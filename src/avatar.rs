//! Shared avatar resolution with strict priority order:
//! 1. `ContactPhoto` — user-set contact photo (local contact, Microsoft Graph `/me/contacts/{id}/photo/$value`,
//!    CardDAV/vCard `PHOTO`, or Google People API when Contacts OAuth scope is already granted).
//! 2. `DirectoryPhoto` — Microsoft 365 work/school same-tenant directory (`/users/{upn}/photos/96x96/$value`).
//! 3. `BrandLogo` — reserved slot for BIMI brand logos (merged from `t3/sender-logos`).
//! 4. `Initials` — deterministic coloured initials fallback.

use crate::{
    store::{val, Store},
    Result,
};
use base64::Engine;
use image::{imageops::FilterType, ImageFormat, ImageReader};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Cursor,
    sync::{Arc, Condvar, Mutex},
};

/// Hard security cap on raw downloaded/decoded photo bytes (256 KB).
pub const MAX_PHOTO_BYTES: usize = 256 * 1024;
/// Target square dimension (pixels) for downscaled cached avatars.
pub const AVATAR_PX: u32 = 96;
/// Weekly cache refresh interval (7 days).
pub const CACHE_TTL_SECS: i64 = 7 * 24 * 60 * 60;
/// Maximum concurrent background avatar fetches.
pub const MAX_CONCURRENCY: usize = 4;
/// Maximum queued visible/recently-visible fetches; scrolling past evicts older unseen entries.
pub const MAX_PENDING_QUEUE: usize = 64;
/// Maximum decoded/negative entries kept in the UI-fast in-memory LRU cache.
const MAX_MEMORY_CACHE: usize = 512;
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

/// Extension hook allowing the BIMI branch (`t3/sender-logos`) to plug brand logos
/// into priority slot #3 (`AvatarSource::BrandLogo`) without altering contact/directory logic.
pub type BrandLogoLookup = Arc<dyn Fn(&str, &str) -> Option<DecodedAvatar> + Send + Sync>;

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
}

impl AvatarCacheEntry {
    pub fn no_photo(now: i64) -> Self {
        Self {
            source: None,
            png: None,
            fetched_at: now,
        }
    }

    pub fn is_fresh(&self, now: i64) -> bool {
        now.saturating_sub(self.fetched_at) < CACHE_TTL_SECS
    }
}

/// Normalizes an email address for deduplication and cache keys.
pub fn normalize_email(address: &str) -> String {
    address.trim().trim_matches(['<', '>']).trim().to_ascii_lowercase()
}

/// Deterministic accessible background/foreground colours for initials circles (WCAG AA).
pub fn avatar_colors(address: &str, name: &str) -> ([u8; 3], [u8; 3]) {
    // Curated deep-tone backgrounds paired with crisp white ink (>= 4.5:1 contrast).
    const PALETTE: [[u8; 3]; 10] = [
        [0x3a, 0x24, 0x9b], // indigo
        [0x0f, 0x6c, 0xbd], // azure
        [0x00, 0x73, 0x67], // teal
        [0x1e, 0x7a, 0x3b], // forest
        [0x9a, 0x4b, 0x0a], // amber
        [0xb1, 0x2a, 0x35], // crimson
        [0x8a, 0x26, 0x7a], // plum
        [0x4c, 0x4f, 0x82], // slate
        [0x24, 0x6b, 0x82], // ocean
        [0x6d, 0x4c, 0x3d], // bronze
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
        0x0590..=0x05FF // Hebrew
            | 0x0600..=0x06FF // Arabic
            | 0x0750..=0x077F // Arabic Supplement
            | 0x08A0..=0x08FF // Arabic Extended-A
            | 0xFB50..=0xFDFF // Arabic Presentation Forms-A
            | 0xFE70..=0xFEFF // Arabic Presentation Forms-B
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
                // Single letter for cursive RTL scripts (Arabic/Hebrew) avoids forming unintended ligatures.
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
    // Center-crop non-square portraits so circular avatars stay centred.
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

/// Unfolds RFC 2426 / RFC 6350 folded vCard lines.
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
            // Never fetch arbitrary external URLs from vCard PHOTO fields.
            continue;
        }
        let b64_payload = if let Some(rest) = lower.strip_prefix("data:") {
            // vCard 4.0: data:image/jpeg;base64,... or data:image/png;base64,...
            let prefix_len = "data:".len();
            let rest_orig = &val_trimmed[prefix_len..];
            let (meta, data) = rest_orig.split_once(',')?;
            let meta_lower = meta.to_ascii_lowercase();
            if !(meta_lower.starts_with("image/jpeg") || meta_lower.starts_with("image/png"))
                || !meta_lower.contains(";base64")
            {
                let _ = rest;
                continue;
            }
            data
        } else {
            // vCard 3.0: PHOTO;ENCODING=b;TYPE=JPEG:... or ENCODING=BASE64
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

fn is_consumer_microsoft_domain(domain: &str) -> bool {
    let d = domain.to_ascii_lowercase();
    matches!(
        d.as_str(),
        "outlook.com"
            | "hotmail.com"
            | "live.com"
            | "msn.com"
            | "hotmail.co.uk"
            | "hotmail.fr"
            | "live.co.uk"
            | "outlook.co.uk"
    ) || d.starts_with("outlook.")
        || d.starts_with("hotmail.")
        || d.starts_with("live.")
}

/// Returns true if the account config represents a Microsoft 365 work or school account
/// (as opposed to a consumer Outlook.com / Hotmail MSA account).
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
    if !tenant_id.trim().is_empty() {
        return !tenant_id.trim().eq_ignore_ascii_case(MSA_TENANT_ID);
    }
    email_domain(&val(config, "/email"))
        .is_some_and(|d| !is_consumer_microsoft_domain(&d))
}

/// Returns true only when `config` is a Microsoft work/school account AND `sender_email`
/// belongs to the same organisation tenant.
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

/// Checks if a locally stored contact carries an embedded photo (`photoPng` or vCard `PHOTO`).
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

/// Resolves an avatar for `(account, address)` at timestamp `now`, enforcing:
/// - `show_contact_photos` setting (zero fetches when OFF)
/// - Priority order: ContactPhoto > DirectoryPhoto > BrandLogo (optional slot) > Initials
/// - Encrypted store caching (photos + negative "no photo" results, 7-day TTL)
/// - Strict JPEG/PNG + 256 KB + downscale security
#[cfg_attr(not(test), allow(dead_code))]
pub fn fetch_avatar_at(
    store: &Store,
    account: &str,
    name: &str,
    address: &str,
    now: i64,
) -> Result<ResolvedAvatar> {
    fetch_avatar_with_brand(store, account, name, address, now, None)
}

pub fn fetch_avatar_with_brand(
    store: &Store,
    account: &str,
    name: &str,
    address: &str,
    now: i64,
    brand_logo: Option<&BrandLogoLookup>,
) -> Result<ResolvedAvatar> {
    let norm = normalize_email(address);
    if norm.is_empty() {
        return Ok(ResolvedAvatar::initials_only(name, address));
    }

    let brand_fallback = || -> ResolvedAvatar {
        if let Some(lookup) = brand_logo {
            if let Some(logo) = lookup(account, &norm) {
                return ResolvedAvatar::with_photo(AvatarSource::BrandLogo, logo, name, address);
            }
        }
        ResolvedAvatar::initials_only(name, address)
    };

    // Rule: with "Show contact photos" OFF, zero fetches and no contact/directory photos.
    if !store.show_contact_photos()? {
        trace_avatar(account, &norm, "disabled");
        return Ok(brand_fallback());
    }

    // Priority 1a: Local contact photo or vCard PHOTO stored in Bareed (works for ALL accounts, incl. Proton).
    let contact = store.contact_for_email(account, &norm)?;
    if let Some((ref c, _)) = contact {
        if let Some(local_photo) = local_contact_photo(c) {
            trace_avatar(account, &norm, "hit=local-contact");
            return Ok(ResolvedAvatar::with_photo(
                AvatarSource::ContactPhoto,
                local_photo,
                name,
                address,
            ));
        }
    }

    // Check encrypted cache (both positive photos and negative "no photo" results, 7-day TTL).
    if let Some(cached) = store.cached_avatar(account, &norm)? {
        if cached.is_fresh(now) {
            if let (Some(source), Some(png_b64)) = (cached.source, cached.png.as_deref()) {
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(png_b64) {
                    if let Ok(decoded) = decode_photo(&bytes) {
                        trace_avatar(account, &norm, &format!("cache-hit={source:?}"));
                        return Ok(ResolvedAvatar::with_photo(source, decoded, name, address));
                    }
                }
            } else {
                trace_avatar(account, &norm, "cache-hit=no-photo");
                return Ok(brand_fallback());
            }
        }
    }

    // Account config determines which provider endpoints are allowed (own provider only).
    let Some(config) = store.try_config(account)? else {
        return Ok(brand_fallback());
    };
    let provider = val(&config, "/provider");

    let req = match provider.as_str() {
        "outlook" => {
            let contact_id = contact
                .as_ref()
                .filter(|(_, own)| *own)
                .map(|(c, _)| val(c, "/id"))
                .filter(|id| !id.is_empty());
            let directory_upn = is_same_tenant_sender(&config, &norm).then(|| norm.clone());
            if contact_id.is_none() && directory_upn.is_none() {
                let _ = store.put_cached_avatar(account, &norm, &AvatarCacheEntry::no_photo(now));
                trace_avatar(account, &norm, "skip=outlook-external-noncontact");
                return Ok(brand_fallback());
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
                let _ = store.put_cached_avatar(account, &norm, &AvatarCacheEntry::no_photo(now));
                trace_avatar(account, &norm, "skip=google-no-contacts-scope");
                return Ok(brand_fallback());
            }
            json!({"op": "contact-photo", "email": norm})
        }
        "imap" if !val(&config, "/carddavUrl").trim().is_empty() => {
            json!({"op": "contact-photo", "email": norm})
        }
        // Proton and generic IMAP without CardDAV have no remote photo source.
        _ => {
            let _ = store.put_cached_avatar(account, &norm, &AvatarCacheEntry::no_photo(now));
            trace_avatar(account, &norm, "skip=no-remote-source");
            return Ok(brand_fallback());
        }
    };

    let reply = match crate::jobs::provider_contact_photo(store, account, req) {
        Ok(r) => r,
        Err(e) => {
            // Transient errors (5xx, timeout, offline) are NOT cached as 7-day no-photo.
            trace_avatar(account, &norm, &format!("transient-err={e}"));
            return Ok(brand_fallback());
        }
    };

    if reply["noPhoto"] == true || reply["rejected"] == true {
        let _ = store.put_cached_avatar(account, &norm, &AvatarCacheEntry::no_photo(now));
        trace_avatar(account, &norm, "remote=no-photo-or-rejected");
        return Ok(brand_fallback());
    }

    if let Some(b64) = reply["bytes"].as_str() {
        let source = match reply["source"].as_str() {
            Some("contact") => AvatarSource::ContactPhoto,
            Some("directory") => AvatarSource::DirectoryPhoto,
            _ => AvatarSource::ContactPhoto,
        };
        if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64) {
            if let Ok(decoded) = decode_photo(&raw) {
                if let Ok(png) = encode_png(&decoded) {
                    let entry = AvatarCacheEntry {
                        source: Some(source),
                        png: Some(base64::engine::general_purpose::STANDARD.encode(&png)),
                        fetched_at: now,
                    };
                    let _ = store.put_cached_avatar(account, &norm, &entry);
                }
                trace_avatar(account, &norm, &format!("remote-ok={source:?}"));
                return Ok(ResolvedAvatar::with_photo(source, decoded, name, address));
            }
        }
        // Invalid format (e.g. GIF, WebP, SVG, HTML, corrupt) or oversized -> reject & cache negative.
        let _ = store.put_cached_avatar(account, &norm, &AvatarCacheEntry::no_photo(now));
        trace_avatar(account, &norm, "remote=rejected-decode");
        return Ok(brand_fallback());
    }

    let _ = store.put_cached_avatar(account, &norm, &AvatarCacheEntry::no_photo(now));
    Ok(brand_fallback())
}

#[derive(Clone)]
struct MemEntry {
    fetched_at: i64,
    source: AvatarSource,
    photo: Option<DecodedAvatar>,
}

struct LoaderState {
    enabled: bool,
    shutdown: bool,
    mem_cache: HashMap<(String, String), MemEntry>,
    mem_order: VecDeque<(String, String)>,
    in_flight: HashSet<(String, String)>,
    pending: VecDeque<(String, String, String)>, // (account, normalized_email, display_name)
    pending_set: HashSet<(String, String)>,
    active_workers: usize,
}

impl LoaderState {
    fn insert_mem(&mut self, key: (String, String), entry: MemEntry) {
        if !self.mem_cache.contains_key(&key) {
            if self.mem_order.len() >= MAX_MEMORY_CACHE {
                if let Some(evicted) = self.mem_order.pop_front() {
                    self.mem_cache.remove(&evicted);
                }
            }
            self.mem_order.push_back(key.clone());
        }
        self.mem_cache.insert(key, entry);
    }
}

/// Bounded background avatar loader with per-address deduplication and visible-window eviction.
/// Never blocks the UI thread or process shutdown; delivers resolved avatars through `on_ready`.
pub struct AvatarLoader {
    shared: Arc<(Mutex<LoaderState>, Condvar)>,
}

impl AvatarLoader {
    pub fn new(
        store: Arc<Store>,
        enabled: bool,
        on_ready: impl Fn(String, String, ResolvedAvatar) + Send + Sync + 'static,
    ) -> Self {
        Self::with_brand_logo(store, enabled, None, on_ready)
    }

    pub fn with_brand_logo(
        store: Arc<Store>,
        enabled: bool,
        brand_logo: Option<BrandLogoLookup>,
        on_ready: impl Fn(String, String, ResolvedAvatar) + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(LoaderState {
                enabled,
                shutdown: false,
                mem_cache: HashMap::new(),
                mem_order: VecDeque::new(),
                in_flight: HashSet::new(),
                pending: VecDeque::new(),
                pending_set: HashSet::new(),
                active_workers: 0,
            }),
            Condvar::new(),
        ));
        let on_ready = Arc::new(on_ready);
        for _ in 0..MAX_CONCURRENCY {
            let shared = shared.clone();
            let store = store.clone();
            let on_ready = on_ready.clone();
            let brand_logo = brand_logo.clone();
            std::thread::spawn(move || {
                loop {
                    let job = {
                        let (lock, cv) = &*shared;
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if st.shutdown {
                                return;
                            }
                            if st.enabled {
                                if let Some((acct, addr, name)) = st.pending.pop_front() {
                                    let key = (acct.clone(), addr.clone());
                                    st.pending_set.remove(&key);
                                    if !st.in_flight.insert(key) {
                                        continue;
                                    }
                                    st.active_workers += 1;
                                    break (acct, addr, name);
                                }
                            }
                            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                    };

                    let (acct, addr, name) = job;
                    let now = chrono::Utc::now().timestamp();
                    let resolved = fetch_avatar_with_brand(
                        &store,
                        &acct,
                        &name,
                        &addr,
                        now,
                        brand_logo.as_ref(),
                    )
                    .unwrap_or_else(|_| ResolvedAvatar::initials_only(&name, &addr));

                    let should_notify = {
                        let (lock, cv) = &*shared;
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        let key = (acct.clone(), addr.clone());
                        st.in_flight.remove(&key);
                        st.active_workers = st.active_workers.saturating_sub(1);
                        let notify = st.enabled;
                        if notify {
                            st.insert_mem(
                                key,
                                MemEntry {
                                    fetched_at: now,
                                    source: resolved.source,
                                    photo: resolved.photo.clone(),
                                },
                            );
                        }
                        cv.notify_all();
                        notify
                    };

                    if should_notify {
                        on_ready(acct, addr, resolved);
                    }
                }
            });
        }
        Self { shared }
    }

    pub fn set_enabled(&self, enabled: bool) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.enabled = enabled;
        if !enabled {
            st.pending.clear();
            st.pending_set.clear();
            st.mem_cache.clear();
            st.mem_order.clear();
        }
        cv.notify_all();
    }

    /// Non-blocking UI-thread cache check. Returns `Some` if already cached in memory and fresh.
    pub fn get_cached(&self, account: &str, name: &str, address: &str) -> Option<ResolvedAvatar> {
        let norm = normalize_email(address);
        if norm.is_empty() {
            return Some(ResolvedAvatar::initials_only(name, address));
        }
        let st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if !st.enabled {
            return Some(ResolvedAvatar::initials_only(name, address));
        }
        let now = chrono::Utc::now().timestamp();
        let entry = st.mem_cache.get(&(account.to_owned(), norm))?;
        if now.saturating_sub(entry.fetched_at) >= CACHE_TTL_SECS {
            return None;
        }
        Some(match &entry.photo {
            Some(photo) => ResolvedAvatar::with_photo(entry.source, photo.clone(), name, address),
            None => ResolvedAvatar::initials_only(name, address),
        })
    }

    /// Invalidates an address from the in-memory cache (e.g. after editing a contact's photo).
    pub fn invalidate(&self, account: &str, address: &str) {
        let norm = normalize_email(address);
        if norm.is_empty() {
            return;
        }
        let (lock, _) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let key = (account.to_owned(), norm);
        st.mem_cache.remove(&key);
    }

    /// Queues visible/recently-visible `(name, address)` entries for `account`.
    /// Deduplicates per address, skips cached/in-flight addresses, prioritizes the most
    /// recently visible entries, and bounds the queue to `MAX_PENDING_QUEUE`.
    pub fn request_visible(&self, account: &str, entries: &[(String, String)]) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !st.enabled || st.shutdown {
            return;
        }
        let now = chrono::Utc::now().timestamp();
        let mut batch_seen = HashSet::new();
        // Iterate in reverse and push_front so the first visible row stays at the front of the queue.
        for (name, addr) in entries.iter().rev() {
            let norm = normalize_email(addr);
            if norm.is_empty() || !batch_seen.insert(norm.clone()) {
                continue;
            }
            let key = (account.to_owned(), norm.clone());
            if let Some(cached) = st.mem_cache.get(&key) {
                if now.saturating_sub(cached.fetched_at) < CACHE_TTL_SECS {
                    continue;
                }
            }
            if st.in_flight.contains(&key) {
                continue;
            }
            if st.pending_set.contains(&key) {
                continue;
            }
            st.pending_set.insert(key);
            st.pending.push_front((account.to_owned(), norm, name.clone()));
            while st.pending.len() > MAX_PENDING_QUEUE {
                if let Some((ev_acct, ev_addr, _)) = st.pending.pop_back() {
                    st.pending_set.remove(&(ev_acct, ev_addr));
                }
            }
        }
        if !st.pending.is_empty() {
            cv.notify_all();
        }
    }

    /// Waits until all queued and in-flight fetches finish (primarily for tests).
    #[cfg(test)]
    pub fn wait_idle(&self, timeout: std::time::Duration) -> bool {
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
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.shutdown = true;
        st.pending.clear();
        st.pending_set.clear();
        cv.notify_all();
    }
}

#[cfg(test)]
#[path = "avatar_tests.rs"]
mod tests;
