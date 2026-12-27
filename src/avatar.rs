//! Shared avatar resolution with strict priority order:
//! 1. `ContactPhoto` — user-set contact photo (local contact, Microsoft Graph `/me/contacts/{id}/photo/$value`,
//!    CardDAV/vCard `PHOTO`, or Google People API when Contacts OAuth scope is already granted).
//! 2. `DirectoryPhoto` — Microsoft 365 work/school same-tenant directory (incremental `User.ReadBasic.All`
//!    consent, resolved by `mail`/`proxyAddresses` to user ID, then `/users/{id}/photos/96x96/$value`).
//! 3. `BrandLogo` — the sender domain's *verified* BIMI logo (VMC, clean CRL), read only from
//!    the BIMI caches through [`bimi_brand_logo_lookup`]; never fetched by the avatar loader.
//! 4. `Initials` — deterministic coloured initials fallback.

use crate::{
    pictures::{self, ReceivingProvider},
    store::{val, Store},
    Result,
};
use base64::Engine;
use image::{imageops::FilterType, ImageFormat, ImageReader};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Cursor,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    time::Duration,
};

/// Hard security cap on raw downloaded/decoded photo bytes (256 KB).
pub const MAX_PHOTO_BYTES: usize = 256 * 1024;
/// Target square dimension (pixels) for downscaled cached avatars.
pub const AVATAR_PX: u32 = 96;
/// Weekly cache refresh interval (7 days).
pub const CACHE_TTL_SECS: i64 = 7 * 24 * 60 * 60;
/// Short in-memory backoff after a transient network/5xx failure (never 7 days).
pub const TRANSIENT_BACKOFF_SECS: i64 = 60;
/// How long a BIMI brand logo (or a "no photo" answer reached while a brand-logo hook is
/// wired) counts as fresh before the BIMI caches are asked again. Far shorter than
/// [`CACHE_TTL_SECS`] so an expired or revoked mark, or a logo that only became known after
/// a message from that domain was checked, shows up within the hour instead of a week.
/// A stale brand logo keeps being shown while it is re-checked (serve-stale-while-revalidate),
/// and is replaced only when the re-check comes back different.
pub const BRAND_LOGO_TTL_SECS: i64 = 60 * 60;
/// Maximum concurrent background avatar fetches.
pub const MAX_CONCURRENCY: usize = 4;
/// Maximum queued visible/recently-visible fetches.
pub const MAX_PENDING_QUEUE: usize = 64;
/// Maximum decoded/negative entries kept in the UI-fast in-memory LRU cache.
pub const MAX_MEMORY_CACHE: usize = 512;
/// Microsoft personal/consumer account (MSA) tenant GUID.
const MSA_TENANT_ID: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";

/// Priority order for the shared round avatar slot.
/// Smaller discriminant = higher priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub enum AvatarSource {
    /// 1. User's own contact photo.
    ContactPhoto = 1,
    /// 2. Organisation directory photo (same-tenant Microsoft work/school).
    DirectoryPhoto = 2,
    /// 3. BIMI brand logo (slot reserved for `t3/sender-logos`).
    BrandLogo = 3,
    /// 4. Deterministic coloured initials fallback.
    Initials = 4,
}

/// Optional brand-logo lookup hook (tier 3, between organisation directory photo and initials).
/// Receives `(account, normalized_address, policy)` so the implementation can enforce
/// picture policy and `AuthorshipVerdict::Signed` before returning any brand logo.
/// Production wires [`bimi_brand_logo_lookup`]; it runs only on loader worker threads.
pub type BrandLogoLookup =
    Arc<dyn Fn(&str, &str, &AvatarPolicy) -> Option<DecodedAvatar> + Send + Sync>;

/// The production tier-3 hook: the sender domain's verified BIMI logo, read from the BIMI
/// worker's existing per-domain caches only ([`crate::bimi::Worker::verified_domain_logo_png`]),
/// so it never fetches and honours "Show sender logos". The hook is only reached after
/// [`resolve_avatar`] has passed the contact-photo setting, authorship, and picture-policy
/// gates, and found no contact or directory photo.
pub fn bimi_brand_logo_lookup(worker: Arc<crate::bimi::Worker>) -> BrandLogoLookup {
    Arc::new(move |_account, address, policy| {
        if !policy.allows_photo() {
            return None;
        }
        let png = worker.verified_domain_logo_png(address)?;
        decode_photo(&png).ok()
    })
}

/// In-memory expiry for a loader result: brand logos, and "no photo" answers that a later
/// brand logo could replace, are re-checked after [`BRAND_LOGO_TTL_SECS`].
fn mem_expiry(source: AvatarSource, fetched_at: i64, now: i64, brand_hook: bool) -> i64 {
    let full = fetched_at.saturating_add(CACHE_TTL_SECS);
    let recheck = source == AvatarSource::BrandLogo || (source == AvatarSource::Initials && brand_hook);
    if recheck {
        full.min(now.saturating_add(BRAND_LOGO_TTL_SECS))
    } else {
        full
    }
}

/// Picture-policy context passed with an avatar request so junk, suspicious, unverified,
/// and blocked-picture senders never trigger remote photo fetches or show cached photos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvatarPolicy {
    pub folder: String,
    pub folder_role: String,
    pub suspicious: bool,
    pub pictures_allowed: bool,
    pub authorship: AuthorshipVerdict,
}

/// Sender authorship verdict derived solely from [`crate::pictures::Authorship::signed_domain`].
/// Fails closed: ONLY [`AuthorshipVerdict::Signed`] allows showing or fetching photos for mail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuthorshipVerdict {
    #[default]
    Unknown,
    Signed,
    PathOnly,
    ForeignTenant,
    Failed,
}

impl AuthorshipVerdict {
    /// Converts a computed [`crate::pictures::Authorship`] using `signed_domain()` as
    /// the sole positive trust gate.
    pub fn from_authorship(a: &pictures::Authorship) -> Self {
        if a.signed_domain().is_some_and(|d| !d.is_empty()) {
            return Self::Signed;
        }
        match a {
            pictures::Authorship::PathOnly { .. } => Self::PathOnly,
            pictures::Authorship::ForeignTenant { .. } => Self::ForeignTenant,
            pictures::Authorship::Failed => Self::Failed,
            pictures::Authorship::Signed(_)
            | pictures::Authorship::NotAddressedToYou { .. }
            | pictures::Authorship::Unknown => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Signed => "signed",
            Self::PathOnly => "path_only",
            Self::ForeignTenant => "foreign_tenant",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    /// Parses a persisted authorship verdict from brief or thread JSON.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "signed" => Self::Signed,
            "path_only" | "pathonly" => Self::PathOnly,
            "foreign_tenant" | "foreigntenant" => Self::ForeignTenant,
            "failed" => Self::Failed,
            _ => Self::Unknown,
        }
    }

    /// Strictest-wins merge when multiple requests share an address.
    pub fn merge_conservative(self, other: Self) -> Self {
        let rank = |v: Self| match v {
            Self::Signed => 0,
            Self::Unknown => 1,
            Self::PathOnly => 2,
            Self::ForeignTenant => 3,
            Self::Failed => 4,
        };
        if rank(self) >= rank(other) { self } else { other }
    }

    /// Fails closed: only an aligned DKIM-signed verdict (`signed_domain().is_some()`)
    /// grants positive trust for displaying or looking up photos on mail.
    pub fn allows_verified_photo(self) -> bool {
        matches!(self, Self::Signed)
    }

    /// Alias kept for clarity at directory lookup call sites.
    pub fn allows_same_tenant_directory(self) -> bool {
        self.allows_verified_photo()
    }
}

impl Default for AvatarPolicy {
    fn default() -> Self {
        Self {
            folder: String::new(),
            folder_role: String::new(),
            suspicious: false,
            pictures_allowed: true,
            authorship: AuthorshipVerdict::Unknown,
        }
    }
}

impl AvatarPolicy {
    /// Policy for non-mail surfaces (People address book, compose recipient chips,
    /// and verified compose autocomplete candidates) where no incoming email headers exist.
    pub fn trusted_surface() -> Self {
        Self {
            folder: String::new(),
            folder_role: String::new(),
            suspicious: false,
            pictures_allowed: true,
            authorship: AuthorshipVerdict::Signed,
        }
    }

    /// Whether ANY photo (cached, local, remote, directory, or brand logo) may be shown
    /// or looked up under this policy. Fails closed on `PathOnly`, `ForeignTenant`,
    /// `Failed`, `Unknown`, suspicious messages, and messages on hold (`!pictures_allowed`).
    pub fn allows_photo(&self) -> bool {
        self.authorship.allows_verified_photo() && !self.suspicious && self.pictures_allowed
    }
}

/// One visible avatar request tagged with its originating account and picture policy.
#[derive(Clone, Debug)]
pub struct AvatarRequest {
    pub account: String,
    pub name: String,
    pub address: String,
    pub policy: AvatarPolicy,
}

/// Downscaled RGBA8 avatar pixels ready for Slint rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedAvatar {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

impl DecodedAvatar {
    pub fn to_slint_image(&self) -> slint::Image {
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            &self.rgba,
            self.width,
            self.height,
        );
        slint::Image::from_rgba8(buf)
    }
}

/// Final resolved avatar ready for display in any avatar slot.
#[derive(Clone, Debug)]
pub struct ResolvedAvatar {
    pub source: AvatarSource,
    pub photo: Option<DecodedAvatar>,
    pub initials: String,
    pub bg: [u8; 3],
    pub fg: [u8; 3],
}

impl ResolvedAvatar {
    pub fn initials_only(name: &str, address: &str) -> Self {
        let (bg, fg) = avatar_colors(address, name);
        Self {
            source: AvatarSource::Initials,
            photo: None,
            initials: initials(name, address),
            bg,
            fg,
        }
    }

    pub fn with_photo(source: AvatarSource, photo: DecodedAvatar, name: &str, address: &str) -> Self {
        let (bg, fg) = avatar_colors(address, name);
        Self {
            source,
            photo: Some(photo),
            initials: initials(name, address),
            bg,
            fg,
        }
    }

    /// The same avatar without a BIMI brand logo. Mail list rows and the Mail reading header
    /// get their verified logo from the per-message BIMI pipeline instead, which sits between
    /// the contact photo and initials there, so a domain logo arriving through the avatar
    /// loader never swaps that slot a second time.
    pub fn without_brand_logo(self) -> Self {
        if self.source != AvatarSource::BrandLogo {
            return self;
        }
        Self {
            source: AvatarSource::Initials,
            photo: None,
            ..self
        }
    }

    pub fn slint_image(&self) -> slint::Image {
        self.photo
            .as_ref()
            .map(DecodedAvatar::to_slint_image)
            .unwrap_or_default()
    }

    pub fn slint_bg(&self) -> slint::Color {
        slint::Color::from_rgb_u8(self.bg[0], self.bg[1], self.bg[2])
    }

    pub fn slint_fg(&self) -> slint::Color {
        slint::Color::from_rgb_u8(self.fg[0], self.fg[1], self.fg[2])
    }
}

/// Outcome of resolving an avatar, distinguishing definite results from transient
/// failures and skipped/policy-blocked/disabled lookups.
#[derive(Clone, Debug)]
pub enum FetchOutcome {
    /// Resolved a photo with its original `fetched_at` timestamp (never renewed on promotion).
    Photo { avatar: ResolvedAvatar, fetched_at: i64 },
    /// Definite "no photo" from a completed remote lookup (cached for 7 days from `fetched_at`).
    NoPhoto { fetched_at: i64 },
    /// Transient failure (5xx, 429, network timeout): short in-memory backoff only, never disk-cached.
    TransientError,
    /// Disabled setting, cancelled, picture-policy blocked, no eligible remote source,
    /// or missing directory consent. `cacheable` is true ONLY when there is definitively
    /// no eligible remote photo source for this account/address (never for temporary
    /// policy holds, disable, or missing consent — so a policy-held BrandLogo never
    /// blocks a later Contact/Directory lookup).
    Skipped {
        avatar: ResolvedAvatar,
        cacheable: bool,
    },
}

impl FetchOutcome {
    pub fn into_resolved(self, name: &str, address: &str) -> ResolvedAvatar {
        match self {
            FetchOutcome::Photo { avatar, .. } | FetchOutcome::Skipped { avatar, .. } => avatar,
            FetchOutcome::NoPhoto { .. } | FetchOutcome::TransientError => {
                ResolvedAvatar::initials_only(name, address)
            }
        }
    }
}

/// Selects the highest-priority candidate (lowest `AvatarSource` rank), falling back to `Initials`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn select_best(
    candidates: impl IntoIterator<Item = (AvatarSource, DecodedAvatar)>,
    name: &str,
    address: &str,
) -> ResolvedAvatar {
    let best = candidates
        .into_iter()
        .filter(|(src, _)| *src != AvatarSource::Initials)
        .min_by_key(|(src, _)| *src);
    match best {
        Some((source, photo)) => ResolvedAvatar::with_photo(source, photo, name, address),
        None => ResolvedAvatar::initials_only(name, address),
    }
}

/// Encrypted cache record persisted in RocksDB under the `avatar` family.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AvatarCacheEntry {
    /// `None` represents a cached negative ("no photo") lookup.
    pub source: Option<AvatarSource>,
    /// Compact downscaled PNG encoded as base64 when `source.is_some()`.
    pub png: Option<String>,
    /// Unix timestamp (seconds) when this result was fetched.
    pub fetched_at: i64,
    /// Whether a contact record existed when this negative result was cached.
    #[serde(default)]
    pub had_contact: bool,
}

impl AvatarCacheEntry {
    pub fn no_photo(now: i64, had_contact: bool) -> Self {
        Self {
            source: None,
            png: None,
            fetched_at: now,
            had_contact,
        }
    }

    pub fn is_fresh(&self, now: i64) -> bool {
        now.saturating_sub(self.fetched_at) < CACHE_TTL_SECS
    }
}

pub(crate) fn is_email_format_char(c: char) -> bool {
    crate::bidi::is_bidi_control(c)
        || matches!(
            c,
            '\u{00AD}' // Soft Hyphen
            | '\u{034F}' // Combining Grapheme Joiner
            | '\u{180E}' // Mongolian Vowel Separator
            | '\u{200B}'..='\u{200D}' // ZWSP, ZWNJ, ZWJ
            | '\u{2060}'..='\u{2064}' // Word Joiner & invisible operators
            | '\u{FEFF}' // BOM / ZWNBSP
        )
}

/// Explicit list of prohibited / spoofing email characters (T3):
/// - invisible format & bidi control characters (`is_email_format_char`)
/// - ASCII / Unicode control characters (`c.is_control()`)
/// - full-width ASCII forms (`U+FF01..=U+FF5E`) and ideographic space (`U+3000`)
/// - compatibility / spoofing single-letter symbols whose case mapping collides
///   with an ASCII letter (`U+212A` Kelvin -> k, `U+017F` long s -> s,
///   `U+2126` Ohm, `U+212B` Angstrom).
/// Ordinary international letters of any script (including German `ß`, Turkish `ı`/`İ`,
/// accented Latin, Arabic, Cyrillic, etc.) stay valid as themselves.
pub(crate) fn is_confusable_email_char(c: char) -> bool {
    is_email_format_char(c)
        || c.is_control()
        || matches!(
            c,
            '\u{FF01}'..='\u{FF5E}'
                | '\u{3000}'
                | '\u{2126}'
                | '\u{212A}'
                | '\u{212B}'
                | '\u{017F}'
        )
}

/// Normalizes an email address for deduplication and DENIAL matching (junk, blocked,
/// compose provenance floor): strips bidi controls and invisible format characters, trims
/// whitespace and angle brackets, and performs full Unicode lowercasing.
pub fn normalize_email(address: &str) -> String {
    let stripped: String = crate::bidi::strip_bidi_controls(address)
        .chars()
        .filter(|&c| !is_email_format_char(c))
        .collect();
    stripped.trim().trim_matches(['<', '>']).trim().to_lowercase()
}

/// Returns `true` only when `raw_address` is safe to use as a positive photo lookup/cache key:
/// denies addresses containing bidi/invisible format characters, control characters,
/// full-width ASCII lookalikes, or non-ASCII characters that fold to ASCII or compatibility
/// singleton letters (`U+212A` Kelvin, `U+212B` Angstrom, `U+2126` Ohm).
pub fn address_photo_eligible(raw_address: &str) -> bool {
    let core = raw_address.trim().trim_matches(['<', '>']).trim();
    if core.is_empty() {
        return false;
    }
    !core.chars().any(is_confusable_email_char)
}

/// Deterministic accessible background/foreground colours for initials circles (WCAG AA).
pub fn avatar_colors(address: &str, name: &str) -> ([u8; 3], [u8; 3]) {
    const PALETTE: [[u8; 3]; 10] = [
        [0x3a, 0x24, 0x9b],
        [0x0f, 0x6c, 0xbd],
        [0x00, 0x73, 0x67],
        [0x1e, 0x7a, 0x3b],
        [0x9a, 0x4b, 0x0a],
        [0xb1, 0x2a, 0x35],
        [0x8a, 0x26, 0x7a],
        [0x4c, 0x4f, 0x82],
        [0x24, 0x6b, 0x82],
        [0x6d, 0x4c, 0x3d],
    ];
    let seed = normalize_email(address);
    let key = if seed.is_empty() {
        name.trim().to_lowercase()
    } else {
        seed
    };
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let bg = PALETTE[(hash as usize) % PALETTE.len()];
    (bg, [0xff, 0xff, 0xff])
}

fn is_rtl_script(c: char) -> bool {
    matches!(
        c as u32,
        0x0590..=0x05FF
            | 0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x08A0..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF
    )
}

/// Computes crisp Unicode- and Arabic/RTL-safe initials from a display name or email address.
pub fn initials(name: &str, address: &str) -> String {
    let cleaned = name
        .trim()
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '<' || c == '>');
    let words: Vec<&str> = cleaned
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
        .collect();
    if let Some(first_word) = words.first() {
        if let Some(first_char) = first_word.chars().find(|c| c.is_alphanumeric()) {
            if is_rtl_script(first_char) {
                return first_char.to_uppercase().collect();
            }
            if words.len() >= 2 {
                if let Some(last_char) = words
                    .last()
                    .and_then(|w| w.chars().find(|c| c.is_alphanumeric()))
                {
                    let mut s: String = first_char.to_uppercase().collect();
                    for ch in last_char.to_uppercase() {
                        s.push(ch);
                    }
                    return s;
                }
            }
            return first_char.to_uppercase().collect();
        }
    }
    let norm = normalize_email(address);
    let local = norm.split('@').next().unwrap_or("");
    let parts: Vec<&str> = local
        .split(['.', '_', '-', '+'])
        .filter(|p| !p.is_empty())
        .collect();
    if let Some(first) = parts.first().and_then(|p| p.chars().find(|c| c.is_alphanumeric())) {
        if parts.len() >= 2 {
            if let Some(last) = parts.last().and_then(|p| p.chars().find(|c| c.is_alphanumeric())) {
                let mut s: String = first.to_uppercase().collect();
                for ch in last.to_uppercase() {
                    s.push(ch);
                }
                return s;
            }
        }
        return first.to_uppercase().collect();
    }
    "?".into()
}

/// Strictly validates and decodes JPEG or PNG bytes (<= 256 KB) and downscales to `<= 96x96` RGBA8.
/// Rejects GIF, WebP, SVG, HTML, BMP, ICO, oversized payloads, and decompression bombs.
pub fn decode_photo(bytes: &[u8]) -> Result<DecodedAvatar> {
    if bytes.is_empty() || bytes.len() > MAX_PHOTO_BYTES {
        return Err("Avatar photo exceeds 256 KB or is empty.".into());
    }
    let format = image::guess_format(bytes)?;
    if !matches!(format, ImageFormat::Jpeg | ImageFormat::Png) {
        return Err("Avatar photo must be JPEG or PNG.".into());
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(16 << 20);
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    use image::ImageDecoder;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || w > 4096 || h > 4096 || u64::from(w) * u64::from(h) > 16_000_000 {
        return Err("Avatar dimensions out of bounds.".into());
    }
    if decoder.total_bytes() > 16 << 20 {
        return Err("Avatar decoded size too large.".into());
    }
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    if w != h {
        let side = w.min(h);
        let x = (w - side) / 2;
        let y = (h - side) / 2;
        img = img.crop_imm(x, y, side, side);
    }
    let side = img.width().min(AVATAR_PX);
    if img.width() > AVATAR_PX || img.height() > AVATAR_PX {
        img = img.resize_exact(side, side, FilterType::Triangle);
    }
    let rgba = img.into_rgba8();
    let (rw, rh) = (rgba.width(), rgba.height());
    Ok(DecodedAvatar {
        width: rw,
        height: rh,
        rgba: Arc::from(rgba.into_raw()),
    })
}

/// Encodes a downscaled `DecodedAvatar` as a compact PNG for encrypted cache storage.
pub fn encode_png(avatar: &DecodedAvatar) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    image::write_buffer_with_format(
        &mut out,
        &avatar.rgba,
        avatar.width,
        avatar.height,
        image::ExtendedColorType::Rgba8,
        ImageFormat::Png,
    )?;
    Ok(out.into_inner())
}

fn unfold_vcard(vcard: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in vcard.replace("\r\n", "\n").split('\n') {
        if let Some(rest) = raw.strip_prefix(' ').or_else(|| raw.strip_prefix('\t')) {
            if let Some(last) = lines.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        lines.push(raw.to_owned());
    }
    lines
}

/// Returns true if a vCard contains an `EMAIL` property matching `normalized_target`.
pub fn vcard_has_email(vcard: &str, normalized_target: &str) -> bool {
    let target = normalize_email(normalized_target);
    if target.is_empty() {
        return false;
    }
    for line in unfold_vcard(vcard) {
        let Some((head, value)) = line.split_once(':') else {
            continue;
        };
        let prop = head.split(';').next().unwrap_or("");
        let prop = prop.rsplit('.').next().unwrap_or(prop);
        if prop.eq_ignore_ascii_case("EMAIL") && normalize_email(value) == target {
            return true;
        }
    }
    false
}

/// Extracts inline photo bytes from a vCard 3.0 or 4.0 `PHOTO` field.
/// Refuses external `http://`, `https://`, or `file://` URIs for privacy and security.
pub fn parse_vcard_photo(vcard: &str) -> Option<Vec<u8>> {
    let max_b64_len = (MAX_PHOTO_BYTES * 4 / 3) + 128;
    for line in unfold_vcard(vcard) {
        let Some((head, value)) = line.split_once(':') else {
            continue;
        };
        let mut head_parts = head.split(';');
        let prop = head_parts.next().unwrap_or("");
        let prop = prop.rsplit('.').next().unwrap_or(prop);
        if !prop.eq_ignore_ascii_case("PHOTO") {
            continue;
        }
        let val_trimmed = value.trim();
        let lower = val_trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("file://") {
            continue;
        }
        let b64_payload = if lower.starts_with("data:") {
            let rest_orig = &val_trimmed["data:".len()..];
            let (meta, data) = rest_orig.split_once(',')?;
            let meta_lower = meta.to_ascii_lowercase();
            if !(meta_lower.starts_with("image/jpeg") || meta_lower.starts_with("image/png"))
                || !meta_lower.contains(";base64")
            {
                continue;
            }
            data
        } else {
            let is_b64 = head_parts.any(|p| {
                let p = p.trim();
                p.eq_ignore_ascii_case("ENCODING=b")
                    || p.eq_ignore_ascii_case("ENCODING=BASE64")
                    || p.eq_ignore_ascii_case("BASE64")
            });
            if !is_b64 {
                continue;
            }
            val_trimmed
        };
        let cleaned: String = b64_payload.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        if cleaned.is_empty() || cleaned.len() > max_b64_len {
            continue;
        }
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&cleaned) {
            if bytes.len() <= MAX_PHOTO_BYTES {
                return Some(bytes);
            }
        }
    }
    None
}

fn email_domain(addr: &str) -> Option<String> {
    let norm = normalize_email(addr);
    let (_, domain) = norm.split_once('@')?;
    let domain = domain.trim();
    (!domain.is_empty() && !domain.contains('@')).then(|| domain.to_owned())
}

/// Returns true ONLY when positive tenant evidence confirms a Microsoft 365 work/school account
/// (non-MSA `homeId` tenant GUID or explicit non-MSA `tenantId`). Fails closed when absent.
pub fn is_microsoft_work_account(config: &Value) -> bool {
    if val(config, "/provider") != "outlook" {
        return false;
    }
    let home_id = val(config, "/homeId");
    if let Some((_, tid)) = home_id.split_once('.') {
        let tid = tid.trim();
        if !tid.is_empty() {
            return !tid.eq_ignore_ascii_case(MSA_TENANT_ID);
        }
    }
    let tenant_id = val(config, "/tenantId");
    let tenant_id = tenant_id.trim();
    if !tenant_id.is_empty() {
        return !tenant_id.eq_ignore_ascii_case(MSA_TENANT_ID);
    }
    false
}

/// Returns true only when `config` is a Microsoft work/school account with positive tenant
/// evidence AND `sender_email` belongs to the same organisation tenant.
pub fn is_same_tenant_sender(config: &Value, sender_email: &str) -> bool {
    if !is_microsoft_work_account(config) {
        return false;
    }
    let Some(sender_domain) = email_domain(sender_email) else {
        return false;
    };
    if let Some(account_domain) = email_domain(&val(config, "/email")) {
        if sender_domain.eq_ignore_ascii_case(&account_domain) {
            return true;
        }
    }
    if config["tenant"]["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|d| d.trim().eq_ignore_ascii_case(&sender_domain))
    {
        return true;
    }
    config["tenantDomains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|d| d.trim().eq_ignore_ascii_case(&sender_domain))
}

fn trace_avatar(account: &str, email: &str, event: &str) {
    let Ok(path) = std::env::var("BAREED_AVATAR_TRACE") else {
        return;
    };
    if path.trim().is_empty() {
        return;
    }
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(normalize_email(email).as_bytes());
    let digest = hasher.finalize();
    let short_hash = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(
            f,
            "{} acct={} addr_sha={} {}",
            chrono::Utc::now().to_rfc3339(),
            account,
            short_hash,
            event
        );
    }
}

fn local_contact_photo(contact: &Value) -> Option<DecodedAvatar> {
    if let Some(b64) = contact["photoPng"].as_str().filter(|s| !s.is_empty()) {
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
            if let Ok(decoded) = decode_photo(&bytes) {
                return Some(decoded);
            }
        }
    }
    if let Some(vcard) = contact["vcard"].as_str().filter(|s| !s.is_empty()) {
        if let Some(bytes) = parse_vcard_photo(vcard) {
            if let Ok(decoded) = decode_photo(&bytes) {
                return Some(decoded);
            }
        }
    }
    None
}

impl AvatarPolicy {
    /// Combines two policies for the same address conservatively (order-independent,
    /// strictest wins on EVERY dimension):
    /// - Any junk folder wins over non-junk;
    /// - Any non-own-mail folder (e.g. Inbox) wins over an own-mail folder (Sent/Drafts/Outbox),
    ///   so merging `[Sent, Inbox]` or `[Inbox, Sent]` never bypasses `ask_before_pictures`;
    /// - `suspicious` ORs, `pictures_allowed` ANDs, and `authorship` takes the strictest verdict.
    pub fn merge_conservative(&self, other: &Self) -> Self {
        let self_junk = pictures::is_junk_folder(
            &self.folder,
            &self.folder_role,
            ReceivingProvider::Generic,
        );
        let other_junk = pictures::is_junk_folder(
            &other.folder,
            &other.folder_role,
            ReceivingProvider::Generic,
        );
        let self_own = pictures::is_own_mail_role(&self.folder_role, pictures::RoleSource::Server);
        let other_own =
            pictures::is_own_mail_role(&other.folder_role, pictures::RoleSource::Server);
        let (folder, folder_role) = if self_junk {
            (self.folder.clone(), self.folder_role.clone())
        } else if other_junk {
            (other.folder.clone(), other.folder_role.clone())
        } else if !self_own && other_own {
            (self.folder.clone(), self.folder_role.clone())
        } else if self_own && !other_own {
            (other.folder.clone(), other.folder_role.clone())
        } else if !self.folder.is_empty() || !self.folder_role.is_empty() {
            (self.folder.clone(), self.folder_role.clone())
        } else {
            (other.folder.clone(), other.folder_role.clone())
        };
        Self {
            folder,
            folder_role,
            suspicious: self.suspicious || other.suspicious,
            pictures_allowed: self.pictures_allowed && other.pictures_allowed,
            authorship: self.authorship.merge_conservative(other.authorship),
        }
    }
}

/// Checks whether Bareed's picture policy permits remote photo fetches for this sender/message.
/// Junk, suspicious, blocked-sender, blocked-picture, and untrusted (when ask-before-pictures is on)
/// messages NEVER make remote photo lookups; local contact photos are checked beforehand.
fn remote_photo_allowed(
    store: &Store,
    account: &str,
    config: &Value,
    name: &str,
    address: &str,
    policy: &AvatarPolicy,
) -> bool {
    if !crate::connectivity::POLICY.optional_downloads()
        || !policy.pictures_allowed
        || policy.suspicious
    {
        return false;
    }
    let provider = ReceivingProvider::from_account_config(config);
    if !policy.folder.is_empty() || !policy.folder_role.is_empty() {
        if pictures::is_junk_folder(&policy.folder, &policy.folder_role, provider) {
            return false;
        }
    }
    if pictures::display_name_impersonates(name, address) {
        return false;
    }
    if store.is_blocked_sender(account, address).unwrap_or(false) {
        return false;
    }
    if store.is_picture_blocked(account, address).unwrap_or(false) {
        return false;
    }
    let (cfg_role, cfg_role_source) =
        pictures::folder_role_and_source_in_config(config, &policy.folder);
    let eff_role = if policy.folder_role.is_empty() {
        cfg_role.as_str()
    } else {
        policy.folder_role.as_str()
    };
    let is_trusted_own = address_photo_eligible(address)
        && store.is_own_address(account, address).unwrap_or(false)
        && pictures::is_own_mail_role(eff_role, cfg_role_source);
    if store.ask_before_pictures().unwrap_or(false)
        && !is_trusted_own
        && !store.trusted_sender(account, address).unwrap_or(false)
    {
        return false;
    }
    true
}

/// Resolves an avatar for `(account, address)` at timestamp `now` on a trusted non-mail surface.
#[cfg_attr(not(test), allow(dead_code))]
pub fn fetch_avatar_at(
    store: &Store,
    account: &str,
    name: &str,
    address: &str,
    now: i64,
) -> Result<ResolvedAvatar> {
    Ok(resolve_avatar(
        store,
        account,
        name,
        address,
        now,
        &AvatarPolicy::trusted_surface(),
        None,
        &|| false,
    )?
    .into_resolved(name, address))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn fetch_avatar_with_brand(
    store: &Store,
    account: &str,
    name: &str,
    address: &str,
    now: i64,
    brand_logo: Option<&BrandLogoLookup>,
) -> Result<ResolvedAvatar> {
    Ok(resolve_avatar(
        store,
        account,
        name,
        address,
        now,
        &AvatarPolicy::trusted_surface(),
        brand_logo,
        &|| false,
    )?
    .into_resolved(name, address))
}

/// Core priority-ordered avatar resolver returning a rich [`FetchOutcome`]:
/// - Checks setting & cancellation token (never caches disabled/cancelled results)
/// - Enforces [`AvatarPolicy::allows_photo`] (`AuthorshipVerdict::Signed`, not suspicious,
///   not held) BEFORE local contact photos, encrypted cache, remote lookups, or brand logos
/// - Priority 1a: Local contact photo / vCard `PHOTO` (allowed once authorship/hold gate passes)
/// - Enforces picture policy before any remote lookup or brand logo
/// - Runs contact-id check before honoring any negative cache entry
/// - Preserves original `fetched_at` on cache hit
/// - Never writes 7-day negative cache for non-fetched, consent-missing, or transient failures
#[allow(clippy::too_many_arguments)]
pub fn resolve_avatar(
    store: &Store,
    account: &str,
    name: &str,
    address: &str,
    now: i64,
    policy: &AvatarPolicy,
    brand_logo: Option<&BrandLogoLookup>,
    cancelled: &dyn Fn() -> bool,
) -> Result<FetchOutcome> {
    let norm = normalize_email(address);
    if norm.is_empty() || !address_photo_eligible(address) {
        return Ok(FetchOutcome::Skipped {
            avatar: ResolvedAvatar::initials_only(name, address),
            cacheable: false,
        });
    }

    if cancelled() || !store.show_contact_photos()? {
        trace_avatar(account, &norm, "skipped=disabled-or-cancelled");
        return Ok(FetchOutcome::Skipped {
            avatar: ResolvedAvatar::initials_only(name, address),
            cacheable: false,
        });
    }

    // Fail closed: no photo (local, cached, remote, directory, or brand logo) may ever
    // show for PathOnly, ForeignTenant, Failed, Unknown, suspicious, or held messages.
    if !policy.allows_photo() {
        trace_avatar(account, &norm, "skipped=authorship-or-hold");
        return Ok(FetchOutcome::Skipped {
            avatar: ResolvedAvatar::initials_only(name, address),
            cacheable: false,
        });
    }

    // Snapshot the account's persisted purge revision BEFORE reading contacts or
    // hitting the provider so any concurrent contact save/delete/account purge
    // aborts our cache commit transactionally in RocksDB.
    let start_purge_rev = store.avatar_purge_rev(account)?;

    // Priority 1a: Local contact photo or vCard PHOTO stored in Bareed (works for ALL accounts,
    // including Proton, once authorship/hold gate has passed).
    let contact = store.contact_for_email(account, &norm)?;
    if let Some((ref c, _)) = contact {
        if let Some(local_photo) = local_contact_photo(c) {
            trace_avatar(account, &norm, "hit=local-contact");
            return Ok(FetchOutcome::Photo {
                avatar: ResolvedAvatar::with_photo(AvatarSource::ContactPhoto, local_photo, name, address),
                fetched_at: now,
            });
        }
    }

    let Some(config) = store.try_config(account)? else {
        return Ok(FetchOutcome::Skipped {
            avatar: ResolvedAvatar::initials_only(name, address),
            cacheable: false,
        });
    };

    // Enforce picture policy: junk, suspicious, blocked-sender, and blocked-picture senders
    // must make ZERO remote photo lookups and must NEVER invoke brand logos.
    if !remote_photo_allowed(store, account, &config, name, &norm, policy) {
        trace_avatar(account, &norm, "skipped=picture-policy");
        return Ok(FetchOutcome::Skipped {
            avatar: ResolvedAvatar::initials_only(name, address),
            cacheable: false,
        });
    }

    // Brand logo tier 3 closure is ONLY invoked after both authorship (`Signed`) and
    // picture policy (`remote_photo_allowed`) have succeeded.
    let brand_or_initials = || -> ResolvedAvatar {
        if let Some(lookup) = brand_logo {
            if let Some(logo) = lookup(account, &norm, policy) {
                return ResolvedAvatar::with_photo(AvatarSource::BrandLogo, logo, name, address);
            }
        }
        ResolvedAvatar::initials_only(name, address)
    };

    let provider = val(&config, "/provider");
    let contact_id = contact
        .as_ref()
        .filter(|(_, own)| *own)
        .map(|(c, _)| val(c, "/id"))
        .filter(|id| !id.is_empty());
    let had_contact = contact_id.is_some();

    // Check encrypted cache (preserving original `fetched_at`!).
    // Authorship & picture policy are already verified above before honoring any cached photo.
    // Run contact-id check before honoring a negative cache entry: if the sender became a
    // contact since a previous non-contact negative entry, bypass the stale negative cache.
    if let Some(cached) = store.cached_avatar(account, &norm)? {
        if cached.is_fresh(now) {
            if let (Some(source), Some(png_b64)) = (cached.source, cached.png.as_deref()) {
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(png_b64) {
                    if let Ok(decoded) = decode_photo(&bytes) {
                        trace_avatar(account, &norm, &format!("cache-hit={source:?}"));
                        return Ok(FetchOutcome::Photo {
                            avatar: ResolvedAvatar::with_photo(source, decoded, name, address),
                            fetched_at: cached.fetched_at,
                        });
                    }
                }
            } else if !had_contact || cached.had_contact {
                trace_avatar(account, &norm, "cache-hit=no-photo");
                let brand = brand_or_initials();
                if brand.photo.is_some() {
                    // The logo was looked up just now; the no-photo entry's age is not its age.
                    return Ok(FetchOutcome::Photo {
                        avatar: brand,
                        fetched_at: now,
                    });
                }
                return Ok(FetchOutcome::NoPhoto {
                    fetched_at: cached.fetched_at,
                });
            }
        }
    }

    // Determine eligible remote provider request. If none is eligible, NEVER write a 7-day negative cache.
    let req = match provider.as_str() {
        "outlook" => {
            let directory_upn = if is_same_tenant_sender(&config, &norm)
                && policy.authorship.allows_same_tenant_directory()
                && config["directoryConsentMissing"] != true
            {
                Some(norm.clone())
            } else {
                None
            };
            if contact_id.is_none() && directory_upn.is_none() {
                let consent_held = is_same_tenant_sender(&config, &norm)
                    && config["directoryConsentMissing"] == true;
                trace_avatar(account, &norm, "skipped=outlook-no-eligible-remote");
                return Ok(FetchOutcome::Skipped {
                    avatar: brand_or_initials(),
                    cacheable: !consent_held && policy.authorship.allows_same_tenant_directory(),
                });
            }
            json!({
                "op": "contact-photo",
                "email": norm,
                "contactId": contact_id.unwrap_or_default(),
                "directoryUpn": directory_upn.unwrap_or_default(),
            })
        }
        "imap" if config["google"] == true => {
            if !crate::provider::google::has_contacts_scope(&config) {
                trace_avatar(account, &norm, "skipped=google-no-contacts-scope");
                return Ok(FetchOutcome::Skipped {
                    avatar: brand_or_initials(),
                    cacheable: true,
                });
            }
            json!({"op": "contact-photo", "email": norm})
        }
        "imap" if !val(&config, "/carddavUrl").trim().is_empty() => {
            json!({"op": "contact-photo", "email": norm})
        }
        _ => {
            trace_avatar(account, &norm, "skipped=no-remote-source");
            return Ok(FetchOutcome::Skipped {
                avatar: brand_or_initials(),
                cacheable: true,
            });
        }
    };

    // Re-check cancellation and setting IMMEDIATELY before provider dispatch.
    if cancelled() || !store.show_contact_photos()? {
        trace_avatar(account, &norm, "cancelled-before-dispatch");
        return Ok(FetchOutcome::Skipped {
            avatar: ResolvedAvatar::initials_only(name, address),
            cacheable: false,
        });
    }

    let reply = match crate::jobs::provider_contact_photo(store, account, req) {
        Ok(r) => r,
        Err(e) => {
            trace_avatar(account, &norm, &format!("transient-err={e}"));
            return Ok(FetchOutcome::TransientError);
        }
    };

    if cancelled() || !store.show_contact_photos()? {
        trace_avatar(account, &norm, "cancelled-after-dispatch");
        return Ok(FetchOutcome::Skipped {
            avatar: ResolvedAvatar::initials_only(name, address),
            cacheable: false,
        });
    }

    if reply["needsConsent"] == true || reply["authError"] == true {
        trace_avatar(account, &norm, "skipped=needs-consent-or-auth-error");
        return Ok(FetchOutcome::Skipped {
            avatar: brand_or_initials(),
            cacheable: false,
        });
    }

    if reply["malformed"] == true || reply["rejected"] == true || reply["collectionMissing"] == true {
        trace_avatar(account, &norm, "remote=malformed-rejected-or-collection-missing");
        return Ok(FetchOutcome::TransientError);
    }

    if reply["noPhoto"] == true {
        if cancelled() || !store.show_contact_photos()? {
            return Ok(FetchOutcome::Skipped {
                avatar: ResolvedAvatar::initials_only(name, address),
                cacheable: false,
            });
        }
        let committed = store
            .put_cached_avatar_if_rev(
                account,
                &norm,
                &AvatarCacheEntry::no_photo(now, had_contact),
                start_purge_rev,
            )
            .unwrap_or(false);
        if !committed {
            trace_avatar(account, &norm, "aborted=purge-rev-changed");
            return Ok(FetchOutcome::Skipped {
                avatar: ResolvedAvatar::initials_only(name, address),
                cacheable: false,
            });
        }
        trace_avatar(account, &norm, "remote=no-photo");
        let brand = brand_or_initials();
        if brand.photo.is_some() {
            return Ok(FetchOutcome::Photo {
                avatar: brand,
                fetched_at: now,
            });
        }
        return Ok(FetchOutcome::NoPhoto { fetched_at: now });
    }

    if let Some(b64) = reply["bytes"].as_str() {
        let source = match reply["source"].as_str() {
            Some("contact") => AvatarSource::ContactPhoto,
            Some("directory") => AvatarSource::DirectoryPhoto,
            _ => AvatarSource::ContactPhoto,
        };
        if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64) {
            if let Ok(decoded) = decode_photo(&raw) {
                if cancelled() || !store.show_contact_photos()? {
                    return Ok(FetchOutcome::Skipped {
                        avatar: ResolvedAvatar::initials_only(name, address),
                        cacheable: false,
                    });
                }
                if let Ok(png) = encode_png(&decoded) {
                    let entry = AvatarCacheEntry {
                        source: Some(source),
                        png: Some(base64::engine::general_purpose::STANDARD.encode(&png)),
                        fetched_at: now,
                        had_contact,
                    };
                    let committed = store
                        .put_cached_avatar_if_rev(account, &norm, &entry, start_purge_rev)
                        .unwrap_or(false);
                    if !committed {
                        trace_avatar(account, &norm, "aborted=purge-rev-changed");
                        return Ok(FetchOutcome::Skipped {
                            avatar: ResolvedAvatar::initials_only(name, address),
                            cacheable: false,
                        });
                    }
                }
                trace_avatar(account, &norm, &format!("remote-ok={source:?}"));
                return Ok(FetchOutcome::Photo {
                    avatar: ResolvedAvatar::with_photo(source, decoded, name, address),
                    fetched_at: now,
                });
            }
        }
        // Malformed or unsupported image payload: reject without writing a 7-day negative cache.
        trace_avatar(account, &norm, "remote=rejected-decode");
        return Ok(FetchOutcome::TransientError);
    }

    if cancelled() || !store.show_contact_photos()? {
        return Ok(FetchOutcome::Skipped {
            avatar: ResolvedAvatar::initials_only(name, address),
            cacheable: false,
        });
    }
    let committed = store
        .put_cached_avatar_if_rev(
            account,
            &norm,
            &AvatarCacheEntry::no_photo(now, had_contact),
            start_purge_rev,
        )
        .unwrap_or(false);
    if !committed {
        return Ok(FetchOutcome::Skipped {
            avatar: ResolvedAvatar::initials_only(name, address),
            cacheable: false,
        });
    }
    let brand = brand_or_initials();
    if brand.photo.is_some() {
        return Ok(FetchOutcome::Photo {
            avatar: brand,
            fetched_at: now,
        });
    }
    Ok(FetchOutcome::NoPhoto { fetched_at: now })
}

#[derive(Clone)]
struct MemEntry {
    /// After this the entry is re-checked on the next visible request.
    expires_at: i64,
    /// Until this the entry is still shown while it is re-checked. Equal to `expires_at`
    /// except for brand logos, which are served stale so a re-check never flashes initials.
    serve_until: i64,
    source: AvatarSource,
    photo: Option<DecodedAvatar>,
    transient_backoff: bool,
}

impl MemEntry {
    fn new(expires_at: i64, now: i64, source: AvatarSource, photo: Option<DecodedAvatar>) -> Self {
        let serve_until = if source == AvatarSource::BrandLogo && photo.is_some() {
            expires_at.max(now.saturating_add(CACHE_TTL_SECS))
        } else {
            expires_at
        };
        Self {
            expires_at,
            serve_until,
            source,
            photo,
            transient_backoff: false,
        }
    }

    fn is_brand_logo(&self) -> bool {
        self.source == AvatarSource::BrandLogo && self.photo.is_some() && !self.transient_backoff
    }
}

struct PendingJob {
    account: String,
    address: String,
    name: String,
    policy: AvatarPolicy,
    gen: u64,
    policy_rev: u64,
}

struct LoaderState {
    enabled: bool,
    shutdown: bool,
    gen: u64,
    /// Bumped by [`AvatarLoader::drop_brand_logos`]; a brand logo looked up under an older
    /// epoch (e.g. while "Show sender logos" was being turned off) is never cached or shown.
    brand_epoch: u64,
    mem_cache: HashMap<(String, String), MemEntry>,
    mem_order: VecDeque<(String, String)>,
    /// Active workers keyed by `(account, address, job_gen, purge_ver, policy_rev, brand_epoch)`
    /// so disabling/re-enabling, purging an account, changing policy, or toggling sender logos
    /// never drops fresh fetches behind a superseded one.
    in_flight: HashSet<(String, String, u64, u64, u64, u64)>,
    pending: VecDeque<PendingJob>,
    pending_set: HashSet<(String, String)>,
    purged_accounts: HashMap<String, u64>,
    purge_atoms: HashMap<String, Arc<AtomicU64>>,
    /// Per-`(account, address)` latest policy + global monotonic revision + atomic for instant
    /// cancellation of superseded in-flight workers when policy tightens or relaxes.
    policy_state: HashMap<(String, String), (AvatarPolicy, u64, Arc<AtomicU64>)>,
    policy_order: VecDeque<(String, String)>,
    next_policy_rev: u64,
    active_workers: usize,
    #[cfg(test)]
    observed_submissions: Vec<(String, String, AvatarPolicy)>,
}

impl LoaderState {
    fn purge_atom(&mut self, account: &str) -> Arc<AtomicU64> {
        let initial = self.purged_accounts.get(account).copied().unwrap_or(0);
        self.purge_atoms
            .entry(account.to_owned())
            .or_insert_with(|| Arc::new(AtomicU64::new(initial)))
            .clone()
    }

    fn alloc_policy_rev(&mut self) -> u64 {
        self.next_policy_rev = self.next_policy_rev.wrapping_add(1).max(1);
        self.next_policy_rev
    }

    fn touch_policy(&mut self, key: &(String, String)) {
        if let Some(pos) = self.policy_order.iter().position(|k| k == key) {
            self.policy_order.remove(pos);
            self.policy_order.push_back(key.clone());
        }
    }

    fn policy_entry(
        &mut self,
        key: &(String, String),
        policy: &AvatarPolicy,
    ) -> (u64, Arc<AtomicU64>, bool) {
        if self.policy_state.contains_key(key) {
            self.touch_policy(key);
            let changed = self
                .policy_state
                .get(key)
                .is_some_and(|(prev_pol, _, _)| prev_pol != policy);
            if changed {
                let next_rev = self.alloc_policy_rev();
                let (prev_pol, rev, atom) = self.policy_state.get_mut(key).unwrap();
                *prev_pol = policy.clone();
                *rev = next_rev;
                atom.store(next_rev, Ordering::Release);
                return (next_rev, atom.clone(), true);
            }
            let (_, rev, atom) = self.policy_state.get(key).unwrap();
            return (*rev, atom.clone(), false);
        }
        // Bounded LRU eviction: never clear the whole map or reset revision numbers.
        let cap = MAX_MEMORY_CACHE * 2;
        while self.policy_order.len() >= cap {
            if let Some(evicted) = self.policy_order.pop_front() {
                self.policy_state.remove(&evicted);
            }
        }
        let rev = self.alloc_policy_rev();
        let atom = Arc::new(AtomicU64::new(rev));
        self.policy_order.push_back(key.clone());
        self.policy_state
            .insert(key.clone(), (policy.clone(), rev, atom.clone()));
        (rev, atom, false)
    }

    fn policy_atom_for(&mut self, key: &(String, String), policy: &AvatarPolicy) -> (u64, Arc<AtomicU64>) {
        if let Some((_, rev, atom)) = self.policy_state.get(key) {
            return (*rev, atom.clone());
        }
        let (rev, atom, _) = self.policy_entry(key, policy);
        (rev, atom)
    }

    fn touch_mem(&mut self, key: &(String, String)) {
        if let Some(pos) = self.mem_order.iter().position(|k| k == key) {
            self.mem_order.remove(pos);
            self.mem_order.push_back(key.clone());
        }
    }

    fn insert_mem(&mut self, key: (String, String), entry: MemEntry) {
        if self.mem_cache.contains_key(&key) {
            self.touch_mem(&key);
        } else {
            while self.mem_order.len() >= MAX_MEMORY_CACHE {
                if let Some(evicted) = self.mem_order.pop_front() {
                    self.mem_cache.remove(&evicted);
                }
            }
            self.mem_order.push_back(key.clone());
        }
        self.mem_cache.insert(key, entry);
    }

    fn purge_account_locked(&mut self, account: &str) {
        let next = {
            let e = self.purged_accounts.entry(account.to_owned()).or_default();
            *e = e.wrapping_add(1);
            *e
        };
        let atom = self.purge_atom(account);
        atom.store(next, Ordering::Release);
        self.mem_cache.retain(|(a, _), _| a != account);
        self.mem_order.retain(|(a, _)| a != account);
        self.pending.retain(|j| j.account != account);
        self.pending_set.retain(|(a, _)| a != account);
        self.policy_state.retain(|(a, _), _| a != account);
        self.policy_order.retain(|(a, _)| a != account);
    }
}

type ReadyCallback =
    Arc<dyn Fn(String, String, ResolvedAvatar, i64, u64, u64, u64, bool) + Send + Sync>;

/// Bounded background avatar loader with per-address deduplication, cancellation on
/// disable/account removal, and strict viewport-limited queuing.
pub struct AvatarLoader {
    store: Arc<Store>,
    shared: Arc<(Mutex<LoaderState>, Condvar)>,
    enabled_flag: Arc<AtomicBool>,
    gen_flag: Arc<AtomicU64>,
    on_ready: ReadyCallback,
}

impl AvatarLoader {
    #[cfg(test)]
    pub fn new(
        store: Arc<Store>,
        enabled: bool,
        on_ready: impl Fn(String, String, ResolvedAvatar, i64) + Send + Sync + 'static,
    ) -> Self {
        Self::with_brand_logo(store, enabled, None, on_ready)
    }

    #[cfg(test)]
    pub fn new_stamped(
        store: Arc<Store>,
        enabled: bool,
        on_ready: impl Fn(String, String, ResolvedAvatar, i64, u64, u64, u64, bool)
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self::with_brand_logo_stamped(store, enabled, None, on_ready)
    }

    #[cfg(test)]
    pub fn with_brand_logo(
        store: Arc<Store>,
        enabled: bool,
        brand_logo: Option<BrandLogoLookup>,
        on_ready: impl Fn(String, String, ResolvedAvatar, i64) + Send + Sync + 'static,
    ) -> Self {
        Self::with_brand_logo_stamped(
            store,
            enabled,
            brand_logo,
            move |acct, addr, resolved, fetched_at, _, _, _, _| {
                on_ready(acct, addr, resolved, fetched_at)
            },
        )
    }

    pub fn with_brand_logo_stamped(
        store: Arc<Store>,
        enabled: bool,
        brand_logo: Option<BrandLogoLookup>,
        on_ready: impl Fn(String, String, ResolvedAvatar, i64, u64, u64, u64, bool)
            + Send
            + Sync
            + 'static,
    ) -> Self {
        let enabled_flag = Arc::new(AtomicBool::new(enabled));
        let gen_flag = Arc::new(AtomicU64::new(0));
        let shared = Arc::new((
            Mutex::new(LoaderState {
                enabled,
                shutdown: false,
                gen: 0,
                brand_epoch: 0,
                mem_cache: HashMap::new(),
                mem_order: VecDeque::new(),
                in_flight: HashSet::new(),
                pending: VecDeque::new(),
                pending_set: HashSet::new(),
                purged_accounts: HashMap::new(),
                purge_atoms: HashMap::new(),
                policy_state: HashMap::new(),
                policy_order: VecDeque::new(),
                next_policy_rev: 0,
                active_workers: 0,
                #[cfg(test)]
                observed_submissions: Vec::new(),
            }),
            Condvar::new(),
        ));
        let on_ready: ReadyCallback = Arc::new(on_ready);
        for _ in 0..MAX_CONCURRENCY {
            let shared = shared.clone();
            let store = store.clone();
            let on_ready = on_ready.clone();
            let brand_logo = brand_logo.clone();
            let has_brand_hook = brand_logo.is_some();
            let enabled_flag = enabled_flag.clone();
            let gen_flag = gen_flag.clone();
            std::thread::spawn(move || {
                let _hold = store.holders.hold(crate::holders::Holder::AvatarLoader);
                loop {
                    let (job, purge_ver, purge_atom, policy_atom, job_brand_epoch) = {
                        let (lock, cv) = &*shared;
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if st.shutdown {
                                return;
                            }
                            if st.enabled {
                                if let Some(job) = st.pending.pop_front() {
                                    let key = (job.account.clone(), job.address.clone());
                                    st.pending_set.remove(&key);
                                    if job.gen != st.gen {
                                        continue;
                                    }
                                    let (cur_pol_rev, pol_atom) = st.policy_atom_for(&key, &job.policy);
                                    if job.policy_rev != cur_pol_rev {
                                        continue;
                                    }
                                    let pv = st.purged_accounts.get(&job.account).copied().unwrap_or(0);
                                    let brand_epoch = st.brand_epoch;
                                    let flight_key = (
                                        job.account.clone(),
                                        job.address.clone(),
                                        job.gen,
                                        pv,
                                        job.policy_rev,
                                        brand_epoch,
                                    );
                                    if !st.in_flight.insert(flight_key) {
                                        continue;
                                    }
                                    let atom = st.purge_atom(&job.account);
                                    st.active_workers += 1;
                                    break (job, pv, atom, pol_atom, brand_epoch);
                                }
                            }
                            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                    };

                    let job_gen = job.gen;
                    let job_pol_rev = job.policy_rev;
                    let ef = enabled_flag.clone();
                    let gf = gen_flag.clone();
                    let pa = purge_atom.clone();
                    let poa = policy_atom.clone();
                    let cancel_check = move || {
                        !ef.load(Ordering::Acquire)
                            || gf.load(Ordering::Acquire) != job_gen
                            || pa.load(Ordering::Acquire) != purge_ver
                            || poa.load(Ordering::Acquire) != job_pol_rev
                    };

                    let now = chrono::Utc::now().timestamp();
                    let outcome = resolve_avatar(
                        &store,
                        &job.account,
                        &job.name,
                        &job.address,
                        now,
                        &job.policy,
                        brand_logo.as_ref(),
                        &cancel_check,
                    )
                    .unwrap_or(FetchOutcome::TransientError);

                    let notify_payload = {
                        let (lock, _) = &*shared;
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        let key = (job.account.clone(), job.address.clone());
                        st.in_flight.remove(&(
                            job.account.clone(),
                            job.address.clone(),
                            job_gen,
                            purge_ver,
                            job_pol_rev,
                            job_brand_epoch,
                        ));
                        let cur_pv = st.purged_accounts.get(&job.account).copied().unwrap_or(0);
                        let cur_pol_rev = st
                            .policy_state
                            .get(&key)
                            .map(|(_, r, _)| *r)
                            .unwrap_or(job_pol_rev);
                        let still_valid = st.enabled
                            && !st.shutdown
                            && st.gen == job_gen
                            && cur_pv == purge_ver
                            && cur_pol_rev == job_pol_rev;
                        // Any answer looked up before "Show sender logos" changed is dropped (neither
                        // cached nor shown): a logo found while turning them off, or a "no logo"
                        // found while turning them on. The request made after the toggle runs
                        // alongside it (the in-flight key carries the epoch) and decides.
                        let stale_epoch = st.brand_epoch != job_brand_epoch;
                        // The brand logo this address showed before the re-check, if any.
                        let prev_brand = st
                            .mem_cache
                            .get(&key)
                            .filter(|e| e.is_brand_logo())
                            .and_then(|e| e.photo.clone());
                        // A re-check that finds the same logo refreshes the entry quietly.
                        let unchanged = |avatar: &ResolvedAvatar| {
                            avatar.source == AvatarSource::BrandLogo
                                && prev_brand.is_some()
                                && avatar.photo == prev_brand
                        };
                        if still_valid && stale_epoch {
                            None
                        } else if still_valid {
                            match outcome {
                                FetchOutcome::Photo { avatar, fetched_at } => {
                                    let same = unchanged(&avatar);
                                    st.insert_mem(
                                        key,
                                        MemEntry::new(
                                            mem_expiry(avatar.source, fetched_at, now, has_brand_hook),
                                            now,
                                            avatar.source,
                                            avatar.photo.clone(),
                                        ),
                                    );
                                    (!same).then_some((avatar, fetched_at, job_pol_rev, false))
                                }
                                FetchOutcome::NoPhoto { fetched_at } => {
                                    st.insert_mem(
                                        key,
                                        MemEntry::new(
                                            mem_expiry(AvatarSource::Initials, fetched_at, now, has_brand_hook),
                                            now,
                                            AvatarSource::Initials,
                                            None,
                                        ),
                                    );
                                    Some((
                                        ResolvedAvatar::initials_only(&job.name, &job.address),
                                        fetched_at,
                                        job_pol_rev,
                                        true,
                                    ))
                                }
                                FetchOutcome::TransientError => {
                                    let kept_brand = match st.mem_cache.get_mut(&key) {
                                        Some(e) if e.is_brand_logo() => {
                                            // Keep showing the brand logo; try again after the backoff.
                                            e.expires_at = now.saturating_add(TRANSIENT_BACKOFF_SECS);
                                            true
                                        }
                                        _ => false,
                                    };
                                    if !kept_brand {
                                        // Short backoff in memory; NEVER 7 days, NEVER disk-cached.
                                        st.insert_mem(
                                            key,
                                            MemEntry {
                                                expires_at: now.saturating_add(TRANSIENT_BACKOFF_SECS),
                                                serve_until: now.saturating_add(TRANSIENT_BACKOFF_SECS),
                                                source: AvatarSource::Initials,
                                                photo: None,
                                                transient_backoff: true,
                                            },
                                        );
                                    }
                                    None
                                }
                                FetchOutcome::Skipped { avatar, cacheable } => {
                                    if avatar.photo.is_some() {
                                        let same = unchanged(&avatar);
                                        // Brand logos are cached (for their short re-check time) even
                                        // when the skip itself is not cacheable, e.g. a same-tenant
                                        // sender awaiting directory consent, so replace-once applies.
                                        if cacheable || avatar.source == AvatarSource::BrandLogo {
                                            st.insert_mem(
                                                key,
                                                MemEntry::new(
                                                    mem_expiry(avatar.source, now, now, has_brand_hook),
                                                    now,
                                                    avatar.source,
                                                    avatar.photo.clone(),
                                                ),
                                            );
                                        }
                                        (!same).then_some((avatar, now, job_pol_rev, false))
                                    } else if !job.policy.allows_photo() {
                                        // Policy denied this address: emit initials replacement so
                                        // the UI never retains a previously displayed photo.
                                        Some((avatar, now, job_pol_rev, false))
                                    } else if prev_brand.is_some() {
                                        // The re-check, run under an allowing policy and the current
                                        // setting, found no logo any more (expired, revoked, or the
                                        // sender is now picture-blocked): replace the stale logo once.
                                        st.mem_cache.remove(&key);
                                        st.mem_order.retain(|k| k != &key);
                                        Some((avatar, now, job_pol_rev, true))
                                    } else {
                                        None
                                    }
                                }
                            }
                        } else if st.enabled
                            && !st.shutdown
                            && st.gen == job_gen
                            && cur_pv == purge_ver
                            && cur_pol_rev != job_pol_rev
                            && st
                                .policy_state
                                .get(&key)
                                .is_some_and(|(cur_pol, _, _)| !cur_pol.allows_photo())
                        {
                            // Policy tightened while this worker ran: deliver an initials
                            // replacement stamped with the current policy revision.
                            Some((
                                ResolvedAvatar::initials_only(&job.name, &job.address),
                                now,
                                cur_pol_rev,
                                false,
                            ))
                        } else {
                            None
                        }
                    };

                    if let Some((resolved, fetched_at, stamp_pol_rev, evict_cache)) = notify_payload
                    {
                        on_ready(
                            job.account,
                            job.address,
                            resolved,
                            fetched_at,
                            job_gen,
                            purge_ver,
                            stamp_pol_rev,
                            evict_cache,
                        );
                    }

                    {
                        let (lock, cv) = &*shared;
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        st.active_workers = st.active_workers.saturating_sub(1);
                        cv.notify_all();
                    }
                }
            });
        }
        Self {
            store,
            shared,
            enabled_flag,
            gen_flag,
            on_ready,
        }
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// Verifies that a UI callback's `(gen, purge_ver, policy_rev)` stamp is still current.
    pub fn is_stamp_current(
        &self,
        account: &str,
        address: &str,
        gen: u64,
        purge_ver: u64,
        policy_rev: u64,
    ) -> bool {
        let st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let cur_pv = st.purged_accounts.get(account).copied().unwrap_or(0);
        if !st.enabled || st.shutdown || st.gen != gen || cur_pv != purge_ver {
            return false;
        }
        let key = (account.to_owned(), normalize_email(address));
        match st.policy_state.get(&key) {
            Some((_, cur_rev, _)) => *cur_rev == policy_rev,
            None => true,
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled_flag.store(enabled, Ordering::Release);
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if st.enabled != enabled {
            st.gen = st.gen.wrapping_add(1);
            self.gen_flag.store(st.gen, Ordering::Release);
        }
        st.enabled = enabled;
        if !enabled {
            st.pending.clear();
            st.pending_set.clear();
            st.mem_cache.clear();
            st.mem_order.clear();
        }
        cv.notify_all();
    }

    /// Forgets every in-memory BIMI brand logo and every "no photo" answer, so the next
    /// visible request re-resolves them against the current sender-logo setting. Lookups
    /// already running are fenced off by the brand epoch: their brand logos are dropped.
    pub fn drop_brand_logos(&self) {
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        st.brand_epoch = st.brand_epoch.wrapping_add(1);
        let LoaderState { mem_cache, mem_order, .. } = &mut *st;
        mem_cache.retain(|_, e| {
            e.transient_backoff || !matches!(e.source, AvatarSource::BrandLogo | AvatarSource::Initials)
        });
        mem_order.retain(|k| mem_cache.contains_key(k));
    }

    /// Purges all cached and pending avatar entries for a removed or refreshed account,
    /// and bumps the persisted RocksDB purge revision so concurrent fetches cannot commit stale cache.
    pub fn purge_account(&self, account: &str) {
        let _ = self.store.bump_avatar_purge_rev(account);
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.purge_account_locked(account);
        cv.notify_all();
    }

    /// Non-blocking UI-thread cache check gated by `policy`.
    /// Never returns a cached photo when `!policy.allows_photo()`.
    pub fn get_cached_for_policy(
        &self,
        account: &str,
        name: &str,
        address: &str,
        policy: &AvatarPolicy,
    ) -> Option<ResolvedAvatar> {
        if !policy.allows_photo() || !address_photo_eligible(address) {
            return None;
        }
        self.get_cached_at(account, name, address, chrono::Utc::now().timestamp())
    }

    /// Non-blocking UI-thread cache check (tests & trusted non-mail surfaces).
    #[cfg(test)]
    pub fn get_cached(&self, account: &str, name: &str, address: &str) -> Option<ResolvedAvatar> {
        self.get_cached_at(account, name, address, chrono::Utc::now().timestamp())
    }

    pub fn get_cached_at(&self, account: &str, name: &str, address: &str, now: i64) -> Option<ResolvedAvatar> {
        let norm = normalize_email(address);
        if norm.is_empty() || !address_photo_eligible(address) {
            return Some(ResolvedAvatar::initials_only(name, address));
        }
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if !st.enabled {
            return Some(ResolvedAvatar::initials_only(name, address));
        }
        let key = (account.to_owned(), norm);
        let (source, photo) = {
            let entry = st.mem_cache.get(&key)?;
            // A stale brand logo stays on screen while `set_visible` re-checks it.
            if entry.transient_backoff || now >= entry.serve_until {
                return None;
            }
            (entry.source, entry.photo.clone())
        };
        st.touch_mem(&key);
        Some(match photo {
            Some(photo) => ResolvedAvatar::with_photo(source, photo, name, address),
            None => ResolvedAvatar::initials_only(name, address),
        })
    }

    /// Moves every in-memory entry `secs` into the past (tests of expiry and staleness).
    #[cfg(test)]
    pub fn age_mem_for_test(&self, secs: i64) {
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        for e in st.mem_cache.values_mut() {
            e.expires_at -= secs;
            e.serve_until -= secs;
        }
    }

    #[cfg(test)]
    pub fn pending_count(&self) -> usize {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).pending.len()
    }

    #[cfg(test)]
    pub fn current_policy_rev(&self, account: &str, address: &str) -> Option<u64> {
        let st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        st.policy_state
            .get(&(account.to_owned(), normalize_email(address)))
            .map(|(_, rev, _)| *rev)
    }

    #[cfg(test)]
    pub fn take_observed_submissions(&self) -> Vec<(String, String, AvatarPolicy)> {
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut st.observed_submissions)
    }

    /// Replaces the viewport queue for `account` with `entries`:
    /// - Cancels pending jobs for `account` that are no longer visible;
    /// - Promotes pending jobs that are visible to the front of the queue;
    /// - Skips addresses already fresh in `mem_cache` or `in_flight`;
    /// - When policy tightens to deny photos, immediately emits an initials replacement callback;
    /// - Bounds the queue to `MAX_PENDING_QUEUE`.
    pub fn set_visible(&self, account: &str, entries: &[AvatarRequest]) {
        let now = chrono::Utc::now().timestamp();
        let mut denied_replacements: Vec<(String, String, String, u64, u64, u64)> = Vec::new();
        {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !st.enabled || st.shutdown {
                return;
            }
            let gen = st.gen;
            let cur_pv = st.purged_accounts.get(account).copied().unwrap_or(0);

            // Decide fetch eligibility per displayed slot: if ANY visible slot for an
            // address allows a photo, let the fetch proceed (preferring a slot whose
            // folder permits remote lookup); each displayed slot is individually
            // re-gated by `Workspace::resolve_ui_avatar` / `apply_avatar_with_ts`.
            // Only when EVERY visible slot denies photos does the address stay denied.
            let mut merged: Vec<(String, String, AvatarPolicy)> = Vec::new();
            let mut index_by_addr: HashMap<String, usize> = HashMap::new();
            for req in entries {
                if req.account != account {
                    continue;
                }
                let norm = normalize_email(&req.address);
                if norm.is_empty() {
                    continue;
                }
                let eff_policy = if address_photo_eligible(&req.address) {
                    req.policy.clone()
                } else {
                    AvatarPolicy {
                        pictures_allowed: false,
                        authorship: AuthorshipVerdict::Unknown,
                        ..req.policy.clone()
                    }
                };
                if let Some(&idx) = index_by_addr.get(&norm) {
                    let cur = &merged[idx].2;
                    let cur_ok = cur.allows_photo();
                    let new_ok = eff_policy.allows_photo();
                    let chosen = match (cur_ok, new_ok) {
                        (true, false) => cur.clone(),
                        (false, true) => eff_policy.clone(),
                        (false, false) => cur.merge_conservative(&eff_policy),
                        (true, true) => {
                            let cur_junk = pictures::is_junk_folder(
                                &cur.folder,
                                &cur.folder_role,
                                pictures::ReceivingProvider::Generic,
                            );
                            let new_junk = pictures::is_junk_folder(
                                &eff_policy.folder,
                                &eff_policy.folder_role,
                                pictures::ReceivingProvider::Generic,
                            );
                            if cur_junk && !new_junk {
                                eff_policy.clone()
                            } else if !cur_junk && new_junk {
                                cur.clone()
                            } else {
                                cur.merge_conservative(&eff_policy)
                            }
                        }
                    };
                    merged[idx].2 = chosen;
                } else {
                    index_by_addr.insert(norm.clone(), merged.len());
                    merged.push((norm, req.name.clone(), eff_policy));
                }
            }

            // Cancel stale pending jobs for this account that are no longer visible.
            st.pending
                .retain(|j| j.account != account || index_by_addr.contains_key(&j.address));
            st.pending_set
                .retain(|(a, addr)| a != account || index_by_addr.contains_key(addr));

            // Iterate in reverse and push_front so the first visible item sits at the front.
            for (norm, name, policy) in merged.into_iter().rev() {
                #[cfg(test)]
                st.observed_submissions
                    .push((account.to_owned(), norm.clone(), policy.clone()));
                let key = (account.to_owned(), norm.clone());
                let (policy_rev, _, policy_changed) = st.policy_entry(&key, &policy);
                if policy_changed {
                    // Policy tightened or relaxed: invalidate stale in-memory entry so the
                    // new policy takes effect immediately (and supersedes any in-flight worker).
                    st.mem_cache.remove(&key);
                    st.mem_order.retain(|k| k != &key);
                    if !policy.allows_photo() {
                        denied_replacements.push((
                            account.to_owned(),
                            norm.clone(),
                            name.clone(),
                            gen,
                            cur_pv,
                            policy_rev,
                        ));
                    }
                }
                if !policy.allows_photo() {
                    // Fail closed immediately without queuing a worker when policy denies all photos.
                    if st.pending_set.remove(&key) {
                        st.pending.retain(|j| !(j.account == account && j.address == norm));
                    }
                    continue;
                }
                let fresh_mem = st
                    .mem_cache
                    .get(&key)
                    .is_some_and(|cached| now < cached.expires_at);
                if fresh_mem {
                    st.touch_mem(&key);
                    continue;
                }
                if st.in_flight.contains(&(
                    account.to_owned(),
                    norm.clone(),
                    gen,
                    cur_pv,
                    policy_rev,
                    st.brand_epoch,
                )) {
                    continue;
                }
                if st.pending_set.contains(&key) {
                    // Promote already-pending job to the front with updated conservative policy.
                    st.pending.retain(|j| !(j.account == account && j.address == norm));
                } else {
                    st.pending_set.insert(key);
                }
                st.pending.push_front(PendingJob {
                    account: account.to_owned(),
                    address: norm,
                    name,
                    policy,
                    gen,
                    policy_rev,
                });
                while st.pending.len() > MAX_PENDING_QUEUE {
                    if let Some(evicted) = st.pending.pop_back() {
                        st.pending_set.remove(&(evicted.account, evicted.address));
                    }
                }
            }
            if !st.pending.is_empty() {
                cv.notify_all();
            }
        }
        for (acct, addr, name, gen, cur_pv, policy_rev) in denied_replacements {
            (self.on_ready)(
                acct,
                addr.clone(),
                ResolvedAvatar::initials_only(&name, &addr),
                now,
                gen,
                cur_pv,
                policy_rev,
                false,
            );
        }
    }

    /// Convenience helper queuing visible `(name, address)` pairs on a trusted non-mail surface.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn request_visible(&self, account: &str, entries: &[(String, String)]) {
        let reqs: Vec<AvatarRequest> = entries
            .iter()
            .map(|(name, addr)| AvatarRequest {
                account: account.to_owned(),
                name: name.clone(),
                address: addr.clone(),
                policy: AvatarPolicy::trusted_surface(),
            })
            .collect();
        self.set_visible(account, &reqs);
    }

    #[cfg(test)]
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !st.pending.is_empty() || st.active_workers > 0 {
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            let (next, res) = cv.wait_timeout(st, rem).unwrap_or_else(|e| e.into_inner());
            st = next;
            if res.timed_out() && (!st.pending.is_empty() || st.active_workers > 0) {
                return false;
            }
        }
        true
    }
}

impl Drop for AvatarLoader {
    fn drop(&mut self) {
        self.enabled_flag.store(false, Ordering::Release);
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.shutdown = true;
        st.pending.clear();
        st.pending_set.clear();
        cv.notify_all();
    }
}

/// Bounded LRU avatar cache owned by the UI-thread `Workspace` (max 512 entries, 7-day TTL,
/// purged on account removal).
pub struct WorkspaceAvatarCache {
    entries: HashMap<(String, String), (i64, ResolvedAvatar)>,
    order: VecDeque<(String, String)>,
}

impl Default for WorkspaceAvatarCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl WorkspaceAvatarCache {
    pub fn get(&self, account: &str, norm_addr: &str, now: i64) -> Option<ResolvedAvatar> {
        let key = (account.to_owned(), normalize_email(norm_addr));
        let (fetched_at, av) = self.entries.get(&key)?;
        // Same rule as the loader: a brand logo past `BRAND_LOGO_TTL_SECS` is stale but still
        // shown; the loader re-checks it on the next visible request and only a changed
        // answer (a `NoPhoto` with `evict_cache`, or a new logo) replaces it here.
        if now.saturating_sub(*fetched_at) >= CACHE_TTL_SECS {
            return None;
        }
        Some(av.clone())
    }

    /// Whether the cached avatar is a brand logo due for its re-check.
    #[cfg(test)]
    pub fn is_stale_brand_logo(&self, account: &str, norm_addr: &str, now: i64) -> bool {
        let key = (account.to_owned(), normalize_email(norm_addr));
        self.entries.get(&key).is_some_and(|(fetched_at, av)| {
            av.source == AvatarSource::BrandLogo && now.saturating_sub(*fetched_at) >= BRAND_LOGO_TTL_SECS
        })
    }

    /// Forgets every BIMI brand logo (e.g. when "Show sender logos" is turned off).
    pub fn drop_brand_logos(&mut self) {
        self.entries.retain(|_, (_, av)| av.source != AvatarSource::BrandLogo);
        let entries = &self.entries;
        self.order.retain(|k| entries.contains_key(k));
    }

    pub fn insert(&mut self, account: &str, norm_addr: &str, fetched_at: i64, resolved: ResolvedAvatar) {
        let key = (account.to_owned(), normalize_email(norm_addr));
        if self.entries.contains_key(&key) {
            self.order.retain(|k| k != &key);
        } else {
            while self.order.len() >= MAX_MEMORY_CACHE {
                if let Some(evicted) = self.order.pop_front() {
                    self.entries.remove(&evicted);
                }
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, (fetched_at, resolved));
    }

    pub fn remove(&mut self, account: &str, norm_addr: &str) {
        let key = (account.to_owned(), normalize_email(norm_addr));
        if self.entries.remove(&key).is_some() {
            self.order.retain(|k| k != &key);
        }
    }

    pub fn purge_account(&mut self, account: &str) {
        self.entries.retain(|(a, _), _| a != account);
        self.order.retain(|(a, _)| a != account);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

struct AutocompletePending {
    gen: u64,
    account: String,
    field: i32,
    query: String,
}

struct AutocompleteState {
    shutdown: bool,
    gen: u64,
    pending: Option<AutocompletePending>,
    active: bool,
}

/// Single debounced background worker for compose recipient autocomplete.
/// Replaces per-keystroke thread spawning and drops stale or cleared queries cleanly.
pub struct AutocompleteWorker {
    shared: Arc<(Mutex<AutocompleteState>, Condvar)>,
}

impl AutocompleteWorker {
    pub fn new(
        store: Arc<Store>,
        debounce: Duration,
        on_results: impl Fn(u64, String, i32, String, Vec<(String, String, bool)>) + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(AutocompleteState {
                shutdown: false,
                gen: 0,
                pending: None,
                active: false,
            }),
            Condvar::new(),
        ));
        let w_shared = shared.clone();
        std::thread::spawn(move || {
            let _hold = store.holders.hold(crate::holders::Holder::Autocomplete);
            loop {
                let job = {
                    let (lock, cv) = &*w_shared;
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if st.shutdown {
                            return;
                        }
                        if let Some(p) = st.pending.as_ref() {
                            let target_gen = p.gen;
                            if !debounce.is_zero() {
                                let (next, _) = cv
                                    .wait_timeout(st, debounce)
                                    .unwrap_or_else(|e| e.into_inner());
                                st = next;
                                if st.shutdown {
                                    return;
                                }
                                if st.gen != target_gen {
                                    continue;
                                }
                            }
                            if let Some(job) = st.pending.take() {
                                if job.gen != st.gen {
                                    continue;
                                }
                                st.active = true;
                                break job;
                            }
                        } else {
                            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                };

                let mut items = store
                    .autocomplete_people_with_eligibility(&job.account, &job.query, 6)
                    .unwrap_or_default();

                if matches!(job.field, 0 | 1) && job.query.chars().count() >= 2 {
                    if let Ok(rows) = crate::contacts::directory(&store, &job.account, &job.query, false) {
                        crate::contacts::append_directory(&mut items, rows);
                    }
                }
                let still_current = {
                    let (lock, _) = &*w_shared;
                    let st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    !st.shutdown && st.gen == job.gen
                };

                if still_current {
                    on_results(job.gen, job.account, job.field, job.query, items);
                }

                {
                    let (lock, cv) = &*w_shared;
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    st.active = false;
                    cv.notify_all();
                }
            }
        });
        Self { shared }
    }

    pub fn submit(&self, account: String, field: i32, query: String) -> u64 {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.gen = st.gen.wrapping_add(1);
        let gen = st.gen;
        st.pending = Some(AutocompletePending {
            gen,
            account,
            field,
            query,
        });
        cv.notify_all();
        gen
    }

    pub fn clear(&self) -> u64 {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.gen = st.gen.wrapping_add(1);
        st.pending = None;
        let gen = st.gen;
        cv.notify_all();
        gen
    }

    pub fn current_gen(&self) -> u64 {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).gen
    }

    #[cfg(test)]
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        while st.pending.is_some() || st.active {
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            let (next, res) = cv.wait_timeout(st, rem).unwrap_or_else(|e| e.into_inner());
            st = next;
            if res.timed_out() && (st.pending.is_some() || st.active) {
                return false;
            }
        }
        true
    }
}

impl Drop for AutocompleteWorker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.shutdown = true;
        st.pending = None;
        cv.notify_all();
    }
}

#[cfg(test)]
#[path = "avatar_tests.rs"]
mod tests;
