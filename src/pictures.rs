//! Only the picture worker resolves image sources. It has a single replaceable
//! pending request, independent of the mailbox reader and the event loop.
mod clipboard;
pub(crate) mod mail;
use crate::{store::Store, Desktop, Result};
use base64::Engine;
use image::{ImageFormat, ImageReader};
use serde_json::Value;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::{
    collections::VecDeque,
    io::Cursor,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};
use ureq::unversioned::{
    resolver::{ResolvedSocketAddrs, Resolver},
    transport::{DefaultConnector, NextTimeout},
};

pub const BYTES: usize = 8 << 20;
pub const HTML_LIMIT: usize = 512 * 1024;
const PIXELS: u64 = 12_000_000;
const COUNT: usize = 16;
/// Maximum stored dimension per side for decoded mail pictures (keeps HiDPI banners & screenshots crisp).
const MAX_DECODE_DIM: u32 = 2560;
/// Pixels all of one message's pictures may decode to, before downsampling.
const MESSAGE_PIXELS: u64 = 32_000_000;

thread_local! {
    /// The decode budget left for the message this thread is showing.
    static PIXELS_LEFT: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
}
/// Runs `work` with one message's picture budget, restoring "no budget" after.
fn per_message<T>(work: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PIXELS_LEFT.with(|p| p.set(u64::MAX));
        }
    }
    PIXELS_LEFT.with(|p| p.set(MESSAGE_PIXELS));
    let _reset = Reset;
    work()
}
type Pixels = SharedPixelBuffer<Rgba8Pixel>;

pub fn inline_id(file: &Value) -> Option<&str> {
    let id = file["contentId"].as_str()?.trim().trim_matches(['<', '>']);
    (file["isInline"] == true
        && !id.is_empty()
        && id.len() <= 255
        && id
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"<>\"".contains(&b)))
    .then_some(id)
}

fn dimensions(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 || w > 8192 || h > 8192 || u64::from(w) * u64::from(h) > PIXELS {
        return Err(crate::i18n::tr("Picture exceeds 8192 pixels per side or 12 megapixels.").into());
    }
    Ok(())
}

// Extended WebP can hide a much larger VP8 frame inside a small VP8X
// canvas. Accept only a single simple bitstream, including its RIFF padding.
fn simple_webp(bytes: &[u8]) -> Result<()> {
    let header = bytes.get(..20).ok_or(crate::i18n::tr("Truncated WebP"))?;
    let size = u32::from_le_bytes(header[16..20].try_into()?) as usize;
    if u32::from_le_bytes(header[4..8].try_into()?) as usize != bytes.len() - 8
        || size > BYTES
        || size.next_multiple_of(2) != bytes.len() - 20
    {
        return Err(crate::i18n::tr("Invalid WebP length.").into());
    }
    let frame = &bytes[20..20 + size];
    match &header[12..16] {
        b"VP8 " if frame.len() >= 10 && frame[0] & 1 == 0 && frame[3..6] == [157, 1, 42] => {
            dimensions(
                u16::from_le_bytes(frame[6..8].try_into()?) as u32 & 0x3fff,
                u16::from_le_bytes(frame[8..10].try_into()?) as u32 & 0x3fff,
            )
        }
        _ => Err(crate::i18n::tr("Use a simple lossy WebP or PNG picture.").into()),
    }
}

// A GIF's screen can be 1x1 while its first frame, the one decoded, is far
// larger: only frames that fit inside a screen within limits are accepted.
fn gif_frame(bytes: &[u8]) -> Result<()> {
    let bad = || crate::i18n::tr("Invalid GIF.");
    let u16_at = |i: usize| -> Result<u32> {
        Ok(u32::from(u16::from_le_bytes(bytes.get(i..i + 2).ok_or_else(bad)?.try_into()?)))
    };
    let (w, h) = (u16_at(6)?, u16_at(8)?);
    dimensions(w, h)?;
    let packed = *bytes.get(10).ok_or_else(bad)?;
    let mut i = 13;
    if packed & 0x80 != 0 {
        i += 3 << ((packed & 7) + 1);
    }
    loop {
        match *bytes.get(i).ok_or_else(bad)? {
            0x21 => {
                // Extension: label, then sub-blocks until an empty one.
                i += 2;
                loop {
                    let n = usize::from(*bytes.get(i).ok_or_else(bad)?);
                    i += 1 + n;
                    if n == 0 {
                        break;
                    }
                }
            }
            0x2c => {
                let (left, top, fw, fh) = (u16_at(i + 1)?, u16_at(i + 3)?, u16_at(i + 5)?, u16_at(i + 7)?);
                if fw == 0 || fh == 0 || left + fw > w || top + fh > h {
                    return Err(crate::i18n::tr("GIF frame lies outside its picture.").into());
                }
                return Ok(());
            }
            _ => return Err(bad().into()),
        }
    }
}

fn read_image(bytes: &[u8], format: ImageFormat) -> Result<image::DynamicImage> {
    if bytes.len() > BYTES {
        return Err(crate::i18n::tr("Picture exceeds 8 MB.").into());
    }
    if format == ImageFormat::WebP {
        simple_webp(bytes)?;
    }
    if format == ImageFormat::Gif {
        gif_frame(bytes)?;
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 << 20);
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    use image::ImageDecoder;
    let (w, h) = decoder.dimensions();
    dimensions(w, h)?;
    let needed = u64::from(w) * u64::from(h);
    let left = PIXELS_LEFT.with(|p| p.get());
    if needed > left {
        return Err(crate::i18n::tr("This message's pictures are too large to show.").into());
    }
    PIXELS_LEFT.with(|p| p.set(left - needed));
    if decoder.total_bytes() > 96 << 20 {
        return Err(crate::i18n::tr("Picture is too large.").into());
    }
    Ok(image::DynamicImage::from_decoder(decoder)?)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<(Pixels, ImageFormat)> {
    if bytes.len() > BYTES {
        return Err(crate::i18n::tr("Pictures must be 8 MB or smaller.").into());
    }
    let format = image::guess_format(bytes)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return Err(crate::i18n::tr("Choose a PNG, JPEG, GIF or WebP picture.").into());
    }
    let img = read_image(bytes, format)?;
    let (w, h) = (img.width(), img.height());
    let img = if w > MAX_DECODE_DIM || h > MAX_DECODE_DIM {
        img.resize(
            MAX_DECODE_DIM,
            MAX_DECODE_DIM,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        img
    }
    .into_rgba8();
    Ok((
        Pixels::clone_from_slice(img.as_raw(), img.width(), img.height()),
        format,
    ))
}

/// Downsamples an RGBA8 pixel buffer to `(dst_w, dst_h)` using Lanczos3 so Slint's renderer
/// blits crisp 1:1 physical pixels without nearest-neighbor aliasing. Never upscales beyond the
/// natural source dimensions so small images or spacers cannot trigger large RGBA allocations.
pub(self) fn resample_pixels(src: &Pixels, dst_w: u32, dst_h: u32) -> Pixels {
    let (sw, sh) = (src.width(), src.height());
    if sw == 0 || sh == 0 {
        return src.clone();
    }
    let dst_w = dst_w.clamp(1, sw.min(MAX_DECODE_DIM));
    let dst_h = dst_h.clamp(1, sh.min(MAX_DECODE_DIM));
    if sw == dst_w && sh == dst_h {
        return src.clone();
    }
    let Some(view) = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(sw, sh, src.as_bytes())
    else {
        return src.clone();
    };
    let resized = image::imageops::resize(&view, dst_w, dst_h, image::imageops::FilterType::Lanczos3);
    Pixels::clone_from_slice(resized.as_raw(), resized.width(), resized.height())
}

pub fn guard_insert<T>(work: impl FnOnce() -> Result<T>) -> std::result::Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .map_err(|_| crate::i18n::tr("Could not insert picture.").to_owned())?
        .map_err(|e| e.to_string())
}

pub fn insert(path: Option<std::path::PathBuf>) -> Result<Arc<crate::attachments::Picked>> {
    let (bytes, format) = if let Some(path) = path {
        use std::io::Read;
        let mut bytes = vec![];
        std::fs::File::open(path)?
            .take(BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        let (_, format) = decode(&bytes)?;
        (bytes, format)
    } else {
        (clipboard::png()?, ImageFormat::Png)
    };
    Ok(crate::attachments::stage(
        &format!("picture.{}", format.extensions_str()[0]),
        bytes,
    ))
}

/// Full SSRF public-address check matching `PublicOnly`: rejects private,
/// loopback, link-local, documentation, unspecified, multicast, CGNAT
/// (`100.64.0.0/10`), benchmarking (`198.18.0.0/15`), IETF protocol assignments
/// (`192.0.0.0/24`), non-global IPv6, 6to4 (`2002::/16`), Teredo (`2001:0::/32`),
/// and IPv4-mapped IPv6 addresses resolving to any of the above.
pub(crate) fn is_public_routable_ip(ip: std::net::IpAddr) -> bool {
    match ip.to_canonical() {
        std::net::IpAddr::V4(ip) => {
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || ip.octets()[0] == 0
                || ip.octets()[0] >= 224
                || matches!(
                    ip.octets(),
                    [100, 64..=127, _, _] | [198, 18..=19, _, _] | [192, 0, 0, _]
                ))
        }
        std::net::IpAddr::V6(ip) => {
            ip.segments()[0] & 0xe000 == 0x2000
                && !matches!(ip.segments(), [0x2002, ..] | [0x2001, 0, ..])
        }
    }
}

// Check the addresses actually passed to the connector, including after DNS
// resolution. Don't follow redirects or send the mailbox's cookies/credentials.
#[derive(Debug)]
struct PublicOnly;
impl Resolver for PublicOnly {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        let addresses = crate::provider::net::SystemResolver::default().resolve(uri, config, timeout)?;
        if addresses.iter().any(|a| !is_public_routable_ip(a.ip())) {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(addresses)
    }
}
pub fn https(src: &str) -> bool {
    src.get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

/// Standard base64: alphabet characters, then at most two `=` at the end.
fn base64_text(data: &str) -> bool {
    let body = data.trim_end_matches('=');
    data.len() % 4 == 0
        && data.len() - body.len() <= 2
        && body.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
}

pub fn data_image(src: &str) -> Option<(ImageFormat, &str)> {
    let (header, data) = src.split_once(',')?;
    if header.len() > 24 || data.is_empty() || data.len() > HTML_LIMIT || !base64_text(data) {
        return None;
    }
    let format = match header.to_ascii_lowercase().as_str() {
        "data:image/png;base64" => ImageFormat::Png,
        "data:image/jpeg;base64" => ImageFormat::Jpeg,
        "data:image/gif;base64" => ImageFormat::Gif,
        "data:image/webp;base64" => ImageFormat::WebP,
        _ => return None,
    };
    Some((format, data))
}

fn remote(src: &str) -> Option<Vec<u8>> {
    remote_with_route(src, &crate::privacy::PictureFetchRoute::Direct)
}
pub(crate) fn remote_with_route(
    src: &str,
    route: &crate::privacy::PictureFetchRoute,
) -> Option<Vec<u8>> {
    let url = url::Url::parse(src).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    match route {
        crate::privacy::PictureFetchRoute::Direct => {
            let config = remote_config();
            let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), PublicOnly);
            fetch(&agent, url.as_str())
        }
        crate::privacy::PictureFetchRoute::UserProxy(proxy_url) => {
            if !crate::privacy::target_url_allowed_for_proxy(&url) {
                return None;
            }
            let proxy = ureq::Proxy::new(proxy_url).ok()?;
            let config = ureq::Agent::config_builder()
                .proxy(Some(proxy))
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(12)))
                .build();
            let agent = ureq::Agent::new_with_config(config);
            fetch(&agent, url.as_str())
        }
    }
}
fn remote_config() -> ureq::config::Config {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(6)))
        .build()
}
fn fetch(agent: &ureq::Agent, url: &str) -> Option<Vec<u8>> {
    if !crate::connectivity::POLICY.optional_downloads() {
        return None;
    }
    let mut response = agent.get(url).call().ok()?;
    if !response.status().is_success() {
        return None;
    }
    response
        .body_mut()
        .with_config()
        .limit(BYTES as u64)
        .read_to_vec()
        .ok()
}

fn cid<'a>(files: &'a Value, src: &str) -> Option<&'a str> {
    let id = percent_encoding::percent_decode_str(src.get(4..)?)
        .decode_utf8()
        .ok()?;
    let id = id.trim_matches(['<', '>']);
    let file = files
        .as_array()?
        .iter()
        .find(|file| inline_id(file).is_some_and(|v| v.eq_ignore_ascii_case(id)))?;
    file["contentBytes"]
        .as_str()
        .map(str::trim)
        .filter(|s| s.len() <= BYTES.div_ceil(3) * 4)
}

#[derive(Default)]
struct Cache(VecDeque<(String, CachedImage)>);

#[cfg(test)]
pub(crate) fn cache_load_for_test(
    src: &str,
    allowed: bool,
    download: impl FnOnce() -> Option<Vec<u8>>,
) -> bool {
    let mut cache = Cache::default();
    cache.load_with(&Value::Null, src, allowed, "test", download).is_some()
}

#[derive(Clone)]
struct CachedImage {
    pixels: Pixels,
    // An HTTPS URL can return different content after eviction. Identify
    // the encoded bytes once on cache fill and reuse the digest on every tick.
    digest: [u8; 32],
}

impl CachedImage {
    fn new(bytes: &[u8]) -> Option<Self> {
        use sha2::{Digest, Sha256};
        let (pixels, _) = decode(bytes).ok()?;
        Some(Self { pixels, digest: Sha256::digest(bytes).into() })
    }

    pub(self) fn encode_png(&self) -> Result<Vec<u8>> {
        clipboard::encode_output(self.pixels.width(), self.pixels.height(), self.pixels.as_bytes())
    }
}
impl Cache {
    fn load(&mut self, files: &Value, src: &str, allowed: bool, scope: &str) -> Option<CachedImage> {
        self.load_with(files, src, allowed, scope, || remote(src))
    }
    fn load_with(
        &mut self,
        files: &Value,
        src: &str,
        allowed: bool,
        scope: &str,
        download: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<CachedImage> {
        use sha2::{Digest, Sha256};
        let embedded = src.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("cid:"));
        let (key, data, expected) = if embedded {
            let data = cid(files, src)?;
            (format!("{:x}", Sha256::digest(data)), Some(data), None)
        } else if let Some((format, data)) = data_image(src) {
            (
                format!("data:{format:?}:{:x}", Sha256::digest(data)),
                Some(data),
                Some(format),
            )
        } else if allowed && https(src) {
            (format!("{scope}:{src}"), None, None)
        } else {
            return None;
        };
        if let Some((_, pixels)) = self.0.iter().find(|(k, _)| k == &key) {
            return Some(pixels.clone());
        }
        let bytes = match data {
            Some(data) => base64::engine::general_purpose::STANDARD
                .decode(data)
                .ok()?,
            None => download()?,
        };
        if let Some(format) = expected {
            if image::guess_format(&bytes).ok()? != format {
                return None;
            }
        }
        let pixels = CachedImage::new(&bytes)?;
        if self.0.len() >= COUNT {
            self.0.pop_front();
        }
        self.0.push_back((key, pixels.clone()));
        Some(pixels)
    }
}

#[derive(Clone)]
pub struct Block {
    /// The parsed message this block is a leaf of, when it was laid out.
    doc: Option<std::sync::Arc<mail::Document>>,
    style: mail::Style,
    link: String,
    text: String,
    is_markdown: bool,
    src: String,
    pixels: Option<CachedImage>,
    font_px: i32,
    failed: bool,
    label: String,
    rtl: bool,
}
impl Block {
    fn resolve(&mut self, load: impl FnOnce(&str) -> Option<CachedImage>) {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load(&self.src))) {
            Ok(pixels) => self.pixels = pixels,
            // A local (cid: or data:) picture cannot be retried over HTTPS.
            Err(_) => self.failed = https(&self.src),
        }
    }

    pub fn display(self) -> crate::BodyBlock {
        self.display_with_pane(None)
    }

    pub(self) fn display_scaled(self, pane_width: f32, scale: f32) -> crate::BodyBlock {
        self.display_with_pane(Some((pane_width, scale)))
    }

    fn display_with_pane(self, pane: Option<(f32, f32)>) -> crate::BodyBlock {
        // A standalone button has a native click target. Never feed its URL
        // to the Markdown parser or expose generated markup on parse failure.
        let native = !self.link.is_empty() && (self.style.button || self.style.undecorated);
        let raw_text = if self.text.chars().any(crate::bidi::is_bidi_control) {
            crate::bidi::strip_bidi_controls(&self.text)
        } else {
            self.text
        };
        let label = if self.label.chars().any(crate::bidi::is_bidi_control) {
            crate::bidi::strip_bidi_controls(&self.label)
        } else {
            self.label
        };
        let text = (self.is_markdown && !native)
            .then(|| slint::StyledText::from_markdown(&raw_text).ok())
            .flatten()
            .unwrap_or_else(|| slint::StyledText::from_plain_text(if self.is_markdown { &label } else { &raw_text }));
        let picture = self
            .pixels
            .map(|image| {
                let pixels = if let Some((pane_w, scale)) = pane {
                    let max_w = (pane_w.max(240.) * scale.max(1.)).round() as u32;
                    let (sw, sh) = (image.pixels.width(), image.pixels.height());
                    if sw > max_w && sw > 0 && sh > 0 {
                        let dst_h = ((sh as f64) * (max_w as f64) / (sw as f64))
                            .round()
                            .max(1.0) as u32;
                        resample_pixels(&image.pixels, max_w, dst_h)
                    } else {
                        image.pixels
                    }
                } else {
                    image.pixels
                };
                slint::Image::from_rgba8(pixels)
            })
            .unwrap_or_default();
        crate::BodyBlock {
            text,
            picture,
            has_text: !raw_text.is_empty(),
            label: label.into(),
            font_px: self.font_px,
            failed: self.failed,
            rtl: self.rtl,
            ..Default::default()
        }
    }
    pub fn plain_with_rtl(text: String, rtl: bool) -> Self {
        Self {
            doc: None,
            style: Default::default(),
            link: String::new(),
            label: text.clone(),
            text,
            font_px: 14,
            failed: false,
            is_markdown: false,
            src: String::new(),
            pixels: None,
            rtl,
        }
    }
    pub fn from_json(b: &Value) -> Self {
        Self {
            doc: None,
            link: String::new(),
            style: Default::default(),
            text: crate::bidi::strip_bidi_controls(b["text"].as_str().unwrap_or("")),
            is_markdown: b["isMarkdown"].as_bool().unwrap_or(false),
            label: crate::bidi::strip_bidi_controls(b["label"].as_str().unwrap_or("")),
            font_px: b["fontPx"].as_i64().unwrap_or(14) as i32,
            failed: false,
            src: String::new(),
            pixels: None,
            rtl: b["rtl"].as_bool().unwrap_or(false),
        }
    }
    pub fn plain(text: String) -> Self {
        let rtl = crate::bidi::is_rtl_paragraph(&text, crate::i18n::is_rtl());
        Self::plain_with_rtl(text, rtl)
    }
    pub fn is_rtl(&self) -> bool {
        self.rtl
    }
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "text": self.text,
            "isMarkdown": self.is_markdown,
            "label": self.label,
            "fontPx": self.font_px,
            "rtl": self.rtl,
        })
    }
    #[cfg(test)]
    pub fn has_picture(&self) -> bool {
        self.pixels.is_some()
    }
    #[cfg(test)]
    pub fn src_str(&self) -> &str {
        &self.src
    }
    #[cfg(test)]
    pub fn align(&self) -> i32 {
        self.style.align
    }
}

use html5ever::tokenizer::{BufferQueue, StartTag, Token, TokenSink, TokenSinkResult, Tokenizer};
fn tokens(html: &str, visit: impl FnMut(Token)) {
    struct Sink<F>(std::cell::RefCell<F>);
    impl<F: FnMut(Token)> TokenSink for Sink<F> {
        type Handle = ();
        fn process_token(&self, t: Token, _: u64) -> TokenSinkResult<()> {
            (self.0.borrow_mut())(t);
            TokenSinkResult::Continue
        }
    }
    let input = BufferQueue::default();
    input.push_back(html.into());
    let parser = Tokenizer::new(Sink(std::cell::RefCell::new(visit)), Default::default());
    let _ = parser.feed(&input);
    parser.end();
}
fn source(tag: &html5ever::tokenizer::Tag) -> Option<&str> {
    if tag.kind != StartTag || &*tag.name != "img" {
        return None;
    }
    tag.attrs
        .iter()
        .find(|a| &*a.name.local == "src")
        .map(|a| a.value.as_ref())
        .filter(|s| !s.is_empty())
}
/// Forward recovery must only fetch parts that survive outgoing sanitization.
pub(crate) fn outgoing_references(html: &str) -> std::collections::HashSet<String> {
    references(&crate::provider::mime::outgoing(html))
}

pub fn references(html: &str) -> std::collections::HashSet<String> {
    let mut ids = std::collections::HashSet::new();
    mail::reader_tokens(html, |token| {
        if let Token::TagToken(tag) = token {
            let bg = mail::background(&tag);
            if let Some(src) =
                source(&tag).or(bg.as_deref()).filter(|s| s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("cid:")))
            {
                if let Ok(id) = percent_encoding::percent_decode_str(&src[4..]).decode_utf8() {
                    ids.insert(id.trim_matches(['<', '>']).to_ascii_lowercase());
                }
            }
        }
    });
    ids
}

// The sanitizer has already balanced the tree. Close and reopen its ancestors
// at image boundaries so both halves retain their links and quote levels.
pub(crate) struct Layout {
    blocks: Vec<Block>,
    structured: bool,
}

impl Layout {
    /// The links of this layout, for the check of each against where it leads.
    pub(crate) fn page(&self) -> PageLinks {
        match self.blocks.iter().find_map(|b| b.doc.clone()) {
            _ if !self.structured => PageLinks::Rich,
            Some(doc) => PageLinks::Laid(doc),
            None => PageLinks::Unread,
        }
    }

    fn has_remote(&self) -> bool {
        self.blocks.iter().any(|b| https(&b.src))
    }

    /// Reserve declared image geometry without decoding. The worker owns the
    /// original layout and resolves all sources, including local images.
    pub(crate) fn interim(&self) -> Option<Vec<Block>> {
        self.structured.then(|| {
            self.blocks.iter().filter(|b| !b.text.is_empty() || (!b.src.is_empty() && mail::roomy(&b.style))).cloned().collect()
        })
    }
}

pub(crate) fn layout(html: &str) -> Option<Layout> {
    if html.len() <= HTML_LIMIT && mail::structured(html) {
        if let Some(blocks) = mail::layout(html) {
            return Some(Layout { blocks, structured: true });
        }
    }
    // A large table or deeply quoted reply can exceed the native cell
    // budget. Keep image resolution and permission reporting independent.
    split_blocks(html, false, false).map(|blocks| Layout { blocks, structured: false })
}

/// Splits an HTML message into per-direction blocks whenever it contains
/// mixed-direction paragraphs or explicit `dir="rtl"` / `dir="ltr"` overrides.
/// Returns `None` when the HTML is too large or empty.
pub fn bidi_blocks(html: &str) -> Option<Vec<Block>> {
    split_blocks(html, false, true)
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "blockquote"
            | "li"
            | "ul"
            | "ol"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "pre"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "main"
            | "aside"
            | "table"
            | "tr"
            | "td"
            | "th"
            | "dt"
            | "dd"
    )
}

fn is_void_tag(name: &str) -> bool {
    matches!(
        name,
        "br" | "hr"
            | "img"
            | "meta"
            | "link"
            | "input"
            | "area"
            | "base"
            | "col"
            | "embed"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PieceDir {
    Ltr,
    Rtl,
    Auto(usize),
}

fn effective_dir(dir_stack: &[Option<PieceDir>]) -> Option<PieceDir> {
    dir_stack.iter().rev().flatten().copied().next()
}

fn tag_explicit_dir(tag: &html5ever::tokenizer::Tag) -> Option<&'static str> {
    let css = tag
        .attrs
        .iter()
        .find(|a| &*a.name.local == "style")
        .and_then(|a| crate::bidi::parse_css_direction(&a.value));
    if css.is_some() {
        return css;
    }
    tag.attrs
        .iter()
        .find(|a| &*a.name.local == "dir")
        .and_then(|a| crate::bidi::parse_html_dir(&a.value))
}

fn resolve_explicit_rtl(explicit_dir: Option<PieceDir>, auto_dirs: &[Option<bool>]) -> Option<bool> {
    match explicit_dir {
        Some(PieceDir::Rtl) => Some(true),
        Some(PieceDir::Ltr) => Some(false),
        // Per the HTML spec, a neutral dir="auto" element resolves to LTR.
        Some(PieceDir::Auto(id)) => Some(auto_dirs.get(id).copied().flatten().unwrap_or(false)),
        None => None,
    }
}

/// Upper bound on total fragment markup allocated across all pieces while
/// splitting an HTML message, preventing quadratic blowup from large open
/// ancestors (e.g. a huge `<a href>` wrapping hundreds of short paragraphs).
const SPLIT_ALLOC_LIMIT: usize = HTML_LIMIT * 2;

// Slint 1.19 supports one base size and one horizontal alignment per StyledText.
// Split runs at image boundaries, preview font size changes, and block-level
// direction boundaries, retaining the open ancestor stack (including inherited
// `dir` attributes) on each side, then coalesce adjacent same-direction runs.
fn split_blocks(html: &str, preview: bool, bidi_mode: bool) -> Option<Vec<Block>> {
    if html.len() > HTML_LIMIT {
        return None;
    }
    struct RawPiece {
        fragment: String,
        src: String,
        font_px: i32,
        explicit_dir: Option<PieceDir>,
    }
    let mut stack: Vec<(String, String)> = vec![];
    let mut dir_stack: Vec<Option<PieceDir>> = vec![];
    let mut auto_dirs: Vec<Option<bool>> = vec![];
    let mut ol_next: Vec<Option<i64>> = vec![];
    let mut part = String::new();
    let mut part_has_text = false;
    let mut parts: Vec<RawPiece> = vec![];
    let mut total_bytes = 0usize;
    let mut stack_bytes = 0usize;
    let mut sizes = vec![14];
    let mut images = 0usize;
    let mut resizes = 0usize;
    let mut deep = false;
    let flush_piece = |parts: &mut Vec<RawPiece>,
                       total_bytes: &mut usize,
                       deep: &mut bool,
                       part: &mut String,
                       part_has_text: &mut bool,
                       stack: &[(String, String)],
                       dir_stack: &[Option<PieceDir>],
                       ol_next: &[Option<i64>],
                       stack_bytes: usize,
                       src: String,
                       font_px: i32,
                       explicit_dir: Option<PieceDir>| {
        if total_bytes
            .saturating_add(part.len())
            .saturating_add(stack_bytes)
            > SPLIT_ALLOC_LIMIT
        {
            *deep = true;
            return;
        }
        for (n, _) in stack.iter().rev() {
            part.push_str(&format!("</{n}>"));
        }
        *total_bytes = total_bytes.saturating_add(part.len());
        parts.push(RawPiece {
            fragment: std::mem::take(part),
            src,
            font_px,
            explicit_dir,
        });
        for (((n, open), &dir), &next_ol) in stack.iter().zip(dir_stack).zip(ol_next) {
            if n == "ol" {
                if let Some(start) = next_ol {
                    let dir_attr = match dir {
                        Some(PieceDir::Rtl) => Some("rtl"),
                        Some(PieceDir::Ltr) => Some("ltr"),
                        Some(PieceDir::Auto(_)) => Some("auto"),
                        None => None,
                    };
                    match (start != 1, dir_attr) {
                        (true, Some(d)) => part.push_str(&format!("<ol start=\"{start}\" dir=\"{d}\">")),
                        (true, None) => part.push_str(&format!("<ol start=\"{start}\">")),
                        (false, Some(d)) => part.push_str(&format!("<ol dir=\"{d}\">")),
                        (false, None) => part.push_str("<ol>"),
                    }
                    continue;
                }
            }
            part.push_str(open);
        }
        if total_bytes.saturating_add(part.len()) > SPLIT_ALLOC_LIMIT {
            *deep = true;
        }
        *part_has_text = false;
    };
    tokens(html, |token| {
        if deep {
            return;
        }
        match token {
            Token::CharacterTokens(t) => {
                if let Some(PieceDir::Auto(id)) = effective_dir(&dir_stack) {
                    if auto_dirs[id].is_none() {
                        match crate::bidi::first_strong_dir(&t) {
                            crate::bidi::TextDir::Rtl => auto_dirs[id] = Some(true),
                            crate::bidi::TextDir::Ltr => auto_dirs[id] = Some(false),
                            crate::bidi::TextDir::Neutral => {}
                        }
                    }
                }
                if !part_has_text && t.chars().any(|c| !c.is_whitespace()) {
                    part_has_text = true;
                }
                let escaped = t.replace('&', "&amp;").replace('<', "&lt;");
                if total_bytes.saturating_add(part.len()).saturating_add(escaped.len()) > SPLIT_ALLOC_LIMIT {
                    deep = true;
                    return;
                }
                part.push_str(&escaped);
            }
            Token::TagToken(tag) => {
                let name = &*tag.name;
                let resize = preview && name == "font";
                let picture = source(&tag).filter(|_| images < COUNT);
                if resize || picture.is_some() {
                    if parts.len() >= 2048 || resizes + images >= 128 {
                        deep = true;
                        return;
                    }
                    let dir = effective_dir(&dir_stack);
                    if picture.is_some() && part_has_text {
                        // Flush preceding text with its own enclosing direction before
                        // emitting the image so an image with an explicit `dir` doesn't
                        // override preceding text.
                        flush_piece(
                            &mut parts,
                            &mut total_bytes,
                            &mut deep,
                            &mut part,
                            &mut part_has_text,
                            &stack,
                            &dir_stack,
                            &ol_next,
                            stack_bytes,
                            String::new(),
                            *sizes.last().unwrap(),
                            dir,
                        );
                        if deep {
                            return;
                        }
                    }
                    let img_dir = if picture.is_some() {
                        match tag_explicit_dir(&tag) {
                            Some("rtl") => Some(PieceDir::Rtl),
                            Some("ltr") => Some(PieceDir::Ltr),
                            Some("auto") => Some(PieceDir::Ltr),
                            _ => dir,
                        }
                    } else {
                        dir
                    };
                    flush_piece(
                        &mut parts,
                        &mut total_bytes,
                        &mut deep,
                        &mut part,
                        &mut part_has_text,
                        &stack,
                        &dir_stack,
                        &ol_next,
                        stack_bytes,
                        picture.unwrap_or_default().to_owned(),
                        *sizes.last().unwrap(),
                        img_dir,
                    );
                    if deep {
                        return;
                    }
                    if resize {
                        resizes += 1;
                        if tag.kind == StartTag {
                            let size = tag
                                .attrs
                                .iter()
                                .find(|a| &*a.name.local == "size")
                                .map(|a| &*a.value);
                            sizes.push(match size {
                                Some("1" | "2") => 11,
                                Some("4" | "5" | "6" | "7") => 20,
                                _ => 14,
                            });
                        } else if sizes.len() > 1 {
                            sizes.pop();
                        }
                    } else {
                        images += 1;
                    }
                } else if name == "img" {
                    return;
                } else if tag.kind == StartTag {
                    if is_block_tag(name) && part_has_text && parts.len() < 2048 {
                        let dir = effective_dir(&dir_stack);
                        flush_piece(
                            &mut parts,
                            &mut total_bytes,
                            &mut deep,
                            &mut part,
                            &mut part_has_text,
                            &stack,
                            &dir_stack,
                            &ol_next,
                            stack_bytes,
                            String::new(),
                            *sizes.last().unwrap(),
                            dir,
                        );
                        if deep {
                            return;
                        }
                    }
                    let mut open = format!("<{name}");
                    if let Some(a) = tag.attrs.iter().find(|a| &*a.name.local == "href") {
                        open.push_str(&format!(
                            " href=\"{}\"",
                            a.value
                                .replace('&', "&amp;")
                                .replace('"', "&quot;")
                                .replace('>', "&gt;")
                        ));
                    }
                    let ol_start = if name == "ol" {
                        let start = tag
                            .attrs
                            .iter()
                            .find(|a| &*a.name.local == "start")
                            .and_then(|a| a.value.trim().parse::<i64>().ok())
                            .unwrap_or(1);
                        if start != 1 {
                            open.push_str(&format!(" start=\"{start}\""));
                        }
                        Some(start)
                    } else {
                        None
                    };
                    let tag_dir_str = tag_explicit_dir(&tag)
                        .or_else(|| (name == "bdi").then_some("auto"));
                    if let Some(dir) = tag_dir_str {
                        open.push_str(&format!(" dir=\"{dir}\""));
                    }
                    let tag_dir = tag_dir_str.map(|d| match d {
                        "rtl" => PieceDir::Rtl,
                        "ltr" => PieceDir::Ltr,
                        _ => {
                            let id = auto_dirs.len();
                            auto_dirs.push(None);
                            PieceDir::Auto(id)
                        }
                    });
                    open.push('>');
                    if total_bytes.saturating_add(part.len()).saturating_add(open.len()) > SPLIT_ALLOC_LIMIT {
                        deep = true;
                        return;
                    }
                    part.push_str(&open);
                    if name == "li" {
                        // Track item count on the nearest enclosing list so `<ol>`
                        // keeps continuous numbering when reopened after a split.
                        for ((parent_name, _), next_ol) in stack.iter().rev().zip(ol_next.iter_mut().rev()) {
                            if parent_name == "ol" {
                                if let Some(n) = next_ol.as_mut() {
                                    *n = n.saturating_add(1);
                                }
                                break;
                            } else if parent_name == "ul" {
                                break;
                            }
                        }
                    }
                    if !is_void_tag(name) {
                        stack_bytes = stack_bytes.saturating_add(open.len() + name.len() + 3);
                        stack.push((name.to_owned(), open));
                        dir_stack.push(tag_dir);
                        ol_next.push(ol_start);
                        deep = stack.len() > 128 || stack_bytes > SPLIT_ALLOC_LIMIT;
                    }
                } else {
                    let closing_dir = effective_dir(&dir_stack);
                    let close = format!("</{name}>");
                    if total_bytes.saturating_add(part.len()).saturating_add(close.len()) > SPLIT_ALLOC_LIMIT {
                        deep = true;
                        return;
                    }
                    part.push_str(&close);
                    if let Some(pos) = stack.iter().rposition(|(n, _)| n == name) {
                        for (n, o) in stack.drain(pos..) {
                            stack_bytes = stack_bytes.saturating_sub(o.len() + n.len() + 3);
                        }
                        dir_stack.truncate(pos);
                        ol_next.truncate(pos);
                    } else if let Some((n, o)) = stack.pop() {
                        stack_bytes = stack_bytes.saturating_sub(o.len() + n.len() + 3);
                        dir_stack.pop();
                        ol_next.pop();
                    }
                    if is_block_tag(name) && part_has_text && parts.len() < 2048 {
                        flush_piece(
                            &mut parts,
                            &mut total_bytes,
                            &mut deep,
                            &mut part,
                            &mut part_has_text,
                            &stack,
                            &dir_stack,
                            &ol_next,
                            stack_bytes,
                            String::new(),
                            *sizes.last().unwrap(),
                            closing_dir,
                        );
                    }
                }
            }
            _ => {}
        }
    });
    if deep {
        return None;
    }
    if !bidi_mode && !preview && images == 0 {
        return None;
    }
    if part_has_text || parts.is_empty() {
        let dir = effective_dir(&dir_stack);
        for (n, _) in stack.iter().rev() {
            part.push_str(&format!("</{n}>"));
        }
        parts.push(RawPiece {
            fragment: part,
            src: String::new(),
            font_px: *sizes.last().unwrap(),
            explicit_dir: dir,
        });
    }
    // Resolve each piece's direction (using the once-per-element `auto_dirs`
    // results) and coalesce adjacent text-only pieces with matching `(rtl, font_px)`.
    struct MergedPiece {
        fragment: String,
        src: String,
        font_px: i32,
        rtl: bool,
        explicit: bool,
        has_text: bool,
    }
    let mut merged: Vec<MergedPiece> = vec![];
    for piece in parts {
        let plain = crate::rich::plain(&piece.fragment);
        let empty_text = plain.trim().is_empty();
        if piece.src.is_empty() && empty_text {
            continue;
        }
        let explicit_rtl = resolve_explicit_rtl(piece.explicit_dir, &auto_dirs);
        if empty_text && !piece.src.is_empty() {
            let rtl = explicit_rtl
                .unwrap_or_else(|| merged.last().map(|p| p.rtl).unwrap_or_else(crate::i18n::is_rtl));
            if let Some(prev) = merged.last_mut() {
                if prev.src.is_empty() && (explicit_rtl.is_none() || prev.rtl == rtl) {
                    prev.src = piece.src;
                    continue;
                }
            }
            merged.push(MergedPiece {
                fragment: piece.fragment,
                src: piece.src,
                font_px: piece.font_px,
                rtl,
                explicit: explicit_rtl.is_some(),
                has_text: false,
            });
            continue;
        }
        let rtl = explicit_rtl
            .unwrap_or_else(|| crate::bidi::is_rtl_paragraph(&plain, crate::i18n::is_rtl()));
        if let Some(prev) = merged.last_mut() {
            if prev.src.is_empty() && piece.src.is_empty() && prev.rtl == rtl && prev.font_px == piece.font_px {
                prev.fragment.push_str(&piece.fragment);
                continue;
            }
        }
        merged.push(MergedPiece {
            fragment: piece.fragment,
            src: piece.src,
            font_px: piece.font_px,
            rtl,
            explicit: explicit_rtl.is_some(),
            has_text: true,
        });
    }
    if let Some(first_text_rtl) = merged.iter().find(|p| p.has_text).map(|p| p.rtl) {
        for p in &mut merged {
            if p.has_text {
                break;
            }
            if !p.src.is_empty() && !p.explicit {
                p.rtl = first_text_rtl;
            }
        }
    }
    if merged.is_empty() || merged.len() > 128 {
        return None;
    }
    // If there are no images, no font resizes, and every paragraph resolved to
    // the exact same direction, parse the untouched original HTML so list and
    // blockquote structure is preserved verbatim.
    if images == 0 && resizes == 0 && merged.len() == 1 {
        let rtl = merged[0].rtl;
        let markdown = crate::rich::markdown(html);
        let is_markdown = markdown.is_some();
        let text = markdown.unwrap_or_else(|| crate::rich::plain(html));
        let lines = if text.is_empty() { 0 } else { 1 + text.matches('\n').count() };
        if text.len() > crate::rich::MAX_LEN || lines > crate::rich::MAX_LINES {
            return None;
        }
        return Some(vec![Block {
            doc: None,
            link: String::new(),
            style: Default::default(),
            label: crate::rich::plain(html),
            failed: false,
            font_px: 14,
            text,
            is_markdown,
            src: String::new(),
            pixels: None,
            rtl,
        }]);
    }
    let (mut bytes, mut lines) = (0, 0);
    let mut blocks = vec![];
    for piece in merged {
        let markdown = crate::rich::markdown(&piece.fragment);
        let is_markdown = markdown.is_some();
        let text = markdown.unwrap_or_else(|| crate::rich::plain(&piece.fragment));
        if preview && text.is_empty() && piece.src.is_empty() {
            continue;
        }
        bytes += text.len();
        lines += if text.is_empty() {
            0
        } else {
            1 + text.matches('\n').count()
        };
        if bytes > crate::rich::MAX_LEN || lines > crate::rich::MAX_LINES {
            return None;
        }
        let label = crate::rich::caption(&piece.fragment);
        blocks.push(Block {
            doc: None,
            style: Default::default(),
            link: String::new(),
            label,
            failed: false,
            font_px: piece.font_px,
            text,
            is_markdown,
            src: piece.src,
            pixels: None,
            rtl: piece.rtl,
        });
    }
    Some(blocks)
}

/// Compose previews share the bounded decoder, but can never access the network.
pub fn preview(html: &str, files: &Value) -> Vec<Block> {
    if html.trim().is_empty() {
        return vec![];
    }
    let mut blocks = split_blocks(html, true, true)
        .or_else(|| layout(html).map(|layout| layout.blocks))
        .unwrap_or_else(|| {
            let label = crate::rich::plain(html);
            let rtl = crate::bidi::is_rtl_paragraph(&label, crate::i18n::is_rtl());
            vec![Block {
                doc: None,
                style: Default::default(),
                link: String::new(),
                label,
                font_px: 14,
                failed: false,
                is_markdown: true,
                text: crate::rich::markdown(html).unwrap_or_else(|| crate::i18n::tr("Preview too long.").into()),
                src: String::new(),
                pixels: None,
                rtl,
            }]
        });
    let mut cache = Cache::default();
    per_message(|| {
        for b in &mut blocks {
            if !b.src.is_empty() {
                b.resolve(|src| cache.load(files, src, false, ""));
            }
        }
    });
    blocks
}

/// Schema version for stored per-message policy header evidence (`authHeaders`,
/// `spamFlag`, `exchangeScl`). Messages missing this version allow pictures by
/// default until positive block evidence is fetched.
/// v2 requires explicit `aboveBoundary` metadata on every `authHeaders` entry
/// and full header-only (`BODY.PEEK[HEADER]`) trace-block extraction.
/// v3 adds `pathHints`, the sender-side routing hints behind the authorship verdict.
pub const POLICY_EVIDENCE_VERSION: u64 = 3;

const MAX_AUTH_HEADERS: usize = 16;
const MAX_HEADER_VALUE_CHARS: usize = 2048;
const LINK_TEXT_LIMIT: usize = 2048;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReceivingProvider {
    Gmail,
    Microsoft,
    Proton,
    #[default]
    Generic,
}

impl ReceivingProvider {
    pub fn from_account_config(cfg: &Value) -> Self {
        let provider = cfg["provider"].as_str().unwrap_or("").trim();
        if provider.eq_ignore_ascii_case("outlook") {
            return Self::Microsoft;
        }
        if provider.eq_ignore_ascii_case("proton") || provider.eq_ignore_ascii_case("proton-native")
        {
            return Self::Proton;
        }
        if cfg["google"] == true {
            return Self::Gmail;
        }
        let host = cfg["imapHost"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if host == "imap.gmail.com"
            || host.ends_with(".gmail.com")
            || host == "imap.googlemail.com"
            || host.ends_with(".googlemail.com")
        {
            return Self::Gmail;
        }
        Self::Generic
    }

    pub fn matches_authserv_id(self, authserv_id: &str) -> bool {
        let id = authserv_id.trim().trim_end_matches('.').to_ascii_lowercase();
        if id.is_empty() {
            return false;
        }
        match self {
            Self::Gmail => id == "mx.google.com" || id.ends_with(".google.com"),
            Self::Microsoft => {
                id == "outlook.com"
                    || id.ends_with(".protection.outlook.com")
                    || id.ends_with(".outlook.com")
                    || id.ends_with(".hotmail.com")
                    || id.ends_with(".microsoft.com")
                    || id.ends_with(".office365.com")
            }
            Self::Proton => {
                host_in_domain(&id, "protonmail.ch")
                    || host_in_domain(&id, "proton.ch")
                    || host_in_domain(&id, "proton.me")
                    || host_in_domain(&id, "protonmail.com")
            }
            Self::Generic => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthHeaderKind {
    Auth,
    Arc,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthHeader {
    pub kind: AuthHeaderKind,
    pub value: String,
    /// True if this header appeared above the first external `Received` hop
    /// (inside the receiving provider's internal delivery block).
    pub above_boundary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthOutcome {
    Pass,
    Fail,
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockReason {
    Junk,
    BlockedSender,
    PictureBlocked,
    MultipleFrom,
    AuthFailure,
    ForeignTenant,
    DisplayNameImpersonation,
    Lookalike,
    LinkDomainMismatch,
    ProviderSpamFlag,
    AskBeforeDownloading,
    /// Held quietly until the message's headers arrive ([`awaits_evidence`]).
    AwaitingEvidence,
}

impl BlockReason {
    /// Compact UI reason code passed to Slint so each bar shows a localized
    /// message and only the actions that apply.
    pub fn ui_code(self) -> &'static str {
        match self {
            Self::Junk => "junk",
            Self::BlockedSender => "blocked-sender",
            Self::PictureBlocked => "picture-blocked",
            Self::MultipleFrom
            | Self::AuthFailure
            | Self::ForeignTenant
            | Self::DisplayNameImpersonation
            | Self::Lookalike
            | Self::LinkDomainMismatch
            | Self::ProviderSpamFlag => "suspicious",
            Self::AskBeforeDownloading => "privacy",
            Self::AwaitingEvidence => "pending",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Decision {
    Allow,
    Block(BlockReason),
}

fn host_in_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn provider_host_family(host: &str) -> Option<ReceivingProvider> {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return None;
    }
    if host_in_domain(&h, "outlook.com")
        || host_in_domain(&h, "office365.com")
        || host_in_domain(&h, "protection.outlook.com")
    {
        return Some(ReceivingProvider::Microsoft);
    }
    if host_in_domain(&h, "google.com") {
        return Some(ReceivingProvider::Gmail);
    }
    if host_in_domain(&h, "protonmail.ch") || host_in_domain(&h, "proton.ch") {
        return Some(ReceivingProvider::Proton);
    }
    None
}

fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            !(v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified())
        }
        std::net::IpAddr::V6(v6) => {
            !(v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

/// True if `ip` belongs to the known internal relay IP ranges of `family`
/// (e.g. Microsoft Exchange Online's IPv6/IPv4 internal transport hops or
/// Proton Mail's Swiss mail-in infrastructure). Used only when both `from` and
/// `by` hostnames belong to `family`; an attacker spoofing a provider HELO from
/// an arbitrary public IP will not match and is treated as an external boundary.
fn is_provider_internal_ip(family: ReceivingProvider, ip: std::net::IpAddr) -> bool {
    match (family, ip) {
        (ReceivingProvider::Microsoft, std::net::IpAddr::V6(v6)) => {
            let s = v6.segments();
            // Exchange Online internal IPv6 hops: `2603:10x6::/32` (1006..=10f6 across
            // NA/EU/APAC, deliberately excluding Azure VM ranges inside `2603:1000::/24`)
            // and `2a01:111:f400::/46`.
            (s[0] == 0x2603 && (s[1] & 0xff0f) == 0x1006)
                || (s[0] == 0x2a01 && s[1] == 0x0111 && (s[2] & 0xfffc) == 0xf400)
        }
        (ReceivingProvider::Microsoft, std::net::IpAddr::V4(v4)) => {
            let [a, b, c, _] = v4.octets();
            // Exchange Online / EOP ranges: 40.92.0.0/15, 40.96.0.0/12,
            // 52.100.0.0/14, 104.47.0.0/17.
            (a == 40 && (matches!(b, 92..=93) || (96..=111).contains(&b)))
                || (a == 52 && (100..=103).contains(&b))
                || (a == 104 && b == 47 && c < 128)
        }
        (ReceivingProvider::Proton, std::net::IpAddr::V4(v4)) => {
            let [a, b, c, _] = v4.octets();
            // Proton AG mail-in IPv4 infrastructure: 185.70.40.0/22, 185.205.70.0/24,
            // 176.119.200.0/24, 79.135.106.0/24.
            // Note: Proton IPv6 internal hops are not enumerated; if encountered they
            // fail open (treated as external boundary -> missing auth -> allow).
            (a == 185 && b == 70 && (40..=43).contains(&c))
                || (a == 185 && b == 205 && c == 70)
                || (a == 176 && b == 119 && c == 200)
                || (a == 79 && b == 135 && c == 106)
        }
        // Gmail internal hops use `by ...` without a `from` clause (or non-public IPs);
        // any `from <host> ([public-ip]) by mx.google.com` is an external boundary.
        _ => false,
    }
}

/// Extracts peer IP literals strictly from the `from ...` clause of a `Received:`
/// header (before ` by `), ignoring any receiver IP literals inside the `by` clause.
fn received_peer_ips(from_clause: &str, from_host: &str) -> Vec<std::net::IpAddr> {
    let mut ips = Vec::new();
    let mut push_tok = |raw: &str| {
        let tok = raw.trim();
        let tok = tok.strip_prefix("ipv6:").unwrap_or(tok).trim();
        if let Ok(ip) = tok.parse::<std::net::IpAddr>() {
            ips.push(ip);
        }
    };
    push_tok(from_host);
    for (open, close) in [('[', ']'), ('(', ')')] {
        for part in from_clause.split(open).skip(1) {
            let Some(inside) = part.split(close).next() else {
                continue;
            };
            for tok in inside.split(|c: char| {
                c.is_whitespace() || matches!(c, '[' | ']' | '(' | ')' | ',' | ';')
            }) {
                push_tok(tok);
            }
        }
    }
    ips
}

/// Heuristic identifying a `Received:` header representing an external SMTP hop
/// (as opposed to purely internal/loopback or verified same-provider relay hops).
///
/// Classifies the hop by its actual peer address(es) in the `from` clause (never
/// receiver IPs in the `by` clause). A hop whose `from` HELO merely looks like a
/// provider hostname while carrying an arbitrary public peer IP is treated as an
/// external boundary.
fn is_external_received(val: &str) -> bool {
    // Collapse folded header whitespace so `\r\n\tby ` matches ` by `.
    let lower = val
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let Some(pos) = lower.find("from ") else {
        // Purely internal trace header (e.g. Gmail's `by 2002:... with SMTP id ...`).
        return false;
    };
    let after_from = lower[pos + 5..].trim_start();
    let (from_clause, by_host) = match after_from.find(" by ") {
        Some(by_pos) => {
            let bh = after_from[by_pos + 4..]
                .trim_start()
                .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | ';'))
                .next()
                .unwrap_or("")
                .trim_end_matches('.');
            (&after_from[..by_pos], Some(bh))
        }
        None => (after_from, None),
    };
    let from_host = from_clause
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | ';'))
        .next()
        .unwrap_or("")
        .trim_end_matches('.');
    let same_provider_family = by_host.and_then(|bh| {
        let from_fam = provider_host_family(from_host)?;
        let by_fam = provider_host_family(bh)?;
        (from_fam == by_fam).then_some(from_fam)
    });
    let peer_ips = received_peer_ips(from_clause, from_host);
    if !peer_ips.is_empty() {
        // If any peer IP is public and NOT a verified internal IP of the same provider,
        // this hop is an external boundary (blocks hostile HELO spoofing and mixed IPs).
        let has_external_peer = peer_ips.iter().any(|&ip| {
            is_public_ip(ip)
                && !same_provider_family
                    .is_some_and(|fam| is_provider_internal_ip(fam, ip))
        });
        return has_external_peer;
    }
    // A hop with no peer IP evidence (even with a same-family hostname) is uncertain;
    // treat it conservatively as the external boundary rather than trusting it.
    if matches!(from_host, "" | "localhost" | "127.0.0.1" | "::1")
        || from_host.ends_with(".local")
        || from_host.ends_with(".internal")
        || from_host.ends_with(".localhost")
    {
        return false;
    }
    true
}

/// Headers that belong to the receiving provider's immediate trace/authentication
/// block right after the first external `Received` hop (e.g. Gmail's
/// `Received: ... by mx.google.com`, `Received-SPF`, `Authentication-Results`, `ARC-*`).
/// Any non-trace header (such as `DKIM-Signature`, `From`, `Subject`, `X-*`, or another
/// `Received`) terminates that trace block immediately.
fn is_trace_auth_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("Received-SPF")
        || name.eq_ignore_ascii_case("Authentication-Results")
        || name.eq_ignore_ascii_case("ARC-Seal")
        || name.eq_ignore_ascii_case("ARC-Message-Signature")
        || name.eq_ignore_ascii_case("ARC-Authentication-Results")
}

/// Extracts only bounded policy evidence from an ordered top-down sequence of
/// `(name, value)` headers into `target`, preserving wire order, header identity
/// (`auth` vs `arc`), and whether each entry sat above the first external `Received`
/// boundary (`aboveBoundary`), writing explicit empty/null values when absent.
///
/// Accepts headers above the first external `Received` header AND the contiguous
/// trace/auth block belonging to that first external hop (`Received-SPF`,
/// `Authentication-Results`, `ARC-*`), stopping immediately at the first non-trace
/// header or next `Received` header.
pub fn apply_policy_headers<'a>(
    target: &mut Value,
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
) {
    let scan = scan_policy_headers(headers);
    let auth_headers = scan
        .auth_headers
        .into_iter()
        .map(|h| {
            serde_json::json!({
                "kind": if h.kind == AuthHeaderKind::Arc { "arc" } else { "auth" },
                "value": h.value,
                "aboveBoundary": h.above_boundary,
            })
        })
        .collect();
    target["authHeaders"] = Value::Array(auth_headers);
    target["spamFlag"] = scan.spam_flag.map(Value::String).unwrap_or(Value::Null);
    target["exchangeScl"] = scan
        .exchange_scl
        .map(serde_json::Value::from)
        .unwrap_or(Value::Null);
    target["pathHints"] = scan.hints.to_json();
    target["bimiSelector"] = scan.bimi_selector.map(Value::String).unwrap_or(Value::Null);
    target["bimiSelectorDkimDomains"] = if scan.bimi_selector_dkim_domains.is_empty() {
        Value::Null
    } else {
        Value::Array(
            scan.bimi_selector_dkim_domains
                .into_iter()
                .map(Value::String)
                .collect(),
        )
    };
    target["bimiSelectorDkimSignatures"] = if scan.bimi_selector_dkim_signatures.is_empty() {
        Value::Null
    } else {
        Value::Array(scan.bimi_selector_dkim_signatures)
    };
    if scan.multiple_from {
        target["multipleFrom"] = Value::Bool(true);
    }
    target["policyEvidenceVersion"] = serde_json::Value::from(POLICY_EVIDENCE_VERSION);
}

/// Record fields that together hold one message's policy evidence. Every place
/// that copies, caches or clears that evidence walks this list.
pub const POLICY_EVIDENCE_FIELDS: [&str; 9] = [
    "authHeaders",
    "spamFlag",
    "exchangeScl",
    "pathHints",
    "policyEvidenceVersion",
    "bimiSelector",
    "bimiSelectorDkimDomains",
    "bimiSelectorDkimSignatures",
    "multipleFrom",
];

/// Values kept from each end of a repeated routing header.
const MAX_PATH_HINTS: usize = 4;

/// Routing hints copied from the stamps Exchange Online leaves on a message
/// (`X-OriginatorOrg`, `X-MS-Exchange-CrossTenant-*`,
/// `X-Forefront-Antispam-Report`).
///
/// A sender can add any of these headers, but cannot remove the ones a
/// service stamps after it. So every header of the message is read and each
/// field only accumulates: one more header can raise suspicion and can never
/// lower it. Nothing here is evidence in a sender's favour.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathHints {
    /// Distinct organizations named by `X-OriginatorOrg`, as normalized hosts
    /// in header order: the first and the last [`MAX_PATH_HINTS`] of them.
    pub orgs: Vec<String>,
    /// More distinct organizations were named than `orgs` holds.
    pub more_orgs: bool,
    /// Distinct `X-MS-Exchange-CrossTenant-Id` values, kept like `orgs`.
    pub tenants: Vec<String>,
    /// More distinct tenant ids were named than `tenants` holds.
    pub more_tenants: bool,
    /// An `X-MS-Exchange-CrossTenant-FromEntityHeader` said `HybridOnPrem`.
    pub hybrid: bool,
    /// An `X-MS-Exchange-CrossTenant-AuthAs` said `Internal`.
    pub internal: bool,
    /// An `X-Forefront-Antispam-Report` carried `SFP:1501`.
    pub sfp_1501: bool,
    /// An `X-Forefront-Antispam-Report` named a HELO address (`H:`) that is
    /// not its connecting address (`CIP:`).
    pub helo_mismatch: bool,
}

impl PathHints {
    /// Records one more distinct value, keeping the first and the last
    /// [`MAX_PATH_HINTS`] seen and reporting whether one had to be dropped.
    ///
    /// A service adds its stamp at one end of the headers it was handed, so
    /// headers a sender wrote can never push the genuine stamp out. The cap
    /// bounds only what is stored and shown: a dropped value sets the
    /// overflow flag, which counts as an unrelated value.
    fn remember(list: &mut Vec<String>, item: String) -> bool {
        if list.contains(&item) {
            return false;
        }
        let dropped = list.len() == 2 * MAX_PATH_HINTS;
        if dropped {
            list.remove(MAX_PATH_HINTS);
        }
        list.push(item);
        dropped
    }

    fn add_org(&mut self, raw: &str) {
        // Normalizing lower-cases the host, so values differing only in case
        // are one organization.
        if let Some(host) = idna_normalize_host(raw).filter(|h| valid_domain_labels(h)) {
            self.more_orgs |= Self::remember(&mut self.orgs, host);
        }
    }

    fn add_tenant(&mut self, raw: &str) {
        let id = raw.trim().to_ascii_lowercase();
        if is_tenant_id(&id) {
            self.more_tenants |= Self::remember(&mut self.tenants, id);
        }
    }

    fn observe(&mut self, name: &str, val: &str) {
        if name.eq_ignore_ascii_case("X-OriginatorOrg") {
            self.add_org(val);
        } else if name.eq_ignore_ascii_case("X-MS-Exchange-CrossTenant-Id") {
            self.add_tenant(val);
        } else if name.eq_ignore_ascii_case("X-MS-Exchange-CrossTenant-FromEntityHeader") {
            self.hybrid |= val.trim().eq_ignore_ascii_case("HybridOnPrem");
        } else if name.eq_ignore_ascii_case("X-MS-Exchange-CrossTenant-AuthAs") {
            self.internal |= val.trim().eq_ignore_ascii_case("Internal");
        } else if name.eq_ignore_ascii_case("X-Forefront-Antispam-Report") {
            let (mut cip, mut helo) = (None, None);
            for field in val.split(';').take(64) {
                let Some((key, value)) = field.split_once(':') else {
                    continue;
                };
                let value = value.trim();
                let ip = || {
                    value
                        .trim_matches(|c| matches!(c, '[' | ']'))
                        .parse::<std::net::IpAddr>()
                        .ok()
                };
                match key.trim().to_ascii_uppercase().as_str() {
                    "SFP" if value == "1501" => self.sfp_1501 = true,
                    "CIP" => cip = ip(),
                    "H" => helo = ip(),
                    _ => {}
                }
            }
            // A HELO host name cannot be compared with an address offline, so
            // only a literal HELO address that differs counts. Exchange Online
            // writes 255.255.255.255 as the connecting address of mail it
            // sends itself, and an unspecified address names no one either.
            let placeholder = |ip: std::net::IpAddr| match ip {
                std::net::IpAddr::V4(v4) => v4.is_unspecified() || v4.is_broadcast(),
                std::net::IpAddr::V6(v6) => v6.is_unspecified(),
            };
            if matches!((cip, helo), (Some(c), Some(h)) if c != h && !placeholder(c)) {
                self.helo_mismatch = true;
            }
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn to_json(&self) -> Value {
        if self.is_empty() {
            return Value::Null;
        }
        serde_json::json!({
            "orgs": self.orgs,
            "moreOrgs": self.more_orgs,
            "tenants": self.tenants,
            "moreTenants": self.more_tenants,
            "hybrid": self.hybrid,
            "internal": self.internal,
            "sfp1501": self.sfp_1501,
            "heloMismatch": self.helo_mismatch,
        })
    }

    /// Reads stored hints through the same accumulating rules as a header
    /// scan, so a stored record can say no less than its headers did.
    fn from_json(v: &Value) -> Self {
        let mut hints = Self::default();
        let strings = |key: &str| {
            v[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
        };
        for org in strings("orgs") {
            hints.add_org(org);
        }
        for tenant in strings("tenants") {
            hints.add_tenant(tenant);
        }
        hints.more_orgs |= v["moreOrgs"] == true;
        hints.more_tenants |= v["moreTenants"] == true;
        // Records written before the flags existed listed the entity values.
        hints.hybrid = v["hybrid"] == true
            || strings("entities")
                .iter()
                .any(|e| e.eq_ignore_ascii_case("HybridOnPrem"));
        hints.internal = v["internal"] == true;
        hints.sfp_1501 = v["sfp1501"] == true;
        hints.helo_mismatch = v["heloMismatch"] == true;
        hints
    }
}

/// A directory (tenant) id: a lower-case GUID.
fn is_tenant_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// The tenant personal Microsoft accounts sign in to.
const CONSUMER_SIGN_IN_TENANT: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";
/// The tenant Outlook.com stamps on personal mailboxes' mail.
const CONSUMER_MAIL_TENANT: &str = "84df9e7f-e9f6-40af-b435-aaaaaaaaaaaa";
/// Verified domains kept for one organization. A larger organization is
/// treated as unknown rather than judged against a partial list.
pub const MAX_TENANT_DOMAINS: usize = 500;

/// The Microsoft 365 organization an account's mailbox belongs to. Its own
/// stamps on a message can be told from a sender's only by knowing it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnTenant {
    /// Tenant ids the mailbox's own organization stamps.
    pub ids: Vec<String>,
    /// Identities ([`org_identity`]) of the organization's verified domains.
    pub domains: Vec<String>,
    /// A personal Microsoft account, whose organization is Outlook.com.
    pub consumer: bool,
}

impl OwnTenant {
    /// Reads the organization from an account's stored configuration: the
    /// tenant id from its sign-in, and the verified domains a sync cached in
    /// `tenant`. `None` when the account is not a Microsoft one or its
    /// organization has not been learned.
    pub fn from_config(config: &Value) -> Option<Self> {
        if config["provider"] != "outlook" {
            return None;
        }
        let home = config["homeId"].as_str()?.rsplit_once('.')?.1.to_ascii_lowercase();
        if !is_tenant_id(&home) {
            return None;
        }
        let own_address = config["email"].as_str().and_then(address_domain);
        if home == CONSUMER_SIGN_IN_TENANT {
            return Some(Self {
                ids: vec![home, CONSUMER_MAIL_TENANT.to_owned()],
                domains: own_address.into_iter().collect(),
                consumer: true,
            });
        }
        let tenant = &config["tenant"];
        let id = tenant["id"].as_str()?.to_ascii_lowercase();
        let listed = tenant["domains"].as_array()?;
        if !is_tenant_id(&id) || listed.is_empty() || listed.len() > MAX_TENANT_DOMAINS {
            return None;
        }
        let mut domains: Vec<String> = listed
            .iter()
            .filter_map(Value::as_str)
            .filter_map(idna_normalize_host)
            .filter(|h| valid_domain_labels(h))
            .map(|h| org_identity(&h))
            .chain(own_address)
            .collect();
        domains.sort();
        domains.dedup();
        let mut ids = vec![id];
        if !ids.contains(&home) {
            ids.push(home);
        }
        Some(Self {
            ids,
            domains,
            consumer: false,
        })
    }

    /// Whether `identity` is one of this organization's own domains.
    pub(crate) fn owns(&self, identity: &str) -> bool {
        self.domains.iter().any(|d| d == identity)
            || (self.consumer && is_microsoft_consumer_domain(identity))
    }
}

/// Mailbox domains of personal Microsoft accounts.
fn is_microsoft_consumer_domain(identity: &str) -> bool {
    matches!(identity, "msn.com" | "passport.com" | "windowslive.com")
        || identity
            .split_once('.')
            .is_some_and(|(label, _)| matches!(label, "outlook" | "hotmail" | "live"))
}

#[derive(Default)]
struct PolicyScan {
    auth_headers: Vec<AuthHeader>,
    spam_flag: Option<String>,
    exchange_scl: Option<i64>,
    hints: PathHints,
    bimi_selector: Option<String>,
    bimi_selector_dkim_domains: Vec<String>,
    bimi_selector_dkim_signatures: Vec<Value>,
    multiple_from: bool,
    has_list_id: bool,
}

/// Reads bounded policy evidence from an ordered top-down header sequence.
///
/// Trusted evidence (`Authentication-Results`, spam verdicts) is taken only
/// from headers above the first external `Received` header and from the
/// contiguous trace/auth block of that first external hop, which ends at the
/// first non-trace header or the next `Received`. [`PathHints`] are read
/// from every header: Exchange Online writes its stamps at the foot of the
/// block on the sending and on the receiving side alike, so position cannot
/// separate the two, and each hint only ever accumulates.
fn scan_policy_headers<'a>(headers: impl IntoIterator<Item = (&'a str, &'a str)>) -> PolicyScan {
    let mut scan = PolicyScan::default();
    let mut seen_external_received = false;
    let mut trace_open = true;
    let mut from_count = 0usize;
    for (name, raw_val) in headers {
        let val = raw_val.trim();
        if val.is_empty() {
            continue;
        }
        if name.eq_ignore_ascii_case("From") {
            from_count += 1;
            if from_count > 1 {
                scan.multiple_from = true;
            }
        } else if name.eq_ignore_ascii_case("List-Id") {
            scan.has_list_id = true;
        }
        scan.hints.observe(name, val);
        if scan.bimi_selector.is_none() && name.eq_ignore_ascii_case("BIMI-Selector") {
            scan.bimi_selector = Some(val.chars().take(256).collect());
        } else if name.eq_ignore_ascii_case("DKIM-Signature")
            && scan.bimi_selector_dkim_signatures.len() < 8
        {
            // Record signing `d=`, `s=`, and `b=` prefix only when this DKIM-Signature
            // covers `bimi-selector` in `h=`, so BIMI binds the signature to its own
            // passing Authentication-Results entry (preventing a failing signature from
            // piggybacking on another passing signature for the same `d=`).
            let mut d_dom: Option<String> = None;
            let mut s_sel: Option<String> = None;
            let mut b_prefix: Option<String> = None;
            let mut covers_bimi_selector = false;
            for tag in val.split(';') {
                if let Some((k, v)) = tag.split_once('=') {
                    let key = k.trim().to_ascii_lowercase();
                    let vv = v.trim();
                    if key == "d" && d_dom.is_none() {
                        let clean: String = vv
                            .chars()
                            .filter(|c| !c.is_whitespace())
                            .collect::<String>()
                            .trim_end_matches('.')
                            .to_ascii_lowercase();
                        if !clean.is_empty() && clean.len() <= 253 {
                            d_dom = Some(clean);
                        }
                    } else if key == "s" && s_sel.is_none() {
                        let clean: String = vv
                            .chars()
                            .filter(|c| !c.is_whitespace())
                            .collect::<String>()
                            .to_ascii_lowercase();
                        if !clean.is_empty() && clean.len() <= 63 {
                            s_sel = Some(clean);
                        }
                    } else if key == "b" && b_prefix.is_none() {
                        let clean: String = vv
                            .chars()
                            .filter(|c| !c.is_whitespace())
                            .take(16)
                            .collect();
                        if !clean.is_empty() {
                            b_prefix = Some(clean);
                        }
                    } else if key == "h" {
                        if vv.split(':').any(|h| {
                            h.chars()
                                .filter(|c| !c.is_whitespace())
                                .collect::<String>()
                                .eq_ignore_ascii_case("bimi-selector")
                        }) {
                            covers_bimi_selector = true;
                        }
                    }
                }
            }
            if covers_bimi_selector {
                if let Some(d) = d_dom {
                    if !scan.bimi_selector_dkim_domains.contains(&d) {
                        scan.bimi_selector_dkim_domains.push(d.clone());
                    }
                    scan.bimi_selector_dkim_signatures.push(serde_json::json!({
                        "d": d,
                        "s": s_sel,
                        "b": b_prefix,
                    }));
                }
            }
        }
        if !trace_open {
            continue;
        }
        if name.eq_ignore_ascii_case("Received") {
            if seen_external_received {
                trace_open = false;
            } else if is_external_received(val) {
                seen_external_received = true;
            }
            continue;
        }
        if seen_external_received && !is_trace_auth_header(name) {
            trace_open = false;
            continue;
        }
        let above_boundary = !seen_external_received;
        let kind = if name.eq_ignore_ascii_case("Authentication-Results") {
            Some(AuthHeaderKind::Auth)
        } else if name.eq_ignore_ascii_case("ARC-Authentication-Results") {
            Some(AuthHeaderKind::Arc)
        } else {
            None
        };
        if let Some(kind) = kind {
            if scan.auth_headers.len() < MAX_AUTH_HEADERS {
                scan.auth_headers.push(AuthHeader {
                    kind,
                    value: val.chars().take(MAX_HEADER_VALUE_CHARS).collect(),
                    above_boundary,
                });
            }
        } else if above_boundary
            && name.eq_ignore_ascii_case("X-Spam-Flag")
            && scan.spam_flag.is_none()
        {
            scan.spam_flag = Some(val.chars().take(64).collect());
        } else if above_boundary
            && name.eq_ignore_ascii_case("X-MS-Exchange-Organization-SCL")
            && scan.exchange_scl.is_none()
        {
            scan.exchange_scl = val.parse::<i64>().ok();
        }
    }
    scan
}

/// What the reader's own layout of the picture copy says of its links, so
/// that judging a message does not parse it again.
#[derive(Clone, Default)]
pub(crate) enum PageLinks {
    /// Nobody laid the copy out yet: it is parsed when it is judged.
    #[default]
    Unread,
    /// It is shown as rich text, and has no page.
    Rich,
    Laid(std::sync::Arc<mail::Document>),
}

impl std::fmt::Debug for PageLinks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unread => "Unread",
            Self::Rich => "Rich",
            Self::Laid(_) => "Laid",
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct PolicyInput {
    pub account: String,
    pub sender: String,
    pub from_name: String,
    pub folder: String,
    pub folder_role: String,
    pub folder_role_source: RoleSource,
    pub provider: ReceivingProvider,
    /// For Generic IMAP accounts, the account's configured IMAP server host used to
    /// match `Authentication-Results` `authserv-id` (exact host or registered domain).
    pub trusted_auth_host: String,
    /// Registrable domain of the account's own address. An organization header
    /// naming it was stamped by the receiving side, not by the sender.
    pub own_domain: String,
    /// The account's own Microsoft 365 organization, once it is known.
    pub own_tenant: Option<OwnTenant>,
    pub path_hints: PathHints,
    pub has_policy_evidence: bool,
    pub own_sender: bool,
    pub html: String,
    /// The copy the page is laid out from, when it is another than `html`.
    /// Only this one has the pictures, and so what a blocked picture inside
    /// a link says in the place of the words of that link.
    pub picture_html: String,
    /// The links of the page the reader laid out from `picture_html`.
    pub(crate) page: PageLinks,
    pub is_junk: bool,
    /// Local user override set by "Not junk", suppressing stale provider spam
    /// flags (e.g. Outlook MAPI SCL >= 5 or Proton SpamScore / inbox junk mark)
    /// while the message is outside Junk.
    pub not_junk_override: bool,
    pub auth_headers: Vec<AuthHeader>,
    pub spam_flag: Option<String>,
    pub exchange_scl: Option<i64>,
    pub labels: Vec<String>,
    pub once: bool,
    pub sender_blocked: bool,
    pub picture_blocked: bool,
    pub ask_before_downloading: bool,
    /// Opt-in: ask before loading pictures from senders the user has never
    /// written to (default false, SEC-16).
    pub ask_before_unknown_senders: bool,
    /// True when the raw message carried more than one `From` header or more
    /// than one mailbox in `From` (SEC-03).
    pub multiple_from: bool,
    /// True when `toRecipients` or `ccRecipients` was present on the record.
    pub recipients_present: bool,
    /// Normalized lowercase addresses from `toRecipients` and `ccRecipients`.
    pub recipients: Vec<String>,
    /// True when a `List-Id` header is present on the message (mailing list).
    pub has_list_id: bool,
    /// Normalized lowercase addresses belonging to this account (primary + aliases).
    pub own_addresses: Vec<String>,
    /// Plain-text body content (used for plain-text link look-alike detection).
    pub plain_body: String,
    /// Precomputed store-backed look-alike finding (known-domain or contact-name
    /// look-alike) attached by `reader.rs` (SEC-05).
    pub lookalike: Option<crate::lookalike::LookalikeFinding>,
}

#[cfg(test)]
pub fn policy_input_from_record(
    account: &str,
    record: &Value,
    folder_role: &str,
    html: &str,
) -> PolicyInput {
    match record.as_object() {
        Some(map) => policy_input_from_map(
            account,
            map,
            Some(folder_role),
            ReceivingProvider::Generic,
            html,
        ),
        None => PolicyInput {
            account: account.to_owned(),
            folder_role: folder_role.to_owned(),
            html: html.to_owned(),
            ..Default::default()
        },
    }
}

pub fn policy_input_from_map(
    account: &str,
    fields: &serde_json::Map<String, Value>,
    folder_role: Option<&str>,
    provider: ReceivingProvider,
    html: &str,
) -> PolicyInput {
    // T2: keep policy.sender raw (never lowercase before trust/block checks).
    let sender = fields
        .get("from")
        .and_then(|v| v.pointer("/emailAddress/address"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let from_name = fields
        .get("from")
        .and_then(|v| v.pointer("/emailAddress/name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let folder = fields
        .get("folder")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let is_junk = fields.get("isJunk") == Some(&Value::Bool(true))
        || fields.get("junk") == Some(&Value::Bool(true));
    let not_junk_override = fields.get("notJunkOverride") == Some(&Value::Bool(true));
    let mut auth_headers = Vec::new();
    let mut spam_flag: Option<String> = fields
        .get("spamFlag")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut exchange_scl: Option<i64> = fields.get("exchangeScl").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    });

    let mut has_policy_evidence = fields
        .get("policyEvidenceVersion")
        .and_then(Value::as_u64)
        == Some(POLICY_EVIDENCE_VERSION);

    if let Some(arr) = fields.get("authHeaders").and_then(Value::as_array) {
        for item in arr {
            // Require explicit `aboveBoundary` metadata; ignore legacy entries that
            // predate boundary tracking (POLICY_EVIDENCE_VERSION=2 triggers backfill).
            let Some(above_boundary) = item.get("aboveBoundary").and_then(Value::as_bool) else {
                continue;
            };
            let kind = match item.get("kind").and_then(Value::as_str) {
                Some("arc") => AuthHeaderKind::Arc,
                _ => AuthHeaderKind::Auth,
            };
            if let Some(val) = item
                .get("value")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if auth_headers.len() < MAX_AUTH_HEADERS {
                    auth_headers.push(AuthHeader {
                        kind,
                        value: val.to_owned(),
                        above_boundary,
                    });
                }
            }
        }
    }

    let mut path_hints = fields
        .get("pathHints")
        .map(PathHints::from_json)
        .unwrap_or_default();

    let mut multiple_from = fields.get("multipleFrom") == Some(&Value::Bool(true));
    let mut has_list_id = fields.get("listId") == Some(&Value::Bool(true))
        || fields
            .get("listIdValue")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    let recipients_present =
        fields.contains_key("toRecipients") || fields.contains_key("ccRecipients");
    let mut recipients = Vec::new();
    for field in ["toRecipients", "ccRecipients"] {
        if let Some(arr) = fields.get(field).and_then(Value::as_array) {
            for item in arr {
                if let Some(addr) = item
                    .pointer("/emailAddress/address")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                {
                    if !recipients.contains(&addr) {
                        recipients.push(addr);
                    }
                }
            }
        }
    }

    // Ordered `internetMessageHeaders` arrays preserve wire order and honor the
    // external-Received trust boundary. Unordered `fields["headers"]` maps are
    // intentionally ignored because they cannot enforce header ordering or boundaries.
    if let Some(headers) = fields
        .get("internetMessageHeaders")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
    {
        has_policy_evidence = true;
        let scan = scan_policy_headers(
            headers
                .iter()
                .filter_map(|h| Some((h["name"].as_str()?, h["value"].as_str()?))),
        );
        let room = MAX_AUTH_HEADERS.saturating_sub(auth_headers.len());
        auth_headers.extend(scan.auth_headers.into_iter().take(room));
        spam_flag = spam_flag.or(scan.spam_flag);
        exchange_scl = exchange_scl.or(scan.exchange_scl);
        multiple_from |= scan.multiple_from;
        has_list_id |= scan.has_list_id;
        if path_hints.is_empty() {
            path_hints = scan.hints;
        }
    }

    let mut labels = Vec::new();
    for field in ["gmailLabels", "labels", "flags"] {
        if let Some(arr) = fields.get(field).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    labels.push(s.to_owned());
                }
            }
        }
    }

    let plain_body = fields
        .get("body")
        .and_then(|b| b.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let lookalike = fields.get("lookalikeNote").and_then(|n| {
        let kind = match n.get("kind").and_then(Value::as_str)? {
            "sender" => "sender",
            "link" => "link",
            "name" => "name",
            _ => return None,
        };
        let target = n.get("target").and_then(Value::as_str)?.trim();
        (!target.is_empty()).then(|| crate::lookalike::LookalikeFinding {
            kind,
            target: target.to_owned(),
        })
    });

    PolicyInput {
        account: account.to_owned(),
        sender,
        from_name,
        folder,
        folder_role: folder_role.unwrap_or("").to_owned(),
        folder_role_source: RoleSource::NameInferred,
        provider,
        trusted_auth_host: String::new(),
        own_domain: String::new(),
        own_tenant: None,
        path_hints,
        has_policy_evidence,
        own_sender: false,
        html: html.to_owned(),
        picture_html: String::new(),
        page: PageLinks::Unread,
        is_junk,
        not_junk_override,
        auth_headers,
        spam_flag,
        exchange_scl,
        labels,
        once: false,
        sender_blocked: false,
        picture_blocked: false,
        ask_before_downloading: false,
        ask_before_unknown_senders: false,
        multiple_from,
        recipients_present,
        recipients,
        has_list_id,
        own_addresses: Vec::new(),
        plain_body,
        lookalike,
    }
}

pub fn is_junk_folder_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let normalized = trimmed.replace(" / ", "/");
    // Unify with `junk::junk_name` across top-level and known provider/namespace
    // prefixes, plus Graph's well-known `"junkemail"` alias, including subfolders.
    for prefix in ["", "INBOX.", "INBOX/", "[Gmail]/", "[Google Mail]/"] {
        if let Some(rest) = normalized
            .get(..prefix.len())
            .filter(|h| h.eq_ignore_ascii_case(prefix))
            .map(|_| &normalized[prefix.len()..])
        {
            let head = rest.split(['/', '.']).next().unwrap_or("");
            if head.eq_ignore_ascii_case("junkemail") || crate::junk::junk_name(head, "") {
                return true;
            }
        }
    }
    false
}

pub fn is_junk_folder(folder: &str, role: &str, provider: ReceivingProvider) -> bool {
    if role.eq_ignore_ascii_case(crate::junk::ROLE) || role.eq_ignore_ascii_case("spam") {
        return true;
    }
    let trimmed = folder.trim();
    if provider == ReceivingProvider::Proton && trimmed == "4" {
        return true;
    }
    is_junk_folder_name(trimmed)
}

/// True if a provider label/flag marks a message as junk/spam.
pub fn is_junk_label(label: &str) -> bool {
    matches!(
        label.trim().to_ascii_lowercase().as_str(),
        "\\junk" | "\\spam" | "$junk" | "$spam" | "junk" | "spam"
    )
}

/// Single shared hard-junk classifier used by both the picture worker and the
/// reading-pane InfoBar. Normalizes folder role/name, `isJunk` flags, and
/// provider junk labels (`\Junk`, `\Spam`, `$Junk`, `junk`, `spam`) into one
/// hard block that cannot be bypassed by one-time consent.
pub fn is_hard_junk(
    is_junk_flag: bool,
    folder: &str,
    folder_role: &str,
    provider: ReceivingProvider,
    labels: &[String],
) -> bool {
    is_junk_flag
        || is_junk_folder(folder, folder_role, provider)
        || labels.iter().any(|l| is_junk_label(l))
}

/// Evaluates [`is_hard_junk`] directly on a stored message record JSON value.
/// A local `notJunkOverride` clears non-folder junk marks (e.g. Proton SpamScore
/// or Gmail junk labels on a message already in Inbox), while a message physically
/// inside a Junk folder remains junk.
pub fn record_is_hard_junk(
    record: &Value,
    folder_role: &str,
    provider: ReceivingProvider,
) -> bool {
    let folder = record["folder"].as_str().unwrap_or("");
    if is_junk_folder(folder, folder_role, provider) {
        return true;
    }
    if record["notJunkOverride"] == true {
        return false;
    }
    let is_junk_flag = record["isJunk"] == true || record["junk"] == true;
    let mut labels = Vec::new();
    for field in ["gmailLabels", "labels", "flags"] {
        if let Some(arr) = record.get(field).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    labels.push(s.to_owned());
                }
            }
        }
    }
    is_hard_junk(is_junk_flag, folder, folder_role, provider, &labels)
}

/// Provenance of a folder's assigned role. Only `Server` (e.g. IMAP RFC 6154 `\Sent`/`\Drafts`)
/// and `Provider` (Graph well-known / Proton static system folders) are trusted for own-mail
/// exemptions; `NameInferred` (display-name fallbacks or unverified IMAP configs) fails closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RoleSource {
    #[default]
    NameInferred,
    Server,
    Provider,
}

impl RoleSource {
    pub fn parse(raw: &str, provider: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "server" => Self::Server,
            "provider" => Self::Provider,
            "name" => Self::NameInferred,
            "" => {
                if matches!(provider, "outlook" | "proton-native" | "sample") {
                    Self::Provider
                } else {
                    Self::NameInferred
                }
            }
            _ => Self::NameInferred,
        }
    }

    pub fn is_trusted_for_own_mail(self) -> bool {
        matches!(self, Self::Server | Self::Provider)
    }
}

/// Resolves a folder's `(role, RoleSource)` from an account config JSON object.
pub fn folder_role_and_source_in_config(config: &Value, folder: &str) -> (String, RoleSource) {
    let provider = crate::store::val(config, "/provider");
    let Some(entry) = config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| crate::store::val(f, "/id") == folder)
    else {
        return (String::new(), RoleSource::NameInferred);
    };
    let role = crate::store::val(entry, "/role").to_lowercase();
    let src = if role.is_empty() {
        RoleSource::NameInferred
    } else {
        RoleSource::parse(&crate::store::val(entry, "/roleSource"), &provider)
    };
    (role, src)
}

/// True only for server-assigned special-use or provider well-known own-mail folder roles
/// (`sent`, `sentitems`, `drafts`, `outbox`). Rejects `RoleSource::NameInferred` and never
/// falls back to user-editable display names.
pub fn is_own_mail_role(role: &str, source: RoleSource) -> bool {
    source.is_trusted_for_own_mail()
        && matches!(
            role.trim().to_ascii_lowercase().as_str(),
            "sent" | "sentitems" | "drafts" | "outbox"
        )
}

fn strip_rfc822_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in input.chars() {
        if escaped {
            escaped = false;
            if depth == 0 {
                out.push(ch);
            }
            continue;
        }
        if ch == '\\' && (in_quotes || depth > 0) {
            escaped = true;
            if depth == 0 {
                out.push(ch);
            }
            continue;
        }
        if depth == 0 && ch == '"' {
            in_quotes = !in_quotes;
            out.push(ch);
            continue;
        }
        if !in_quotes {
            if ch == '(' {
                depth += 1;
                out.push(' ');
                continue;
            }
            if ch == ')' && depth > 0 {
                depth -= 1;
                out.push(' ');
                continue;
            }
        }
        if depth == 0 {
            out.push(ch);
        }
    }
    out
}

/// Splits an RFC 8601 header value on `;` outside double-quoted strings
/// (honoring `\"` escapes).
fn split_clauses_quoted(input: &str) -> Vec<&str> {
    split_outside_quotes(input, |ch| ch == ';')
}

fn split_outside_quotes(input: &str, separator: impl Fn(char) -> bool) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && separator(ch) {
            out.push(&input[start..idx]);
            start = idx + 1;
        }
    }
    out.push(&input[start..]);
    out
}

/// Extracts the RFC 8601 `authserv-id` from an `Authentication-Results` or
/// `ARC-Authentication-Results` header (where clause 0 is `i=<n>` and clause 1
/// is `authserv-id`).
fn parse_authserv_id(header: &AuthHeader) -> Option<String> {
    let clean = strip_rfc822_comments(&header.value);
    let mut clauses = split_clauses_quoted(&clean)
        .into_iter()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let first = clauses.next()?;
    let candidate = match header.kind {
        AuthHeaderKind::Auth => {
            if first.contains('=') {
                return None;
            }
            first
        }
        AuthHeaderKind::Arc => {
            let (k, _) = first.split_once('=')?;
            if !k.trim().eq_ignore_ascii_case("i") {
                return None;
            }
            let second = clauses.next()?;
            if second.contains('=') {
                return None;
            }
            second
        }
    };
    let token = candidate
        .split_whitespace()
        .next()?
        .trim_matches('"')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    (!token.is_empty()).then_some(token)
}

/// Splits a raw RFC 8601 header value on `;` outside double-quoted strings AND
/// outside RFC 822 `(...)` comments, preserving comments for DMARC disposition parsing.
fn split_clauses_raw(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && (in_quotes || depth > 0) {
            escaped = true;
            continue;
        }
        if depth == 0 && ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes {
            if ch == '(' {
                depth += 1;
                continue;
            }
            if ch == ')' && depth > 0 {
                depth -= 1;
                continue;
            }
            if ch == ';' && depth == 0 {
                out.push(&input[start..idx]);
                start = idx + 1;
            }
        }
    }
    out.push(&input[start..]);
    out
}

/// Checks whether a raw `dmarc=fail` clause should block pictures:
/// blocks on `dmarc=fail` UNLESS the RFC 822 `(...)` comment explicitly shows a
/// non-enforcing policy (`dis=NONE`, or when no `dis=` is present, `p=NONE` or
/// `policy=none`). Thus rspamd's `dmarc=fail (policy=reject)` blocks while
/// Gmail's `dmarc=fail (p=NONE sp=NONE dis=NONE)` / `(p=REJECT sp=REJECT dis=NONE)` allows.
fn dmarc_fail_is_actionable(raw_rhs: &str) -> bool {
    let mut comments = Vec::new();
    let mut depth = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut start = None;
    for (idx, ch) in raw_rhs.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && (in_quotes || depth > 0) {
            escaped = true;
            continue;
        }
        if depth == 0 && ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes {
            if ch == '(' {
                if depth == 0 {
                    start = Some(idx + 1);
                }
                depth += 1;
            } else if ch == ')' && depth > 0 {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start.take() {
                        comments.push(&raw_rhs[s..idx]);
                    }
                }
            }
        }
    }
    let mut dis_val: Option<String> = None;
    let mut policy_val: Option<String> = None;
    for comment in comments {
        for token in comment.split(|c: char| c.is_whitespace() || c == ';') {
            if let Some((k, v)) = token.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                let val = v
                    .trim()
                    .trim_matches(|c: char| !c.is_ascii_alphanumeric())
                    .to_ascii_lowercase();
                if key == "dis" && dis_val.is_none() {
                    dis_val = Some(val);
                } else if matches!(key.as_str(), "p" | "policy") && policy_val.is_none() {
                    policy_val = Some(val);
                }
            }
        }
    }
    if let Some(dis) = dis_val {
        return dis != "none";
    }
    if let Some(p) = policy_val {
        return p != "none";
    }
    true
}

fn auth_headers_failed(headers: &[&AuthHeader], provider: ReceivingProvider) -> bool {
    let mut dmarc_actionable_fail = false;
    let mut compauth_present = false;
    let mut compauth_fail = false;
    for header in headers {
        for raw_clause in split_clauses_raw(&header.value) {
            let Some((raw_lhs, raw_rhs)) = raw_clause.split_once('=') else {
                continue;
            };
            let lhs = strip_rfc822_comments(raw_lhs);
            // RFC 8601 allows `method/version=result` (e.g. `dmarc/1=fail`).
            let method = lhs
                .trim()
                .split('/')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let rhs_clean = strip_rfc822_comments(raw_rhs);
            let result: String = rhs_clean
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
                .to_ascii_lowercase();
            match method.as_str() {
                "compauth" => {
                    compauth_present = true;
                    if result == "fail" {
                        compauth_fail = true;
                    }
                }
                "dmarc" => {
                    if result == "fail" && dmarc_fail_is_actionable(raw_rhs) {
                        dmarc_actionable_fail = true;
                    }
                }
                _ => {}
            }
        }
    }
    // Microsoft Exchange Online: when `compauth` is present, decide ONLY on `compauth`
    // (`compauth=fail` fails; `compauth=pass` / `compauth=softpass` allow even with `dmarc=fail`).
    if provider == ReceivingProvider::Microsoft && compauth_present {
        return compauth_fail;
    }
    // `compauth` is Microsoft-only; Gmail, Proton, and Generic decide on actionable DMARC only.
    dmarc_actionable_fail
}

/// Normalizes a server hostname for use as a trusted `authserv-id`, or `None`
/// when it is not a DNS name: empty, `localhost`, or an IP literal in any
/// spelling (`127.0.0.1`, `::1`, `[::1]`). A DNS hostname never contains
/// `[`, `]` or `:`, so anything still holding one is rejected too.
pub(crate) fn trusted_host_name(raw: &str) -> Option<String> {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    let inner = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(&host);
    if inner.is_empty()
        || inner == "localhost"
        || inner.split('%').next().unwrap_or_default().parse::<std::net::IpAddr>().is_ok()
        || inner.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || inner.contains('%')
        || inner.contains(['[', ']', ':'])
    {
        return None;
    }
    Some(host)
}

fn authserv_matches_host(id: &str, trusted_host: &str) -> bool {
    let id = id.trim().trim_end_matches('.').to_ascii_lowercase();
    let Some(host) = trusted_host_name(trusted_host) else {
        return false;
    };
    if id.is_empty() {
        return false;
    }
    if id == host {
        return true;
    }
    let Some(id_reg) = psl::domain_str(&id) else {
        return false;
    };
    let Some(host_reg) = psl::domain_str(&host) else {
        return false;
    };
    !id_reg.is_empty() && id_reg == host_reg
}

/// Evaluates the receiving provider's authoritative `Authentication-Results`
/// header(s) in the top trace block.
///
/// - Microsoft: accepts only recognized Microsoft `authserv-id`s, or Exchange Online
///   results that genuinely have no `authserv-id` and sit above the external boundary.
/// - Proton: accepts only `Authentication-Results` above the external boundary with a
///   recognized Proton `authserv-id`, merging clauses across split headers sharing the
///   topmost `authserv-id`.
/// - Gmail: matches Google `authserv-id`s; above the boundary any conflicting trusted
///   failure wins, and below the boundary the first matching Google trace header wins.
/// - Generic IMAP: accepts only `Authentication-Results` whose `authserv-id` matches
///   `trusted_host` (the account's IMAP server host or its registered domain); if no
///   trusted host or no matching header exists, returns `Missing` (allow).
/// - Unverified `ARC-Authentication-Results` headers are treated as missing evidence.
#[cfg(test)]
pub fn evaluate_auth(headers: &[AuthHeader], provider: ReceivingProvider) -> AuthOutcome {
    evaluate_auth_with_host(headers, provider, None)
}

/// Returns the set of receiving-provider-trusted `Authentication-Results`
/// headers strictly above the first external `Received` boundary (`above_boundary == true`)
/// so BIMI never trusts forged or lower-hop auth headers for any provider (including Gmail).
pub(crate) fn trusted_auth_headers<'a>(
    headers: &'a [AuthHeader],
    provider: ReceivingProvider,
    trusted_host: Option<&str>,
) -> Vec<&'a AuthHeader> {
    let trusted_host = trusted_host.map(str::trim).filter(|s| !s.is_empty());
    let matches_provider = |h: &AuthHeader| -> bool {
        if !h.above_boundary {
            return false;
        }
        match provider {
            ReceivingProvider::Generic => trusted_host.is_some_and(|host| {
                parse_authserv_id(h).is_some_and(|id| authserv_matches_host(&id, host))
            }),
            ReceivingProvider::Microsoft => parse_authserv_id(h)
                .is_none_or(|id| ReceivingProvider::Microsoft.matches_authserv_id(&id)),
            ReceivingProvider::Proton => parse_authserv_id(h)
                .is_some_and(|id| ReceivingProvider::Proton.matches_authserv_id(&id)),
            known => parse_authserv_id(h).is_some_and(|id| known.matches_authserv_id(&id)),
        }
    };
    headers
        .iter()
        .filter(|h| h.kind == AuthHeaderKind::Auth && matches_provider(h))
        .collect()
}

pub(crate) fn strip_rfc822_comments_pub(input: &str) -> String {
    strip_rfc822_comments(input)
}

pub(crate) fn split_clauses_raw_pub(input: &str) -> Vec<&str> {
    split_clauses_raw(input)
}

/// The receiving provider's own `Authentication-Results` headers, selected by
/// the `authserv-id` and boundary rules documented on [`evaluate_auth`].
fn provider_auth_headers<'a>(
    headers: &'a [AuthHeader],
    provider: ReceivingProvider,
    trusted_host: Option<&str>,
) -> Vec<&'a AuthHeader> {
    let trusted_host = trusted_host.map(str::trim).filter(|s| !s.is_empty());
    let matches_provider = |h: &AuthHeader| -> bool {
        match provider {
            ReceivingProvider::Generic => {
                h.above_boundary
                    && trusted_host.is_some_and(|host| {
                        parse_authserv_id(h).is_some_and(|id| authserv_matches_host(&id, host))
                    })
            }
            ReceivingProvider::Microsoft => {
                h.above_boundary
                    && parse_authserv_id(h)
                        .is_none_or(|id| ReceivingProvider::Microsoft.matches_authserv_id(&id))
            }
            ReceivingProvider::Proton => {
                h.above_boundary
                    && parse_authserv_id(h)
                        .is_some_and(|id| ReceivingProvider::Proton.matches_authserv_id(&id))
            }
            known => parse_authserv_id(h).is_some_and(|id| known.matches_authserv_id(&id)),
        }
    };
    let trusted: Vec<&AuthHeader> = headers
        .iter()
        .filter(|h| h.kind == AuthHeaderKind::Auth && matches_provider(h))
        .collect();
    if trusted.is_empty() || provider == ReceivingProvider::Proton {
        return trusted;
    }
    // Above the external-Received boundary, every matching header was added by the
    // receiving server's infrastructure. Below the boundary (e.g. Gmail's immediate
    // post-Received trace block), only the first matching header belongs to the
    // receiving server.
    let above: Vec<&AuthHeader> = trusted.iter().copied().filter(|h| h.above_boundary).collect();
    if above.is_empty() {
        vec![trusted[0]]
    } else {
        above
    }
}

pub fn evaluate_auth_with_host(
    headers: &[AuthHeader],
    provider: ReceivingProvider,
    trusted_host: Option<&str>,
) -> AuthOutcome {
    let trusted = provider_auth_headers(headers, provider, trusted_host);
    if trusted.is_empty() {
        return AuthOutcome::Missing;
    }
    let failed = if provider == ReceivingProvider::Proton {
        // Group trusted above-boundary headers by authserv-id so split SPF/DKIM/DMARC
        // headers from one mailin host merge cleanly, then evaluate every group so an
        // actionable fail on any trusted Proton host (e.g. mailin02) wins.
        let mut by_id: std::collections::BTreeMap<Option<String>, Vec<&AuthHeader>> =
            Default::default();
        for h in trusted {
            by_id.entry(parse_authserv_id(h)).or_default().push(h);
        }
        by_id
            .values()
            .any(|group| auth_headers_failed(group, provider))
    } else {
        // If several trusted results conflict, any failure wins rather than being
        // suppressed by an earlier pass.
        trusted.iter().any(|h| auth_headers_failed(&[*h], provider))
    };
    if failed {
        AuthOutcome::Fail
    } else {
        AuthOutcome::Pass
    }
}

/// Who a message can be attributed to, judged only from the receiving
/// provider's own `Authentication-Results`.
///
/// SPF, SPF-aligned DMARC and ARC describe the path a message took. Shared
/// sending infrastructure can satisfy all three for a domain that never wrote
/// the message, so only a passing DKIM signature aligned with the From domain
/// counts as evidence of authorship.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Authorship {
    /// A passing DKIM signature whose domain aligns with the From domain
    /// (relaxed alignment on [`org_identity`]), with no DMARC failure
    /// reported beside it. Carries that domain.
    Signed(String),
    /// A signed message (aligned DKIM + no DMARC failure) where none of the
    /// account's addresses appears in To or Cc and no `List-Id` header is
    /// present (possible DKIM replay, SEC-11). Verified mark is hidden, mail
    /// and pictures remain unchanged.
    NotAddressedToYou { domain: String },
    /// The delivery path passed (`spf=pass`, `dmarc=pass` or another domain's
    /// signature) without an aligned signature. `relay` names another domain
    /// that SPF or DKIM verified, and is empty when there is none.
    PathOnly { relay: String },
    /// A path-only message whose Microsoft 365 headers show a sending
    /// organization unrelated to the From domain; `org` is empty when they
    /// do not name it. `relayed` is set when the headers also show an
    /// on-premises relay (`HybridOnPrem` with `SFP:1501` or a mismatched
    /// HELO address): only then is the message warned about and its pictures
    /// blocked. Without that it gets a neutral note.
    ForeignTenant { org: String, relayed: bool },
    /// The receiving provider reported an authentication failure.
    Failed,
    /// No trusted result, or none that says anything about this sender.
    #[default]
    Unknown,
}

impl Authorship {
    /// The From domain's registrable domain, when the message is signed by it.
    ///
    /// This is the only verdict that may grant positive trust: a "verified"
    /// mark, a brand logo, a sender or domain allowance, or an exception to a
    /// warning. Every other verdict must be treated as unverified.
    pub fn signed_domain(&self) -> Option<&str> {
        match self {
            Self::Signed(domain) => Some(domain),
            _ => None,
        }
    }

    /// The From domain's registrable domain when the message carried an aligned
    /// passing DKIM signature without a DMARC failure — including forwarded /
    /// replayed messages (`NotAddressedToYou`) where the verified badge is
    /// hidden (SEC-11) while legitimate brand link-tracking exceptions remain
    /// intact so pictures stay unchanged.
    pub(crate) fn dkim_aligned_domain(&self) -> Option<&str> {
        match self {
            Self::Signed(domain) | Self::NotAddressedToYou { domain } => Some(domain),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn is_verified(&self) -> bool {
        self.signed_domain().is_some()
    }
}

/// One `method=result key=value ...` clause of an `Authentication-Results` value.
struct AuthClause {
    method: String,
    result: String,
    props: Vec<(String, String)>,
}

impl AuthClause {
    /// Identity ([`org_identity`]) named by the first present property in `keys`.
    fn domain(&self, keys: &[&str]) -> Option<String> {
        let (_, value) = self
            .props
            .iter()
            .find(|(key, _)| keys.contains(&key.as_str()))?;
        let value = value.trim_matches(|c| matches!(c, '"' | '<' | '>'));
        let host = value.rsplit_once('@').map_or(value, |(_, host)| host);
        idna_normalize_host(host)
            .filter(|h| valid_domain_labels(h))
            .map(|h| org_identity(&h))
    }
}

fn auth_clauses(value: &str) -> Vec<AuthClause> {
    split_clauses_raw(value)
        .into_iter()
        .filter_map(|raw| {
            let clean = strip_rfc822_comments(raw);
            let (lhs, rhs) = clean.split_once('=')?;
            // RFC 8601 allows `method/version=result` (e.g. `dmarc/1=pass`).
            let method = lhs.trim().split('/').next()?.trim().to_ascii_lowercase();
            if method.is_empty() || method.contains(char::is_whitespace) {
                return None;
            }
            // A quoted reason may contain spaces and text resembling header.d.
            let mut words = split_outside_quotes(rhs, |ch| ch.is_ascii_whitespace())
                .into_iter()
                .filter(|word| !word.is_empty());
            let result = words
                .next()?
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
                .to_ascii_lowercase();
            let props = words
                .filter_map(|word| {
                    let (key, value) = word.split_once('=')?;
                    Some((key.to_ascii_lowercase(), value.to_owned()))
                })
                .collect();
            Some(AuthClause { method, result, props })
        })
        .collect()
}

/// Show the receiver's checks, keeping the signed domain exclusively from
/// the same authorship verdict used by the reading pane.
pub(crate) fn authentication_results(input: &PolicyInput) -> Value {
    let verdict = authorship(input);
    let mut results = serde_json::json!({});
    if let Some(domain) = verdict.signed_domain() {
        // A signed verdict means the aligned DKIM clause passed. An unrelated
        // signature's failure must not replace that result in the details.
        results["signedDomain"] = Value::from(domain);
        results["dkim"] = Value::from("pass");
    }
    let host = Some(input.trusted_auth_host.as_str());
    let rank = |s: &str| match s {
        "fail" => 5,
        "pass" => 4,
        "none" => 1,
        "" => 0,
        _ => 2,
    };
    for header in provider_auth_headers(&input.auth_headers, input.provider, host) {
        for clause in auth_clauses(&header.value) {
            let method = clause.method.as_str();
            match method {
                "dkim" if verdict.signed_domain().is_some() => continue,
                "spf" | "dkim" | "dmarc" => {}
                "compauth" if input.provider == ReceivingProvider::Microsoft => {}
                _ => continue,
            }
            // This label only explains an unrelated signature. It cannot grant trust.
            if method == "dkim" && clause.result == "pass"
                && clause.domain(&["header.d", "header.i"]).zip(address_domain(&input.sender))
                    .is_some_and(|(signer, sender)| signer != sender)
            {
                results["otherSigner"] = Value::Bool(true);
            }
            if rank(&clause.result) > rank(results[method].as_str().unwrap_or("")) {
                results[method] = Value::String(clause.result);
            }
        }
    }
    results
}

/// Free and shared mailbox provider domains, vendored as data. The file's
/// header names its source and licence.
static SHARED_MAILBOX_DOMAINS: std::sync::LazyLock<Vec<&'static str>> =
    std::sync::LazyLock::new(|| {
        include_str!("../assets/free-email-domains.txt")
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect()
    });

/// Shared providers the vendored list lacks: mailing-list hosts, whose domain
/// signs for every list they carry, and a few mailbox providers.
const SHARED_MAILBOX_EXTRA: [&str; 15] = [
    "groups.io", "hey.com", "googlegroups.com", "yahoogroups.com", "freelists.org",
    "simplelogin.com", "duck.com", "mozmail.com", "passport.com", "pm.me", "proton.me",
    "tuta.com", "tuta.io", "skiff.com", "mailbox.org",
];

/// Mailbox providers whose domain is shared by every one of their users, so a
/// signature from it says nothing about a link that names the domain. Takes a
/// registrable domain; the families cover the providers' country domains.
pub(crate) fn is_shared_mailbox_domain(domain: &str) -> bool {
    const FAMILIES: [&str; 9] = [
        "outlook", "hotmail", "live", "yahoo", "gmx", "yandex", "fastmail", "zoho", "sina",
    ];
    SHARED_MAILBOX_EXTRA.contains(&domain)
        || SHARED_MAILBOX_DOMAINS.binary_search(&domain).is_ok()
        || domain
            .split_once('.')
            .is_some_and(|(label, _)| FAMILIES.contains(&label))
}

/// Suffixes under which Microsoft hands every organization its own name. The
/// public suffix list does not carry them, so without this every tenant
/// would share one registrable domain. Tenant names are first come, first
/// served: a name resembling a brand says nothing about who holds it.
const TENANT_SUFFIXES: [&str; 3] = [
    ".mail.onmicrosoft.com",
    ".onmicrosoft.com",
    ".microsoftonline.com",
];

/// The identity a normalized host is compared by when asking who signed or
/// sent a message: the whole host under a [`TENANT_SUFFIXES`] entry, and the
/// registrable domain everywhere else.
pub(crate) fn org_identity(host: &str) -> String {
    if TENANT_SUFFIXES.iter().any(|suffix| host.ends_with(suffix)) {
        host.to_owned()
    } else {
        registrable_domain(host)
    }
}

/// Identity ([`org_identity`]) of an address's host part.
pub(crate) fn address_domain(address: &str) -> Option<String> {
    let (_, host) = address.rsplit_once('@')?;
    idna_normalize_host(host)
        .map(|h| org_identity(&h))
        .filter(|d| !d.is_empty())
}

/// The unrelated organization that sent a path-only message, if its headers
/// show one, and whether relay markers accompany it. The organization's name
/// is empty when the headers show one without naming it.
///
/// Every input is a header a sender may have written, and each can only add
/// suspicion.
fn foreign_tenant(input: &PolicyInput, from_domain: &str) -> Option<(String, bool)> {
    let hints = &input.path_hints;
    let tenant = input.own_tenant.as_ref();
    let microsoft = input.provider == ReceivingProvider::Microsoft;
    if microsoft {
        // A Microsoft mailbox carries its own organization's stamps in the
        // same headers. Until that organization is known they cannot be told
        // from a sender's, and its own mail is not judged here.
        if tenant?.owns(from_domain) {
            return None;
        }
    }
    let ours = |identity: &str| {
        identity == input.own_domain || tenant.is_some_and(|t| t.owns(identity))
    };
    // The stamp nearest the foot of the headers is the likeliest genuine one.
    let org = hints.orgs.iter().rev().find(|org| {
        let identity = org_identity(org);
        identity != from_domain && !ours(&identity)
    });
    let foreign_id = tenant.filter(|_| microsoft).is_some_and(|t| {
        hints.more_tenants || hints.tenants.iter().any(|id| !t.ids.contains(id))
    });
    // The receiving organization's own stamps: it took the message as its
    // own internal mail, although the From domain is not one of its domains.
    // A hybrid organization that receives outside mail through its own
    // servers stamps every such message this way, so it earns the note only.
    let taken_as_internal = microsoft && (hints.hybrid || hints.internal);
    if org.is_none() && !hints.more_orgs && !foreign_id && !taken_as_internal {
        return None;
    }
    // A relay is an on-premises submission together with a sign that it did
    // not come from the organization's own servers. Either alone is ordinary:
    // security gateways hand mail back as `HybridOnPrem`, and bounces and
    // outbound spam carry `SFP:1501`.
    let relayed = hints.hybrid && (hints.sfp_1501 || hints.helo_mismatch);
    Some((org.cloned().unwrap_or_default(), relayed))
}

fn canonical_address_exact(raw: &str) -> Option<(String, String)> {
    let cleaned = raw.trim().trim_matches(['<', '>']).trim().to_lowercase();
    if cleaned.is_empty() {
        return None;
    }
    let (local, dom) = cleaned.rsplit_once('@')?;
    let dom = dom.trim_end_matches('.');
    if local.is_empty() || dom.is_empty() {
        return None;
    }
    let ascii_dom = idna::domain_to_ascii(dom)
        .ok()
        .map(|d| d.trim_end_matches('.').to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| dom.to_owned());
    Some((local.to_owned(), ascii_dom))
}

/// Extracts all normalized email addresses belonging to an account from its
/// config JSON (primary email, `@`-containing username, and configured or
/// provider-synced aliases/addresses), deduplicating by canonical ASCII-domain
/// address so Unicode IDN and Punycode forms are treated equivalently.
pub(crate) fn own_addresses_from_config(config: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    let mut push = |raw: &str| {
        let norm = crate::junk::normalize_address(raw).unwrap_or_else(|| {
            let e = crate::avatar::normalize_email(raw);
            if e.contains('@') { e } else { String::new() }
        });
        if norm.is_empty() {
            return;
        }
        if let Some(canon) = canonical_address_exact(&norm) {
            if seen.insert(canon) {
                out.push(norm);
            }
        } else if !out.contains(&norm) {
            out.push(norm);
        }
    };
    if let Some(email) = config["email"].as_str() {
        push(email);
    }
    if let Some(username) = config["username"].as_str() {
        if username.contains('@') {
            push(username);
        }
    }
    for field in ["aliases", "providerAliases", "addresses", "Addresses"] {
        for item in config[field].as_array().into_iter().flatten() {
            if let Some(s) = item.as_str() {
                push(s);
            } else if item.is_object() {
                for key_name in ["address", "email", "Email"] {
                    if let Some(s) = item.get(key_name).and_then(Value::as_str) {
                        push(s);
                    }
                }
            }
        }
    }
    out
}

/// True when `sender` is a clean, photo-eligible address matching one of the
/// account's own addresses (with IDN/punycode domain equivalence).
pub(crate) fn is_own_sender(sender: &str, own_addresses: &[String]) -> bool {
    if !crate::avatar::address_photo_eligible(sender) {
        return false;
    }
    let Some(sender_canon) = canonical_address_exact(sender) else {
        return false;
    };
    own_addresses
        .iter()
        .any(|own| canonical_address_exact(own).as_ref() == Some(&sender_canon))
}

fn address_matches_own(recipient: &str, own_addresses: &[String]) -> bool {
    let rec = recipient.trim().to_lowercase();
    if rec.is_empty() {
        return false;
    }
    let rec_canon = canonical_address_exact(&rec);
    own_addresses.iter().any(|own| {
        let own_norm = own.trim().to_lowercase();
        if own_norm.is_empty() {
            return false;
        }
        if rec == own_norm {
            return true;
        }
        if let (Some((rl, rd)), Some((ol, od))) =
            (rec_canon.as_ref(), canonical_address_exact(&own_norm))
        {
            let bare_rec = rl.split_once('+').map(|(l, _)| l).unwrap_or(rl);
            let bare_own = ol.split_once('+').map(|(l, _)| l).unwrap_or(ol.as_str());
            bare_rec == bare_own && *rd == od
        } else {
            false
        }
    })
}

/// Computes the [`Authorship`] verdict for a message.
pub fn authorship(input: &PolicyInput) -> Authorship {
    if input.multiple_from {
        return Authorship::Unknown;
    }
    let trusted_host =
        (!input.trusted_auth_host.is_empty()).then_some(input.trusted_auth_host.as_str());
    match evaluate_auth_with_host(&input.auth_headers, input.provider, trusted_host) {
        AuthOutcome::Fail => return Authorship::Failed,
        AuthOutcome::Missing => return Authorship::Unknown,
        AuthOutcome::Pass => {}
    }
    let Some(from_domain) = address_domain(&input.sender) else {
        return Authorship::Unknown;
    };
    let mut signed = false;
    // The receiving server reported a DMARC failure, enforced or not.
    let mut dmarc_failed = false;
    // The path passed for the From domain itself (SPF-aligned DMARC).
    let mut aligned_path = false;
    let mut other_path = false;
    // A domain SPF or DKIM verified that is not the From domain.
    let mut passing_domain = None;
    for header in provider_auth_headers(&input.auth_headers, input.provider, trusted_host) {
        for clause in auth_clauses(&header.value) {
            if clause.method == "dmarc" {
                // The receiving server judged a From domain other than the
                // one shown, so its verdict is about a different sender.
                if clause
                    .domain(&["header.from"])
                    .is_some_and(|domain| domain != from_domain)
                {
                    return Authorship::Failed;
                }
                match clause.result.as_str() {
                    "pass" => aligned_path = true,
                    "fail" => dmarc_failed = true,
                    _ => {}
                }
                continue;
            }
            if clause.result != "pass" {
                continue;
            }
            match clause.method.as_str() {
                "dkim" => match clause.domain(&["header.d", "header.i"]) {
                    Some(domain) if domain == from_domain => signed = true,
                    Some(domain) => {
                        other_path = true;
                        passing_domain.get_or_insert(domain);
                    }
                    // A pass that names no domain cannot be aligned with anything.
                    None => {}
                },
                "spf" => match clause.domain(&["smtp.mailfrom"]) {
                    Some(domain) if domain == from_domain => aligned_path = true,
                    Some(domain) => {
                        other_path = true;
                        passing_domain.get_or_insert(domain);
                    }
                    None => other_path = true,
                },
                "compauth" => other_path = true,
                _ => {}
            }
        }
    }
    if signed && !dmarc_failed {
        if !input.own_sender
            && !input.has_list_id
            && input.recipients_present
            && !input.own_addresses.is_empty()
            && !input
                .recipients
                .iter()
                .any(|r| address_matches_own(r, &input.own_addresses))
        {
            return Authorship::NotAddressedToYou {
                domain: from_domain,
            };
        }
        return Authorship::Signed(from_domain);
    }
    // A signature the receiving server's DMARC check did not accept (strict
    // alignment, say) is no more than a path that passed.
    other_path |= signed;
    if aligned_path {
        if let Some((org, relayed)) = foreign_tenant(input, &from_domain) {
            return Authorship::ForeignTenant { org, relayed };
        }
    } else if !other_path {
        return Authorship::Unknown;
    }
    // Only a domain SPF or DKIM verified is named. The host name a server
    // resolved for the connecting address is whatever that address's owner
    // published, so it is never shown.
    Authorship::PathOnly {
        relay: passing_domain.unwrap_or_default(),
    }
}

fn is_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

fn strip_format_chars(s: &str) -> String {
    s.chars().filter(|&c| !is_format_char(c)).collect()
}

fn strip_host_port(host_part: &str) -> &str {
    if host_part.starts_with('[') {
        if let Some(end) = host_part.find(']') {
            let tail = &host_part[end + 1..];
            if tail.is_empty()
                || tail
                    .strip_prefix(':')
                    .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            {
                return &host_part[..=end];
            }
        }
        return host_part;
    }
    if let Some((host, port)) = host_part.rsplit_once(':') {
        if !host.contains(':')
            && !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
        {
            return host;
        }
    }
    host_part.trim_end_matches(':')
}

fn idna_normalize_host(host: &str) -> Option<String> {
    let cleaned = strip_format_chars(host);
    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    match url::Host::parse(trimmed).ok()? {
        url::Host::Domain(d) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            // URL parsing accepts punctuation such as `!`, `'`, `,` and `=` in a
            // host. No real name carries it, and it would read as part of the
            // sentence that shows the host.
            let plain = d
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
            (!d.is_empty() && plain).then_some(d)
        }
        url::Host::Ipv4(ip) => Some(ip.to_string()),
        url::Host::Ipv6(ip) => Some(format!("[{ip}]")),
    }
}

fn valid_domain_labels(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    let tld = labels.last().unwrap();
    let alpha_tld =
        tld.len() >= 2 && tld.len() <= 24 && tld.bytes().all(|b| b.is_ascii_alphabetic());
    let punycode_tld = tld.starts_with("xn--") && tld.len() >= 6 && tld.len() <= 63;
    alpha_tld || punycode_tld
}

/// True if the From display name embeds an email address that differs from the
/// actual From address.
fn display_name_embeds_other_address(display_name: &str, sender_address: &str) -> bool {
    let clean_name = strip_format_chars(display_name);
    let clean_actual = strip_format_chars(sender_address);
    let actual = clean_actual.trim().to_lowercase();
    if clean_name.trim().is_empty() {
        return false;
    }
    let norm_actual = actual
        .split_once('@')
        .and_then(|(al, ad)| Some(format!("{al}@{}", idna_normalize_host(ad)?)))
        .unwrap_or(actual);
    for token in clean_name.split(|c: char| {
        c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '"' | '\'')
    }) {
        let token = token.trim_matches(|c: char| matches!(c, '.' | '!' | '?'));
        let Some((local, domain)) = token.split_once('@') else {
            continue;
        };
        if local.is_empty() || domain.contains('@') {
            continue;
        }
        let local_ok = local.chars().all(|c| {
            !c.is_control()
                && !c.is_whitespace()
                && (c.is_alphanumeric() || ".!#$%&'*+-/=?^_`{|}~".contains(c))
        });
        let Some(norm_domain) = idna_normalize_host(domain) else {
            continue;
        };
        if local_ok && valid_domain_labels(&norm_domain) {
            let norm_token = format!("{}@{norm_domain}", local.to_lowercase());
            if norm_token != norm_actual {
                return true;
            }
        }
    }
    false
}

/// True if the From display name embeds an email address that differs from the
/// actual From address or uses a well-known brand name on an unrelated domain
/// (SEC-22).
pub fn display_name_impersonates(display_name: &str, sender_address: &str) -> bool {
    display_name_embeds_other_address(display_name, sender_address)
        || crate::lookalike::brand_impersonated(display_name, sender_address, None).is_some()
}

/// Computes the registrable domain (eTLD+1) after UTS #46 IDNA normalization,
/// using Mozilla's Public Suffix List including private suffixes (e.g. `github.io`).
/// IP literals (IPv4 and IPv6) are returned verbatim without PSL lookup.
fn registrable_domain(host: &str) -> String {
    let cleaned = strip_format_chars(host);
    let trimmed = cleaned.trim().trim_end_matches('.');
    match url::Host::parse(trimmed) {
        Ok(url::Host::Ipv4(ip)) => ip.to_string(),
        Ok(url::Host::Ipv6(ip)) => format!("[{ip}]"),
        Ok(url::Host::Domain(d)) => {
            let ascii = d.trim_end_matches('.').to_ascii_lowercase();
            psl::domain_str(&ascii)
                .map(str::to_owned)
                .unwrap_or(ascii)
        }
        Err(_) => trimmed.to_ascii_lowercase(),
    }
}

fn is_file_extension(tld: &str) -> bool {
    matches!(
        tld,
        "pdf" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico"
            | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "csv" | "rtf"
            | "zip" | "rar" | "tar" | "gz" | "7z" | "mp3" | "mp4" | "mov" | "avi" | "wav"
            | "html" | "htm" | "css" | "js" | "ts" | "json" | "xml" | "md" | "yml" | "yaml"
            | "exe" | "msi" | "dmg" | "apk" | "ics" | "eml" | "rs" | "py" | "java" | "cpp"
    )
}

/// Digits that run from right to left among letters that do not: the
/// Arabic-Indic digits and the signs that go with them (bidi class AN).
/// Like a letter of a right to left script, one of them between two
/// names lets the second be drawn before the first.
fn is_arabic_number(c: char) -> bool {
    matches!(
        c as u32,
        0x0600..=0x0605
            | 0x0660..=0x0669
            | 0x066B..=0x066C
            | 0x06DD
            | 0x0890..=0x0891
            | 0x08E2
            | 0x10D30..=0x10D39
            | 0x10E60..=0x10E7E
    )
}

/// The hosts a reader would take the words of a link to name. Text that
/// runs from right to left is drawn in another order than it is written:
/// a host written after such text can be drawn before it, with what was
/// written first looking like its path. So the words are read twice: as
/// written, and with every letter or digit that runs from right to left
/// (bidi classes R, AL and AN) as a break.
fn extract_hosts_from_link_text(text: &str) -> Vec<String> {
    let reorders = |c: char| crate::bidi::is_strong_rtl(c) || is_arabic_number(c);
    let mut hosts = hosts_written(text);
    if text.chars().any(reorders) {
        let parted: String = text.chars().map(|c| if reorders(c) { ' ' } else { c }).collect();
        for host in hosts_written(&parted) {
            if !hosts.contains(&host) {
                hosts.push(host);
            }
        }
    }
    hosts
}

/// Words that sites put in front of their own name. Before a country's
/// ending they make no name of a site (`shop.us`, `en.us`, `go.to`).
const FRONT_WORDS: &[&str] = &[
    "www", "shop", "store", "en", "us", "eu", "uk", "ar", "m", "go", "my", "mail", "email", "news", "help", "support", "app", "apps", "web", "api", "cdn", "img",
    "static", "blog", "docs", "dev", "secure", "login", "account", "accounts", "portal", "cloud", "console", "view", "click", "link", "links", "track", "info",
];

/// Sites that are known by one of those words on a country's ending.
const FRONT_BRANDS: &[&str] = &["mail.ru", "web.de", "mail.de", "email.it", "m.me", "go.jp"];

/// An ending a reader takes for the end of a site's name: the old general
/// ones, and those of countries with what stands under them (`co.uk`,
/// `com.sa`, `paypal.de`, `du.ae`). The newer endings (`aws`, `cloud`,
/// `dev`, `support`, `store`, `email`) are also words that sites put in
/// front of their own name, and a front that ends in one is no name to a
/// reader. Before a bare country ending, one of those words alone
/// (`shop.us`) is as likely a part of a longer name, and is left out.
fn site_ending(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    let last = parts.last().copied().unwrap_or("");
    if matches!(last, "com" | "net" | "org" | "edu" | "gov" | "mil" | "int" | "info" | "biz") {
        return parts.len() >= 2;
    }
    last.len() == 2 && last.bytes().all(|b| b.is_ascii_alphabetic()) && (parts.len() >= 3 || (parts.len() == 2 && (!FRONT_WORDS.contains(&parts[0]) || FRONT_BRANDS.contains(&name))))
}

/// What is left of each name in these words when its end is covered: the
/// front of the name, cut at or before the place where the domain it
/// really belongs to begins. `www.bank-example.com.x.io` belongs to
/// `x.io`, and with that covered reads `www.bank-example.com`. The first
/// part of that domain is also cut at each hyphen, for a cover that ends
/// inside it: `www.bank-example.com-x.io` reads `www.bank-example.com`.
/// A front counts only if it ends as a reader expects a site to end
/// ([`site_ending`]): `console.aws.amazon.com` and `shop.store-locator.com`
/// have none. The name is taken out of the word first, so an address is
/// cut as its host and not as written, and every front has to be a name
/// by the same rules as any other word.
fn fronts_of_names(words: &str) -> String {
    let mut fronts = String::new();
    for host in hosts_written(words) {
        let parts: Vec<&str> = host.split('.').collect();
        let own = registrable_domain(&host).split('.').count();
        if parts.len() > 16 || own > parts.len() {
            continue;
        }
        let before = parts.len() - own;
        // Each front of this name, and whether it was cut at a hyphen.
        let mut cuts: Vec<(String, bool)> = (2..=before).map(|cut| (parts[..cut].join("."), false)).collect();
        if before >= 1 {
            let first = parts[before];
            cuts.extend(first.match_indices('-').filter(|(at, _)| *at > 0).map(|(at, _)| (format!("{}.{}", parts[..before].join("."), &first[..at]), true)));
        }
        let mut found: Vec<String> = Vec::new();
        for (front, cut_at_hyphen) in cuts {
            if !site_ending(&front) {
                continue;
            }
            // Honest sites have names like `info-center`: a cut at a hyphen
            // counts only where it leaves one of the endings most taken for a site's.
            if cut_at_hyphen && ["info", "biz", "int", "mil"].iter().any(|end| front.ends_with(&format!(".{end}"))) {
                continue;
            }
            // A leading `www.` makes a name of anything: without it the
            // front is a name only if it ends as names do.
            let front = front.strip_prefix("www.").unwrap_or(&front);
            if !hosts_written(front).is_empty() && !found.iter().any(|known| known == front) {
                found.push(front.to_owned());
            }
        }
        // `bank-example.co` beside `bank-example.co.uk` is the same name read
        // short of its country: only the whole of it is a name.
        let whole = |short: &String| found.iter().any(|long| long.strip_prefix(short.as_str()).is_some_and(|rest| rest.len() == 3 && rest.starts_with('.')));
        for front in found.iter().filter(|front| !whole(front)) {
            if fronts.len() + front.len() < 2 * LINK_TEXT_LIMIT {
                fronts.push_str(front);
                fronts.push(' ');
            }
        }
    }
    fronts
}

fn hosts_written(text: &str) -> Vec<String> {
    let cleaned = strip_format_chars(text);
    let mut hosts = Vec::new();
    for raw in cleaned.split_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '{' | '}' | '<' | '>' | ',' | ';' | '"' | '\'' | '!' | '?')
        });
        // Preserve bracketed IPv6 literals `[2001:db8::1]` while trimming unmatched outer brackets.
        let tok = if tok.starts_with('[') && tok.contains(':') && tok.contains(']') {
            tok
        } else {
            tok.trim_matches(|c: char| matches!(c, '[' | ']'))
        };
        let tok = tok.trim_end_matches('.');
        if tok.is_empty() {
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            if let Ok(u) = url::Url::parse(tok) {
                if let Some(h) = u.host_str().and_then(idna_normalize_host) {
                    hosts.push(h);
                }
            }
            continue;
        }
        if lower.starts_with("www.") {
            if let Ok(u) = url::Url::parse(&format!("https://{tok}")) {
                if let Some(h) = u.host_str().and_then(idna_normalize_host) {
                    hosts.push(h);
                }
            }
            continue;
        }
        if tok.contains('@') || tok.contains("://") {
            continue;
        }
        let has_path = tok.contains('/');
        let raw_host_part = tok.split(['/', '?', '#']).next().unwrap_or("");
        let host_part = strip_host_port(raw_host_part);
        if host_part.is_empty() {
            continue;
        }
        if let Ok(ip) = host_part.parse::<std::net::Ipv4Addr>() {
            hosts.push(ip.to_string());
            continue;
        }
        if let Some(inner) = host_part.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if let Ok(ip) = inner.parse::<std::net::Ipv6Addr>() {
                hosts.push(format!("[{ip}]"));
                continue;
            }
        }
        // Only domain hosts pass through `url::Host::parse`; bare integers/decimals
        // like order numbers (`12345`), dates (`2026.12`), or prices (`19.99`) must
        // never be treated as WHATWG shorthand IPv4 literals.
        if let Ok(url::Host::Domain(d)) = url::Host::parse(host_part) {
            let ascii_host = d.trim_end_matches('.').to_ascii_lowercase();
            if !ascii_host.contains('.') || !valid_domain_labels(&ascii_host) {
                continue;
            }
            let tld = ascii_host.rsplit('.').next().unwrap_or("");
            if is_file_extension(tld) {
                continue;
            }
            let known_psl = psl::suffix(ascii_host.as_bytes()).is_some_and(|s| s.is_known());
            let reserved_test_tld =
                matches!(tld, "test" | "example" | "invalid" | "localhost");
            if has_path || known_psl || reserved_test_tld {
                hosts.push(ascii_host);
            }
        }
    }
    hosts
}

#[cfg(test)]
fn push_bounded(buf: &mut String, chunk: &str, limit: usize) {
    if buf.len() >= limit {
        return;
    }
    let remaining = limit - buf.len();
    if chunk.len() <= remaining {
        buf.push_str(chunk);
    } else {
        let mut cut = remaining;
        while cut > 0 && !chunk.is_char_boundary(cut) {
            cut -= 1;
        }
        buf.push_str(&chunk[..cut]);
    }
}

/// Unwraps tightly-scoped, validated provider Safe Links / redirect wrappers to
/// their embedded destination host so legitimate links wrapped by Microsoft Safe
/// Links (`*.safelinks.protection.outlook.com/?url=...`) or Google (`google.com/url?q=...`)
/// do not falsely trigger `LinkDomainMismatch`.
///
/// Requires canonical wrapper paths, exact case-sensitive parameter names, and
/// rejects duplicate or conflicting destination parameters (e.g. `URL=` + `url=`,
/// or `q=` + `url=`), falling back to the wrapper host so mismatches are flagged.
fn unwrap_known_safe_link(u: &url::Url) -> Option<String> {
    if u.scheme() != "https" {
        return None;
    }
    let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let canonical_params: &[&str] =
        if host_in_domain(&host, "safelinks.protection.outlook.com")
            && matches!(u.path(), "/" | "")
        {
            &["url"]
        } else if (host == "google.com" || host == "www.google.com") && u.path() == "/url" {
            &["q", "url"]
        } else {
            return None;
        };
    let mut matched: Option<(String, String)> = None;
    for (k, v) in u.query_pairs() {
        if canonical_params.iter().any(|p| k.eq_ignore_ascii_case(p)) {
            if matched.is_some() {
                // Duplicate or conflicting destination parameter (e.g. `URL=` + `url=`,
                // `url=` + `url=`, or `q=` + `url=`): reject unwrapping.
                return None;
            }
            matched = Some((k.into_owned(), v.into_owned()));
        }
    }
    let (key, raw_dest) = matched?;
    // Exact case-sensitive match against the canonical parameter name.
    if !canonical_params.contains(&key.as_str()) {
        return None;
    }
    let dest = strip_format_chars(&raw_dest);
    let inner = url::Url::parse(dest.trim()).ok()?;
    if !matches!(inner.scheme(), "http" | "https") {
        return None;
    }
    inner.host_str().and_then(idna_normalize_host)
}

fn effective_href_host(href: &str) -> Option<String> {
    let u = url::Url::parse(&strip_format_chars(href)).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    if let Some(unwrapped) = unwrap_known_safe_link(&u) {
        return Some(unwrapped);
    }
    let host = u.host_str()?;
    // A target is still compared when its host is not a plain name: its
    // punctuation is escaped so the link is flagged and shown safely.
    idna_normalize_host(host).or_else(|| {
        use std::fmt::Write;
        let mut escaped = String::new();
        for b in host.to_ascii_lowercase().bytes().take(253) {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_') {
                escaped.push(b as char);
            } else {
                let _ = write!(escaped, "%{b:02X}");
            }
        }
        (!escaped.is_empty()).then_some(escaped)
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkMismatch {
    shown: String,
    target: String,
}

/// What a suspicious-message warning names so it can say exactly why.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WarningDetail {
    Link(LinkMismatch),
    /// The message is too long for all its links to be read.
    Unchecked,
    /// An unrelated organization relayed the message; `org` is empty when the
    /// headers do not name it.
    Tenant { org: String, domain: String },
    /// The display name uses a well-known brand name that does not match the
    /// sender's domain (SEC-22).
    Brand(String),
    /// A sender domain, contact display name, or link uses look-alike letters (SEC-05).
    Lookalike { kind: &'static str, target: String },
}

/// The picture decision for one message with everything the banner shows.
pub(crate) struct Judgement {
    pub decision: Decision,
    pub detail: Option<WarningDetail>,
    pub authorship: Authorship,
    pub tracking_picture: bool,
}

fn link_text_mismatch(
    target: String,
    link_text: &str,
    sender_domain: Option<&str>,
) -> Option<LinkMismatch> {
    let target_domain = registrable_domain(&target);
    // A sender's own name over a bare address is never its own tracker.
    let sender_domain =
        sender_domain.filter(|_| matches!(url::Host::parse(&target), Ok(url::Host::Domain(_))));
    for shown in extract_hosts_from_link_text(link_text) {
        let domain = registrable_domain(&shown);
        if domain != target_domain && Some(domain.as_str()) != sender_domain {
            return Some(LinkMismatch { shown, target });
        }
    }
    None
}

/// Returns true if a message's JSON `flags` array contains a junk flag
/// (ignoring read/unread `\Seen` or starred `\Flagged` transitions).
pub(crate) fn is_junk_flag_list(flags: Option<&Value>) -> bool {
    flags
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(is_junk_label))
}

/// Laying a page out failed, so nobody knows what its links show.
struct LayoutPanicked;

/// The links of a page, or an error where laying it out failed. The fonts of
/// the system and a stranger's HTML meet there, inside a sync as well: what
/// goes wrong costs this one check, never the sync.
fn safe_mail_anchors(html: &str) -> std::result::Result<Option<Vec<mail::Anchor>>, LayoutPanicked> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mail::anchors(html))).map_err(|_| {
        mail::reset_trial_shaper();
        // Taken, so that a later failure of the same job is not told as this one.
        let site = crate::diagnostics::take_thread_panic();
        tracing::warn!(
            event = "mail.layout_panic",
            panic_site = %site.file,
            line = site.line,
            col = site.col,
            kind = site.kind,
            "Mail HTML layout panicked; falling back to conservative link check"
        );
        LayoutPanicked
    })
}

/// Returns true iff updating a message's HTML changes its link-mismatch
/// assessment (checked both without and with the sender's own-domain exception),
/// so harmless HTML/read-state updates do not flicker cached BIMI logos.
pub(crate) fn link_mismatch_changed(old_html: &str, new_html: &str, sender: &str) -> bool {
    if old_html == new_html {
        return false;
    }
    // Links nobody read hold a message as a deceptive one does.
    if links_unchecked(old_html) != links_unchecked(new_html) {
        return true;
    }
    let sender_dom = address_domain(sender).filter(|d| !is_shared_mailbox_domain(d));
    let own = sender_dom.as_deref();
    // A link is read as the picture policy reads it, which is what decides
    // whether a logo is shown: as the page shows it, and as it is written.
    // Each copy is laid out once, and only when the two differ.
    let read = |html: &str| -> std::result::Result<[Option<LinkMismatch>; 2], LayoutPanicked> {
        let Some(bounded) = linked(html) else {
            return Ok([None, None]);
        };
        let anchors = safe_mail_anchors(bounded)?;
        Ok([None, own].map(|domain| {
            anchors.as_deref().and_then(|anchors| shown_mismatch_in(anchors, domain)).or_else(|| written_link_mismatch(bounded, domain))
        }))
    };
    match (read(old_html), read(new_html)) {
        (Ok(old), Ok(new)) => old != new,
        // Nobody knows what one of the pages shows: judge the message again.
        _ => true,
    }
}

#[cfg(test)]
fn link_domain_mismatch(html: &str) -> bool {
    first_link_mismatch(html, None).is_some()
}

/// Keep the first deceptive pair so the warning describes exactly what blocked pictures.
///
/// A link is judged by what the reader sees in it. The page is asked first:
/// its parser gives the words and the stand-in of every link as it draws
/// them, with hidden text left out and space set as the page sets it. The
/// markup is then read once more as written, which is what the rich text
/// shows when the page is not laid out, and it knows nothing of styles.
/// Either one finding a link that names another site is enough.
///
/// The work is bounded by [`HTML_LIMIT`] alone: every link and every word
/// under it is read. [`links_unchecked`] says when a copy is over it.
#[cfg(test)]
fn first_link_mismatch(html: &str, sender_domain: Option<&str>) -> Option<LinkMismatch> {
    let bounded = linked(html)?;
    shown_link_mismatch(bounded, sender_domain).or_else(|| written_link_mismatch(bounded, sender_domain))
}

/// The part of a copy that is read for its links. None: it has no link.
fn linked(html: &str) -> Option<&str> {
    let bounded = if html.len() > HTML_LIMIT {
        let mut cut = HTML_LIMIT;
        while cut > 0 && !html.is_char_boundary(cut) {
            cut -= 1;
        }
        &html[..cut]
    } else {
        html
    };
    // A copy with a tag too crowded to read is not read: it is told as unchecked.
    (has_anchor(bounded) && !crowded_tag(bounded)).then_some(bounded)
}

/// A tag with more parts than this is not read for a link: the reader of
/// tags compares every attribute of a tag with every other.
const TAG_PARTS: usize = 512;

/// The states of a tag after its `<`, as the HTML standard names them, and
/// where each byte leads from each.
mod tag {
    // The states of a tag after its `<`, as the HTML standard names them.
    pub(super) const NAME: usize = 0; // tag name
    pub(super) const BEFORE: usize = 1; // before attribute name
    pub(super) const ATTR: usize = 2; // attribute name
    pub(super) const AFTER: usize = 3; // after attribute name
    pub(super) const VALUE: usize = 4; // before attribute value
    pub(super) const DOUBLE: usize = 5; // attribute value, double-quoted
    pub(super) const SINGLE: usize = 6; // attribute value, single-quoted
    pub(super) const BARE: usize = 7; // attribute value, unquoted
    pub(super) const QUOTED: usize = 8; // after attribute value, quoted
    pub(super) const SLASH: usize = 9; // self-closing start tag
    pub(super) const END: usize = 10;
    // Where a byte leads from a state, and whether a name begins with it.
    pub(super) fn step(state: usize, b: u8) -> (usize, u32) {
        let space = matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ');
        match state {
            NAME => match b {
                _ if space => (BEFORE, 0),
                b'/' => (SLASH, 0),
                b'>' => (END, 0),
                _ => (NAME, 0),
            },
            // A `=` where a name may begin is the first letter of one.
            BEFORE => match b {
                _ if space => (BEFORE, 0),
                b'/' => (SLASH, 0),
                b'>' => (END, 0),
                _ => (ATTR, 1),
            },
            ATTR => match b {
                _ if space => (AFTER, 0),
                b'/' => (SLASH, 0),
                b'>' => (END, 0),
                b'=' => (VALUE, 0),
                _ => (ATTR, 0),
            },
            AFTER => match b {
                _ if space => (AFTER, 0),
                b'/' => (SLASH, 0),
                b'=' => (VALUE, 0),
                b'>' => (END, 0),
                _ => (ATTR, 1),
            },
            // A quote opens a value only here: anywhere else it is a letter.
            VALUE => match b {
                _ if space => (VALUE, 0),
                b'"' => (DOUBLE, 0),
                b'\'' => (SINGLE, 0),
                b'>' => (END, 0),
                _ => (BARE, 0),
            },
            DOUBLE => (if b == b'"' { QUOTED } else { DOUBLE }, 0),
            SINGLE => (if b == b'\'' { QUOTED } else { SINGLE }, 0),
            BARE => match b {
                _ if space => (BEFORE, 0),
                b'>' => (END, 0),
                _ => (BARE, 0),
            },
            QUOTED => match b {
                _ if space => (BEFORE, 0),
                b'/' => (SLASH, 0),
                b'>' => (END, 0),
                _ => (ATTR, 1),
            },
            // After a slash that closes nothing, a name may begin.
            _ => match b {
                _ if space => (BEFORE, 0),
                b'/' => (SLASH, 0),
                b'>' => (END, 0),
                _ => (ATTR, 1),
            },
        }
    }
}

/// Every `<` of this copy that starts a tag with more than [`TAG_PARTS`]
/// attribute names, from the last to the first, until `found` says stop.
///
/// A reader of tags may take any `<` before a letter for the start of a
/// tag, depending on what it is in: a comment, a script, a title. Which it
/// is in is not reckoned here. Every such `<` is counted as if it were a
/// start, by the states a tag goes through once it has started, which are
/// the same wherever it stands. The copy is read once from its end: for
/// each place and each state, how many names begin from there to the end
/// of the tag is what it is at the next place, and one more where a name
/// begins.
fn crowded_starts(html: &str, mut found: impl FnMut(usize) -> bool) {
    use tag::*;
    let bytes = html.as_bytes();
    // A crowded tag is longer than twice its parts: a shorter copy has none.
    if bytes.len() <= 2 * TAG_PARTS {
        return;
    }
    // What each byte does to each state is worked out once: a long copy
    // is then read by looking that up, a byte at a time.
    static STEPS: std::sync::OnceLock<Vec<[(u8, u8); END]>> = std::sync::OnceLock::new();
    let steps = STEPS.get_or_init(|| {
        (0..=255u8)
            .map(|b| {
                let mut row = [(0u8, 0u8); END];
                for (state, to) in row.iter_mut().enumerate() {
                    let (next, begins) = step(state, b);
                    *to = (next as u8, begins as u8);
                }
                row
            })
            .collect()
    });
    let mut names = [0u32; END + 1];
    for at in (0..bytes.len()).rev() {
        let b = bytes[at];
        let row = &steps[b as usize];
        let mut here = [0u32; END + 1];
        for (count, (next, begins)) in here.iter_mut().zip(row) {
            *count = names[*next as usize].saturating_add(u32::from(*begins));
        }
        names = here;
        // A letter after `<` or `</` is the first of a tag's name.
        if b.is_ascii_alphabetic() && names[NAME] as usize > TAG_PARTS {
            let start = match (at.checked_sub(1).map(|i| bytes[i]), at.checked_sub(2).map(|i| bytes[i])) {
                (Some(b'<'), _) => Some(at - 1),
                (Some(b'/'), Some(b'<')) => Some(at - 2),
                _ => None,
            };
            if let Some(start) = start {
                if !found(start) {
                    return;
                }
            }
        }
    }
}

/// Some tag of this copy has more than [`TAG_PARTS`] attributes, whatever
/// the reader of tags is in when it comes to it.
pub(crate) fn crowded_tag(html: &str) -> bool {
    let mut crowded = false;
    crowded_starts(html, |_| {
        crowded = true;
        false
    });
    crowded
}

/// The copy with every crowded tag cut down to its name: `<p a b c …>`
/// becomes `<p>`, and `</style a b c …>` becomes `</style>`, so that what
/// the tag opened or closed is still opened or closed and only its
/// attributes are gone. A copy with no such tag is given back as it is.
///
/// This changes what a reader of tags makes of the copy where the crowded
/// tag was not a tag to it: inside a script or a comment, text that looked
/// like a crowded tag is cut down too, and a script may end elsewhere than
/// it did. That is taken: the copy is cleaned after this, and nothing of a
/// script or a comment is kept. What is cut away may leave another tag
/// crowded that was not, where one began inside the other; the copy is
/// read again until none is, and after a few rounds whatever is left is
/// made text, which can leave none.
pub(crate) fn uncrowded(html: &str) -> std::borrow::Cow<'_, str> {
    use tag::*;
    let mut copy = std::borrow::Cow::Borrowed(html);
    for _ in 0..4 {
        let mut starts = Vec::new();
        crowded_starts(&copy, |start| {
            starts.push(start);
            true
        });
        if starts.is_empty() {
            return copy;
        }
        let bytes = copy.as_bytes();
        let mut cut = String::with_capacity(copy.len());
        let mut from = 0;
        for start in starts.into_iter().rev() {
            // A start inside a tag already cut away went with it.
            if start < from {
                continue;
            }
            let closing = bytes.get(start + 1) == Some(&b'/');
            let named = start + 1 + usize::from(closing);
            let name = named + bytes[named..].iter().take_while(|b| b.is_ascii_alphanumeric()).count();
            // To the end of the tag, as its states say where that is.
            let (mut state, mut end) = (NAME, name);
            while end < bytes.len() && state != END {
                state = step(state, bytes[end]).0;
                end += 1;
            }
            cut.push_str(&copy[from..start]);
            cut.push_str(if closing { "</" } else { "<" });
            cut.push_str(&copy[named..name]);
            cut.push('>');
            from = end;
        }
        cut.push_str(&copy[from..]);
        copy = cut.into();
    }
    let mut starts = Vec::new();
    crowded_starts(&copy, |start| {
        starts.push(start);
        true
    });
    if starts.is_empty() {
        return copy;
    }
    // The letters put in the place of a `<` are letters to every state
    // of a tag as the `<` was: no other tag counts more names for it.
    let mut text = String::with_capacity(copy.len() + 3 * starts.len());
    let mut from = 0;
    for start in starts.into_iter().rev() {
        text.push_str(&copy[from..start]);
        text.push_str("&lt;");
        from = start + 1;
    }
    text.push_str(&copy[from..]);
    text.into()
}

/// A copy has a link in it: the start of an anchor with an address. It is
/// read as the page reads it: `<article>` and `<address>` are no anchors,
/// an anchor with a `name` or a `data-href` leads nowhere, and one inside
/// a comment is not there. A copy with no `<a` in it at all is not read.
/// The rest is read a stretch at a time, and no further than the first
/// link. A copy with a tag too crowded to read cheaply is taken to have
/// one: nothing is passed over because it was made hard to read.
fn has_anchor(html: &str) -> bool {
    let near = html.as_bytes().windows(3).any(|w| w[0] == b'<' && matches!(w[1], b'a' | b'A') && (w[2].is_ascii_whitespace() || w[2] == b'/'));
    if !near {
        return false;
    }
    if crowded_tag(html) {
        return true;
    }
    struct Found(std::rc::Rc<std::cell::Cell<bool>>);
    impl TokenSink for Found {
        type Handle = ();
        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            if let Token::TagToken(tag) = token {
                if tag.kind == StartTag && &*tag.name == "a" && tag.attrs.iter().any(|a| &*a.name.local == "href") {
                    self.0.set(true);
                }
            }
            TokenSinkResult::Continue
        }
    }
    let found = std::rc::Rc::new(std::cell::Cell::new(false));
    let input = BufferQueue::default();
    let parser = Tokenizer::new(Found(found.clone()), Default::default());
    let mut rest = html;
    while !rest.is_empty() && !found.get() {
        let mut cut = rest.len().min(64 * 1024);
        while !rest.is_char_boundary(cut) {
            cut += 1;
        }
        let (stretch, after) = rest.split_at(cut);
        input.push_back(stretch.into());
        let _ = parser.feed(&input);
        rest = after;
    }
    if !found.get() {
        parser.end();
    }
    found.get()
}

/// A copy with links in it that nobody checked: it is too long to be read
/// to its end, or, whatever its length, a tag of it is too crowded to read.
fn links_unchecked(html: &str) -> bool {
    if html.len() > HTML_LIMIT {
        has_anchor(html)
    } else {
        html.len() > TAG_PARTS && has_anchor(html) && crowded_tag(html)
    }
}

/// The first deceptive link of a message, by both of its copies. The page
/// is laid out from the picture copy, and the reader hands over the links
/// of that layout, so the copy is parsed once for a message and not once
/// for every time it is judged.
fn deceptive_link(input: &PolicyInput, sender_domain: Option<&str>) -> Option<LinkMismatch> {
    let page = if input.picture_html.is_empty() { &input.html } else { &input.picture_html };
    let shown = match &input.page {
        PageLinks::Laid(doc) => shown_mismatch_in(doc.anchors(), sender_domain),
        // Shown as rich text: the markup as written is what is shown.
        PageLinks::Rich => None,
        PageLinks::Unread => linked(page).and_then(|page| shown_link_mismatch(page, sender_domain)),
    };
    shown
        .or_else(|| written_link_mismatch(linked(&input.html)?, sender_domain))
        .or_else(|| written_link_mismatch(Some(page).filter(|page| **page != input.html).and_then(|page| linked(page))?, sender_domain))
}

/// The links as the page shows them.
fn shown_link_mismatch(html: &str, sender_domain: Option<&str>) -> Option<LinkMismatch> {
    shown_mismatch_in(&safe_mail_anchors(html).ok().flatten()?, sender_domain)
}

fn shown_mismatch_in(anchors: &[mail::Anchor], sender_domain: Option<&str>) -> Option<LinkMismatch> {
    for anchor in anchors {
        let Some(host) = effective_href_host(&anchor.href).or_else(|| effective_href_host(&anchor.link)) else {
            continue;
        };
        // What a picture says stands alone on the page, in the place of
        // the picture: it is read alone, whatever is around it. The words
        // are read whole, then without what cannot be read, then a
        // stretch of one look at a time.
        fn other<'a>(words: &'a String, whole: &str) -> Option<&'a String> {
            Some(words).filter(|words| words.as_str() != whole)
        }
        // Something may lie over the end of a name: what is left is read too.
        let ends = anchor.overlapped.then(|| fronts_of_names(&anchor.words)).filter(|ends| !ends.is_empty());
        let readings = anchor
            .said
            .iter()
            .chain([&anchor.words])
            .chain(other(&anchor.legible, &anchor.words))
            .chain(other(&anchor.parts, &anchor.words))
            .chain(ends.as_ref());
        for said in readings {
            if let Some(found) = link_text_mismatch(host.clone(), said, sender_domain) {
                return Some(found);
            }
        }
    }
    None
}

/// The words of one link as they are written, read a stretch at a time.
#[derive(Default)]
struct WrittenLink {
    host: Option<String>,
    text: String,
    /// Where the last space of `text` is, when it has one.
    space: Option<usize>,
}

impl WrittenLink {
    fn check(&self, sender_domain: Option<&str>) -> Option<LinkMismatch> {
        link_text_mismatch(self.host.clone()?, &self.text, sender_domain)
    }

    /// Add text, with any run of space as one. A full stretch is checked
    /// up to its last space, and the word still being written is carried
    /// on whole: padding, however long, pushes nothing out of sight, and
    /// no word is read cut in two.
    fn add(&mut self, chunk: &str, sender_domain: Option<&str>) -> Option<LinkMismatch> {
        for c in chunk.chars() {
            if c.is_whitespace() {
                if !self.text.is_empty() && !self.text.ends_with(' ') {
                    self.space = Some(self.text.len());
                    self.text.push(' ');
                }
                continue;
            }
            self.text.push(c);
            if self.text.len() >= LINK_TEXT_LIMIT {
                if let Some(space) = self.space.take() {
                    if let Some(found) = link_text_mismatch(self.host.clone()?, &self.text[..space], sender_domain) {
                        return Some(found);
                    }
                    self.text.drain(..=space);
                }
            }
        }
        None
    }
}

/// Anchors open inside one another this deep are each read as their own.
const WRITTEN_DEPTH: usize = 64;

/// The links as the markup writes them. Anchors are kept as they open and
/// close, as the page keeps them: one inside another that leads nowhere
/// of its own ends nothing, and when one that does lead somewhere closes,
/// the words after it are the outer link's again.
fn written_link_mismatch(html: &str, sender_domain: Option<&str>) -> Option<LinkMismatch> {
    let mut link = WrittenLink::default();
    let mut around: Vec<WrittenLink> = Vec::new();
    // For each open anchor: it began a link of its own.
    let mut opens: Vec<bool> = Vec::new();
    // For each open table (true) or cell: how many anchors were open when it began.
    let mut marks: Vec<(bool, usize)> = Vec::new();
    let mut mismatch = None;
    tokens(html, |token| {
        if mismatch.is_some() {
            return;
        }
        match token {
            Token::TagToken(tag) if &*tag.name == "a" => {
                if tag.kind == StartTag {
                    let host = tag.attrs.iter().find(|a| &*a.name.local == "href").and_then(|a| effective_href_host(&a.value));
                    match host {
                        Some(host) if around.len() < WRITTEN_DEPTH => {
                            // What the link around it says so far is read now.
                            mismatch = link.check(sender_domain);
                            around.push(std::mem::take(&mut link));
                            link.host = Some(host);
                            opens.push(true);
                        }
                        // No address of its own, or none with a host: it
                        // does not end the link it is in.
                        _ => opens.push(false),
                    }
                } else {
                    match opens.pop() {
                        Some(false) => {}
                        Some(true) => {
                            mismatch = link.check(sender_domain);
                            link = around.pop().unwrap_or_default();
                        }
                        // An end with no start ends whatever is open.
                        None => {
                            mismatch = link.check(sender_domain);
                            link = WrittenLink::default();
                        }
                    }
                }
            }
            // A cell, a caption and a table end every anchor opened inside
            // them, as the page and browsers do: one left open in a cell
            // does not take the words of the cells after it.
            Token::TagToken(tag) if matches!(&*tag.name, "td" | "th" | "caption" | "table") => {
                let table = &*tag.name == "table";
                let mut close_to = None;
                if tag.kind == StartTag {
                    // A cell that was not ended ends where the next begins.
                    if !table && marks.last().is_some_and(|mark| !mark.0) {
                        close_to = marks.pop().map(|mark| mark.1);
                    }
                } else if let Some(at) = marks.iter().rposition(|mark| mark.0 == table) {
                    close_to = Some(marks[at].1);
                    marks.truncate(at);
                }
                if let Some(depth) = close_to {
                    while mismatch.is_none() && opens.len() > depth {
                        if opens.pop() == Some(true) {
                            mismatch = link.check(sender_domain);
                            link = around.pop().unwrap_or_default();
                        }
                    }
                }
                if tag.kind == StartTag && marks.len() < 4 * WRITTEN_DEPTH {
                    marks.push((table, opens.len()));
                }
                if mismatch.is_none() && link.host.is_some() {
                    mismatch = link.add(" ", sender_domain);
                }
            }
            Token::TagToken(tag)
                if link.host.is_some()
                    && matches!(&*tag.name, "br" | "p" | "div" | "td" | "li" | "tr") =>
            {
                mismatch = link.add(" ", sender_domain);
            }
            // What a picture inside the link says stands in for it while
            // it is blocked, and reads as the words of the link. It is
            // checked alone as soon as it is read, and with the words.
            Token::TagToken(tag) if link.host.is_some() && tag.kind == StartTag && &*tag.name == "img" => {
                if let Some(alt) = tag.attrs.iter().find(|a| &*a.name.local == "alt") {
                    mismatch = link
                        .host
                        .clone()
                        .and_then(|host| link_text_mismatch(host, &alt.value, sender_domain))
                        .or_else(|| link.add(" ", sender_domain))
                        .or_else(|| link.add(&alt.value, sender_domain))
                        .or_else(|| link.add(" ", sender_domain));
                }
            }
            Token::CharacterTokens(t) if link.host.is_some() => {
                mismatch = link.add(&t, sender_domain);
            }
            _ => {}
        }
    });
    mismatch
        .or_else(|| link.check(sender_domain))
        .or_else(|| around.iter().find_map(|link| link.check(sender_domain)))
}

pub fn has_provider_spam_flag(
    spam_flag: Option<&str>,
    exchange_scl: Option<i64>,
    labels: &[String],
) -> bool {
    if spam_flag.is_some_and(|v| {
        v.split_whitespace()
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("yes"))
    }) {
        return true;
    }
    if exchange_scl.is_some_and(|scl| scl >= 5) {
        return true;
    }
    labels.iter().any(|l| is_junk_label(l))
}

/// Evaluates whether remote HTTPS pictures should load automatically or be
/// blocked for this message.
///
/// Pictures are blocked ONLY on positive evidence: Junk (folder, flags, labels),
/// blocked sender, explicit per-sender picture block, clear provider auth failure,
/// a path-only message relayed by an unrelated sending organization,
/// display-name or link-domain impersonation, provider spam flag (unless cleared
/// by a local Not-junk override outside Junk), or global "Ask before downloading"
/// for untrusted senders. Anything missing, unresolved, or ambiguous allows.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SenderTrust {
    /// Explicit allow, safe sender, correspondent, or contact (`ask_before_downloading`).
    pub general: bool,
    /// Explicit allow or correspondent only (`ask_before_unknown_senders`, SEC-16).
    pub written: bool,
}

pub(crate) fn judge_pictures(
    input: &PolicyInput,
    trusted_sender: impl FnOnce(&str, &str) -> bool,
) -> Judgement {
    judge_pictures_with_trust(input, |a, s| {
        let trusted = trusted_sender(a, s);
        SenderTrust {
            general: trusted,
            written: trusted,
        }
    })
}

/// Evaluates picture policy with separate general (`ask_before_downloading`)
/// and written-to (`ask_before_unknown_senders`, SEC-16) trust flags.
pub(crate) fn judge_pictures_with_trust(
    input: &PolicyInput,
    trust: impl FnOnce(&str, &str) -> SenderTrust,
) -> Judgement {
    let authorship = authorship(input);
    let (decision, detail) = decide_pictures_with_authorship(input, &authorship, trust);
    let tracking_picture = crate::privacy::html_has_tracking_picture(&input.picture_html)
        || crate::privacy::html_has_tracking_picture(&input.html);
    Judgement {
        decision,
        detail,
        authorship,
        tracking_picture,
    }
}

#[cfg(test)]
pub(crate) fn decide_pictures_with_link(
    input: &PolicyInput,
    trusted_sender: impl FnOnce(&str, &str) -> bool,
) -> (Decision, Option<WarningDetail>) {
    let verdict = judge_pictures(input, trusted_sender);
    (verdict.decision, verdict.detail)
}

/// The warning for a path-only message that an unrelated organization
/// relayed. Without relay markers the same finding is only a neutral note:
/// one organization sending for another's domain is ordinary.
fn tenant_warning(input: &PolicyInput, authorship: &Authorship) -> Option<WarningDetail> {
    let Authorship::ForeignTenant { org, relayed: true } = authorship else {
        return None;
    };
    Some(WarningDetail::Tenant {
        org: org.clone(),
        domain: address_domain(&input.sender).unwrap_or_default(),
    })
}

fn is_hard_junk_input(input: &PolicyInput) -> bool {
    let in_junk_folder = is_junk_folder(&input.folder, &input.folder_role, input.provider);
    in_junk_folder
        || (!input.not_junk_override
            && is_hard_junk(
                input.is_junk,
                &input.folder,
                &input.folder_role,
                input.provider,
                &input.labels,
            ))
}

/// Shared ordered suspicion rules used by both `classify_message_policy` (briefs/avatars)
/// and `decide_pictures_with_authorship` (picture banner). Returns the highest-priority
/// non-junk suspicion reason (if any) plus its optional warning detail.
///
/// `laid`: the links are read as the page shows them as well as as they are
/// written, which lays the page out unless the reader handed its layout
/// over. The picture banner asks so. A list asks for every row of it, and
/// reads a link as written only.
fn detect_lookalike(input: &PolicyInput) -> Option<crate::lookalike::LookalikeFinding> {
    if let Some(ref pre) = input.lookalike {
        return Some(pre.clone());
    }
    if let Some((_, dom)) = input.sender.rsplit_once('@') {
        if let Some(hit) = crate::lookalike::lookalike_host(dom, |_, _| false) {
            return Some(crate::lookalike::LookalikeFinding {
                kind: "sender",
                target: hit.display,
            });
        }
    }
    let link_html = if !input.picture_html.is_empty() {
        input.picture_html.as_str()
    } else {
        input.html.as_str()
    };
    if let Some(hit) =
        crate::lookalike::first_lookalike_link(link_html, &input.plain_body, |_, _| false)
    {
        return Some(crate::lookalike::LookalikeFinding {
            kind: "link",
            target: hit.display,
        });
    }
    None
}

fn suspicion_reason(
    input: &PolicyInput,
    authorship: &Authorship,
    laid: bool,
) -> Option<(BlockReason, Option<WarningDetail>)> {
    if input.multiple_from {
        return Some((BlockReason::MultipleFrom, None));
    }
    if *authorship == Authorship::Failed {
        return Some((BlockReason::AuthFailure, None));
    }
    // A path-only pass does not block by itself: legitimate SPF-only senders exist.
    if let Some(tenant) = tenant_warning(input, authorship) {
        return Some((BlockReason::ForeignTenant, Some(tenant)));
    }
    if display_name_embeds_other_address(&input.from_name, &input.sender) {
        return Some((BlockReason::DisplayNameImpersonation, None));
    }
    if let Some(brand) =
        crate::lookalike::brand_impersonated(&input.from_name, &input.sender, authorship.signed_domain())
    {
        return Some((
            BlockReason::DisplayNameImpersonation,
            Some(WarningDetail::Brand(brand.to_owned())),
        ));
    }
    if let Some(finding) = detect_lookalike(input) {
        return Some((
            BlockReason::Lookalike,
            Some(WarningDetail::Lookalike {
                kind: finding.kind,
                target: finding.target,
            }),
        ));
    }
    // A brand may route its own links through a tracker, but only a message the
    // brand's domain signed earns that exception. A path-only pass or missing
    // authentication says nothing about who wrote the link text, and a mailbox
    // provider's signature covers every one of its users. Forwarded signed mail
    // (`NotAddressedToYou`) still carries the brand's aligned DKIM signature, so
    // it preserves this link-tracking exception while hiding the verified mark.
    let own_domain = authorship
        .dkim_aligned_domain()
        .filter(|domain| !is_shared_mailbox_domain(domain));
    // A deceptive link comes before what the provider said of the message,
    // however the link was found: the warning names the link.
    let link = if laid { deceptive_link(input, own_domain) } else { linked(&input.html).and_then(|html| written_link_mismatch(html, own_domain)) };
    if let Some(link) = link {
        return Some((
            BlockReason::LinkDomainMismatch,
            Some(WarningDetail::Link(link)),
        ));
    }
    if !input.not_junk_override
        && has_provider_spam_flag(
            input.spam_flag.as_deref(),
            input.exchange_scl,
            &input.labels,
        )
    {
        return Some((BlockReason::ProviderSpamFlag, None));
    }
    None
}

/// Single source of truth for message suspicion and sender authorship.
/// Shares `is_hard_junk_input` and `suspicion_reason` verbatim with
/// `decide_pictures_with_authorship`.
pub(crate) fn classify_message_policy(input: &PolicyInput) -> (bool, Authorship) {
    let authorship = authorship(input);
    let suspicious =
        is_hard_junk_input(input) || suspicion_reason(input, &authorship, false).is_some();
    (suspicious, authorship)
}

fn decide_pictures_with_authorship(
    input: &PolicyInput,
    authorship: &Authorship,
    trust: impl FnOnce(&str, &str) -> SenderTrust,
) -> (Decision, Option<WarningDetail>) {
    // Hard blocks cannot be bypassed by one-time consent.
    if is_hard_junk_input(input) {
        return (Decision::Block(BlockReason::Junk), None);
    }
    if input.sender_blocked {
        return (Decision::Block(BlockReason::BlockedSender), None);
    }
    if input.once {
        return (Decision::Allow, None);
    }
    // A brand may route its own links through a tracker, but only a message the
    // brand's domain signed earns that exception. A path-only pass or missing
    // authentication says nothing about who wrote the link text, and a mailbox
    // provider's signature covers every one of its users. Forwarded signed mail
    // (`NotAddressedToYou`) preserves this exception so pictures stay unchanged.
    let own_domain = authorship
        .dkim_aligned_domain()
        .filter(|domain| !is_shared_mailbox_domain(domain));
    let deceptive = || deceptive_link(input, own_domain);
    if input.picture_blocked {
        // The reader blocked this sender's pictures. That says nothing of
        // its links: one that names another site is still warned of.
        return (Decision::Block(BlockReason::PictureBlocked), deceptive().map(WarningDetail::Link));
    }
    // The link as the page shows it, and both copies as written, in its
    // place among the rules: before what the provider said of the message.
    if let Some((reason, detail)) = suspicion_reason(input, authorship, true) {
        return (Decision::Block(reason), detail);
    }
    // Global "Ask before downloading pictures" toggle:
    // - Sent, Drafts, and Outbox stay trusted.
    // - Incoming Inbox messages claiming the user's own address do NOT auto-trust.
    // - Trusted senders (explicit allow, contacts, sent-to correspondents, safe senders)
    //   are allowed.
    // Links nobody read are not taken on trust, unless the mail is the
    // reader's own or from a sender the reader trusts.
    let unchecked = links_unchecked(&input.html) || (input.picture_html != input.html && links_unchecked(&input.picture_html));
    if input.ask_before_downloading || input.ask_before_unknown_senders || unchecked {
        if input.own_sender && is_own_mail_role(&input.folder_role, input.folder_role_source) {
            return (Decision::Allow, None);
        }
        // "Ask before loading pictures from senders I have never written to"
        // trusts ONLY explicitly allowed senders and correspondents (not Contacts or Safe Senders).
        let sender_trust = trust(&input.account, &input.sender);
        let ask_unknown_blocked = input.ask_before_unknown_senders && !sender_trust.written;
        let general_blocked = (input.ask_before_downloading || unchecked) && !sender_trust.general;
        if !ask_unknown_blocked && !general_blocked {
            return (Decision::Allow, None);
        }
        if unchecked && general_blocked {
            return (Decision::Block(BlockReason::LinkDomainMismatch), Some(WarningDetail::Unchecked));
        }
        return (Decision::Block(BlockReason::AskBeforeDownloading), None);
    }
    // Block only on positive evidence: missing, unresolved, or ambiguous evidence -> ALLOW.
    (Decision::Allow, None)
}

#[cfg(test)]
pub fn decide_pictures(
    input: &PolicyInput,
    trusted_sender: impl FnOnce(&str, &str) -> bool,
) -> Decision {
    decide_pictures_with_link(input, trusted_sender).0
}

/// Why the picture worker is going to block this message's pictures, from
/// what the store already says. It only puts the banner on the first frame,
/// so the page does not move when the worker confirms it. Nothing is loaded
/// or withheld on its word: the worker decides again before any request.
pub(crate) fn early_block(
    store: &crate::store::Store,
    prepared: &Layout,
    policy: &PolicyInput,
    account: &str,
    sender: &str,
    html: &str,
    once: bool,
) -> Option<&'static str> {
    if !prepared.has_remote() {
        return None;
    }
    let mut policy = policy.clone();
    policy.account = account.to_owned();
    policy.sender = sender.to_owned();
    if policy.html.is_empty() {
        policy.html = html.to_owned();
    }
    if policy.picture_html.is_empty() {
        policy.picture_html = html.to_owned();
        policy.page = prepared.page();
    }
    policy.once = once;
    // A store that cannot be read says nothing: the worker reports it.
    let raw_sender = crate::junk::RawSender::new(sender);
    let senders = store.junk_senders(account).ok()?;
    policy.sender_blocked = senders.sender_is_blocked(raw_sender);
    policy.picture_blocked = store.is_picture_blocked(account, sender).ok()?;
    policy.ask_before_downloading = store.ask_before_pictures().ok()?;
    policy.ask_before_unknown_senders = store.ask_pictures_unknown_senders().ok()?;
    if policy.own_addresses.is_empty() {
        policy.own_addresses = store.own_addresses(account).unwrap_or_default();
    }
    policy.own_sender = is_own_sender(&policy.sender, &policy.own_addresses);
    let allowed = raw_sender
        .trust_key()
        .is_some()
        && store.pictures_allowed(account, sender, false).ok()?;
    let verdict = judge_pictures_with_trust(&policy, |account, address| {
        let raw_addr = crate::junk::RawSender::new(address);
        if raw_addr.trust_key().is_none() {
            return SenderTrust {
                general: false,
                written: false,
            };
        }
        let written = allowed || store.is_correspondent(account, address).unwrap_or(false);
        let general = written
            || senders.sender_may_be_trusted(raw_addr)
            || store.is_contact(account, address).unwrap_or(false);
        SenderTrust { general, written }
    });
    match verdict.decision {
        Decision::Block(reason) => Some(reason.ui_code()),
        Decision::Allow => None,
    }
}

#[derive(Default)]
pub(crate) struct BannerState {
    pub blocked: bool,
    pub trusted: bool,
    pub known_sender: bool,
    pub sender: String,
    pub block_reason: Option<BlockReason>,
    pub detail: Option<WarningDetail>,
    pub authorship: Authorship,
    pub is_junk: bool,
    pub failed_pictures: bool,
    pub enriched_policy: Option<Value>,
    /// True while an asynchronous policy-header enrichment (Graph/Proton) is still
    /// in flight; remote avatar lookups stay held until enrichment settles.
    pub enrichment_pending: bool,
}

fn version(html: &str, blocks: &[Block]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(html.as_bytes());
    for b in blocks {
        hash.update([b.failed as u8, b.pixels.is_some() as u8, b.rtl as u8, b.style.row_rtl as u8]);
        if let Some(image) = &b.pixels {
            hash.update(image.pixels.width().to_le_bytes());
            hash.update(image.pixels.height().to_le_bytes());
            hash.update(image.digest);
        }
    }
    hash.finalize().into()
}

fn install(
    w: &mut crate::workspace::Workspace,
    ui: &Desktop,
    version: [u8; 32],
    structured: bool,
    blocks: Vec<Block>,
) {
    if w.picture_version == Some(version) {
        return;
    }
    if blocks.iter().any(|b| b.pixels.is_some() || b.failed) {
        mail::install_unstructured_pictures(&blocks);
        let rows = mail::rows(blocks);
        // A picture arriving above what is being read pushes it down: the
        // pane scrolls by as much, and the reader's place stays put.
        let moved = mail::anchor(&ui.get_body_blocks(), &rows);
        // The pane is asked to keep the reader's place first, so that the
        // link the keyboard is on is looked for where the pane will be.
        mail::shift(ui, moved);
        mail::carry(ui, &rows);
        ui.set_body_blocks(crate::workspace::model(rows));
        ui.set_text_next(false);
    } else {
        if structured && w.structured_text.is_none() {
            w.install_interim(ui, blocks);
        }
        w.hide_pictures(ui);
    }
    w.picture_version = Some(version);
}

pub(crate) fn set_picture_reason(
    ui: &Desktop,
    reason: Option<BlockReason>,
    detail: Option<WarningDetail>,
) {
    ui.set_picture_block_reason(reason.map(BlockReason::ui_code).unwrap_or_default().into());
    let mut warning = crate::PictureWarning::default();
    let kind = match (reason, detail) {
        (Some(BlockReason::MultipleFrom), _) => "multiple-from",
        (Some(BlockReason::AuthFailure), _) => "auth",
        (Some(BlockReason::DisplayNameImpersonation), Some(WarningDetail::Brand(brand))) => {
            warning.shown = crate::bidi::safe_identity(&brand).into();
            "brand-name"
        }
        (Some(BlockReason::DisplayNameImpersonation), _) => "display-name",
        (Some(BlockReason::Lookalike), Some(WarningDetail::Lookalike { kind, target })) => {
            warning.shown = if kind == "name" {
                crate::bidi::safe_identity(&target).into()
            } else {
                crate::bidi::safe_address(&target).into()
            };
            match kind {
                "sender" => "lookalike-sender",
                "link" => "lookalike-link",
                "name" => "lookalike-name",
                _ => "lookalike-sender",
            }
        }
        (Some(BlockReason::ProviderSpamFlag), _) => "spam",
        // A sender whose pictures the reader blocked can still be warned of.
        (Some(BlockReason::LinkDomainMismatch | BlockReason::PictureBlocked), Some(WarningDetail::Link(link))) => {
            warning.shown = crate::bidi::safe_address(&link.shown).into();
            warning.target = crate::bidi::safe_address(&link.target).into();
            "link"
        }
        (Some(BlockReason::LinkDomainMismatch), Some(WarningDetail::Unchecked)) => "unchecked",
        (
            Some(BlockReason::ForeignTenant),
            Some(WarningDetail::Tenant { org, domain }),
        ) => {
            warning.shown = crate::bidi::safe_address(&org).into();
            warning.target = crate::bidi::safe_address(&domain).into();
            if org.is_empty() {
                "relay"
            } else {
                "tenant-relay"
            }
        }
        _ => "",
    };
    warning.kind = kind.into();
    ui.set_picture_warning(warning);
}

/// Shows the neutral delivery note for a path-only message. A path-only pass is
/// never presented as verified, and it is not a warning either. The note names
/// only what was verified: another domain SPF or DKIM passed for, or the
/// sending organization.
pub(crate) fn set_privacy_notes(
    ui: &Desktop,
    tracking_picture: bool,
    tracking_blocked: bool,
    qr_note: Option<&crate::privacy::QrFinding>,
) {
    ui.set_tracking_picture(tracking_picture);
    ui.set_tracking_picture_blocked(tracking_picture && tracking_blocked);
    match qr_note {
        Some(crate::privacy::QrFinding::UrlHost(host)) => {
            ui.set_qr_note_kind("url".into());
            ui.set_qr_note_host(crate::bidi::safe_address(host).into());
        }
        Some(crate::privacy::QrFinding::NonUrl) => {
            ui.set_qr_note_kind("plain".into());
            ui.set_qr_note_host("".into());
        }
        None => {
            ui.set_qr_note_kind("".into());
            ui.set_qr_note_host("".into());
        }
    }
}

pub(crate) fn set_authorship_note(ui: &Desktop, authorship: &Authorship, sender: &str) {
    let mut note = crate::AuthorshipNote::default();
    let (kind, named) = match authorship {
        Authorship::NotAddressedToYou { .. } => ("not-addressed", ""),
        Authorship::PathOnly { relay } if !relay.is_empty() => ("relay", relay.as_str()),
        // A relayed message carries the warning instead.
        Authorship::ForeignTenant { relayed: true, .. } => ("", ""),
        Authorship::ForeignTenant { org, .. } if !org.is_empty() => ("tenant", org.as_str()),
        Authorship::PathOnly { .. } | Authorship::ForeignTenant { .. } => ("path", ""),
        _ => ("", ""),
    };
    if let (false, Some(domain)) = (kind.is_empty(), address_domain(sender)) {
        note.kind = kind.into();
        note.relay = crate::bidi::safe_address(named).into();
        note.domain = crate::bidi::safe_address(&domain).into();
    }
    ui.set_authorship_note(note);
}

/// Applies the picture InfoBar/banner state *before* `install()`'s steady-body
/// `picture_version` early return, so a policy-only change updates the banner
/// without reinstalling unchanged body blocks. Also reconciles bounded Graph
/// policy evidence onto `w.selected` so the next sync tick sees an identical
/// record without flicker.
pub(crate) fn install_with_banner(
    w: &mut crate::workspace::Workspace,
    ui: &Desktop,
    banner: BannerState,
    version: [u8; 32],
    structured: bool,
    blocks: Vec<Block>,
) {
    if let (Some(enriched), Some(selected)) = (
        banner.enriched_policy.as_ref().and_then(Value::as_object),
        w.selected.as_object_mut(),
    ) {
        for field in POLICY_EVIDENCE_FIELDS
            .into_iter()
            .chain(crate::rules::LOOP_HEADER_FIELDS)
        {
            if let Some(val) = enriched.get(field) {
                selected.insert(field.to_owned(), val.clone());
            }
        }
    }
    // The bar leaves when pictures are allowed. Its room stays while the
    // message is open, so the text under it does not jump up.
    if banner.blocked {
        ui.set_picture_room(false);
    } else if ui.get_blocked_pictures() {
        // While a verdict was awaited no bar was shown: the room is that of a bar of one line.
        if ui.get_picture_block_reason() == "pending" {
            ui.set_picture_bar_height(30.);
        }
        ui.set_picture_room(true);
    }
    ui.set_blocked_pictures(banner.blocked);
    ui.set_trusted_pictures(banner.trusted);
    ui.set_known_sender(banner.known_sender);
    ui.set_picture_sender(crate::bidi::safe_address(&banner.sender).into());
    set_picture_reason(ui, banner.block_reason, banner.detail);
    set_authorship_note(ui, &banner.authorship, &banner.sender);
    ui.set_failed_pictures(banner.failed_pictures);
    if banner.is_junk {
        ui.set_junk_message(true);
        ui.set_ribbon_junk(true);
    }
    // A picture that says only its width keeps a likely room while it is
    // expected, and none when it is blocked and will not come. When pictures
    // arrive in this same answer, the new page takes the place of the old
    // one and only what it needs is set.
    if blocks.iter().any(|b| b.pixels.is_some() || b.failed) {
        mail::expect_pictures(!banner.blocked);
    } else {
        mail::keep_room(ui, !banner.blocked);
    }
    let enrichment_pending = banner.enrichment_pending;
    let banner_authorship = banner.authorship;
    install(w, ui, version, structured, blocks);
    w.on_picture_verdict(ui, enrichment_pending, Some(&banner_authorship));
}

/// Applies a late `Warn` verdict (warning banner, authorship state, and avatar policy)
/// when the open message has no picture layout to rebuild (e.g. plain-text or image-free
/// HTML), keeping the existing `body_blocks` untouched.
pub(crate) fn apply_late_warning_without_layout(
    w: &mut crate::workspace::Workspace,
    ui: &Desktop,
    sender: &str,
    reason: BlockReason,
    verdict: Judgement,
    reconciled: serde_json::Map<String, Value>,
) {
    if let Some(selected) = w.selected.as_object_mut() {
        for (k, v) in reconciled {
            selected.insert(k, v);
        }
    }
    ui.set_blocked_pictures(true);
    ui.set_trusted_pictures(false);
    ui.set_known_sender(!sender.is_empty());
    ui.set_picture_sender(crate::bidi::safe_address(sender).into());
    set_picture_reason(ui, Some(reason), verdict.detail);
    set_authorship_note(ui, &verdict.authorship, sender);
    w.on_picture_verdict(ui, false, Some(&verdict.authorship));
}

#[cfg(test)]
pub(crate) fn render_granted_fixture(w: &mut crate::workspace::Workspace, ui: &Desktop, job: Request) {
    let Layout { mut blocks, structured } = job.prepared;
    let mut cache = Cache::default();
    for b in &mut blocks {
        if https(&b.src) {
            b.resolve(|src| cache.load_with(&Value::Null, src, true, "fixture", || Some(tests::png())));
        }
    }
    install(w, ui, version(&job.html, &blocks), structured, blocks);
}

/// The picture worker's answer before any picture is fetched: what the
/// store says of the sender, the verdict on the message as the reader
/// handed it over, and the bar that goes with it.
#[cfg(test)]
pub(crate) fn render_judged_fixture(
    w: &mut crate::workspace::Workspace,
    ui: &Desktop,
    store: &crate::store::Store,
    job: &Request,
) -> (Decision, Option<WarningDetail>) {
    let explicitly_allowed = store.pictures_allowed(&job.account, &job.sender, false).unwrap();
    let senders = store.junk_senders(&job.account).unwrap();
    let mut policy = job.policy.clone();
    policy.account = job.account.clone();
    policy.sender = job.sender.clone();
    if policy.html.is_empty() {
        policy.html = job.html.clone();
    }
    if policy.picture_html.is_empty() {
        policy.picture_html = job.html.clone();
        policy.page = job.prepared.page();
    }
    policy.once = false;
    policy.sender_blocked = senders.is_blocked(&job.sender);
    policy.picture_blocked = store.is_picture_blocked(&job.account, &job.sender).unwrap();
    policy.ask_before_downloading = store.ask_before_pictures().unwrap();
    policy.ask_before_unknown_senders = store.ask_pictures_unknown_senders().unwrap();
    let Judgement { decision, detail, authorship, tracking_picture } =
        judge_pictures_with_trust(&policy, |account, address| {
            let written =
                explicitly_allowed || store.is_correspondent(account, address).unwrap_or(false);
            let general = written
                || senders.is_safe(address)
                || store.is_contact(account, address).unwrap_or(false);
            SenderTrust { general, written }
        });
    let block_reason = match decision {
        Decision::Block(reason) => Some(reason),
        Decision::Allow => None,
    };
    let blocks = job.prepared.blocks.clone();
    let banner = BannerState {
        blocked: block_reason.is_some(),
        trusted: explicitly_allowed && block_reason.is_none(),
        known_sender: !job.sender.is_empty(),
        sender: job.sender.clone(),
        block_reason,
        detail: detail.clone(),
        authorship,
        is_junk: block_reason == Some(BlockReason::Junk),
        failed_pictures: false,
        enriched_policy: None,
        enrichment_pending: false,
    };
    let tracking_blocked =
        block_reason.is_some() || store.block_tracking_pictures().unwrap_or(true);
    install_with_banner(w, ui, banner, version(&job.html, &blocks), job.prepared.structured, blocks);
    set_privacy_notes(ui, tracking_picture, tracking_blocked, None);
    (decision, detail)
}

/// The picture worker's answer when the pictures the reader allowed could
/// not be fetched.
#[cfg(test)]
pub(crate) fn render_failed_fixture(w: &mut crate::workspace::Workspace, ui: &Desktop, job: &Request) {
    let (mut blocks, structured) = (job.prepared.blocks.clone(), job.prepared.structured);
    for b in blocks.iter_mut().filter(|b| https(&b.src)) {
        b.failed = true;
    }
    let banner = BannerState {
        blocked: false,
        trusted: false,
        known_sender: false,
        sender: String::new(),
        block_reason: None,
        detail: None,
        authorship: Authorship::Unknown,
        is_junk: false,
        failed_pictures: true,
        enriched_policy: None,
        enrichment_pending: false,
    };
    install_with_banner(w, ui, banner, version(&job.html, &blocks), structured, blocks);
}

/// The same with a picture a test painted itself, in every remote place.
#[cfg(test)]
pub(crate) fn render_painted_fixture(w: &mut crate::workspace::Workspace, ui: &Desktop, job: &Request, picture: &image::RgbaImage) {
    let (mut blocks, structured) = (job.prepared.blocks.clone(), job.prepared.structured);
    let mut bytes = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    for b in blocks.iter_mut().filter(|b| https(&b.src)) {
        b.pixels = CachedImage::new(bytes.get_ref());
    }
    let banner = BannerState {
        blocked: false,
        trusted: false,
        known_sender: false,
        sender: String::new(),
        block_reason: None,
        detail: None,
        authorship: Authorship::Unknown,
        is_junk: false,
        failed_pictures: false,
        enriched_policy: None,
        enrichment_pending: false,
    };
    install_with_banner(w, ui, banner, version(&job.html, &blocks), structured, blocks);
}

/// The picture worker's answer once the reader allowed pictures.
#[cfg(test)]
pub(crate) fn render_allowed_fixture(w: &mut crate::workspace::Workspace, ui: &Desktop, job: &Request, size: (u32, u32)) {
    let (mut blocks, structured) = (job.prepared.blocks.clone(), job.prepared.structured);
    // No size: the answer that comes before any picture has loaded.
    if size.0 > 0 {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(size.0, size.1, image::Rgba([20, 90, 160, 255]))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        for b in blocks.iter_mut().filter(|b| https(&b.src)) {
            b.pixels = CachedImage::new(bytes.get_ref());
        }
    }
    let banner = BannerState {
        blocked: false,
        trusted: false,
        known_sender: false,
        sender: String::new(),
        block_reason: None,
            detail: None,
            authorship: Authorship::Unknown,
        is_junk: false,
        failed_pictures: false,
        enriched_policy: None,
        enrichment_pending: false,
    };
    install_with_banner(w, ui, banner, version(&job.html, &blocks), structured, blocks);
}

#[cfg(test)]
pub(crate) fn render_local(w: &mut crate::workspace::Workspace, ui: &Desktop, html: &str) {
    if let Some(Layout { mut blocks, structured }) = layout(html) {
        let mut cache = Cache::default();
        per_message(|| {
            for b in &mut blocks {
                if !b.src.is_empty() {
                    b.resolve(|src| cache.load(&Value::Null, src, false, ""));
                }
            }
        });
        let has_remote = blocks.iter().any(|b| https(&b.src));
        let banner = BannerState {
            blocked: has_remote,
            trusted: false,
            known_sender: false,
            sender: String::new(),
            block_reason: has_remote.then_some(BlockReason::AskBeforeDownloading),
            detail: None,
            authorship: Authorship::Unknown,
            is_junk: false,
            failed_pictures: blocks.iter().any(|b| b.failed),
            enriched_policy: None,
            enrichment_pending: false,
        };
        install_with_banner(w, ui, banner, version(html, &blocks), structured, blocks);
    }
}

#[cfg(test)]
pub(crate) fn render_local_with_banner(
    w: &mut crate::workspace::Workspace,
    ui: &Desktop,
    html: &str,
    banner: BannerState,
) {
    if let Some(Layout { mut blocks, structured }) = layout(html) {
        let mut cache = Cache::default();
        per_message(|| {
            for b in &mut blocks {
                if !b.src.is_empty() {
                    b.resolve(|src| cache.load(&Value::Null, src, false, ""));
                }
            }
        });
        install_with_banner(w, ui, banner, version(html, &blocks), structured, blocks);
    }
}
pub struct Request {
    pub(crate) prepared: Layout,
    pub account: String,
    pub id: String,
    pub sender: String,
    pub once: bool,
    pub html: String,
    pub files: Value,
    pub policy: PolicyInput,
    pub generation: u64,
    pub picture_generation: u64,
    pub selection: u64,
}
// A synchronous provider or HTTP call may outlive its reader generation.
// Bound abandoned calls and release the dispatcher promptly on navigation.
fn network<T: Send + 'static>(
    stale: impl Fn() -> bool,
    work: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    struct Slot;
    impl Drop for Slot {
        fn drop(&mut self) {
            ACTIVE.fetch_sub(1, Ordering::AcqRel);
        }
    }
    if stale()
        || ACTIVE
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 4).then_some(n + 1)
            })
            .is_err()
    {
        return None;
    }
    let slot = Slot;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let _slot = slot;
            let _ = tx.send(work());
        })
        .ok()?;
    while !stale() {
        match rx.recv_timeout(Duration::from_millis(30)) {
            Ok(answer) => return answer,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    None
}
// Fire-and-forget bounded background fetch for Outlook Graph policy headers
// (`String 0x007D` + `Integer 0x4076`) or native Proton cached messages whose
// `policyEvidenceVersion` is obsolete (Proton has no header-only endpoint, so
// cached bodies display immediately and refresh bounded headers lazily).
// Never blocks initial picture display and never bumps the global policy epoch
// (scoped to this message's exact `(account, id, generation, picture_generation)`
// via `tightened`). Skips re-judging when a one-time "Download pictures" grant
// is active, and reconciles through `install_with_banner`.
/// How long pictures stay quietly blocked while a message's headers are
/// fetched, before the warning its first look found is shown after all.
const EVIDENCE_HOLD: Duration = Duration::from_secs(10);

/// Whether a first look made without the message's headers should wait for
/// them instead of warning.
///
/// Outlook and Proton hand the headers over a moment after the message. Until
/// then nothing says who signed it, so a brand's own tracked link looks like
/// a mismatch. When that link is the only thing against the message, warning
/// at once and clearing the warning a second later would teach the reader to
/// ignore it: the pictures stay blocked with no warning until the headers
/// decide. An account whose server never reports authentication has nothing
/// to wait for and keeps the warning.
fn awaits_evidence(input: &PolicyInput, first: Decision) -> bool {
    if first != Decision::Block(BlockReason::LinkDomainMismatch)
        || input.has_policy_evidence
        || !matches!(
            input.provider,
            ReceivingProvider::Microsoft | ReceivingProvider::Proton
        )
    {
        return false;
    }
    let Some(domain) = address_domain(&input.sender) else {
        return false;
    };
    // Judge the message as if its sender's domain had signed it: anything
    // still suspicious then does not depend on the missing headers.
    let (decision, _) = decide_pictures_with_authorship(
        input,
        &Authorship::Signed(domain),
        |_, _| SenderTrust {
            general: true,
            written: true,
        },
    );
    !matches!(decision, Decision::Block(reason) if reason.ui_code() == "suspicious")
}

/// Returns true while a message is on hold awaiting bounded policy headers
/// (either explicitly held under [`BlockReason::AwaitingEvidence`] via
/// [`awaits_evidence`], or a Microsoft/Proton message whose current-version
/// policy evidence has not arrived yet).
pub(crate) fn is_message_on_hold(input: &PolicyInput) -> bool {
    if !input.has_policy_evidence
        && matches!(
            input.provider,
            ReceivingProvider::Microsoft | ReceivingProvider::Proton
        )
    {
        return true;
    }
    awaits_evidence(input, judge_pictures(input, |_, _| false).decision)
}

/// What headers fetched after a message was shown change about it.
enum LateVerdict {
    /// The message is suspicious: block its pictures and say why.
    Warn(BlockReason, Judgement),
    /// The message was held for these headers and they clear it: judge it
    /// again in full, with the reader's own settings.
    Release,
    /// Nothing to warn about: show what the headers say about its delivery.
    Note(Authorship),
}

/// Judges late headers exactly like a first decision, in both directions, so
/// a late spam verdict never replaces a more specific warning and a warning
/// keeps its detail. Reasons that depend on the reader's own settings are
/// left to the first decision, or to the full second one after a release.
fn late_verdict(refreshed: &PolicyInput, held: bool) -> LateVerdict {
    let verdict = judge_pictures(refreshed, |_, _| true);
    match verdict.decision {
        Decision::Block(reason) if reason.ui_code() == "suspicious" => {
            LateVerdict::Warn(reason, verdict)
        }
        _ if held => LateVerdict::Release,
        _ => LateVerdict::Note(verdict.authorship),
    }
}

/// Ends a hold without headers: shows the warning the first look found.
#[allow(clippy::too_many_arguments)]
fn show_held_warning(
    ui: &slint::Weak<Desktop>,
    epoch: &Arc<AtomicU64>,
    generation: u64,
    picture_epoch: &Arc<AtomicU64>,
    picture_generation: u64,
    account: &str,
    id: &str,
    detail: WarningDetail,
) {
    let (epoch, picture_epoch) = (epoch.clone(), picture_epoch.clone());
    let (account, id) = (account.to_owned(), id.to_owned());
    let _ = ui.upgrade_in_event_loop(move |ui| {
        if epoch.load(Ordering::Acquire) != generation
            || picture_epoch.load(Ordering::Acquire) != picture_generation
        {
            return;
        }
        crate::with_state(|w| {
            if w.current().id != account
                || w.selected_id() != id
                || w.section != "Mail"
                || w.detail_pending()
            {
                return;
            }
            if ui.get_picture_block_reason() == BlockReason::AwaitingEvidence.ui_code() {
                set_picture_reason(&ui, Some(BlockReason::LinkDomainMismatch), Some(detail));
            }
        });
    });
}

/// Spawns bounded background policy-header enrichment for an open Microsoft/Proton
/// message that has no picture job (plain-text or unlayoutable HTML) and lacks current
/// `policyEvidenceVersion`, so the reading pane holds avatar lookups until real headers
/// arrive and then reconciles via `Workspace::on_policy_enrichment_settled`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_policy_headers_enrichment_for_detail(
    store: Arc<Store>,
    ui: slint::Weak<Desktop>,
    epoch: Arc<AtomicU64>,
    generation: u64,
    picture_epoch: Arc<AtomicU64>,
    picture_generation: u64,
    provider: ReceivingProvider,
    account: String,
    id: String,
    sender: String,
    folder_role: String,
    check_html: String,
) -> bool {
    spawn_policy_headers_fetch(
        store,
        ui,
        epoch,
        generation,
        picture_epoch,
        picture_generation,
        provider,
        account,
        id,
        sender,
        folder_role,
        String::new(),
        check_html,
        Value::Null,
        false,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        None,
    )
}

#[cfg(test)]
type PolicySettlementCb = Box<dyn FnOnce(&mut crate::workspace::Workspace, &Desktop) + Send>;

#[cfg(test)]
static POLICY_SETTLEMENT_SINKS: std::sync::LazyLock<
    Mutex<std::collections::HashMap<usize, mpsc::Sender<PolicySettlementCb>>>,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
pub(crate) struct PolicySettlementSinkGuard {
    store_ptr: usize,
}

#[cfg(test)]
impl Drop for PolicySettlementSinkGuard {
    fn drop(&mut self) {
        POLICY_SETTLEMENT_SINKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.store_ptr);
    }
}

/// Captures the exact production UI-thread settlement closures emitted by
/// `spawn_policy_headers_fetch` for `store` when running under Slint's headless
/// `init_no_event_loop()` test backend (where `upgrade_in_event_loop` has no loop).
#[cfg(test)]
pub(crate) fn install_policy_settlement_sink_for_test(
    store: &Arc<Store>,
) -> (mpsc::Receiver<PolicySettlementCb>, PolicySettlementSinkGuard) {
    let store_ptr = Arc::as_ptr(store) as usize;
    let (tx, rx) = mpsc::channel();
    POLICY_SETTLEMENT_SINKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(store_ptr, tx);
    (rx, PolicySettlementSinkGuard { store_ptr })
}

struct PolicyFetchJob {
    store: Arc<Store>,
    ui: slint::Weak<Desktop>,
    epoch: Arc<AtomicU64>,
    generation: u64,
    picture_epoch: Arc<AtomicU64>,
    picture_generation: u64,
    provider: ReceivingProvider,
    account: String,
    id: String,
    sender: String,
    folder_role: String,
    picture_html: String,
    check_html: String,
    files: Value,
    has_one_time_grant: bool,
    tightened: Arc<std::sync::atomic::AtomicBool>,
    held: Option<WarningDetail>,
}

type PolicyInflightKey = (usize, String, String, u64);

#[derive(Default)]
struct PolicyFetchState {
    active: usize,
    inflight: std::collections::HashSet<PolicyInflightKey>,
    /// Latest queued job per `store_ptr` while all 4 global worker slots are saturated.
    pending: std::collections::HashMap<usize, PolicyFetchJob>,
}

static POLICY_FETCH_POOL: std::sync::LazyLock<Mutex<PolicyFetchState>> =
    std::sync::LazyLock::new(|| Mutex::new(PolicyFetchState::default()));

#[cfg(test)]
pub(crate) struct PolicyPoolTestLock(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

/// Serializes tests that saturate or inspect the global `POLICY_FETCH_POOL` and waits until
/// any prior background enrichment threads have released their slots.
#[cfg(test)]
pub(crate) fn lock_policy_fetch_pool_for_test() -> PolicyPoolTestLock {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let idle = {
            let pool = POLICY_FETCH_POOL.lock().unwrap_or_else(|e| e.into_inner());
            pool.active == 0 && pool.pending.is_empty()
        };
        if idle {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    PolicyPoolTestLock(guard)
}

struct PolicySlot {
    key: PolicyInflightKey,
    started: bool,
}

impl Drop for PolicySlot {
    fn drop(&mut self) {
        let next = {
            let mut pool = POLICY_FETCH_POOL.lock().unwrap_or_else(|e| e.into_inner());
            pool.inflight.remove(&self.key);
            pool.active = pool.active.saturating_sub(1);
            if self.started && pool.active < 4 {
                let stale_or_dup: Vec<usize> = pool
                    .pending
                    .iter()
                    .filter(|(&sp, j)| {
                        j.epoch.load(Ordering::Acquire) != j.generation
                            || pool.inflight.contains(&(
                                sp,
                                j.account.clone(),
                                j.id.clone(),
                                j.generation,
                            ))
                    })
                    .map(|(&sp, _)| sp)
                    .collect();
                for sp in stale_or_dup {
                    pool.pending.remove(&sp);
                }
                let next_store = if pool.pending.contains_key(&self.key.0) {
                    Some(self.key.0)
                } else {
                    pool.pending.keys().next().copied()
                };
                next_store.and_then(|sp| {
                    let job = pool.pending.remove(&sp)?;
                    let key = (sp, job.account.clone(), job.id.clone(), job.generation);
                    pool.active += 1;
                    pool.inflight.insert(key.clone());
                    Some((job, key))
                })
            } else {
                None
            }
        };
        if let Some((job, key)) = next {
            let _ = launch_policy_fetch_job(
                job,
                PolicySlot {
                    key,
                    started: false,
                },
            );
        }
    }
}

/// Starts the fetch (or queues the latest valid generation if all 4 worker slots are saturated)
/// and reports whether it started or was queued. `held` is the warning a first look found and
/// is holding back for these headers; it is shown if they do not arrive within [`EVIDENCE_HOLD`]
/// or cannot be fetched.
#[allow(clippy::too_many_arguments)]
fn spawn_policy_headers_fetch(
    store: Arc<Store>,
    ui: slint::Weak<Desktop>,
    epoch: Arc<AtomicU64>,
    generation: u64,
    picture_epoch: Arc<AtomicU64>,
    picture_generation: u64,
    provider: ReceivingProvider,
    account: String,
    id: String,
    sender: String,
    folder_role: String,
    picture_html: String,
    check_html: String,
    files: Value,
    has_one_time_grant: bool,
    tightened: Arc<std::sync::atomic::AtomicBool>,
    held: Option<WarningDetail>,
) -> bool {
    if epoch.load(Ordering::Acquire) != generation {
        return false;
    }
    let store_ptr = Arc::as_ptr(&store) as usize;
    let inflight_key = (store_ptr, account.clone(), id.clone(), generation);
    let job = PolicyFetchJob {
        store,
        ui,
        epoch,
        generation,
        picture_epoch,
        picture_generation,
        provider,
        account,
        id,
        sender,
        folder_role,
        picture_html,
        check_html,
        files,
        has_one_time_grant,
        tightened,
        held,
    };
    {
        let mut pool = POLICY_FETCH_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.inflight.contains(&inflight_key) {
            return false;
        }
        if pool.active < 4 {
            pool.active += 1;
            pool.inflight.insert(inflight_key.clone());
            if pool.pending.get(&store_ptr).is_some_and(|p| {
                p.epoch.load(Ordering::Acquire) != p.generation || p.generation <= generation
            }) {
                pool.pending.remove(&store_ptr);
            }
        } else {
            // Saturated: queue the latest valid generation for this store so it starts
            // automatically when any active slot frees up.
            pool.pending
                .retain(|_, j| j.epoch.load(Ordering::Acquire) == j.generation);
            pool.pending.insert(store_ptr, job);
            return true;
        }
    }
    launch_policy_fetch_job(
        job,
        PolicySlot {
            key: inflight_key,
            started: false,
        },
    )
}

fn launch_policy_fetch_job(job: PolicyFetchJob, slot: PolicySlot) -> bool {
    std::thread::Builder::new()
        .spawn(move || {
            let mut slot = slot;
            slot.started = true;
            let _slot = slot;
            let PolicyFetchJob {
                store,
                ui,
                epoch,
                generation,
                picture_epoch,
                picture_generation,
                provider,
                account,
                id,
                sender,
                folder_role,
                picture_html,
                check_html,
                files,
                has_one_time_grant,
                tightened,
                held,
            } = job;
            let _hold = store.holders.hold(crate::holders::Holder::MailReader);
            if epoch.load(Ordering::Acquire) != generation {
                return;
            }
            #[cfg(test)]
            let store_ptr = Arc::as_ptr(&store) as usize;
            let settle_ui = ui.clone();
        let dispatch_settlement =
            move |settle: Box<dyn FnOnce(&mut crate::workspace::Workspace, &Desktop) + Send>| {
                #[cfg(test)]
                {
                    let tx = POLICY_SETTLEMENT_SINKS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&store_ptr)
                        .cloned();
                    if let Some(tx) = tx {
                        let _ = tx.send(settle);
                        return;
                    }
                }
                let _ = settle_ui.upgrade_in_event_loop(move |ui| {
                    crate::with_state(|w| settle(w, &ui));
                });
            };
        let mut held = held;
        let was_held = held.is_some();
        let (answered, answer) = mpsc::channel();
        let fetching = {
            let (store, account, id, epoch) =
                (store.clone(), account.clone(), id.clone(), epoch.clone());
            std::thread::Builder::new().spawn(move || {
                let found =
                    crate::jobs::policy_headers(&store, &account, &id, (&epoch, generation)).ok();
                let _ = answered.send(found);
            })
        };
        let mut updated = None;
        if fetching.is_ok() {
            updated = if was_held {
                match answer.recv_timeout(EVIDENCE_HOLD) {
                    Ok(found) => found,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(detail) = held.take() {
                            show_held_warning(
                                &ui,
                                &epoch,
                                generation,
                                &picture_epoch,
                                picture_generation,
                                &account,
                                &id,
                                detail,
                            );
                        }
                        // Late headers still re-judge the message, both ways.
                        answer.recv().ok().flatten()
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => None,
                }
            } else {
                answer.recv().ok().flatten()
            };
        }
        if epoch.load(Ordering::Acquire) != generation {
            return;
        }
        let Some(map) = updated.as_ref().and_then(Value::as_object) else {
            // No headers will come, so the first look stands.
            if let Some(detail) = held.take() {
                show_held_warning(
                    &ui,
                    &epoch,
                    generation,
                    &picture_epoch,
                    picture_generation,
                    &account,
                    &id,
                    detail,
                );
            }
            dispatch_settlement(Box::new(move |w, ui| {
                if epoch.load(Ordering::Acquire) != generation {
                    return;
                }
                if w.current().id == account
                    && w.selected_id() == id
                    && w.section == "Mail"
                    && !w.detail_pending()
                {
                    w.on_policy_enrichment_settled(ui, false);
                }
            }));
            return;
        };
        let mut refreshed = policy_input_from_map(
            &account,
            map,
            (!folder_role.is_empty()).then_some(folder_role.as_str()),
            provider,
            &check_html,
        );
        refreshed.picture_html = picture_html.clone();
        refreshed.own_domain = store.account_domain(&account).ok().flatten().unwrap_or_default();
        refreshed.own_tenant = store.account_tenant(&account).ok().flatten();
        refreshed.own_addresses = store.own_addresses(&account).unwrap_or_default();
        let mut reconciled = serde_json::Map::new();
        for field in POLICY_EVIDENCE_FIELDS.into_iter().chain(crate::rules::LOOP_HEADER_FIELDS) {
            if let Some(v) = map.get(field) {
                reconciled.insert(field.to_owned(), v.clone());
            }
        }
        let still_same_picture_gen =
            picture_epoch.load(Ordering::Acquire) == picture_generation;
        let (mut tightened_reason, mut release, mut note) = (None, false, None);
        if !has_one_time_grant && still_same_picture_gen {
            match late_verdict(&refreshed, was_held) {
                LateVerdict::Warn(reason, verdict) => tightened_reason = Some((reason, verdict)),
                LateVerdict::Release => release = true,
                LateVerdict::Note(authorship) => note = Some(authorship),
            }
        }
        let mut tightened_warning: Option<(BlockReason, Judgement)> = None;
        let tightened_render = tightened_reason.and_then(|(reason, verdict)| {
            // Cancel only this message's active picture job, never another message's.
            tightened.store(true, Ordering::Release);
            let Some(Layout {
                mut blocks,
                structured,
            }) = (!picture_html.is_empty()).then(|| layout(&picture_html)).flatten()
            else {
                // Message has no picture layout (e.g. plain-text or image-free HTML):
                // preserve the warning and authorship verdict independently of layout.
                tightened_warning = Some((reason, verdict));
                return None;
            };
            let mut cache = Cache::default();
            per_message(|| {
                for b in &mut blocks {
                    if !b.src.is_empty() {
                        b.resolve(|src| cache.load(&files, src, false, ""));
                    }
                }
            });
            let ver = version(&picture_html, &blocks);
            Some((reason, verdict, ver, structured, blocks))
        });
        dispatch_settlement(Box::new(move |w, ui| {
            if epoch.load(Ordering::Acquire) != generation {
                return;
            }
            if w.current().id != account
                || w.selected_id() != id
                || w.section != "Mail"
                || w.detail_pending()
            {
                return;
            }
            let same_pictures = picture_epoch.load(Ordering::Acquire) == picture_generation;
            if same_pictures {
                if let Some((reason, verdict, ver, structured, blocks)) = tightened_render {
                    install_with_banner(
                        w,
                        ui,
                        BannerState {
                            blocked: true,
                            trusted: false,
                            known_sender: !sender.is_empty(),
                            sender,
                            block_reason: Some(reason),
                            detail: verdict.detail,
                            authorship: verdict.authorship,
                            is_junk: false,
                            failed_pictures: false,
                            enriched_policy: Some(Value::Object(reconciled)),
                            enrichment_pending: false,
                        },
                        ver,
                        structured,
                        blocks,
                    );
                    w.reprobe_bimi_message(&account, &id, ui);
                    return;
                }
                if let Some((reason, verdict)) = tightened_warning {
                    apply_late_warning_without_layout(
                        w,
                        ui,
                        &sender,
                        reason,
                        verdict,
                        reconciled,
                    );
                    w.reprobe_bimi_message(&account, &id, ui);
                    return;
                }
            }
            if let Some(selected) = w.selected.as_object_mut() {
                for (k, v) in reconciled {
                    selected.insert(k, v);
                }
            }
            w.sync_unsubscribe(ui);
            w.reprobe_bimi_message(&account, &id, ui);
            if !same_pictures {
                return;
            }
            if release {
                // The headers are cached now, so reading the message again
                // judges it in full and loads what it may.
                w.rejudge_pictures(ui);
            } else {
                if let Some(authorship) = note {
                    set_authorship_note(ui, &authorship, &sender);
                }
                w.on_policy_enrichment_settled(ui, true);
            }
        }));
    })
    .is_ok()
}

#[cfg(test)]
static BEFORE_FINAL_CANCEL_HOOKS: std::sync::LazyLock<
    Mutex<std::collections::HashMap<String, Box<dyn FnOnce() + Send>>>,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

enum PermissionOp {
    Pictures(String, String, bool),
    #[cfg(test)]
    BlockSender(String, String, bool),
}

#[derive(Clone, PartialEq, Eq)]
struct ActiveGrant {
    selection: u64,
    account: String,
    id: String,
    sender: String,
    folder: String,
    folder_role: String,
    base_decision: Decision,
}

#[derive(Clone)]
pub struct Worker {
    changes: mpsc::Sender<PermissionOp>,
    pending: Arc<Mutex<Option<Request>>>,
    wake: mpsc::SyncSender<()>,
}
impl Worker {
    pub fn new(
        store: Arc<Store>,
        ui: slint::Weak<Desktop>,
        epoch: Arc<AtomicU64>,
        picture_epoch: Arc<AtomicU64>,
    ) -> (Self, std::thread::JoinHandle<()>) {
        Self::start_with_epochs_and_enrichment(
            store,
            ui,
            epoch,
            picture_epoch,
            None,
            |_, _, _| {},
        )
    }
    #[cfg(test)]
    fn start(
        store: Arc<Store>,
        ui: slint::Weak<Desktop>,
        epoch: Arc<AtomicU64>,
        download: fn(&str) -> Option<Vec<u8>>,
        completed: impl Fn(bool, bool) + Send + 'static,
    ) -> (Self, std::thread::JoinHandle<()>) {
        Self::start_with_epochs(
            store,
            ui,
            epoch,
            Arc::new(AtomicU64::new(0)),
            download,
            completed,
        )
    }
    #[cfg(test)]
    pub(crate) fn start_with_banner_sink(
        store: Arc<Store>,
        ui: slint::Weak<Desktop>,
        epoch: Arc<AtomicU64>,
        picture_epoch: Arc<AtomicU64>,
        on_banner: impl Fn(bool, bool, bool) + Send + 'static,
    ) -> (Self, std::thread::JoinHandle<()>) {
        Self::start_with_epochs_and_enrichment(store, ui, epoch, picture_epoch, Some(|_| None), on_banner)
    }
    fn start_with_epochs(
        store: Arc<Store>,
        ui: slint::Weak<Desktop>,
        epoch: Arc<AtomicU64>,
        picture_epoch: Arc<AtomicU64>,
        download: fn(&str) -> Option<Vec<u8>>,
        completed: impl Fn(bool, bool) + Send + 'static,
    ) -> (Self, std::thread::JoinHandle<()>) {
        Self::start_with_epochs_and_enrichment(
            store,
            ui,
            epoch,
            picture_epoch,
            Some(download),
            move |blocked, failed, _| completed(blocked, failed),
        )
    }
    fn start_with_epochs_and_enrichment(
        store: Arc<Store>,
        ui: slint::Weak<Desktop>,
        epoch: Arc<AtomicU64>,
        picture_epoch: Arc<AtomicU64>,
        download: Option<fn(&str) -> Option<Vec<u8>>>,
        completed: impl Fn(bool, bool, bool) + Send + 'static,
    ) -> (Self, std::thread::JoinHandle<()>) {
        let pending = Arc::new(Mutex::new(None::<Request>));
        let next = pending.clone();
        let (changes, permissions) = mpsc::channel::<PermissionOp>();
        let (wake, rx) = mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || {
            let _hold = store.holders.hold(crate::holders::Holder::MailReader);
            let mut cache = Cache::default();
            // One-time grant applies ONLY to the currently viewed message while its
            // classification stays unchanged; navigation or reclassification drops it.
            let mut active_grant: Option<ActiveGrant> = None;
            // A failed revoke or capacity-full block must keep denying in memory for this session.
            let mut denied = std::collections::HashSet::new();
            #[allow(unused_mut)]
            let mut denied_blocked_senders: std::collections::HashSet<(String, String)> =
                std::collections::HashSet::new();
            while rx.recv().is_ok() {
                let job = next.lock().unwrap().take();
                // Take the replaceable job first. All changes queued before it
                // must be committed even if navigation has already cancelled it.
                for op in permissions.try_iter() {
                    match op {
                        PermissionOp::Pictures(account, sender, allow) => {
                            let folded = crate::rules::fold_address_raw(&sender);
                            if !allow {
                                if active_grant.as_ref().is_some_and(|g| {
                                    g.account == account
                                        && crate::rules::fold_address_raw(&g.sender) == folded
                                }) {
                                    active_grant = None;
                                }
                            }
                            let raw = crate::junk::RawSender::new(&sender);
                            let result = store.picture_permission_raw(&account, raw, Some(allow));
                            let key = (account, folded);
                            let error = match result {
                                Ok(saved) if saved == allow => {
                                    denied.remove(&key);
                                    continue;
                                }
                                Ok(_) => {
                                    crate::i18n::tr("Check the sender address or the 1024-sender limit.").to_owned()
                                }
                                Err(e) => e.to_string(),
                            };
                            if !allow {
                                denied.insert(key);
                            }
                            let _ = ui.upgrade_in_event_loop(move |ui| {
                                ui.set_status(
                                    crate::i18n::tr1("Could not save picture permission. {}", &error).into(),
                                );
                            });
                        }
                        #[cfg(test)]
                        PermissionOp::BlockSender(account, sender, blocked) => {
                            let folded = crate::rules::fold_address_raw(&sender);
                            if blocked {
                                if active_grant.as_ref().is_some_and(|g| {
                                    g.account == account
                                        && crate::rules::fold_address_raw(&g.sender) == folded
                                }) {
                                    active_grant = None;
                                }
                            }
                            let raw = crate::junk::RawSender::new(&sender);
                            let result = store.set_blocked_sender_raw(&account, raw, blocked);
                            let key = (account, folded);
                            let error = match result {
                                Ok(saved) if saved == blocked => {
                                    denied_blocked_senders.remove(&key);
                                    continue;
                                }
                                Ok(_) => "Could not update blocked senders list.".to_owned(),
                                Err(e) => e.to_string(),
                            };
                            if blocked {
                                denied_blocked_senders.insert(key);
                            }
                            let _ = ui.upgrade_in_event_loop(move |ui| {
                                ui.set_status(
                                    format!("Could not update blocked senders. {error}").into(),
                                );
                            });
                        }
                    }
                }
                let Some(mut job) = job else { continue };
                // T2: keep job.sender raw (never lowercase before trust/block checks).
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let generation = job.generation;
                    let picture_generation = job.picture_generation;
                    let policy_epoch_at_start = store.picture_policy_epoch();
                    let tightened = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let stale = || {
                        epoch.load(Ordering::Acquire) != generation
                            || picture_epoch.load(Ordering::Acquire) != picture_generation
                            || store.picture_policy_epoch() != policy_epoch_at_start
                            || tightened.load(Ordering::Acquire)
                    };
                    if stale() {
                        return;
                    }
                    let page = job.prepared.page();
                    let Layout { mut blocks, structured } = job.prepared;
                    let has_remote = blocks.iter().any(|b| https(&b.src));
                    let mut policy_once = false;
                    let mut explicitly_allowed_sender = false;
                    let mut own_mail_folder = false;
                    let (
                        allowed,
                        blocked,
                        trusted,
                        block_reason,
                        detail,
                        authorship,
                        enrichment_spawned,
                    ) = if !has_remote
                    {
                        // Short-circuit before any policy or DB lookups when the message has no
                        // remote HTTPS images (only inline cid:/data: images may still decode).
                        if active_grant.as_ref().is_some_and(|g| {
                            g.selection != job.selection
                                || g.account != job.account
                                || g.id != job.id
                        }) {
                            active_grant = None;
                        }
                        let in_junk_folder = is_junk_folder(
                            &job.policy.folder,
                            &job.policy.folder_role,
                            job.policy.provider,
                        );
                        let junk = in_junk_folder
                            || (!job.policy.not_junk_override
                                && is_hard_junk(
                                    job.policy.is_junk,
                                    &job.policy.folder,
                                    &job.policy.folder_role,
                                    job.policy.provider,
                                    &job.policy.labels,
                                ));
                        let mut policy = job.policy.clone();
                        policy.account = job.account.clone();
                        policy.sender = job.sender.clone();
                        if policy.html.is_empty() {
                            policy.html = job.html.clone();
                        }
                        policy.folder_role_source = store
                            .folder_role_source(&job.account, &policy.folder)
                            .unwrap_or(RoleSource::NameInferred);
                        if policy.own_addresses.is_empty() {
                            policy.own_addresses = store.own_addresses(&job.account).unwrap_or_default();
                        }
                        policy.own_sender = is_own_sender(&policy.sender, &policy.own_addresses);
                        let own =
                            policy.own_sender && is_own_mail_role(&policy.folder_role, policy.folder_role_source);
                        let auth = if junk {
                            Authorship::Unknown
                        } else {
                            authorship(&policy)
                        };
                        let fetch_evidence = !junk
                            && !own
                            && matches!(
                                policy.provider,
                                ReceivingProvider::Microsoft | ReceivingProvider::Proton
                            )
                            && !policy.has_policy_evidence
                            && (store.show_contact_photos().unwrap_or(true)
                                || store.files_await_headers(&job.account, &job.id))
                            && !stale();
                        let enrichment_spawned = if fetch_evidence {
                            spawn_policy_headers_fetch(
                                store.clone(),
                                ui.clone(),
                                epoch.clone(),
                                generation,
                                picture_epoch.clone(),
                                picture_generation,
                                policy.provider,
                                job.account.clone(),
                                job.id.clone(),
                                job.sender.clone(),
                                policy.folder_role.clone(),
                                job.html.clone(),
                                policy.html.clone(),
                                job.files.clone(),
                                false,
                                tightened.clone(),
                                None,
                            )
                        } else {
                            false
                        };
                        (
                            false,
                            false,
                            false,
                            junk.then_some(BlockReason::Junk),
                            None,
                            auth,
                            enrichment_spawned,
                        )
                    } else {
                        let mut read_error = None::<String>;
                        let mut report_err = |e: Box<dyn std::error::Error>| {
                            if read_error.is_none() {
                                read_error =
                                    Some(crate::i18n::tr1("Could not read picture permission. {}", &e));
                            }
                        };
                        let key_pair = (job.account.clone(), job.sender.clone());
                        let explicitly_allowed = !denied.contains(&key_pair)
                            && !denied_blocked_senders.contains(&key_pair)
                            && store
                                .pictures_allowed(&job.account, &job.sender, false)
                                .unwrap_or_else(|e| {
                                    report_err(e);
                                    false
                                });
                        explicitly_allowed_sender = explicitly_allowed;
                        let (junk_senders, junk_read_failed) = match store.junk_senders(&job.account)
                        {
                            Ok(senders) => (senders, false),
                            Err(e) => {
                                report_err(e);
                                (crate::junk::Senders::default(), true)
                            }
                        };
                        // A failed store read must NOT fabricate a blocked-sender or
                        // picture-blocked classification; preserve independently established
                        // in-memory denials and report the read error.
                        let sender_blocked = denied_blocked_senders.contains(&key_pair)
                            || (!junk_read_failed && junk_senders.is_blocked(&job.sender));
                        let picture_blocked = denied.contains(&key_pair)
                            || store
                                .is_picture_blocked(&job.account, &job.sender)
                                .unwrap_or_else(|e| {
                                    report_err(e);
                                    false
                                });
                        let ask_before = store.ask_before_pictures().unwrap_or_else(|e| {
                            report_err(e);
                            false
                        });
                        let ask_unknown = store.ask_pictures_unknown_senders().unwrap_or_else(|e| {
                            report_err(e);
                            false
                        });
                        let mut policy = job.policy.clone();
                        policy.account = job.account.clone();
                        policy.sender = job.sender.clone();
                        if policy.html.is_empty() {
                            policy.html = job.html.clone();
                        }
                        if policy.picture_html.is_empty() {
                            policy.picture_html = job.html.clone();
                            policy.page = page;
                        }
                        policy.once = false;
                        policy.sender_blocked = sender_blocked;
                        policy.picture_blocked = picture_blocked;
                        policy.ask_before_downloading = ask_before;
                        policy.ask_before_unknown_senders = ask_unknown;
                        policy.folder_role_source = store
                            .folder_role_source(&job.account, &policy.folder)
                            .unwrap_or(RoleSource::NameInferred);
                        if policy.own_addresses.is_empty() {
                            policy.own_addresses = store.own_addresses(&job.account).unwrap_or_default();
                        }
                        policy.own_sender = is_own_sender(&policy.sender, &policy.own_addresses);

                        let hard_junk = is_junk_folder(
                            &policy.folder,
                            &policy.folder_role,
                            policy.provider,
                        ) || (!policy.not_junk_override
                            && is_hard_junk(
                                policy.is_junk,
                                &policy.folder,
                                &policy.folder_role,
                                policy.provider,
                                &policy.labels,
                            ));
                        own_mail_folder = policy.own_sender
                            && is_own_mail_role(&policy.folder_role, policy.folder_role_source);

                        let Judgement {
                            decision: base_decision,
                            detail,
                            authorship,
                            tracking_picture: _,
                        } = judge_pictures_with_trust(&policy, |acct, addr| {
                            let raw_addr = crate::junk::RawSender::new(addr);
                            if raw_addr.trust_key().is_none() {
                                return SenderTrust {
                                    general: false,
                                    written: false,
                                };
                            }
                            let k = (acct.to_owned(), addr.to_owned());
                            if denied.contains(&k) || denied_blocked_senders.contains(&k) {
                                return SenderTrust {
                                    general: false,
                                    written: false,
                                };
                            }
                            let written = explicitly_allowed
                                || store.is_correspondent(acct, addr).unwrap_or_else(|e| {
                                    report_err(e);
                                    false
                                });
                            let general = written
                                || (!junk_read_failed && junk_senders.sender_may_be_trusted(raw_addr))
                                || store.is_contact(acct, addr).unwrap_or_else(|e| {
                                    report_err(e);
                                    false
                                });
                            SenderTrust { general, written }
                        });

                        // Drop any prior grant whenever selection lifetime advances OR classification changes.
                        let current_grant = ActiveGrant {
                            selection: job.selection,
                            account: job.account.clone(),
                            id: job.id.clone(),
                            sender: job.sender.clone(),
                            folder: policy.folder.clone(),
                            folder_role: policy.folder_role.clone(),
                            base_decision,
                        };
                        let hard_blocked = matches!(
                            base_decision,
                            Decision::Block(BlockReason::Junk | BlockReason::BlockedSender)
                        );
                        if active_grant.as_ref() != Some(&current_grant) {
                            active_grant = None;
                        }
                        if job.once && !hard_blocked {
                            active_grant = Some(current_grant.clone());
                        }
                        policy.once = active_grant.as_ref() == Some(&current_grant);
                        policy_once = policy.once;

                        // For Outlook/Graph mail synced without transport headers and cached native
                        // Proton mail with obsolete policyEvidenceVersion, fetch bounded policy
                        // headers asynchronously in the background (never blocking initial
                        // rendering). Scoped to this exact `(account, id, generation)` and skips
                        // re-judging when a one-time "Download pictures" grant is active.
                        let fetch_evidence = !hard_junk
                            && !sender_blocked
                            && !own_mail_folder
                            && matches!(
                                policy.provider,
                                ReceivingProvider::Microsoft | ReceivingProvider::Proton
                            )
                            && !policy.has_policy_evidence
                            && !stale();
                        // A warning those headers may yet clear waits for them.
                        let hold =
                            fetch_evidence && !policy.once && awaits_evidence(&policy, base_decision);
                        let mut detail = detail;
                        let mut held = false;
                        let mut enrichment_spawned = false;
                        if fetch_evidence {
                            enrichment_spawned = spawn_policy_headers_fetch(
                                store.clone(),
                                ui.clone(),
                                epoch.clone(),
                                generation,
                                picture_epoch.clone(),
                                picture_generation,
                                policy.provider,
                                job.account.clone(),
                                job.id.clone(),
                                job.sender.clone(),
                                policy.folder_role.clone(),
                                job.html.clone(),
                                policy.html.clone(),
                                job.files.clone(),
                                policy_once,
                                tightened.clone(),
                                if hold { detail.clone() } else { None },
                            );
                            held = hold && enrichment_spawned;
                        }

                        let decision = if policy.once && !hard_blocked {
                            Decision::Allow
                        } else if held {
                            detail = None;
                            Decision::Block(BlockReason::AwaitingEvidence)
                        } else {
                            base_decision
                        };
                        if let Some(error) = read_error {
                            let _ = ui.upgrade_in_event_loop(move |ui| ui.set_status(error.into()));
                        }
                        let allowed = matches!(decision, Decision::Allow);
                        let blocked = !allowed;
                        let block_reason = match decision {
                            Decision::Block(r) => Some(r),
                            Decision::Allow => None,
                        };
                        let trusted = explicitly_allowed && allowed;
                        (
                            allowed,
                            blocked,
                            trusted,
                            block_reason,
                            detail,
                            authorship,
                            enrichment_spawned,
                        )
                    };
                    // Old Outlook attachment caches may predate Content-ID.
                    if blocks.iter().any(|b| {
                        b.src
                            .get(..4)
                            .is_some_and(|p| p.eq_ignore_ascii_case("cid:"))
                            && cid(&job.files, &b.src).is_none()
                    }) && !stale()
                    {
                        let (store, account, id) =
                            (store.clone(), job.account.clone(), job.id.clone());
                        let selection = epoch.clone();
                        if let Some(Value::Array(mut files)) = network(stale, move || {
                            crate::jobs::inline_pictures(
                                &store,
                                &account,
                                &id,
                                (&selection, generation),
                            )
                            .ok()
                        }) {
                            if let Some(existing) = job.files.as_array_mut() {
                                existing.append(&mut files);
                            } else {
                                job.files = Value::Array(files);
                            }
                        }
                    }
                    let mut html_tracker_set =
                        crate::privacy::tracking_picture_urls_in_html(&job.html);
                    if !job.policy.picture_html.is_empty() {
                        html_tracker_set.extend(crate::privacy::tracking_picture_urls_in_html(
                            &job.policy.picture_html,
                        ));
                    }
                    if !job.policy.html.is_empty() {
                        html_tracker_set
                            .extend(crate::privacy::tracking_picture_urls_in_html(&job.policy.html));
                    }
                    let html_trackers = Arc::new(html_tracker_set);
                    let is_html_tracker = |src: &str| -> bool {
                        let trimmed = src.trim();
                        https(trimmed)
                            && (crate::privacy::is_tracker_url(trimmed)
                                || html_trackers.contains(trimmed))
                    };
                    let block_trackers_at_start =
                        store.block_tracking_pictures().unwrap_or(true);
                    let mut blocked_tracker_indices = std::collections::HashSet::new();
                    let start = std::time::Instant::now();
                    per_message(|| {
                        for (block_idx, block) in blocks.iter_mut().enumerate() {
                            if stale() || start.elapsed() > Duration::from_secs(15) {
                                break;
                            }
                            if !block.src.is_empty() {
                                let tracker_tag = is_html_tracker(&block.src);
                                if tracker_tag && block_trackers_at_start {
                                    blocked_tracker_indices.insert(block_idx);
                                    continue;
                                }
                                let html_trackers_inner = html_trackers.clone();
                                block.resolve(|src| {
                                    cache.load_with(&job.files, src, allowed, &job.account, || {
                                        if stale() {
                                            return None;
                                        }
                                        let src = src.to_owned();
                                        let st = store.clone();
                                        let ep = epoch.clone();
                                        let pic_ep = picture_epoch.clone();
                                        let tight = tightened.clone();
                                        let acct = job.account.clone();
                                        let sndr = job.sender.clone();
                                        let ui_err = ui.clone();
                                        let http_err_reported =
                                            Arc::new(std::sync::atomic::AtomicBool::new(false));
                                        network(stale, move || {
                                            let cancelled_now = || {
                                                ep.load(Ordering::Acquire) != generation
                                                    || pic_ep.load(Ordering::Acquire)
                                                        != picture_generation
                                                    || st.picture_policy_epoch()
                                                        != policy_epoch_at_start
                                                    || tight.load(Ordering::Acquire)
                                            };
                                            let report_http_err = |e: Box<dyn std::error::Error>| {
                                                if !http_err_reported.swap(true, Ordering::AcqRel) {
                                                    let msg = e.to_string();
                                                    let _ = ui_err.upgrade_in_event_loop(move |ui| {
                                                        ui.set_status(msg.into());
                                                    });
                                                }
                                            };
                                            // Recheck generation and live authorization inside the
                                            // spawned closure right before the HTTP request, using
                                            // the same consent and read-error rules as `Worker`.
                                            if cancelled_now() {
                                                return None;
                                            }
                                            let trimmed_src = src.trim();
                                            if (tracker_tag
                                                || crate::privacy::is_tracker_url(trimmed_src)
                                                || html_trackers_inner.contains(trimmed_src))
                                                && st.block_tracking_pictures().unwrap_or(true)
                                            {
                                                return None;
                                            }
                                            match st.junk_senders(&acct) {
                                                Ok(s) if s.is_blocked(&sndr) => return None,
                                                Ok(_) => {}
                                                Err(e) => report_http_err(e),
                                            }
                                            if !policy_once {
                                                match st.is_picture_blocked(&acct, &sndr) {
                                                    Ok(true) => return None,
                                                    Ok(false) => {}
                                                    Err(e) => report_http_err(e),
                                                }
                                                let ask_all = st
                                                    .ask_before_pictures()
                                                    .unwrap_or_else(|e| {
                                                        report_http_err(e);
                                                        false
                                                    });
                                                let ask_unknown = st
                                                    .ask_pictures_unknown_senders()
                                                    .unwrap_or_else(|e| {
                                                        report_http_err(e);
                                                        false
                                                    });
                                                if (ask_all || ask_unknown)
                                                    && !own_mail_folder
                                                    && !explicitly_allowed_sender
                                                {
                                                    if ask_unknown {
                                                        let written = st
                                                            .is_correspondent(&acct, &sndr)
                                                            .unwrap_or_else(|e| {
                                                                report_http_err(e);
                                                                false
                                                            });
                                                        if !written {
                                                            return None;
                                                        }
                                                    }
                                                    if ask_all {
                                                        let trusted = st
                                                            .trusted_sender_non_picture(&acct, &sndr)
                                                            .unwrap_or_else(|e| {
                                                                report_http_err(e);
                                                                false
                                                            });
                                                        if !trusted {
                                                            return None;
                                                        }
                                                    }
                                                }
                                            }
                                            #[cfg(test)]
                                            {
                                                let hook = BEFORE_FINAL_CANCEL_HOOKS
                                                    .lock()
                                                    .unwrap_or_else(|e| e.into_inner())
                                                    .remove(&src);
                                                if let Some(hook) = hook {
                                                    hook();
                                                }
                                            }
                                            // Final cancellation check immediately after the live
                                            // authorization store reads and right before download().
                                            if cancelled_now() {
                                                return None;
                                            }
                                            if let Some(custom) = download {
                                                custom(&src)
                                            } else {
                                                let stored_proxy = match st.picture_proxy() {
                                                    Ok(raw) => raw,
                                                    Err(e) => {
                                                        report_http_err(e);
                                                        return None;
                                                    }
                                                };
                                                // Fail closed: never fall back to Direct if a
                                                // non-empty stored proxy fails validation.
                                                let route = crate::privacy::resolve_stored_picture_proxy(
                                                    &stored_proxy,
                                                )?;
                                                remote_with_route(&src, &route)
                                            }
                                        })
                                    })
                                });
                            }
                        }
                    });
                    if stale() {
                        return;
                    }
                    if !blocked_tracker_indices.is_empty() {
                        tracing::debug!(
                            account = %job.account,
                            blocked_trackers = blocked_tracker_indices.len(),
                            "Blocked remote tracking picture(s) before network fetch"
                        );
                    }
                    let block_trackers_now = store.block_tracking_pictures().unwrap_or(true);
                    for (idx, b) in blocks.iter_mut().enumerate() {
                        let tracker_skipped = blocked_tracker_indices.contains(&idx)
                            || (block_trackers_now && is_html_tracker(&b.src));
                        b.failed |= allowed && !tracker_skipped && b.pixels.is_none() && https(&b.src);
                    }
                    let failed_pictures = blocks.iter().any(|b| b.failed);
                    let html_has_tracker = !html_trackers.is_empty();
                    let decoded_tracker = blocks.iter().any(|b| {
                        https(&b.src)
                            && b.pixels.as_ref().is_some_and(|p| {
                                crate::privacy::is_tracking_pixel_dimensions(
                                    p.pixels.width(),
                                    p.pixels.height(),
                                )
                            })
                    });
                    let tracking_picture = html_has_tracker || decoded_tracker;
                    let tracking_blocked = tracking_picture
                        && (blocked
                            || (html_has_tracker
                                && !decoded_tracker
                                && (!blocked_tracker_indices.is_empty() || block_trackers_now)));
                    let qr_note = match crate::privacy::scan_message_qr_images(
                        blocks.iter().filter_map(|b| {
                            b.pixels.as_ref().map(|p| {
                                (p.pixels.width(), p.pixels.height(), p.pixels.as_bytes())
                            })
                        }),
                        crate::privacy::MESSAGE_QR_BUDGET,
                        &stale,
                    ) {
                        crate::privacy::QrScanOutcome::Found(finding)
                        | crate::privacy::QrScanOutcome::Incomplete(Some(finding)) => Some(finding),
                        crate::privacy::QrScanOutcome::Incomplete(None)
                        | crate::privacy::QrScanOutcome::None => None,
                    };
                    let enrichment_pending =
                        enrichment_spawned && !tightened.load(Ordering::Acquire);
                    completed(blocked, failed_pictures, enrichment_pending);
                    // A CID can gain pixels without any change to the message HTML.
                    let version = version(&job.html, &blocks);
                    let current = epoch.clone();
                    let current_pic = picture_epoch.clone();
                    let current_store = store.clone();
                    let current_tight = tightened.clone();
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        if current.load(Ordering::Acquire) != generation
                            || current_pic.load(Ordering::Acquire) != picture_generation
                            || current_store.picture_policy_epoch() != policy_epoch_at_start
                            || current_tight.load(Ordering::Acquire)
                        {
                            return;
                        }
                        crate::with_state(|w| {
                            if w.current().id != job.account
                                || w.selected_id() != job.id
                                || w.section != "Mail"
                                || w.detail_pending()
                            {
                                return;
                            }
                            install_with_banner(
                                w,
                                &ui,
                                BannerState {
                                    blocked,
                                    trusted,
                                    known_sender: !job.sender.is_empty(),
                                    sender: job.sender,
                                    block_reason,
                                    detail,
                                    authorship,
                                    is_junk: block_reason == Some(BlockReason::Junk),
                                    failed_pictures,
                                    enriched_policy: None,
                                    enrichment_pending,
                                },
                                version,
                                structured,
                                blocks,
                            );
                            set_privacy_notes(
                                &ui,
                                tracking_picture,
                                tracking_blocked,
                                qr_note.as_ref(),
                            );
                        });
                    });
                }));
                if outcome.is_err() {
                    completed(false, true, false);
                    let _ = ui.upgrade_in_event_loop(|ui| {
                        ui.set_status(crate::i18n::tr("Could not display picture.").into())
                    });
                }
            }
        });
        (
            Self {
                pending,
                wake,
                changes,
            },
            thread,
        )
    }
    pub fn permission(&self, account: String, sender: String, allow: bool) -> Result<()> {
        // X2: preserve the raw sender all the way to the store (never lowercase here!).
        self.changes
            .send(PermissionOp::Pictures(account, sender, allow))
            .map_err(|_| crate::i18n::tr("Picture worker unavailable."))?;
        let _ = self.wake.try_send(());
        Ok(())
    }
    #[cfg(test)]
    pub fn block_sender(&self, account: String, sender: String, blocked: bool) -> Result<()> {
        // X2: preserve the raw sender all the way to the store (never lowercase here!).
        self.changes
            .send(PermissionOp::BlockSender(account, sender, blocked))
            .map_err(|_| "Picture worker unavailable.")?;
        let _ = self.wake.try_send(());
        Ok(())
    }
    pub fn cancel(&self) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    pub fn request(&self, job: Request) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(job);
        let _ = self.wake.try_send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    pub(super) fn png() -> Vec<u8> {
        let mut output = Cursor::new(Vec::new());
        image::write_buffer_with_format(
            &mut output,
            &[20, 40, 60, 255],
            1,
            1,
            image::ExtendedColorType::Rgba8,
            ImageFormat::Png,
        )
        .unwrap();
        output.into_inner()
    }
    pub(super) fn sized_png(w: u32, h: u32) -> Vec<u8> {
        let mut output = Cursor::new(Vec::new());
        image::write_buffer_with_format(
            &mut output,
            &vec![0u8; (w * h) as usize],
            w,
            h,
            image::ExtendedColorType::L8,
            ImageFormat::Png,
        )
        .unwrap();
        output.into_inner()
    }
    #[test]
    fn a_gif_frame_must_fit_its_screen() {
        // The classic 1x1 GIF: 2-colour table, a graphic control extension, one frame.
        let mut gif = vec![
            0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 1, 0, 1, 0, 0x80, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0x21, 0xf9, 4, 1, 0,
            0, 0, 0, 0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0, 0x3b,
        ];
        assert!(decode(&gif).is_ok());
        // The same 1x1 screen hiding a 4000x3000 frame.
        gif[32..36].copy_from_slice(&[0xa0, 0x0f, 0xb8, 0x0b]);
        assert!(gif_frame(&gif).is_err());
        assert!(decode(&gif).is_err());
        // Truncated before any frame.
        assert!(gif_frame(&gif[..20]).is_err());
    }
    #[test]
    fn data_images_must_be_real_base64() {
        assert!(data_image("data:image/png;base64,iVBORw0KGgo=").is_some());
        assert!(data_image("data:image/png;base64,abc").is_none(), "length not a multiple of 4");
        assert!(data_image(r#"data:image/png;base64,""""""""#).is_none(), "quotes would grow sixfold when escaped");
        assert!(data_image("data:image/png;base64,ab=c").is_none(), "padding only at the end");
        assert!(data_image("data:image/png;base64,a===").is_none(), "at most two padding characters");
        assert!(data_image("data:image/svg+xml;base64,PHN2Zz4=").is_none());
        let long = format!("data:image/png;base64,{}", "A".repeat(HTML_LIMIT + 4));
        assert!(data_image(&long).is_none(), "no payload longer than the message limit");
    }
    #[test]
    fn one_message_cannot_decode_more_than_its_picture_budget() {
        // 4000x3000 is 12 MP, the most one picture may be; three exceed the 32 MP budget.
        let big = sized_png(4000, 3000);
        let decoded = per_message(|| {
            (0..3)
                .map(|_| read_image(&big, ImageFormat::Png).is_ok())
                .collect::<Vec<_>>()
        });
        assert_eq!(decoded, [true, true, false]);
        // The budget is per message: the next one starts fresh, and outside a
        // message (pasting or inserting a picture) there is no budget.
        assert!(per_message(|| read_image(&big, ImageFormat::Png).is_ok()));
        assert!((0..3).all(|_| read_image(&big, ImageFormat::Png).is_ok()));
    }
    #[test]
    fn a_local_picture_that_fails_never_offers_the_https_retry() {
        for (src, retry) in [("cid:a@b", false), ("data:image/png;base64,AAAA", false), ("https://example.test/a.png", true)] {
            let mut b = Block::plain(String::new());
            b.src = src.into();
            b.resolve(|_| panic!("codec failure"));
            assert_eq!(b.failed, retry, "{src}");
        }
    }
    #[test]
    fn cid_resolves_inside_body_and_cache_is_content_addressed() {
        let data = base64::engine::general_purpose::STANDARD.encode(png());
        let files = json!([{"contentId":"<hero@example.test>","isInline":true,"contentBytes":format!(" \r\n{data}  ")}]);
        let html = crate::provider::mime::picture_html(
            r#"<p>Before</p><img src="CID:hero%40example.test"><p>After</p>"#,
        );
        let mut blocks = layout(&html).unwrap().blocks;
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "Before");
        assert_eq!(blocks[1].text, "After");
        let mut cache = Cache::default();
        let b = blocks.remove(0);
        let picture = cache.load(&files, &b.src, false, "").unwrap();
        assert_eq!((picture.pixels.width(), picture.pixels.height()), (1, 1));
        assert!(cache.load(&files, &b.src, false, "").is_some());
        assert_eq!(cache.0.len(), 1);
        assert!(cache.load(&Value::Null, &b.src, true, "").is_none());
        assert!(inline_id(&json!({"contentId":"bad\r\nBcc: x","isInline":true})).is_none());
    }
    #[test]
    fn picture_version_tracks_same_size_replacements_after_cache_eviction() {
        let url = "https://example.test/logo";
        let mut cache = Cache::default();
        let mut block = Block::plain(String::new());
        block.src = url.into();
        let mut load = |reset, bytes| {
            if reset { cache.0.clear(); }
            block.resolve(|src| cache.load_with(&Value::Null, src, true, "a", || bytes));
            assert!(block.has_picture());
            version(url, std::slice::from_ref(&block))
        };
        let initial = load(false, Some(png()));
        assert_eq!(load(false, None), initial);
        assert_ne!(load(true, Some(sized_png(1, 1))), initial);
    }

    #[test]
    fn blocked_remote_sources_cannot_use_network_or_cached_pixels() {
        let mut cache = Cache::default();
        let url = "https://example.test/beacon.png";
        let pixels = CachedImage::new(&png()).unwrap();
        cache.0.push_back((format!("a:{url}"), pixels));
        assert!(cache.load(&Value::Null, url, false, "a").is_none());
        assert!(cache.load(&Value::Null, url, true, "a").is_some());
        assert!(cache
            .load_with(&Value::Null, "http://example.test/x", true, "a", || panic!(
                "HTTP must never reach the downloader"
            ))
            .is_none());
        for bad in [
            "https://169.254.169.254/",
            "https://127.0.0.1/",
            "http://example.test/photo",
            "http://10.0.0.1/",
            "http://100.64.0.1/",
            "http://[::ffff:127.0.0.1]/",
            "https://example.test:8080/",
            "file:///local",
            "http://127.0.0.1/image",
            "http://[::1]/image",
            "https://user:pass@example.test/",
        ] {
            assert!(remote(bad).is_none());
        }
    }
    #[test]
    fn reject_large_and_invalid_images_before_pixel_allocation() {
        assert!(decode(&vec![0; BYTES + 1]).is_err());
        assert!(decode(b"<svg onload='run()'/>").is_err());
        assert!(dimensions(4000, 3000).is_ok());
        assert!(dimensions(4000, 3001).is_err());
        assert!(dimensions(8193, 1).is_err());
        // A GIF with a huge logical canvas but only a single pixel of input.
        let mut tiny = base64::engine::general_purpose::STANDARD
            .decode("R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==")
            .unwrap();
        let mut frame = tiny.clone();
        frame[24..28].fill(255);
        assert!(decode(&frame).is_err());
        tiny[6..10].copy_from_slice(&[255; 4]);
        assert!(decode(&tiny).is_err());
    }

    #[test]
    fn network_abandons_stale_generation() {
        let epoch = Arc::new(AtomicU64::new(0));
        let e = epoch.clone();
        let (tx, rx) = mpsc::channel();
        assert!(network(
            || epoch.load(Ordering::Acquire) != 0,
            move || {
                e.store(1, Ordering::Release);
                rx.recv_timeout(Duration::from_secs(3)).ok()
            }
        )
        .is_none());
        tx.send(()).unwrap();
    }
    #[test]
    fn codec_panic_only_fails_one_picture() {
        let mut blocks = layout(r#"<img src="https://x.test/a.png"><img src="cid:b"><img src="cid:c">"#).unwrap().blocks;
        blocks[0].resolve(|_| panic!("codec"));
        blocks[1].resolve(|_| CachedImage::new(&png()));
        blocks[2].resolve(|_| panic!("codec"));
        // A web picture offers its retry; a local one has nothing to retry.
        assert!(blocks[0].failed && !blocks[0].has_picture());
        assert!(!blocks[1].failed && blocks[1].has_picture());
        assert!(!blocks[2].failed && !blocks[2].has_picture());
    }

    #[test]
    fn permission_fifo_survives_replacement_and_worker_panics() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({"provider":"outlook","homeId":"test","email":"a@test"}))
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let first = std::sync::atomic::AtomicBool::new(true);
        let (worker, _thread) = Worker::start(
            store.clone(),
            Default::default(),
            Arc::new(AtomicU64::new(1)),
            |_| None,
            move |blocked, failed| {
                if first.swap(false, Ordering::Relaxed) {
                    panic!("job panic");
                }
                tx.send((blocked, failed)).unwrap();
            },
        );
        let html = r#"<img src="HTTPS://example.test/test">"#;
        let request = |generation| Request {
            prepared: layout(html).unwrap(),
            account: account.clone(),
            id: "m".into(),
            sender: "a@test".into(),
            once: false,
            html: html.into(),
            files: Value::Null,
            policy: PolicyInput {
                folder: "inbox".into(),
                folder_role: "inbox".into(),
                has_policy_evidence: true,
                ..Default::default()
            },
            generation,
            picture_generation: 0,
            selection: 1,
        };
        worker
            .permission(account.clone(), "a@test".into(), true)
            .unwrap();
        worker.request(request(0));
        worker.request(request(1));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (false, true)
        );
        assert!(store.pictures_allowed(&account, "a@test", false).unwrap());
        worker
            .permission(account.clone(), "a@test".into(), false)
            .unwrap();
        worker.request(request(0));
        worker.request(request(1));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (true, false)
        );
        assert!(!store.pictures_allowed(&account, "a@test", false).unwrap());
    }

    #[test]
    fn worker_requires_consent_before_http() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        store.set_ask_before_pictures(true).unwrap();
        let (tx, rx) = mpsc::channel();
        let (worker, _thread) = Worker::start(
            store,
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| {
                CALLS.fetch_add(1, Ordering::Relaxed);
                None
            },
            move |blocked, failed| tx.send((blocked, failed)).unwrap(),
        );
        for (once, calls) in [(false, 0), (true, 1), (true, 2), (false, 2)] {
            if !once && calls == 2 {
                worker
                    .permission("a".into(), "a@test".into(), false)
                    .unwrap();
            }
            let html = r#"<img src="https://example.test/beacon">"#;
            worker.request(Request {
                prepared: layout(html).unwrap(),
                account: "a".into(),
                id: "m".into(),
                sender: "a@test".into(),
                once,
                html: html.into(),
                files: Value::Null,
                policy: PolicyInput {
                    folder: "inbox".into(),
                    folder_role: "inbox".into(),
                    has_policy_evidence: true,
                    ..Default::default()
                },
                generation: 0,
                picture_generation: 0,
                selection: 1,
            });
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                (!once, once)
            );
            assert_eq!(CALLS.load(Ordering::Relaxed), calls);
        }
    }
    #[test]
    fn redirects_are_not_followed() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 1024]).unwrap();
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /private\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            drop(stream);
            listener
        });
        let agent = ureq::Agent::new_with_config(remote_config());
        assert!(fetch(&agent, &url).is_none());
        let listener = server.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }
    #[test]
    fn preview_preserves_size_and_emphasis_around_pictures() {
        let blocks = preview(
            r#"<b><font size="2">small</font>normal<font size="5">big<img src="cid:x">large</font></b>"#,
            &Value::Null,
        );
        assert_eq!(
            blocks.iter().map(|b| b.font_px).collect::<Vec<_>>(),
            [11, 14, 20, 20]
        );
        assert!(blocks.iter().all(|b| b.text.contains("**")));
        assert_eq!(blocks[0].label, "small");
    }
    #[test]
    fn oversized_layout_keeps_inline_and_blocked_images() {
        let row = format!("<tr>{}</tr>", "<td>Price</td>".repeat(4));
        let table = |rows| format!("<table>{}</table>", row.repeat(rows));
        let deep = format!(r#"<div align="center">{}Text{}</div>"#, "<div>".repeat(100), "</div>".repeat(100));
        let data = base64::engine::general_purpose::STANDARD.encode(png());
        let files = json!([{"contentId":"logo","isInline":true,"contentBytes":data}]);
        for (content, structured) in [(table(35), true), (table(140), false), (deep, false)] {
            let html = crate::provider::mime::picture_html(&format!(
                r#"{content}<img src="cid:logo"><img src="https://example.test/pixel">"#
            ));
            let layout = layout(&html).unwrap();
            assert_eq!(layout.structured, structured);
            let mut cache = Cache::default();
            assert!(layout.blocks.iter().any(|b| https(&b.src)));
            assert!(layout.blocks.iter().any(|b| cache.load(&files, &b.src, false, "").is_some()));
            assert!(layout.blocks.iter().any(|b| !b.text.is_empty()));
        }
    }

    #[test]
    fn newsletter_preserves_inline_context_and_aggregate_budget() {
        let html=format!("<blockquote><a href=\"https://example.test\"><b>Before<img src=\"cid:a\">After</b></a></blockquote>{}","<span></span>".repeat(6000));
        let parts = layout(&html).unwrap().blocks;
        for b in parts {
            assert!(
                b.is_markdown && b.text.contains("https://example.test") && b.text.contains("**"),
                "{}",
                b.text
            );
        }
        let lines = "line<br>".repeat(1100);
        assert!(layout(&format!("{lines}<img src=\"cid:x\">{lines}")).is_none());
        let literal = format!(
            "[click](https://example.test){}<img src='cid:a'>",
            "*".repeat(34000)
        );
        let plain = layout(&literal).unwrap().blocks;
        assert!(!plain[0].is_markdown);
        assert!(plain[0].text.starts_with("[click]"));
    }
    #[test]
    fn lossless_webp_rejected_before_decoder() {
        // 1x1 VP8L, no transforms, color cache enabled with 11 bits.
        let bytes = b"RIFF\x12\0\0\0WEBPVP8L\x06\0\0\0\x2f\0\0\0\0\x2e";
        assert!(simple_webp(bytes).is_err());
        assert!(read_image(bytes, ImageFormat::WebP)
            .unwrap_err()
            .to_string()
            .contains("lossy"));
    }

    #[test]
    fn empty_preview_and_https_only() {
        for html in ["", "  \n\t"] {
            assert!(preview(html, &Value::Null).is_empty());
        }
        assert!(https("HTTPS://example.test"));
        for src in ["http://example.test", "httpx", "https:", "cid:x"] {
            assert!(!https(src));
        }
    }

    #[test]
    fn reader_data_images_are_local_bounded_and_type_checked() {
        use base64::engine::general_purpose::STANDARD;
        let mut cache = Cache::default();
        let mut bytes = png();
        bytes.resize(5000, 0);
        let encoded = STANDARD.encode(bytes);
        let src = format!("data:image/png;base64,{encoded}");
        let html = format!(r#"<img src="{src}">"#);
        let clean = crate::provider::mime::picture_html(&html);
        assert_eq!(layout(&clean).unwrap().blocks[0].src, src);
        assert!(!crate::provider::mime::outgoing(&html).contains("data:"));
        assert!(!crate::provider::mime::safe_html(&html).contains("data:"));
        let mut local =
            |src: &str| cache.load_with(&Value::Null, src, false, "", || panic!("network"));
        assert!(local(&src).is_some());
        assert!(local("data:image/webp;base64,UklGRjwAAABXRUJQVlA4IDAAAADQAQCdASoBAAEAAUAmJaACdLoB+AADsAD+8ut//NgVzXPv9//S4P0uD9Lg/9KQAAA=").is_some());
        let mut jpeg = Cursor::new(vec![]);
        image::write_buffer_with_format(
            &mut jpeg,
            &[1, 2, 3],
            1,
            1,
            image::ExtendedColorType::Rgb8,
            ImageFormat::Jpeg,
        )
        .unwrap();
        assert!(local(&format!(
            "DATA:IMAGE/JPEG;BASE64,{}",
            STANDARD.encode(jpeg.into_inner())
        ))
        .is_some());
        for mime in ["svg+xml", "bmp", "jpeg", "gif", "webp"] {
            assert!(local(&format!("data:image/{mime};base64,{encoded}")).is_none());
        }
        assert!(local("data:image/png;base64,%%%").is_none());
        assert!(
            local("data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==")
                .is_some()
        );
        assert!(local(&format!(
            "data:image/png;base64,{}",
            "A".repeat(BYTES.div_ceil(3) * 4 + 1)
        ))
        .is_none());
        assert!(local(&format!(
            "data:image/gif;base64,{}",
            STANDARD.encode(b"GIF89a\xff\xff\xff\xff")
        ))
        .is_none());
    }
    #[test]
    fn tiny_canvas_cannot_hide_a_large_webp_frame() {
        let bytes = b"RIFF\x28\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\0\0\0\0\0\0VP8 \x0a\0\0\0\x10\0\0\x9d\x01\x2a\xff\x3f\xff\x3f";
        assert_eq!(bytes.len(), 48);
        assert!(simple_webp(bytes).is_err());
        assert!(decode(bytes).is_err());
    }
    #[test]
    fn compressed_headers_cannot_request_huge_canvases() {
        for format in [ImageFormat::Png, ImageFormat::WebP, ImageFormat::Jpeg] {
            let mut out = Cursor::new(vec![]);
            image::write_buffer_with_format(
                &mut out,
                &[1, 2, 3],
                1,
                1,
                image::ExtendedColorType::Rgb8,
                format,
            )
            .unwrap();
            let mut bytes = out.into_inner();
            if format == ImageFormat::WebP {
                assert_eq!(&bytes[12..16], b"VP8L");
                assert!(simple_webp(&bytes).is_err());
            } else {
                assert!(decode(&bytes).is_ok());
            }
            match format {
                ImageFormat::Png => {
                    bytes[16..24].copy_from_slice(&[0, 0, 32, 0, 0, 0, 32, 0]);
                    let mut crc = !0u32;
                    for &b in &bytes[12..29] {
                        crc ^= b as u32;
                        for _ in 0..8 {
                            crc = (crc >> 1) ^ (0xedb88320 & (0u32.wrapping_sub(crc & 1)));
                        }
                    }
                    bytes[29..33].copy_from_slice(&(!crc).to_be_bytes());
                }
                ImageFormat::WebP => {
                    assert_eq!(&bytes[12..16], b"VP8L");
                    bytes[21..25].copy_from_slice(&[255, 255, 255, 15]);
                }
                _ => {
                    let i = bytes.windows(2).position(|p| p == [255, 192]).unwrap();
                    bytes[i + 5..i + 9].fill(255);
                }
            }
            assert!(decode(&bytes).is_err(), "{format:?}");
        }
    }

    #[test]
    fn detail_and_list_lane_advances_suppress_stale_pictures() {
        use crate::reader::{Generations, Lane};
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        store.set_ask_before_pictures(true).unwrap();
        let generations = Arc::new(Generations::default());
        let (tx, rx) = mpsc::channel();
        let (worker, thread) = Worker::start(
            store,
            Default::default(),
            generations.detail_epoch(),
            |_| None,
            move |blocked, failed| {
                let _ = tx.send((blocked, failed));
            },
        );
        let html = r#"<img src="https://example.test/beacon.png">"#;
        let req = |generation, id: &str| Request {
            prepared: layout(html).unwrap(),
            account: "a".into(),
            id: id.into(),
            sender: "a@test".into(),
            once: false,
            html: html.into(),
            files: Value::Null,
            policy: PolicyInput {
                folder: "inbox".into(),
                folder_role: "inbox".into(),
                has_policy_evidence: true,
                ..Default::default()
            },
            generation,
            picture_generation: 0,
            selection: 1,
        };
        // A newer Detail generation supersedes the earlier picture request.
        let g1 = generations.next(Lane::Detail);
        let g2 = generations.next(Lane::Detail);
        worker.request(req(g1, "old"));
        assert!(
            rx.recv_timeout(Duration::from_millis(120)).is_err(),
            "stale detail picture must be suppressed"
        );
        // The current Detail generation completes normally.
        worker.request(req(g2, "current"));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (true, false));
        // A List lane advance (folder switch, search, paging) supersedes Detail
        // and suppresses any picture from the prior Detail generation.
        let _list = generations.next(Lane::List);
        worker.request(req(g2, "after-list"));
        assert!(
            rx.recv_timeout(Duration::from_millis(120)).is_err(),
            "list advance must suppress prior detail's pictures"
        );
        // A fresh Detail generation after the List read works again.
        let g3 = generations.next(Lane::Detail);
        worker.request(req(g3, "fresh"));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (true, false));
        drop(worker);
        thread.join().unwrap();
    }

    #[test]
    fn suspicious_reasons_brand_tracking() {
        for (sender, shown) in [
            ("x@airline-example.test", "airline-example.test"),
            ("x@airline-example.test", "www.airline-example.test/offers"),
            ("x@news.airline-example.test", "airline-example.test"),
        ] {
            let mut input = PolicyInput {
                sender: sender.into(),
                trusted_auth_host: "mx.test".into(),
                auth_headers: vec![AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.test; dkim=pass header.d=airline-example.test; dmarc=pass header.from=airline-example.test".into(),
                    above_boundary: true,
                }],
                html: format!(r#"<a href="https://click.tracker-example.test/abc">{shown}</a>"#),
                ..Default::default()
            };
            assert_eq!(
                evaluate_auth_with_host(&input.auth_headers, input.provider, Some("mx.test")),
                AuthOutcome::Pass
            );
            assert_eq!(decide_pictures(&input, |_, _| false), Decision::Allow, "{sender} {shown}");
            let mut other = input.clone();
            other.html = r#"<a href="https://click.tracker-example.test/abc">payments-example.test</a>"#.into();
            assert_eq!(
                decide_pictures(&other, |_, _| false),
                Decision::Block(BlockReason::LinkDomainMismatch)
            );
            input.auth_headers[0].value = "mx.test; dmarc=fail header.from=airline-example.test".into();
            assert_eq!(
                decide_pictures(&input, |_, _| false),
                Decision::Block(BlockReason::AuthFailure)
            );
            // Only a message the brand's domain signed earns the exception: a
            // path-only pass and missing authentication both leave the link flagged.
            for unsigned in [Some("mx.test; spf=pass smtp.mailfrom=airline-example.test; dmarc=pass header.from=airline-example.test"), None] {
                input.auth_headers.clear();
                input.auth_headers.extend(unsigned.map(|value| AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: value.into(),
                    above_boundary: true,
                }));
                assert_eq!(
                    decide_pictures(&input, |_, _| false),
                    Decision::Block(BlockReason::LinkDomainMismatch),
                    "{unsigned:?}"
                );
            }
        }
    }

    #[test]
    fn picture_policy_decisions_cover_all_rules() {
        let base = || PolicyInput {
            account: "acct".into(),
            sender: "alice@example.com".into(),
            from_name: "Alice Smith".into(),
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Generic,
            trusted_auth_host: "imap.example.org".into(),
            has_policy_evidence: true,
            html: r#"<p>Hello <a href="https://www.example.com/news">https://example.com/news</a></p><img src="https://cdn.example.com/pic.png">"#.into(),
            auth_headers: vec![AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mx.example.org; spf=pass smtp.mailfrom=alice@example.com; dkim=pass; dmarc=pass".into(),
                above_boundary: true,
            }],
            ..Default::default()
        };

        // 1. Normal Inbox message loads automatically by default.
        assert_eq!(decide_pictures(&base(), |_, _| false), Decision::Allow);

        // 2. Junk folder or classified as junk always blocks (even if trusted or once=true).
        for (folder, role, is_junk, provider) in [
            ("junkemail", "junk", false, ReceivingProvider::Microsoft),
            ("4", "", false, ReceivingProvider::Proton),
            ("Spam", "spam", false, ReceivingProvider::Generic),
            ("[Gmail]/Spam", "", false, ReceivingProvider::Gmail),
            ("inbox", "inbox", true, ReceivingProvider::Generic),
        ] {
            let mut p = base();
            p.folder = folder.into();
            p.folder_role = role.into();
            p.is_junk = is_junk;
            p.provider = provider;
            p.once = true;
            assert_eq!(
                decide_pictures(&p, |_, _| true),
                Decision::Block(BlockReason::Junk),
                "folder={folder} role={role} is_junk={is_junk}"
            );
        }

        // 3. Blocked sender is a hard block (even if trusted or once=true).
        let mut p = base();
        p.sender_blocked = true;
        p.once = true;
        assert_eq!(
            decide_pictures(&p, |_, _| true),
            Decision::Block(BlockReason::BlockedSender)
        );

        // 4. Clear actionable DMARC failure in Authentication-Results blocks across providers;
        //    `compauth=fail` is Microsoft-only (Generic/Gmail/Proton ignore compauth).
        for (kind, header, provider) in [
            (
                AuthHeaderKind::Auth,
                "mx.example.org; spf=pass; dkim=pass; dmarc=fail (p=REJECT dis=REJECT) header.from=example.com",
                ReceivingProvider::Generic,
            ),
            (
                AuthHeaderKind::Auth,
                "mx.example.org; spf=pass; dkim=pass; dmarc=fail (p=QUARANTINE dis=QUARANTINE) header.from=example.com",
                ReceivingProvider::Generic,
            ),
            (
                AuthHeaderKind::Auth,
                "mx.example.org; spf=pass; dkim=pass; dmarc=fail header.from=example.com",
                ReceivingProvider::Generic,
            ),
            (
                AuthHeaderKind::Auth,
                "mail.protection.outlook.com; spf=pass; compauth=fail reason=001",
                ReceivingProvider::Microsoft,
            ),
        ] {
            let mut p = base();
            p.provider = provider;
            p.auth_headers = vec![AuthHeader { kind, value: header.into(), above_boundary: true }];
            assert_eq!(
                decide_pictures(&p, |_, _| true),
                Decision::Block(BlockReason::AuthFailure),
                "{provider:?} {header}"
            );
        }
        // `compauth=fail` MUST NOT block on Generic, Gmail, or Proton.
        for (provider, header) in [
            (ReceivingProvider::Generic, "mx.test; spf=pass; compauth=fail reason=001"),
            (ReceivingProvider::Gmail, "mx.google.com; spf=pass; compauth=fail reason=001"),
            (ReceivingProvider::Proton, "mailin01.protonmail.ch; spf=pass; compauth=fail reason=001"),
        ] {
            let mut p = base();
            p.provider = provider;
            p.auth_headers = vec![AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: header.into(),
                above_boundary: true,
            }];
            assert_eq!(
                decide_pictures(&p, |_, _| false),
                Decision::Allow,
                "{provider:?} must ignore compauth=fail"
            );
        }
        // SPF fail / hardfail alone and dkim=fail alone must ALLOW.
        for header in [
            "mx.test; spf=fail (sender IP) smtp.mailfrom=alice@example.com",
            "mx.test; spf=hardfail",
            "mx.test; spf=pass; dkim=fail header.i=@example.com",
        ] {
            let mut p = base();
            p.auth_headers = vec![AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: header.into(),
                above_boundary: true,
            }];
            assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow, "{header}");
        }

        // 5. Display-name impersonation blocks; matching address or ordinary name allows.
        for (name, addr, expected) in [
            ("ceo@company.com", "attacker@evil.test", Decision::Block(BlockReason::DisplayNameImpersonation)),
            ("PayPal Support <support@paypal.com>", "scam@evil.test", Decision::Block(BlockReason::DisplayNameImpersonation)),
            ("alice@example.com", "alice@example.com", Decision::Allow),
            ("Alice (alice@example.com)", "alice@example.com", Decision::Allow),
            ("Alice Smith", "alice@example.com", Decision::Allow),
        ] {
            let mut p = base();
            p.from_name = name.into();
            p.sender = addr.into();
            assert_eq!(decide_pictures(&p, |_, _| true), expected, "{name} <{addr}>");
        }

        // 6. Link text domain vs href domain mismatch blocks; matching subdomains & filenames allow.
        for (html, expected) in [
            (r#"<a href="https://evil.test/login">https://bank.com/login</a>"#, Decision::Block(BlockReason::LinkDomainMismatch)),
            (r#"<a href="https://phish.example/a">www.paypal.com/verify</a>"#, Decision::Block(BlockReason::LinkDomainMismatch)),
            (r#"<a href="https://evil.test/go">bank.com</a>"#, Decision::Block(BlockReason::LinkDomainMismatch)),
            (r#"<a href="https://evil.test/x">Sign in at https://secure.bank.co.uk/auth</a>"#, Decision::Block(BlockReason::LinkDomainMismatch)),
            (r#"<a href="https://mail.example.com/r">https://www.example.com/news</a>"#, Decision::Allow),
            (r#"<a href="https://example.com/files/q4">report.pdf</a>"#, Decision::Allow),
            (r#"<a href="https://example.com/go">Read the announcement</a>"#, Decision::Allow),
            (r#"<a href="mailto:alice@example.com">alice@example.com</a>"#, Decision::Allow),
        ] {
            let mut p = base();
            p.html = html.into();
            assert_eq!(decide_pictures(&p, |_, _| true), expected, "{html}");
        }

        // 7. Provider spam flags (X-Spam-Flag: YES, Exchange SCL >= 5, Gmail \Junk).
        let mut spam_flag = base();
        spam_flag.spam_flag = Some("YES".into());
        assert_eq!(
            decide_pictures(&spam_flag, |_, _| true),
            Decision::Block(BlockReason::ProviderSpamFlag)
        );
        let mut spam_no = base();
        spam_no.spam_flag = Some("NO".into());
        assert_eq!(decide_pictures(&spam_no, |_, _| false), Decision::Allow);

        for (scl, expected) in [
            (-1, Decision::Allow),
            (0, Decision::Allow),
            (4, Decision::Allow),
            (5, Decision::Block(BlockReason::ProviderSpamFlag)),
            (9, Decision::Block(BlockReason::ProviderSpamFlag)),
        ] {
            let mut p = base();
            p.exchange_scl = Some(scl);
            assert_eq!(decide_pictures(&p, |_, _| true), expected, "scl={scl}");
        }

        // Provider junk labels (\Junk, \Spam, $Junk) outside the Spam folder are hard Junk blocks
        // that cannot be bypassed by one-time consent, matching record_is_hard_junk.
        for label in ["\\Junk", "\\Spam", "$Junk"] {
            let mut gmail_junk = base();
            gmail_junk.labels = vec!["\\Inbox".into(), label.into()];
            gmail_junk.once = true;
            assert_eq!(
                decide_pictures(&gmail_junk, |_, _| true),
                Decision::Block(BlockReason::Junk),
                "{label}"
            );
            assert!(record_is_hard_junk(
                &json!({"folder": "INBOX", "gmailLabels": ["\\Inbox", label]}),
                "inbox",
                ReceivingProvider::Gmail
            ));
        }

        // 8. Global "Ask before downloading pictures" toggle ON blocks untrusted senders
        //    and allows trusted senders through the trusted_sender hook.
        let mut ask = base();
        ask.ask_before_downloading = true;
        assert_eq!(
            decide_pictures(&ask, |_, _| false),
            Decision::Block(BlockReason::AskBeforeDownloading)
        );
        assert_eq!(
            decide_pictures(&ask, |acct, addr| acct == "acct" && addr == "alice@example.com"),
            Decision::Allow
        );

        // 9. Explicit one-time consent allows downloading for suspicious or privacy-blocked
        //    messages, but never for hard blocks (Junk / BlockedSender).
        let mut once_suspicious = base();
        once_suspicious.spam_flag = Some("YES".into());
        once_suspicious.once = true;
        assert_eq!(decide_pictures(&once_suspicious, |_, _| false), Decision::Allow);

        // 10. UI reason codes map cleanly for Outlook-style InfoBar variants.
        assert_eq!(BlockReason::Junk.ui_code(), "junk");
        assert_eq!(BlockReason::BlockedSender.ui_code(), "blocked-sender");
        assert_eq!(BlockReason::PictureBlocked.ui_code(), "picture-blocked");
        assert_eq!(BlockReason::AuthFailure.ui_code(), "suspicious");
        assert_eq!(BlockReason::DisplayNameImpersonation.ui_code(), "suspicious");
        assert_eq!(BlockReason::LinkDomainMismatch.ui_code(), "suspicious");
        assert_eq!(BlockReason::ProviderSpamFlag.ui_code(), "suspicious");
        assert_eq!(BlockReason::AskBeforeDownloading.ui_code(), "privacy");
    }

    #[test]
    fn authserv_id_matching_header_order_and_missing_evidence() {
        // Gmail ignores unrelated relay hops and forged non-Google headers.
        let gmail_pass_with_bad_hop = vec![
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mx.google.com; spf=pass; dkim=pass; dmarc=pass".into(),
                above_boundary: true,
            },
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "relay.unrelated.org; dkim=fail; spf=fail".into(),
                above_boundary: true,
            },
        ];
        assert_eq!(
            evaluate_auth(&gmail_pass_with_bad_hop, ReceivingProvider::Gmail),
            AuthOutcome::Pass
        );

        // Forged passing header above Gmail's own failing header cannot bypass DMARC fail.
        let gmail_forged_above = vec![
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "spoof.attacker.test; spf=pass; dkim=pass; dmarc=pass".into(),
                above_boundary: true,
            },
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mx.google.com; spf=pass; dkim=pass; dmarc=fail (p=REJECT dis=REJECT)".into(),
                above_boundary: true,
            },
        ];
        assert_eq!(
            evaluate_auth(&gmail_forged_above, ReceivingProvider::Gmail),
            AuthOutcome::Fail
        );

        // Unverified ARC-Authentication-Results is treated as Missing (never passes auth).
        let ms_arc = vec![AuthHeader {
            kind: AuthHeaderKind::Arc,
            value: "i=99; mx.microsoft.com; spf=pass; dkim=pass; dmarc=pass".into(),
            above_boundary: true,
        }];
        assert_eq!(
            evaluate_auth(&ms_arc, ReceivingProvider::Microsoft),
            AuthOutcome::Missing
        );
        // Real Exchange Online Authentication-Results has NO authserv-id and uses compauth=.
        let exchange_pass = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "spf=pass (sender IP is 209.85.221.42) smtp.mailfrom=gmail.com; dkim=pass (signature was verified) header.d=gmail.com;dmarc=pass action=none header.from=gmail.com;compauth=pass reason=100".into(),
            above_boundary: true,
        }];
        assert_eq!(
            evaluate_auth(&exchange_pass, ReceivingProvider::Microsoft),
            AuthOutcome::Pass
        );
        let exchange_fail = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "spf=fail (sender IP is 198.51.100.5) smtp.mailfrom=bank.com; dkim=none; dmarc=fail action=oreject header.from=bank.com; compauth=fail reason=001".into(),
            above_boundary: true,
        }];
        assert_eq!(
            evaluate_auth(&exchange_fail, ReceivingProvider::Microsoft),
            AuthOutcome::Fail
        );
        let proton_pass = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "mailin01.protonmail.ch; spf=pass; dkim=pass; dmarc=pass".into(),
            above_boundary: true,
        }];
        assert_eq!(
            evaluate_auth(&proton_pass, ReceivingProvider::Proton),
            AuthOutcome::Pass
        );

        // Missing auth evidence allows by default across every provider (block only on
        // positive evidence; never block ordinary mail on Missing/Unverified).
        for provider in [
            ReceivingProvider::Microsoft,
            ReceivingProvider::Gmail,
            ReceivingProvider::Proton,
            ReceivingProvider::Generic,
        ] {
            let missing = PolicyInput {
                account: "acct".into(),
                sender: "stranger@example.com".into(),
                folder: "inbox".into(),
                folder_role: "inbox".into(),
                provider,
                has_policy_evidence: false,
                auth_headers: vec![],
                ..Default::default()
            };
            assert_eq!(
                evaluate_auth(&missing.auth_headers, provider),
                AuthOutcome::Missing,
                "{provider:?}"
            );
            assert_eq!(
                decide_pictures(&missing, |_, _| false),
                Decision::Allow,
                "{provider:?} missing auth must allow by default"
            );
        }

        // Unrelated relay hop header produces AuthOutcome::Missing and allows by default.
        let missing_gmail = PolicyInput {
            account: "acct".into(),
            sender: "stranger@example.com".into(),
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Gmail,
            has_policy_evidence: true,
            auth_headers: vec![AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "unrelated.hop.test; spf=pass; dkim=pass; dmarc=pass".into(),
                above_boundary: true,
            }],
            ..Default::default()
        };
        assert_eq!(
            evaluate_auth(&missing_gmail.auth_headers, ReceivingProvider::Gmail),
            AuthOutcome::Missing
        );
        assert_eq!(
            decide_pictures(&missing_gmail, |_, _| false),
            Decision::Allow
        );

        // Unresolved folder role (None -> role "") allows pictures when there is no positive
        // junk evidence, while junk folder names/flags/labels still block.
        let unresolved = policy_input_from_map(
            "acct",
            json!({
                "folder": "AQMkOpaqueFolder",
                "from": {"emailAddress": {"name": "Alice", "address": "alice@example.com"}}
            })
            .as_object()
            .unwrap(),
            None,
            ReceivingProvider::Microsoft,
            r#"<img src="https://cdn.example.com/a.png">"#,
        );
        assert_eq!(unresolved.folder_role, "");
        assert_eq!(decide_pictures(&unresolved, |_, _| false), Decision::Allow);

        let unresolved_junk_name = policy_input_from_map(
            "acct",
            json!({
                "folder": "Junk Email",
                "from": {"emailAddress": {"name": "Spam", "address": "spam@evil.test"}}
            })
            .as_object()
            .unwrap(),
            None,
            ReceivingProvider::Generic,
            r#"<img src="https://evil.test/a.png">"#,
        );
        assert_eq!(
            decide_pictures(&unresolved_junk_name, |_, _| true),
            Decision::Block(BlockReason::Junk)
        );
    }

    #[test]
    fn twelfth_01_what_a_picture_in_a_link_says_is_checked_as_the_words_of_the_link() {
        // Blocked, the picture is shown by what it says, as the words of the link.
        assert!(link_domain_mismatch(
            r#"<a href="https://evil-example.test/x"><img src="https://cdn.x.test/a.png" alt="https://www.bank-example.test/signin"></a>"#
        ));
        assert!(link_domain_mismatch(
            r#"<a href="https://evil-example.test/x"><IMG alt="bank-example.test" src="https://cdn.x.test/a.png">Sign in</a>"#
        ));
        let found = first_link_mismatch(
            r#"<a href="https://evil-example.test/x">Sign in at<img src="https://cdn.x.test/a.png" alt="bank-example.test">now</a>"#,
            None,
        )
        .expect("the picture names another site than the link leads to");
        assert_eq!((found.shown.as_str(), found.target.as_str()), ("bank-example.test", "evil-example.test"));
        // A picture that names the site the link leads to, or no site, or
        // says nothing, is no mismatch. Nor is a picture outside any link.
        for html in [
            r#"<a href="https://www.bank-example.test/x"><img src="https://cdn.x.test/a.png" alt="bank-example.test"></a>"#,
            r#"<a href="https://evil-example.test/x"><img src="https://cdn.x.test/a.png" alt="Spring sale"></a>"#,
            r#"<a href="https://evil-example.test/x"><img src="https://cdn.x.test/a.png"></a>"#,
            r#"<a href="https://evil-example.test/x">Shop</a><img src="https://cdn.x.test/a.png" alt="bank-example.test">"#,
        ] {
            assert!(!link_domain_mismatch(html), "{html}");
        }
    }

    #[test]
    fn thirteenth_01_an_anchor_that_is_no_link_does_not_end_the_link_it_is_in() {
        // The page keeps the picture, and the words, in the link around them.
        for html in [
            r#"<a href="https://login.evil-example.test/x"><a name="z"><img src="https://cdn.x.test/a.png" alt="https://www.bank-example.test/signin"></a></a>"#,
            r#"<a href="https://login.evil-example.test/x"><a name="z">www.bank-example.test</a></a>"#,
            r#"<a href="https://login.evil-example.test/x"><a name="z">Sign in</a> at www.bank-example.test</a>"#,
            r#"<a href="https://login.evil-example.test/x"><a><a name="z"></a></a><img src="https://cdn.x.test/a.png" alt="bank-example.test"></a>"#,
        ] {
            let found = first_link_mismatch(html, None).unwrap_or_else(|| panic!("no warning for {html}"));
            assert_eq!((registrable_domain(&found.shown).as_str(), found.target.as_str()), ("bank-example.test", "login.evil-example.test"), "{html}");
            // Each reading of the message finds it: as the page shows it, and as it is written.
            assert!(shown_link_mismatch(html, None).is_some(), "the page: {html}");
            assert!(written_link_mismatch(html, None).is_some(), "the markup: {html}");
        }
        // The page says so itself: the picture and the words are the outer link's.
        let anchors = mail::anchors(r#"<a href="https://login.evil-example.test/x">One <a name="z"><img src="https://cdn.x.test/a.png" alt="A picture"></a> two</a> three"#).unwrap();
        assert_eq!(anchors.len(), 1);
        assert_eq!((anchors[0].words.trim(), anchors[0].said.as_slice()), ("One two", &["A picture".to_owned()][..]));
        // An anchor that is no link and is in none has nothing to check.
        assert!(first_link_mismatch(r#"<a name="top">www.bank-example.test</a> <a href="https://www.bank-example.test/">Home</a>"#, None).is_none());
    }

    #[test]
    fn thirteenth_02_padding_pushes_nothing_of_a_link_out_of_the_check() {
        let spaces = "\n".repeat(2100);
        let words = "lorem ipsum ".repeat(400);
        let hidden = format!(r#"<span style="display:none">{}</span>"#, "padding ".repeat(400));
        let cases = [
            // What the picture says is checked alone, as soon as it is read.
            format!(r#"<a href="https://evil-example.test/x">{spaces}<img src="https://cdn.x.test/a.png" alt="bank-example.test"></a>"#),
            format!(r#"<a href="https://evil-example.test/x">{words}<img src="https://cdn.x.test/a.png" alt="bank-example.test"></a>"#),
            format!(r#"<a href="https://evil-example.test/x">{hidden}<img src="https://cdn.x.test/a.png" alt="bank-example.test"></a>"#),
            // And so are words after any length of words.
            format!(r#"<a href="https://evil-example.test/x">{spaces}www.bank-example.test</a>"#),
            format!(r#"<a href="https://evil-example.test/x">{words}www.bank-example.test</a>"#),
            format!(r#"<a href="https://evil-example.test/x">{hidden}www.bank-example.test</a>"#),
            format!(r#"<a href="https://evil-example.test/x">{} www.bank-example.test</a>"#, "x".repeat(5000)),
        ];
        for html in &cases {
            let head = &html[..60];
            assert!(written_link_mismatch(html, None).is_some(), "the markup, after {} bytes: {head}", html.len());
            // Both copies the reader makes of it: the plain one, and the one the page is laid out from.
            if !html.contains("<img") {
                assert!(first_link_mismatch(&crate::provider::mime::safe_html(html), None).is_some(), "the plain copy: {head}");
            }
            let copy = crate::provider::mime::picture_html(html);
            if !copy.is_empty() {
                assert!(first_link_mismatch(&copy, None).is_some(), "the picture copy: {head}");
            }
        }
        // Long words that name the site the link leads to, or none, are no warning.
        let honest = format!(r#"<a href="https://www.bank-example.test/x">{words}www.bank-example.test {} bank-example.test/help</a>"#, "y".repeat(3000));
        assert!(first_link_mismatch(&honest, None).is_none());
        // A long address shown as the words of its own link is cut nowhere into another site's.
        let long = format!("https://www.bank-example.test/a/{}", "b.c/".repeat(1200));
        assert!(first_link_mismatch(&format!(r#"<a href="{long}">{long}</a>"#), None).is_none());
    }

    #[test]
    fn thirteenth_03_a_link_is_checked_by_the_words_the_page_shows_of_it() {
        // Hidden text makes the markup read as the site the link leads to.
        // The page shows `www.bank-example.test`.
        for hide in ["display:none", "visibility:hidden", "display:none;color:#ffffff"] {
            let html = format!(
                r#"<table><tr><td style="padding:8px"><a href="https://x.evil-example.test/">www.bank-example<span style="{hide}">.evil-example.test/</span>.test</a></td></tr></table><img src="https://cdn.x.test/a.png">"#
            );
            assert!(written_link_mismatch(&html, None).is_none(), "as written, the words name the site the link leads to: {hide}");
            let copy = crate::provider::mime::picture_html(&html);
            assert!(!copy.is_empty(), "{hide}");
            let anchors = mail::anchors(&copy).expect("the page is laid out");
            assert_eq!(anchors[0].words, "www.bank-example.test", "{hide}");
            let found = first_link_mismatch(&copy, None).unwrap_or_else(|| panic!("no warning with {hide}"));
            assert_eq!((found.shown.as_str(), found.target.as_str()), ("www.bank-example.test", "x.evil-example.test"));
            // And so the message is held, by the copy the page is laid out from.
            let input = PolicyInput { html: crate::provider::mime::safe_html(&html), picture_html: copy, ..Default::default() };
            assert_eq!(decide_pictures(&input, |_, _| false), Decision::Block(BlockReason::LinkDomainMismatch), "{hide}");
        }
        // Space is set as the page sets it: tags that make no box part no word.
        let anchors = mail::anchors(
            "<a href=\"https://a.test/\">www.<b>bank</b>-example<i>.test</i>   and\n more</a><a href=\"https://b.test/\"><table><tr><td>one</td><td>two</td></tr></table></a>",
        )
        .unwrap();
        assert_eq!(anchors[0].words.trim(), "www.bank-example.test and more");
        assert_eq!(anchors[1].words.trim(), "one two");
    }

    #[test]
    fn thirteenth_04_every_link_of_a_long_newsletter_is_checked() {
        // More runs of text than the page lays out: it is shown as rich text, and read as written.
        let mut html = String::from("<table>");
        for n in 0..700 {
            html.push_str(&format!(r#"<tr><td><a href="https://news-example.test/story/{n}">Story {n}</a></td><td>and what it is about</td></tr>"#));
        }
        let honest = format!("{html}</table>");
        assert!(mail::anchors(&honest).is_none(), "the page lays this out, and the test tests nothing");
        assert!(first_link_mismatch(&honest, None).is_none());
        html.push_str(r#"<tr><td><a href="https://evil-example.test/x">www.bank-example.test</a></td></tr></table>"#);
        let found = first_link_mismatch(&html, None).expect("the last link of 701 is not checked");
        assert_eq!((found.shown.as_str(), found.target.as_str()), ("www.bank-example.test", "evil-example.test"));
        // A page that is laid out, with more links than were once counted.
        let mut html = String::from("<p>");
        for n in 0..300 {
            html.push_str(&format!(r#"<a href="https://news-example.test/{n}">n{n}</a> "#));
        }
        html.push_str(r#"<a href="https://evil-example.test/x">www.bank-example.test</a></p>"#);
        assert_eq!(mail::anchors(&html).map(|anchors| anchors.len()), Some(301));
        assert!(shown_link_mismatch(&html, None).is_some());
        // A copy too long to read to its end is not taken on trust.
        let long = format!(r#"<a href="https://news-example.test/">News</a>{}"#, "<p>word</p>".repeat(HTML_LIMIT / 11 + 1));
        assert!(links_unchecked(&long));
        let input = PolicyInput { html: long, ..Default::default() };
        assert_eq!(
            decide_pictures_with_link(&input, |_, _| false),
            (Decision::Block(BlockReason::LinkDomainMismatch), Some(WarningDetail::Unchecked))
        );
    }

    #[test]
    fn thirteenth_05_a_sender_whose_pictures_are_blocked_is_still_warned_of() {
        let spoof = r#"<a href="https://login.evil-example.test/x"><img src="https://cdn.x.test/a.png" alt="https://www.bank-example.test/signin"></a>"#;
        let blocked = PolicyInput { html: spoof.into(), picture_blocked: true, ..Default::default() };
        let (decision, detail) = decide_pictures_with_link(&blocked, |_, _| true);
        // The block is kept, and the link is named.
        assert_eq!(decision, Decision::Block(BlockReason::PictureBlocked));
        let Some(WarningDetail::Link(link)) = detail else { panic!("the link is not warned of: {detail:?}") };
        assert_eq!((link.shown.as_str(), link.target.as_str()), ("www.bank-example.test", "login.evil-example.test"));
        // Only the picture copy has the picture.
        let split = PolicyInput { html: "<p>Hello</p>".into(), picture_html: spoof.into(), picture_blocked: true, ..Default::default() };
        assert!(matches!(decide_pictures_with_link(&split, |_, _| true), (Decision::Block(BlockReason::PictureBlocked), Some(WarningDetail::Link(_)))));
        // An honest message from that sender is blocked and nothing more.
        let honest = PolicyInput { html: r#"<a href="https://www.bank-example.test/x"><img src="https://cdn.x.test/a.png" alt="bank-example.test"></a>"#.into(), picture_blocked: true, ..Default::default() };
        assert_eq!(decide_pictures_with_link(&honest, |_, _| true), (Decision::Block(BlockReason::PictureBlocked), None));
    }

    #[test]
    fn fifteenth_01_digits_that_run_from_right_to_left_part_two_names_too() {
        // An Arabic-Indic digit is no letter, and still lets what follows it be drawn first.
        let words = "x.io/\u{660}www.bank-example.com";
        assert!(!crate::bidi::is_strong_rtl('\u{660}') && is_arabic_number('\u{660}'));
        assert_eq!(extract_hosts_from_link_text(words), ["x.io", "www.bank-example.com"]);
        let html = format!(r#"<a href="https://x.io/" dir="rtl">{words}</a>"#);
        for found in [first_link_mismatch(&html, None), shown_link_mismatch(&html, None), written_link_mismatch(&html, None)] {
            let found = found.expect("the other site is not read");
            assert_eq!((found.shown.as_str(), found.target.as_str()), ("www.bank-example.com", "x.io"));
        }
        for sign in ['\u{600}', '\u{66b}', '\u{6dd}', '\u{890}', '\u{8e2}', '\u{10d30}', '\u{10e60}'] {
            assert!(link_domain_mismatch(&format!("<a href=\"https://x.io/\">x.io/{sign}www.bank-example.com</a>")), "{:x}", sign as u32);
        }
        // Such digits beside the name of the site the link leads to are no warning.
        assert!(!link_domain_mismatch("<a href=\"https://www.bank-example.com/\">www.bank-example.com/\u{661}\u{662}\u{663}</a>"));
        assert!(!link_domain_mismatch("<a href=\"https://www.bank-example.com/\">\u{661}\u{662} www.bank-example.com</a>"));
    }

    #[test]
    fn fifteenth_05_an_anchor_left_open_in_a_cell_ends_with_the_cell() {
        // The first link is never closed. The words after the second are no words of the first.
        let html = r#"<table><tr><td><a href="https://cdn.mailer-example.com/1">Logo</td><td><a href="https://www.brand-example.com/2">Shop</a> Visit www.brand-example.com</td></tr></table>"#;
        assert!(written_link_mismatch(html, None).is_none(), "the words of the next cell were read as the open link's");
        assert!(!link_domain_mismatch(html));
        // The same where the cells are ended by nothing but the next cell, a caption, or the table.
        for html in [
            r#"<table><tr><td><a href="https://cdn.mailer-example.com/1">Logo<td>Visit www.brand-example.com</table>"#,
            r#"<table><caption><a href="https://cdn.mailer-example.com/1">Logo</caption><tr><td>Visit www.brand-example.com</td></tr></table>"#,
            r#"<table><tr><th><a href="https://cdn.mailer-example.com/1">Logo</th></tr></table><p>Visit www.brand-example.com</p>"#,
        ] {
            assert!(written_link_mismatch(html, None).is_none(), "{html}");
        }
        // Inside its own cell an open link still answers for its words, to the end of the cell.
        let spoof = r#"<table><tr><td><a href="https://cdn.mailer-example.com/1">Logo <b>www.brand-example.com</b></td><td>More</td></tr></table>"#;
        let found = written_link_mismatch(spoof, None).expect("the open link is not read");
        assert_eq!((found.shown.as_str(), found.target.as_str()), ("www.brand-example.com", "cdn.mailer-example.com"));
        // A table inside a link ends only the anchors opened in it: the link goes on after it.
        let around = r#"<a href="https://cdn.mailer-example.com/1"><table><tr><td><a href="https://www.brand-example.com/2">Shop</td></tr></table> www.brand-example.com</a>"#;
        assert!(written_link_mismatch(around, None).is_some(), "the link around the table ended with it");
    }

    #[test]
    fn fifteenth_07_only_an_anchor_that_leads_somewhere_is_a_link() {
        for none in [
            "<article>News</article>",
            "<address>1 Main Street</address>",
            "<ARTICLE class=\"x\"><abbr title=\"href\">a</abbr></ARTICLE>",
            "<a name=\"top\">Top</a>",
            "<a>nothing</a>",
            "<area href=\"https://x.test/\">",
        ] {
            assert!(!has_anchor(none), "{none}");
            let long = format!("{}{none}", "<p>word</p>".repeat(HTML_LIMIT / 11 + 1));
            assert!(!links_unchecked(&long), "{none}");
        }
        for link in [
            "<a href=\"https://x.test/\">x</a>",
            "<A\nHREF='https://x.test/'>x</A>",
            "<a title=\"a > b\" href=\"https://x.test/\">x</a>",
            "<a/href=https://x.test/>x</a>",
            "<article><a class=x href=https://x.test/>x</a></article>",
        ] {
            assert!(has_anchor(link), "{link}");
            let long = format!("{}{link}", "<p>word</p>".repeat(HTML_LIMIT / 11 + 1));
            assert!(links_unchecked(&long), "{link}");
        }
    }

    #[test]
    fn sixteenth_02_finding_a_link_in_a_copy_takes_time_in_step_with_its_length() {
        // No address, an address of another name, or not there at all.
        for none in [
            "<a name=\"href\">x</a>",
            "<a data-href=\"https://x.test/\">x</a>",
            "<a title='href=\"https://x.test/\"'>x</a>",
            "<!-- <a href=\"https://x.test/\">x</a> -->",
            "<a \"",
            "<a href=\"https://x.test/",
        ] {
            assert!(!has_anchor(none), "{none}");
        }
        assert!(has_anchor("<!-- gone --><a data-href=\"no\" href=\"https://x.test/\">x</a>"));
        // Megabytes of anchors that never end, each with a quote that never closes. Such a
        // copy is one tag with more parts than any tag has: it is taken to have a link, at once.
        let started = std::time::Instant::now();
        for unit in ["<a \"", "<a '", "<a ", "<a href=\"", "<a title=\">\" "] {
            let long = unit.repeat(4 * 1024 * 1024 / unit.len());
            assert!(crowded_tag(&long) && has_anchor(&long), "{unit}");
            assert!(links_unchecked(&long), "{unit}");
        }
        // A tag with a hundred thousand attributes of different names, which costs the reader
        // of tags the square of that: not read, and taken to have a link.
        let names: String = (0..100_000).map(|n| format!("a{n} ")).collect();
        for bomb in [
            format!("<a {names}"),
            format!("<a {names}>x</a>"),
            format!("<p>Hello</p><i {names}><a x>"),
            format!("<a q=\">\" {}", names.replace(' ', "=\">\" ")),
            // A `=` where a name may begin is the first letter of a name, and the quote after it is another.
            format!("<a =\" {names}\">x</a>"),
            // A quote inside a value that has begun without one opens nothing.
            format!("<a x=y=\" {names}\">x</a>"),
            format!("<a x= = \"{names}\">x</a>"),
            // Whatever the reader of tags is in when it comes to the tag: a comment that
            // a script ends, a title that ends inside what looks like a value, or a comment.
            format!("<script><!--</script><a {names}>"),
            format!("<title><x a=\"</title><a {names}>"),
            format!("<!-- <a {names}> --><a name=x>y</a>"),
            format!("<a href=x></a {names}>"),
        ] {
            assert!(crowded_tag(&bomb) && has_anchor(&bomb), "{}", &bomb[..40]);
            assert!(links_unchecked(&bomb) && linked(&bomb).is_none(), "{}", &bomb[..40]);
        }
        // A short copy with one such tag is not read either, and says so.
        let crowd: String = (0..TAG_PARTS + 1).map(|n| format!("a{n} ")).collect();
        let short = format!("<p>Hello</p><a {crowd}href=\"https://x.test/\">x</a>");
        assert!(short.len() < HTML_LIMIT && crowded_tag(&short) && links_unchecked(&short) && linked(&short).is_none());
        let honest = "<p>Hello</p><a href=\"https://x.test/\">x</a>";
        assert!(!links_unchecked(honest) && linked(honest).is_some());
        // As many attributes as a tag may have, in hundreds of tags, and no link: read, and none found.
        let full: String = (0..TAG_PARTS - 1).map(|n| format!("a{n} ")).collect();
        let tags = format!("<a {full}>x</a>").repeat(200);
        assert!(!crowded_tag(&tags) && !has_anchor(&tags));
        // What only looks crowded is not: words between tags, a value with spaces in it, and a `<` that starts no tag.
        let words = "word ".repeat(5000);
        for plain in [format!("<p>{words}</p><a name=x>y</a>"), format!("<a title=\"{words}\" name=x>y</a>"), format!("<a title='{words}' name=x>y</a>"), format!("a < b {words}<a name=x>y</a>")] {
            assert!(!crowded_tag(&plain) && !has_anchor(&plain), "{}", &plain[..40]);
        }
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(20), "reading these copies for a link took {took:?}");
        // And as many that do lead somewhere are found.
        assert!(has_anchor(&"<a href=x>y</a>".repeat(200_000)));
    }

    /// A tag of a hundred thousand attributes and no link in the message:
    /// the copies that are stored have no such tag, the words of the
    /// message are still in them, and the page is laid out in good time.
    #[test]
    fn eighteenth_02_a_crowded_tag_is_made_text_before_anything_reads_the_message() {
        let names: String = (0..100_000).map(|n| format!("b{n} ")).collect();
        let started = std::time::Instant::now();
        for bomb in [
            format!("<p {names}>Hello there</p><table><tr><td>Second row</td></tr></table>"),
            format!("<p>Hello there</p><div =\" {names}\">x</div><p>Second row</p>"),
            format!("<script><!--</script><p {names}>Hello there</p><p>Second row</p>"),
            format!("<title><x a=\"</title><p {names}>Hello there</p><p>Second row</p>"),
            format!("<p>Hello there</p></p {names}><p>Second row</p>"),
            format!("<p>Hello there</p><p>Second row</p><i {names}"),
        ] {
            let what = &bomb[..40];
            assert!(crowded_tag(&bomb), "{what}");
            let bounded = uncrowded(&bomb);
            assert!(!crowded_tag(&bounded), "{what}");
            assert!(bounded.len() < 200, "the tag is cut down to its name: {what}: {} letters are left", bounded.len());
            let (safe, pictures) = crate::provider::mime::stored_html(&bomb);
            assert!(!crowded_tag(&safe) && !crowded_tag(&pictures), "{what}");
            assert!(safe.contains("Hello there") && safe.contains("Second row"), "{what}: {}", &safe[..safe.len().min(120)]);
            // No tag of the stored copy has more attributes than the cleaner keeps.
            tokens(&safe, |token| {
                if let Token::TagToken(tag) = token {
                    assert!(tag.attrs.len() <= 32, "{what}: a tag of {} attributes was stored", tag.attrs.len());
                }
            });
            // What is stored is short, and the layout and the check of its links read it.
            assert!(safe.len() < 400 && !links_unchecked(&safe), "{what}: {} letters are stored", safe.len());
            assert!(mail::anchors(&safe).is_some_and(|links| links.is_empty()), "{what}");
        }
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(30), "cleaning and reading six such messages took {took:?}");
        // A message with no such tag is not copied.
        let honest = "<p>Hello</p>".repeat(400);
        assert!(matches!(uncrowded(&honest), std::borrow::Cow::Borrowed(_)));
        // Every crowded tag of a copy is made text, and the rest is as it was.
        let crowd: String = (0..TAG_PARTS + 1).map(|n| format!("b{n} ")).collect();
        let two = format!("<p {crowd}>one</p><b>kept</b><i {crowd}>two</i>");
        assert_eq!(&*uncrowded(&two), "<p>one</p><b>kept</b><i>two</i>");
        // A crowded tag that closes something still closes it: what follows a style, a script,
        // a title or a text area is still in the message.
        for name in ["style", "script", "title", "textarea"] {
            let closed = format!("<p>Hello there</p><{name}>x</{name} {crowd}><p>Second row</p><a href=\"https://evil.x.io/\">www.bank-example.com</a>");
            assert_eq!(*uncrowded(&closed), format!("<p>Hello there</p><{name}>x</{name}><p>Second row</p><a href=\"https://evil.x.io/\">www.bank-example.com</a>"));
            let (safe, _) = crate::provider::mime::stored_html(&closed);
            assert!(safe.contains("Hello there") && safe.contains("Second row"), "{name}: {safe}");
            // The link after it is read, and found out.
            let links = mail::anchors(&safe).expect("the page is laid out");
            assert_eq!(links.iter().map(|a| a.href.as_str()).collect::<Vec<_>>(), ["https://evil.x.io/"], "{name}");
            let found = first_link_mismatch(&safe, None).expect("the link names another site");
            assert_eq!((found.shown.as_str(), found.target.as_str()), ("www.bank-example.com", "evil.x.io"), "{name}");
        }
        // A tag that begins inside another that is cut away goes with it, and nothing is left crowded.
        let nested = format!("<p>Hello there</p><x a='<i {crowd}' {crowd}><p>Second row</p>");
        let cut = uncrowded(&nested);
        assert!(!crowded_tag(&cut) && cut.starts_with("<p>Hello there</p>") && cut.ends_with("<p>Second row</p>") && cut.len() < 80, "{cut}");
        // One attribute fewer is a tag as any other.
        let full: String = (0..TAG_PARTS).map(|n| format!("b{n} ")).collect();
        assert!(!crowded_tag(&format!("<p {full}>one</p>")) && crowded_tag(&format!("<p {full}b>one</p>")));
    }

    #[test]
    fn fourteenth_02_a_host_drawn_out_of_the_order_it_is_written_in_is_still_read() {
        // Written: the site the link leads to, a Hebrew mark, another site. Drawn
        // from right to left the other site can come first, with the true one as its path.
        let words = "x.io/\u{5f3}www.bank-example.com";
        assert_eq!(hosts_written(words), ["x.io"]);
        assert_eq!(extract_hosts_from_link_text(words), ["x.io", "www.bank-example.com"]);
        let html = format!(r#"<a href="https://x.io/" dir="rtl" style="text-align:left">{words}</a>"#);
        for found in [first_link_mismatch(&html, None), shown_link_mismatch(&html, None), written_link_mismatch(&html, None)] {
            let found = found.expect("the other site is not read");
            assert_eq!((found.shown.as_str(), found.target.as_str()), ("www.bank-example.com", "x.io"));
        }
        // Arabic letters between two names part them too.
        assert!(link_domain_mismatch("<a href=\"https://x.io/\">x.io\u{644}www.bank-example.com</a>"));
        // Words of a right to left script beside the name of the site the link leads to are no warning.
        for honest in [
            "<a href=\"https://www.bank-example.com/\">\u{632}\u{648}\u{631}\u{648}\u{627} www.bank-example.com \u{627}\u{644}\u{622}\u{646}</a>",
            "<a href=\"https://www.bank-example.com/\">bank-example.com/\u{5e9}\u{5dc}\u{5d5}\u{5dd}</a>",
            "<a href=\"https://www.bank-example.com/\">\u{5e9}\u{5dc}\u{5d5}\u{5dd}</a>",
        ] {
            assert!(!link_domain_mismatch(honest), "{honest}");
        }
    }

    #[test]
    fn fourteenth_05_a_long_honest_link_is_not_read_cut_in_two() {
        // Wherever a stretch of the words ends, the word it ends in is read whole.
        for pad in 1000..1030 {
            let words = format!("{}www.bank-example.test and more words after it", "a ".repeat(pad));
            let html = format!(r#"<a href="https://www.bank-example.test/x">{words} {words}</a>"#);
            assert!(written_link_mismatch(&html, None).is_none(), "a false warning with {pad} words before the name");
            assert!(first_link_mismatch(&html, None).is_none(), "{pad}");
            // And a name that is another site's is found at the same places.
            let other = format!(r#"<a href="https://evil-example.test/x">{words} {words}</a>"#);
            let found = written_link_mismatch(&other, None).unwrap_or_else(|| panic!("no warning with {pad} words before the name"));
            assert_eq!(found.shown, "www.bank-example.test", "{pad}");
        }
    }

    #[test]
    fn fourteenth_06_the_markup_keeps_its_anchors_as_they_open_and_close() {
        let found = |html: &str| written_link_mismatch(html, None).map(|found| (found.shown, found.target));
        let warned = Some(("www.bank-example.test".to_owned(), "login.evil-example.test".to_owned()));
        // An anchor whose address has no host is no link of its own, and ends nothing.
        for inner in [r##"href="#top""##, r#"href="mailto:a@x.test""#, r#"href="""#, r#"name="z""#] {
            let inside = format!(r#"<a href="https://login.evil-example.test/x"><a {inner}>www.bank-example.test</a></a>"#);
            assert_eq!(found(&inside), warned, "{inside}");
            let after = format!(r#"<a href="https://login.evil-example.test/x"><a {inner}>Sign in</a> at www.bank-example.test</a>"#);
            assert_eq!(found(&after), warned, "{after}");
        }
        // A link inside a link: when it closes, the words are the outer link's again.
        let nested = r#"<a href="https://login.evil-example.test/x"><a href="https://ok-example.test/">ok-example.test</a> or www.bank-example.test</a>"#;
        assert_eq!(found(nested), warned);
        let before = r#"<a href="https://login.evil-example.test/x">www.bank-example.test <a href="https://ok-example.test/">ok-example.test</a></a>"#;
        assert_eq!(found(before), warned);
        // Each is checked against its own address, and honest ones are no warning.
        let honest = r#"<a href="https://www.bank-example.test/x">bank-example.test <a href="https://ok-example.test/">ok-example.test</a> bank-example.test</a> <a href="https://ok-example.test/">ok-example.test</a>"#;
        assert_eq!(found(honest), None);
        // Left open at the end, every one of them is still read.
        let open = r#"<a href="https://login.evil-example.test/x">www.bank-example.test <a href="https://ok-example.test/">ok-example.test"#;
        assert_eq!(found(open), warned);
        // An end with no start, and anchors opened without end, break nothing.
        assert_eq!(found(r#"</a></a><a href="https://login.evil-example.test/x">www.bank-example.test</a>"#), warned);
        let deep = format!(r#"{}www.bank-example.test"#, r#"<a href="https://login.evil-example.test/x">"#.repeat(200));
        assert_eq!(found(&deep), warned);
    }

    #[test]
    fn fourteenth_07_the_links_of_the_reader_s_own_layout_are_the_ones_judged() {
        let spoof = r#"<table><tr><td style="padding:8px"><a href="https://x.evil-example.test/">www.bank-example<span style="display:none">.evil-example.test/</span>.test</a></td></tr></table><img src="https://cdn.x.test/a.png">"#;
        let honest = r#"<table><tr><td style="padding:8px"><a href="https://www.bank-example.test/">www.bank-example.test</a></td></tr></table><img src="https://cdn.x.test/a.png">"#;
        let copy = |html: &str| crate::provider::mime::picture_html(html);
        let page = |html: &str| layout(&copy(html)).expect("the copy is laid out").page();
        assert!(matches!(page(spoof), PageLinks::Laid(_)));
        let judged = |picture_html: String, page: PageLinks| {
            let input = PolicyInput { html: crate::provider::mime::safe_html(spoof), picture_html, page, ..Default::default() };
            decide_pictures(&input, |_, _| false)
        };
        let warned = Decision::Block(BlockReason::LinkDomainMismatch);
        // As the reader hands it over: the page of the copy, laid out once.
        assert_eq!(judged(copy(spoof), page(spoof)), warned);
        // Nobody laid it out: it is parsed for the judging.
        assert_eq!(judged(copy(spoof), PageLinks::Unread), warned);
        // The links are taken from the layout handed over, and the copy is not parsed again:
        // with the layout of another message, this one is judged by that one's links.
        assert_eq!(judged(copy(spoof), page(honest)), Decision::Allow);
        assert_eq!(judged(copy(honest), page(spoof)), warned);
        // Shown as rich text there is no page, and the markup as written is what is shown.
        assert_eq!(judged(copy(spoof), PageLinks::Rich), Decision::Allow);
    }

    #[test]
    fn fourteenth_08_a_message_too_long_to_read_is_held_only_for_links_and_only_from_a_stranger() {
        let filler = "<p>word</p>".repeat(HTML_LIMIT / 11 + 1);
        let linked = format!(r#"{filler}<a href="https://news-example.test/">News</a>"#);
        assert!(links_unchecked(&linked) && !links_unchecked(&filler));
        let input = |html: &str| PolicyInput { html: html.to_owned(), folder: "Inbox".into(), folder_role: "inbox".into(), ..Default::default() };
        // Links past the end nobody read: held, and the bar says why.
        assert_eq!(
            decide_pictures_with_link(&input(&linked), |_, _| false),
            (Decision::Block(BlockReason::LinkDomainMismatch), Some(WarningDetail::Unchecked))
        );
        // No link in it: nothing is unread that could deceive.
        assert_eq!(decide_pictures_with_link(&input(&filler), |_, _| false), (Decision::Allow, None));
        // From a sender the reader trusts, and in the reader's own mail, it is not held.
        assert_eq!(decide_pictures_with_link(&input(&linked), |_, _| true), (Decision::Allow, None));
        // The reader's own mail is what the reader wrote, in a folder the server
        // or the provider names as Sent. A folder only called Sent, or a message
        // there from somebody else, is a stranger's still.
        let sent = PolicyInput {
            folder: "Sent".into(),
            folder_role: "sent".into(),
            folder_role_source: RoleSource::Provider,
            own_sender: true,
            ..input(&linked)
        };
        assert_eq!(decide_pictures_with_link(&sent, |_, _| false), (Decision::Allow, None));
        let held = (Decision::Block(BlockReason::LinkDomainMismatch), Some(WarningDetail::Unchecked));
        let named = PolicyInput { folder_role_source: RoleSource::NameInferred, ..sent.clone() };
        assert_eq!(decide_pictures_with_link(&named, |_, _| false), held);
        let another = PolicyInput { own_sender: false, ..sent.clone() };
        assert_eq!(decide_pictures_with_link(&another, |_, _| false), held);
        // A link that names another site within what was read is named, long message or not.
        let deceptive = format!(r#"<a href="https://evil-example.test/x">www.bank-example.test</a>{linked}"#);
        assert!(matches!(
            decide_pictures_with_link(&input(&deceptive), |_, _| true),
            (Decision::Block(BlockReason::LinkDomainMismatch), Some(WarningDetail::Link(_)))
        ));
        // Asking before pictures still asks, and holds a long message first.
        let asking = PolicyInput { ask_before_downloading: true, ..input(&linked) };
        assert_eq!(decide_pictures_with_link(&asking, |_, _| false).1, Some(WarningDetail::Unchecked));
        let asking = PolicyInput { ask_before_downloading: true, ..input(&filler) };
        assert_eq!(decide_pictures_with_link(&asking, |_, _| false), (Decision::Block(BlockReason::AskBeforeDownloading), None));
    }

    /// A link that only the layout finds, in a message the provider also
    /// flagged: the banner named the flag and not the link, for the rules
    /// read links as written and came to the flag first.
    #[test]
    fn twenty_sixth_6_a_link_the_layout_finds_is_named_before_what_the_provider_said() {
        let spoof = r#"<table><tr><td style="padding:8px"><a href="https://x.evil-example.test/">www.bank-example<span style="display:none">.evil-example.test/</span>.test</a></td></tr></table><img src="https://cdn.x.test/a.png">"#;
        let input = PolicyInput {
            html: crate::provider::mime::safe_html(spoof),
            picture_html: crate::provider::mime::picture_html(spoof),
            spam_flag: Some("YES".into()),
            ..Default::default()
        };
        // As written the link names the site it leads to, and only the flag is found.
        assert_eq!(suspicion_reason(&input, &authorship(&input), false), Some((BlockReason::ProviderSpamFlag, None)));
        let (decision, detail) = decide_pictures_with_link(&input, |_, _| false);
        assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
        assert!(matches!(detail, Some(WarningDetail::Link(_))), "{detail:?}");
        // With no such link the flag is what is said.
        let honest = spoof.replace("x.evil-example.test", "www.bank-example.test").replace(r#"<span style="display:none">.evil-example.test/</span>"#, "");
        let input = PolicyInput { html: crate::provider::mime::safe_html(&honest), picture_html: crate::provider::mime::picture_html(&honest), spam_flag: Some("YES".into()), ..Default::default() };
        assert_eq!(decide_pictures_with_link(&input, |_, _| false), (Decision::Block(BlockReason::ProviderSpamFlag), None));
    }

    /// A message stored again with a link that only the layout finds, or
    /// with links nobody read, is judged differently from before: the
    /// logo of its sender is looked up again.
    #[test]
    fn twenty_sixth_5_a_link_the_layout_finds_and_links_nobody_read_change_the_judging() {
        let plain = "<p>Hello world</p>";
        let spoof = r#"<table><tr><td style="padding:8px"><a href="https://x.evil-example.test/">www.bank-example<span style="display:none">.evil-example.test/</span>.test</a></td></tr></table>"#;
        let honest = r#"<table><tr><td style="padding:8px"><a href="https://www.bank-example.test/">www.bank-example.test</a></td></tr></table>"#;
        let sender = "news@acme.example";
        // As written the spoof names the site it leads to.
        assert!(written_link_mismatch(spoof, None).is_none(), "the test tests nothing: the link is deceptive as written");
        assert!(link_mismatch_changed(plain, spoof, sender));
        assert!(link_mismatch_changed(honest, spoof, sender));
        assert!(link_mismatch_changed(spoof, honest, sender));
        assert!(!link_mismatch_changed(plain, honest, sender));
        assert!(!link_mismatch_changed(spoof, spoof, sender));
        // Too long to be read to its end, with a link in it.
        let long = format!(r#"{}<a href="https://news-example.test/">News</a>"#, "<p>word</p>".repeat(HTML_LIMIT / 11 + 1));
        assert!(links_unchecked(&long));
        assert!(link_mismatch_changed(plain, &long, sender));
        assert!(link_mismatch_changed(&long, plain, sender));
    }

    /// The parser marks its link as one the footer may lie over. Only trying the
    /// page at several widths clears it, which needs the shaper.
    const PULLED: &str = r##"<p><a href="https://www.bank-example.test/">www.bank-example.test</a></p><p>One</p><p>Two</p><p>Three</p><div style="margin-top:-10px;background:#eeeeee;height:30px">Footer</div>"##;

    /// A sync judges links on its own thread, while the windows are on another.
    /// Slint gives its fonts to the thread of the windows, and panics on any other.
    #[test]
    fn a_worker_tries_a_page_while_another_thread_has_the_windows() {
        const TEST: &str =
            "pictures::tests::a_worker_tries_a_page_while_another_thread_has_the_windows";
        let _ = crate::diagnostics::logged_in_child(TEST, || {
            i_slint_backend_testing::init_integration_test_with_mock_time();
            std::thread::spawn(|| {
                let links = mail::anchors(PULLED).expect("the page is laid out");
                assert!(links[0].pulled && !links[0].overlapped);
                assert!(mail::keeps_trial_shaper());
            })
            .join()
            .expect("the worker lays the page out");
        });
    }

    /// The shaper of a thread is lent to each page that is tried. One that a
    /// panic left half way through a line fails on every line after it, so it
    /// must not be there for the next page.
    #[test]
    fn a_layout_that_panics_while_shaping_leaves_the_next_page_a_new_shaper() {
        const TEST: &str =
            "pictures::tests::a_layout_that_panics_while_shaping_leaves_the_next_page_a_new_shaper";
        let Some(log) = crate::diagnostics::logged_in_child(TEST, || {
            let plain = "<p>Hello</p>";
            let sender = "news@acme.example";
            let tried = || !mail::anchors(PULLED).expect("the page is laid out")[0].overlapped;
            assert!(tried());
            assert!(mail::keeps_trial_shaper());

            mail::UNCOVER_PANICS.set(true);
            assert!(link_mismatch_changed(plain, PULLED, sender));
            assert!(
                !mail::keeps_trial_shaper(),
                "the shaper in use at the panic is kept"
            );
            assert!(first_link_mismatch(PULLED, None).is_none());
            mail::UNCOVER_PANICS.set(false);

            assert!(tried());
            assert!(mail::keeps_trial_shaper());
            assert!(!link_mismatch_changed(plain, PULLED, sender));
        }) else {
            return;
        };
        let told: Vec<&str> = log
            .lines()
            .filter(|l| l.contains("event=mail.layout_panic"))
            .collect();
        assert_eq!(told.len(), 2, "{log}");
        for line in told {
            assert!(
                line.contains(r#"panic_site="src/pictures/mail.rs""#),
                "{line}"
            );
        }
    }

    /// A sync judges the links of every message whose HTML changed. A layout
    /// that fails must not end the sync, nor say what the message held.
    #[test]
    fn link_mismatch_changed_and_first_link_mismatch_survive_layout_panic_and_log_redacted_site() {
        const TEST: &str = "pictures::tests::link_mismatch_changed_and_first_link_mismatch_survive_layout_panic_and_log_redacted_site";
        let Some(log) = crate::diagnostics::logged_in_child(TEST, || {
            let plain = "<p>Hello</p>";
            let honest = r#"<p>Hi alice@contoso.com</p><a href="https://www.bank-example.test/">www.bank-example.test</a>"#;
            let spoof = r#"<a href="https://x.evil-example.test/">www.bank-example.test</a>"#;
            let sender = "news@acme.example";
            assert!(!link_mismatch_changed(plain, honest, sender));
            mail::LAYOUT_PANICS.set(true);
            // Nobody knows what the page shows: the sender's logo is looked up again.
            assert!(link_mismatch_changed(plain, honest, sender));
            assert!(link_mismatch_changed(honest, plain, sender));
            // The markup as written is still read.
            assert!(first_link_mismatch(honest, None).is_none());
            assert!(first_link_mismatch(spoof, None).is_some());
            mail::LAYOUT_PANICS.set(false);
            // What the layout recovered from is not told of a later failure.
            let _ = crate::run_job("sync", || -> Result<()> {
                std::panic::resume_unwind(Box::new("later"))
            });
        }) else {
            return;
        };
        let told: Vec<&str> = log
            .lines()
            .filter(|l| l.contains("event=mail.layout_panic"))
            .collect();
        assert_eq!(told.len(), 4, "{log}");
        for line in told {
            assert!(
                line.contains("WARN") && line.contains(r#"panic_site="src/pictures/mail.rs""#),
                "{line}"
            );
            assert!(
                line.contains(r#"kind="other""#) && !line.contains(r#"line="0""#),
                "{line}"
            );
        }
        let job = log
            .lines()
            .find(|l| l.contains("event=job.panic"))
            .expect("the later failure is told");
        assert!(job.contains(r#"panic_site="unknown""#), "{job}");
        for leaked in ["contoso", "bank-example", "evil-example", "no layout of"] {
            assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
        }
    }

    #[test]
    fn psl_private_suffixes_idna_and_bounded_link_text() {
        // Private PSL suffix: bank.github.io != attacker.github.io, sub.bank.github.io == bank.github.io.
        assert!(link_domain_mismatch(
            r#"<a href="https://attacker.github.io/login">https://bank.github.io/login</a>"#
        ));
        assert!(link_domain_mismatch(
            r#"<a href="https://attacker.github.io/login">bank.github.io</a>"#
        ));
        assert!(!link_domain_mismatch(
            r#"<a href="https://sub.bank.github.io/docs">https://bank.github.io/home</a>"#
        ));

        // IDNA: Cyrillic homoglyph 'а' (U+0430) vs ASCII 'a' is caught as a mismatch.
        assert!(link_domain_mismatch(
            "<a href=\"https://b\u{0430}nk.com/login\">https://bank.com/login</a>"
        ));
        assert!(link_domain_mismatch(
            "<a href=\"https://evil.com/login\">b\u{0430}nk.com</a>"
        ));

        // IDNA: equivalent Unicode and punycode normalize to the same domain.
        assert!(!link_domain_mismatch(
            "<a href=\"https://xn--bcher-kva.de/order\">https://b\u{00fc}cher.de/order</a>"
        ));
        assert!(link_domain_mismatch(
            "<a href=\"https://evil.de/order\">https://xn--bcher-kva.de/order</a>"
        ));

        // Link-text byte limit enforced on appended bytes even across multi-byte UTF-8 boundaries.
        let mut buf = "a".repeat(LINK_TEXT_LIMIT - 2);
        push_bounded(&mut buf, "éééééé", LINK_TEXT_LIMIT);
        assert!(buf.len() <= LINK_TEXT_LIMIT);
        assert!(buf.ends_with('é'));
        let huge = format!(
            "<a href=\"https://evil.test\">{} https://bank.com</a>",
            "ü".repeat(2000)
        );
        // Read a stretch at a time: words past 2048 bytes are still read.
        assert!(link_domain_mismatch(&huge));
    }

    #[test]
    fn worker_drops_grants_on_navigation_reclassification_and_hard_blocks_junk() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        store.set_ask_before_pictures(true).unwrap();
        let (tx, rx) = mpsc::channel();
        let (worker, thread) = Worker::start(
            store,
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| {
                CALLS.fetch_add(1, Ordering::Relaxed);
                Some(png())
            },
            move |blocked, failed| tx.send((blocked, failed)).unwrap(),
        );
        let send = |selection: u64, id: &str, folder: &str, role: &str, once: bool| {
            let html = r#"<img src="https://cdn.example.test/x.png">"#.to_owned();
            worker.request(Request {
                prepared: layout(&html).unwrap(),
                account: "a".into(),
                id: id.into(),
                sender: "s@example.test".into(),
                once,
                html: html.clone(),
                files: Value::Null,
                policy: PolicyInput {
                    folder: folder.into(),
                    folder_role: role.into(),
                    has_policy_evidence: true,
                    html,
                    ..Default::default()
                },
                generation: 0,
                picture_generation: 0,
                selection,
            });
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        };

        // Grant once on message m1 (selection 1) in Inbox -> allowed, and kept on same-selection refresh.
        assert_eq!(send(1, "m1", "inbox", "inbox", true), (false, false));
        assert_eq!(send(1, "m1", "inbox", "inbox", false), (false, false));
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);

        // Navigating to plain-text B (no picture job sent to worker!) and back to m1 advances
        // selection lifetime (1 -> 3), dropping m1's one-time grant.
        assert_eq!(send(3, "m1", "inbox", "inbox", false), (true, false));

        // Navigating to m2 and back to m1 also drops m1's one-time grant.
        assert_eq!(send(3, "m1", "inbox", "inbox", true), (false, false));
        assert_eq!(send(4, "m2", "inbox", "inbox", false), (true, false));
        assert_eq!(send(5, "m1", "inbox", "inbox", false), (true, false));
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);

        // Re-grant m1, then move m1 into Junk -> grant dropped and Junk stays hard-blocked even with once=true.
        assert_eq!(send(5, "m1", "inbox", "inbox", true), (false, false));
        assert_eq!(send(5, "m1", "junkemail", "junk", false), (true, false));
        assert_eq!(send(5, "m1", "junkemail", "junk", true), (true, false));
        // Moving back to Inbox does not resurrect the dropped grant.
        assert_eq!(send(5, "m1", "inbox", "inbox", false), (true, false));
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);

        drop(worker);
        thread.join().unwrap();
    }

    #[test]
    fn blocked_picture_capacity_returns_error_and_keeps_in_memory_denial() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({"provider":"imap","email":"me@test","folders":[{"id":"inbox","name":"Inbox","role":"inbox"}]}))
            .unwrap();
        for i in 0..1024 {
            assert!(!store
                .picture_permission(&account, &format!("s{i}@example.test"), Some(false))
                .unwrap());
        }
        // 1,025th blocked sender (with NO prior allow entry) must return distinct
        // PictureLimitReached error AND still bump picture_policy_epoch.
        let epoch_no_allow = store.picture_policy_epoch();
        let err = store
            .picture_permission(&account, "overflow@example.test", Some(false))
            .unwrap_err();
        assert!(err.is::<crate::store::PictureLimitReached>(), "{err}");
        assert!(
            store.picture_policy_epoch() > epoch_no_allow,
            "capacity error must bump picture_policy_epoch even when no allow entry existed"
        );

        // Capacity-error path that revokes an existing allow-list entry MUST bump picture_policy_epoch.
        store
            .picture_permission(&account, "revoked-at-cap@example.test", Some(true))
            .unwrap();
        let epoch_before = store.picture_policy_epoch();
        let cap_err = store
            .picture_permission(&account, "revoked-at-cap@example.test", Some(false))
            .unwrap_err();
        assert!(cap_err.is::<crate::store::PictureLimitReached>(), "{cap_err}");
        assert!(
            store.picture_policy_epoch() > epoch_before,
            "revoking allow-list entry on capacity error must bump picture_policy_epoch"
        );
        assert!(
            !store
                .pictures_allowed(&account, "revoked-at-cap@example.test", false)
                .unwrap()
        );

        // 1,025th allowed sender must also return distinct PictureLimitReached error (not Ok(false)).
        let allow_acct = store
            .connect_account(json!({"provider":"imap","email":"allow@test","folders":[{"id":"inbox","name":"Inbox","role":"inbox"}]}))
            .unwrap();
        for i in 0..1024 {
            assert!(store
                .picture_permission(&allow_acct, &format!("a{i}@example.test"), Some(true))
                .unwrap());
        }
        let allow_err = store
            .picture_permission(&allow_acct, "overflow-allow@example.test", Some(true))
            .unwrap_err();
        assert!(allow_err.is::<crate::store::PictureLimitReached>(), "{allow_err}");

        // Worker retains in-memory denial for the overflow sender.
        let (tx, rx) = mpsc::channel();
        let (worker, thread) = Worker::start(
            store,
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| panic!("overflow blocked sender must never reach HTTP"),
            move |blocked, failed| tx.send((blocked, failed)).unwrap(),
        );
        worker
            .permission(account.clone(), "overflow@example.test".into(), false)
            .unwrap();
        let html = r#"<img src="https://cdn.example.test/x.png">"#.to_owned();
        worker.request(Request {
            prepared: layout(&html).unwrap(),
            account,
            id: "m".into(),
            sender: "overflow@example.test".into(),
            once: false,
            html: html.clone(),
            files: Value::Null,
            policy: PolicyInput {
                folder: "inbox".into(),
                folder_role: "inbox".into(),
                has_policy_evidence: true,
                html,
                ..Default::default()
            },
            generation: 0,
            picture_generation: 0,
            selection: 1,
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (true, false));
        drop(worker);
        thread.join().unwrap();
    }

    #[test]
    fn privacy_toggle_publishes_synchronously_and_block_sender_survives_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let account;
        {
            let store = Arc::new(Store::open(tmp.path()).unwrap());
            account = store
                .connect_account(json!({"provider":"imap","email":"me@test","folders":[{"id":"inbox","name":"Inbox","role":"inbox"}]}))
                .unwrap();
            // Synchronous publish takes effect before any background DB write, and an older
            // queued persist(false, old_rev) never clobbers the newer runtime atomic or disk.
            assert!(!store.ask_before_pictures().unwrap());
            let rev_false = store.publish_ask_before_pictures(false);
            let rev_true = store.publish_ask_before_pictures(true);
            assert!(store.ask_before_pictures().unwrap());
            store.persist_ask_before_pictures(true, rev_true).unwrap();
            store.persist_ask_before_pictures(false, rev_false).unwrap();
            assert!(store.ask_before_pictures().unwrap());

            // Worker::block_sender persists to RocksDB and revokes prior picture allow.
            store.pictures_allowed(&account, "bad@evil.test", true).unwrap();
            let (tx, rx) = mpsc::channel();
            let (worker, thread) = Worker::start(
                store.clone(),
                Default::default(),
                Arc::new(AtomicU64::new(0)),
                |_| Some(png()),
                move |blocked, failed| tx.send((blocked, failed)).unwrap(),
            );
            worker
                .block_sender(account.clone(), "bad@evil.test".into(), true)
                .unwrap();
            let html = r#"<img src="https://cdn.example.test/x.png">"#.to_owned();
            worker.request(Request {
                prepared: layout(&html).unwrap(),
                account: account.clone(),
                id: "m".into(),
                sender: "bad@evil.test".into(),
                once: true,
                html: html.clone(),
                files: Value::Null,
                policy: PolicyInput {
                    folder: "inbox".into(),
                    folder_role: "inbox".into(),
                    has_policy_evidence: true,
                    html,
                    ..Default::default()
                },
                generation: 0,
                picture_generation: 0,
                selection: 1,
            });
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (true, false));
            drop(worker);
            thread.join().unwrap();
        }
        // Reopen Store to verify blocked sender AND non-clobbered privacy toggle survived restart.
        let reopened = Store::open(tmp.path()).unwrap();
        assert!(reopened.ask_before_pictures().unwrap());
        assert!(reopened.is_blocked_sender(&account, "bad@evil.test").unwrap());
        assert!(!reopened.pictures_allowed(&account, "bad@evil.test", false).unwrap());
    }

    #[test]
    fn store_trusted_sender_contacts_correspondents_blocked_and_worker_default_load() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [
                    {"id": "inbox", "name": "Inbox", "role": "inbox"},
                    {"id": "junkemail", "name": "Junk Email", "role": "junk"}
                ]
            }))
            .unwrap();

        // Global toggle defaults to off and persists.
        assert!(!store.ask_before_pictures().unwrap());
        store.set_ask_before_pictures(true).unwrap();
        assert!(store.ask_before_pictures().unwrap());
        store.set_ask_before_pictures(false).unwrap();
        assert!(!store.ask_before_pictures().unwrap());

        // folder_role returns Some for known folders and None for unknown opaque IDs.
        assert_eq!(store.folder_role(&account, "inbox").unwrap().as_deref(), Some("inbox"));
        assert_eq!(store.folder_role(&account, "junkemail").unwrap().as_deref(), Some("junk"));
        assert_eq!(store.folder_role(&account, "AQMkOpaqueUnknown").unwrap(), None);

        // Contacts (account + local), sent-to correspondents, allowed senders, and safe-senders hook.
        assert!(!store.trusted_sender(&account, "stranger@example.test").unwrap());
        store
            .save_item(
                &account,
                "people",
                json!({"displayName": "Contact One", "emailAddresses": [{"address": "contact@example.test"}]}),
            )
            .unwrap();
        store
            .save_item(
                crate::calendar::LOCAL,
                "people",
                json!({"displayName": "Local Contact", "emailAddresses": [{"address": "local-contact@example.test"}]}),
            )
            .unwrap();
        store
            .note_correspondents(&account, &["sent-to@example.test".into()])
            .unwrap();
        store
            .pictures_allowed(&account, "allowed@example.test", true)
            .unwrap();
        store
            .set_safe_sender(&account, "safe@example.test", true)
            .unwrap();
        for addr in [
            "contact@example.test",
            "local-contact@example.test",
            "sent-to@example.test",
            "allowed@example.test",
            "safe@example.test",
        ] {
            assert!(store.trusted_sender(&account, addr).unwrap(), "{addr}");
        }

        // Blocked sender list.
        store
            .set_blocked_sender(&account, "blocked@evil.test", true)
            .unwrap();
        assert!(store.is_blocked_sender(&account, "blocked@evil.test").unwrap());

        // End-to-end Worker verification:
        static DOWNLOADS: AtomicU64 = AtomicU64::new(0);
        let (tx, rx) = mpsc::channel();
        let (worker, thread) = Worker::start(
            store.clone(),
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| {
                DOWNLOADS.fetch_add(1, Ordering::Relaxed);
                Some(png())
            },
            move |blocked, failed| tx.send((blocked, failed)).unwrap(),
        );
        let send_msg = |id: &str, sender: &str, folder: &str, role: &str| {
            let html = r#"<img src="https://cdn.example.test/hero.png">"#.to_owned();
            let policy = PolicyInput {
                account: account.clone(),
                sender: sender.into(),
                from_name: "Normal Sender".into(),
                folder: folder.into(),
                folder_role: role.into(),
                provider: ReceivingProvider::Generic,
                has_policy_evidence: true,
                html: html.clone(),
                ..Default::default()
            };
            worker.request(Request {
                prepared: layout(&html).unwrap(),
                account: account.clone(),
                id: id.into(),
                sender: sender.into(),
                once: false,
                html,
                files: Value::Null,
                policy,
                generation: 0,
                picture_generation: 0,
                selection: 1,
            });
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        };

        // Normal Inbox stranger loads by default.
        assert_eq!(send_msg("m1", "stranger@example.test", "inbox", "inbox"), (false, false));
        assert_eq!(DOWNLOADS.load(Ordering::Relaxed), 1);

        // Junk blocks without downloading (not even cached pixels).
        assert_eq!(send_msg("m2", "contact@example.test", "junkemail", "junk"), (true, false));
        assert_eq!(DOWNLOADS.load(Ordering::Relaxed), 1);

        // Blocked sender blocks without downloading.
        assert_eq!(send_msg("m3", "blocked@evil.test", "inbox", "inbox"), (true, false));
        assert_eq!(DOWNLOADS.load(Ordering::Relaxed), 1);

        // Global toggle ON: blocks stranger, allows contact and sent-to correspondent.
        store.set_ask_before_pictures(true).unwrap();
        assert_eq!(send_msg("m4", "stranger@example.test", "inbox", "inbox"), (true, false));
        assert_eq!(send_msg("m5", "contact@example.test", "inbox", "inbox"), (false, false));
        assert_eq!(send_msg("m6", "sent-to@example.test", "inbox", "inbox"), (false, false));

        drop(worker);
        thread.join().unwrap();
    }

    #[test]
    fn mime_and_graph_headers_feed_policy_input() {
        let raw = b"From: \"boss@company.com\" <spoof@evil.test>\r\n\
To: me@example.test\r\n\
Subject: Wire\r\n\
Authentication-Results: mx.test; dmarc=fail (p=REJECT dis=REJECT) header.from=company.com\r\n\
ARC-Authentication-Results: i=1; mx.test; dkim=fail\r\n\
X-Spam-Flag: YES\r\n\
X-MS-Exchange-Organization-SCL: 6\r\n\
Content-Type: text/html\r\n\r\n\
<p><a href=\"https://evil.test/pay\">https://company.com/pay</a><img src=\"https://evil.test/px.png\"></p>";
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-14T10:00:00+00:00").unwrap();
        let rec = crate::provider::mime::read(raw, when);
        assert_eq!(rec["policyEvidenceVersion"], POLICY_EVIDENCE_VERSION);
        let input = policy_input_from_record("a", &rec, "inbox", rec["html"].as_str().unwrap());
        assert!(input.has_policy_evidence);
        assert_eq!(input.auth_headers.len(), 2);
        assert_eq!(input.auth_headers[0].kind, AuthHeaderKind::Auth);
        assert_eq!(input.auth_headers[1].kind, AuthHeaderKind::Arc);
        assert_eq!(input.spam_flag.as_deref(), Some("YES"));
        assert_eq!(input.exchange_scl, Some(6));
        assert_eq!(
            evaluate_auth_with_host(&input.auth_headers, ReceivingProvider::Generic, Some("mx.test")),
            AuthOutcome::Fail
        );
        // Without a matching trusted IMAP server host, Generic IMAP ignores arbitrary A-R (allow).
        assert_eq!(
            evaluate_auth(&input.auth_headers, ReceivingProvider::Generic),
            AuthOutcome::Missing
        );
        assert!(display_name_impersonates(&input.from_name, &input.sender));
        assert!(link_domain_mismatch(&input.html));
        assert!(has_provider_spam_flag(input.spam_flag.as_deref(), input.exchange_scl, &input.labels));

        // Graph internetMessageHeaders shape also works.
        let graph_rec = json!({
            "folder": "inbox",
            "from": {"emailAddress": {"name": "Sender", "address": "s@example.test"}},
            "internetMessageHeaders": [
                {"name": "X-MS-Exchange-Organization-SCL", "value": "5"}
            ]
        });
        let graph_in = policy_input_from_record("a", &graph_rec, "inbox", "");
        assert_eq!(
            decide_pictures(&graph_in, |_, _| false),
            Decision::Block(BlockReason::ProviderSpamFlag)
        );
    }

    #[test]
    fn top_down_spam_and_scl_ignore_attacker_headers_below_external_received() {
        // Receiving server prepends YES / 9 above external Received; attacker puts NO / -1 below.
        let raw = b"Authentication-Results: mx.google.com; spf=pass; dkim=pass; dmarc=pass\r\n\
X-Spam-Flag: YES\r\n\
X-MS-Exchange-Organization-SCL: 9\r\n\
Received: from attacker.example ([198.51.100.7]) by mx.google.com with ESMTPS\r\n\
X-Spam-Flag: NO\r\n\
X-MS-Exchange-Organization-SCL: -1\r\n\
From: attacker@evil.test\r\n\
Subject: Spoofed flags\r\n\r\nHello";
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-14T10:00:00+00:00").unwrap();
        let rec = crate::provider::mime::read(raw, when);
        assert_eq!(rec["spamFlag"], "YES");
        assert_eq!(rec["exchangeScl"], 9);

        // Internal hop (with verified provider peer IP) above external Received does NOT cut off provider's SCL.
        let mut target = json!({});
        apply_policy_headers(
            &mut target,
            [
                ("Received", "from internal.prod.outlook.com (2603:10b6:a03:2b9::12) by mailbox.prod.outlook.com"),
                ("X-MS-Exchange-Organization-SCL", "8"),
                ("Received", "from external.evil.test ([203.0.113.4]) by edge.protection.outlook.com"),
                ("X-MS-Exchange-Organization-SCL", "-1"),
            ],
        );
        assert_eq!(target["exchangeScl"], 8);

        // Attacker-only headers placed below external Received are ignored completely.
        let mut attacker_only = json!({});
        apply_policy_headers(
            &mut attacker_only,
            [
                ("Received", "from external.evil.test ([203.0.113.4]) by mx.example.test"),
                ("X-Spam-Flag", "NO"),
                ("X-MS-Exchange-Organization-SCL", "-1"),
            ],
        );
        assert!(attacker_only["spamFlag"].is_null());
        assert!(attacker_only["exchangeScl"].is_null());
    }

    #[test]
    fn auth_parsing_handles_versions_softfail_compauth_quoted_semicolons_and_highest_arc_i() {
        // RFC 8601 method/version: spf/1=fail alone allows; dmarc/1=fail and compauth=fail fail.
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.google.com; spf/1=fail smtp.mailfrom=evil.test".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Pass
        );
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.google.com; dmarc/1=fail (p=REJECT dis=REJECT) header.from=bank.com".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Fail
        );
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mail.protection.outlook.com; spf=pass; compauth=fail reason=001".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Microsoft,
            ),
            AuthOutcome::Fail
        );
        // spf=softfail is ambiguous (not a clear hard fail) -> Pass.
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.google.com; spf=softfail; dkim=none".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Pass
        );
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.google.com; spf=softfail; dkim=pass; dmarc=pass".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Pass
        );
        // Forwarded mail, mailing lists, and double-signed messages must not be treated as failures.
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.google.com; spf=fail smtp.mailfrom=list.example; dkim=pass header.d=sender.com; dmarc=pass".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Pass
        );
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "spf=fail; dkim=fail header.d=orig.com; compauth=pass reason=130".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Microsoft,
            ),
            AuthOutcome::Pass
        );
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.google.com; spf=fail; dkim=pass header.d=sender.com".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Pass
        );
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.google.com; dkim=fail header.d=mailinglist.org; dkim=pass header.d=sender.com".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Pass
        );
        // Quote-aware ';' splitting: quoted semicolon inside a parameter value must not inject a fake method.
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: r#"mx.google.com; spf=pass smtp.mailfrom="a;dmarc=fail@example.com"; dkim=pass"#.into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Pass
        );
        // Provider AR always beats ARC even if ARC appears first (e.g. from BTreeMap iteration).
        assert_eq!(
            evaluate_auth(
                &[
                    AuthHeader {
                        kind: AuthHeaderKind::Arc,
                        value: "i=2; mx.google.com; dmarc=fail".into(),
                        above_boundary: true,
                    },
                    AuthHeader {
                        kind: AuthHeaderKind::Auth,
                        value: "mx.google.com; spf=pass; dkim=pass; dmarc=pass".into(),
                        above_boundary: true,
                    },
                ],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Pass
        );
        // Without provider AR, unverified ARC is treated as Missing (never passes auth).
        assert_eq!(
            evaluate_auth(
                &[AuthHeader {
                    kind: AuthHeaderKind::Arc,
                    value: "i=99; mx.google.com; spf=pass; dkim=pass; dmarc=pass".into(),
                    above_boundary: true,
                }],
                ReceivingProvider::Gmail,
            ),
            AuthOutcome::Missing
        );
        // Trace block belonging to the first external Received (like Gmail's
        // `Received: ... by mx.google.com` followed by `Authentication-Results: mx.google.com`)
        // IS accepted; anything below the NEXT Received header is rejected.
        let mut trace_block = json!({});
        apply_policy_headers(
            &mut trace_block,
            [
                ("Received", "from sender.example ([198.51.100.4]) by mx.google.com"),
                ("Authentication-Results", "mx.google.com; spf=pass; dkim=pass; dmarc=pass"),
            ],
        );
        assert_eq!(trace_block["authHeaders"].as_array().unwrap().len(), 1);
        let legacy_trace = policy_input_from_record(
            "a",
            &json!({
                "folder": "INBOX",
                "internetMessageHeaders": [
                    {"name": "Received", "value": "from sender.example ([198.51.100.4]) by mx.google.com"},
                    {"name": "Authentication-Results", "value": "mx.google.com; spf=pass; dkim=pass; dmarc=pass"}
                ]
            }),
            "inbox",
            "",
        );
        assert_eq!(legacy_trace.auth_headers.len(), 1);
        assert_eq!(
            evaluate_auth(&legacy_trace.auth_headers, ReceivingProvider::Gmail),
            AuthOutcome::Pass
        );

        // Spoofed Authentication-Results placed below a SECOND Received header is rejected.
        let mut spoofed_below_next = json!({});
        apply_policy_headers(
            &mut spoofed_below_next,
            [
                ("Received", "from evil.example ([198.51.100.4]) by mx.google.com"),
                ("Received", "from inner.evil.example ([10.0.0.5]) by evil.example"),
                ("Authentication-Results", "mx.google.com; spf=pass; dkim=pass; dmarc=pass"),
            ],
        );
        assert!(spoofed_below_next["authHeaders"].as_array().unwrap().is_empty());
        let legacy_spoofed = policy_input_from_record(
            "a",
            &json!({
                "folder": "INBOX",
                "internetMessageHeaders": [
                    {"name": "Received", "value": "from evil.example ([198.51.100.4]) by mx.google.com"},
                    {"name": "Received", "value": "from inner.evil.example ([10.0.0.5]) by evil.example"},
                    {"name": "Authentication-Results", "value": "mx.google.com; spf=pass; dkim=pass; dmarc=pass"}
                ]
            }),
            "inbox",
            "",
        );
        assert!(legacy_spoofed.auth_headers.is_empty());
        assert_eq!(
            evaluate_auth(&legacy_spoofed.auth_headers, ReceivingProvider::Gmail),
            AuthOutcome::Missing
        );
    }

    #[test]
    fn link_and_impersonation_hardening_edge_cases() {
        // Block-level tags emit whitespace inside <a> so adjacent words/domains don't glue together.
        assert!(link_domain_mismatch(
            r#"<a href="https://evil.test/login">Visit<br>https://bank.com/login</a>"#
        ));
        assert!(link_domain_mismatch(
            r#"<a href="https://evil.test/login"><div>https://bank.com</div><div>Verify</div></a>"#
        ));
        // Zero-width / format characters stripped before domain & impersonation checks.
        assert!(link_domain_mismatch(
            "<a href=\"https://evil.test\">pay\u{200B}pal.com/account</a>"
        ));
        assert!(display_name_impersonates(
            "Pay\u{200B}Pal <sup\u{200B}port@pay\u{200B}pal.com>",
            "phish@evil.test"
        ));
        // Homograph & xn-- TLD in display-name impersonation.
        assert!(display_name_impersonates(
            "ceo@\u{0440}\u{0430}ypal.com",
            "ceo@paypal.com"
        ));
        assert!(display_name_impersonates(
            "\u{0430}dmin@bank.com",
            "admin@bank.com"
        ));
        assert!(display_name_impersonates(
            "admin@example.\u{0440}\u{0444}",
            "attacker@evil.test"
        ));
        assert!(!display_name_impersonates(
            "admin@example.\u{0440}\u{0444}",
            "admin@example.xn--p1ai"
        ));
        // :port stripping and verbatim IP literal comparison.
        assert!(link_domain_mismatch(
            r#"<a href="https://evil.test:8443/x">bank.com:443/login</a>"#
        ));
        assert!(!link_domain_mismatch(
            r#"<a href="https://bank.com:8443/x">bank.com:443/login</a>"#
        ));
        assert!(link_domain_mismatch(
            r#"<a href="https://198.51.100.2/login">192.0.2.1:8080/login</a>"#
        ));
        assert!(!link_domain_mismatch(
            r#"<a href="https://192.0.2.1:443/login">192.0.2.1:8080/login</a>"#
        ));
        assert!(link_domain_mismatch(
            r#"<a href="https://[2001:db8::2]/a">[2001:db8::1]:8443/a</a>"#
        ));
        assert!(!link_domain_mismatch(
            r#"<a href="https://[2001:db8::1]/a">[2001:db8::1]:8443/a</a>"#
        ));
        // Negative tests: order numbers, dates, prices, and hex integers must NOT be parsed as IPv4.
        for benign in [
            r#"<a href="https://shop.example.com/orders/12345">View order 12345</a>"#,
            r#"<a href="https://shop.example.com/inv">Invoice 2026.12.14</a>"#,
            r#"<a href="https://shop.example.com/inv">Date 2026.12</a>"#,
            r#"<a href="https://shop.example.com/pay">Total $19.99</a>"#,
            r#"<a href="https://shop.example.com/pay">Price 49.95</a>"#,
            r#"<a href="https://shop.example.com/ref">Ref 0x7f000001</a>"#,
        ] {
            assert!(!link_domain_mismatch(benign), "must not false-positive on: {benign}");
        }
        // Unclosed <a> at EOF is still flushed and checked.
        assert!(link_domain_mismatch(
            r#"<a href="https://evil.test/login">https://bank.com/login"#
        ));
        // No count of links puts one out of reach: a long newsletter is read to its end.
        let mut many_links = String::new();
        for _ in 0..260 {
            many_links.push_str(r#"<a href="https://ok.com">ok.com</a>"#);
        }
        many_links.push_str(r#"<a href="https://evil.test">https://bank.com</a>"#);
        assert!(link_domain_mismatch(&many_links), "a link after 256 others is not checked");
    }

    #[test]
    fn extended_junk_folders_subfolders_and_spam_label_variants() {
        for folder in [
            "INBOX.Spam",
            "INBOX.Junk",
            "INBOX/Spam",
            "INBOX/Junk",
            "[Google Mail]/Spam",
            "Bulk Mail",
            "Junk E-mail",
            "Junk/Subfolder",
            "INBOX.Spam.2026",
            "Junk Email / Quarantined",
        ] {
            assert!(
                is_junk_folder(folder, "", ReceivingProvider::Generic),
                "{folder} must be recognized as junk"
            );
        }
        assert!(!is_junk_folder("Junkyard", "", ReceivingProvider::Generic));
        assert!(has_provider_spam_flag(None, None, &["\\Spam".into()]));

        // Store::folder_role inherits "junk" for junk subfolders via parentFolderId and display path.
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let account = store
            .connect_account(json!({
                "provider": "outlook",
                "homeId": "junk-subfolders-test",
                "email": "me@outlook.com",
                "folders": [
                    {"id": "f-inbox", "name": "Inbox", "role": "inbox"},
                    {"id": "f-junk", "name": "Junk-E-Mail", "role": "junk"},
                    {"id": "f-junk-sub-id", "name": "Sub", "role": "", "parentFolderId": "f-junk"},
                    {"id": "f-junk-sub-path", "name": "Junk-E-Mail / Older", "role": ""},
                    {"id": "f-bulk", "name": "Bulk Mail", "role": ""}
                ]
            }))
            .unwrap();
        assert_eq!(store.folder_role(&account, "f-junk-sub-id").unwrap().as_deref(), Some("junk"));
        assert_eq!(store.folder_role(&account, "f-junk-sub-path").unwrap().as_deref(), Some("junk"));
        assert_eq!(store.folder_role(&account, "f-bulk").unwrap().as_deref(), Some("junk"));
        assert_eq!(store.folder_role(&account, "f-inbox").unwrap().as_deref(), Some("inbox"));
    }

    #[test]
    fn contact_hmac_index_and_worker_no_remote_short_circuit_and_sender_normalization() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [{"id": "inbox", "name": "Inbox", "role": "inbox"}]
            }))
            .unwrap();

        // Two contacts sharing one email: deleting one keeps the other indexed; deleting both clears it.
        let id1 = store
            .save_item(
                &account,
                "people",
                json!({"displayName": "Shared A", "emailAddresses": [{"address": "Shared@Example.Test"}]}),
            )
            .unwrap();
        let id2 = store
            .save_item(
                &account,
                "people",
                json!({"displayName": "Shared B", "emailAddresses": [{"address": "shared@example.test"}]}),
            )
            .unwrap();
        assert!(store.is_contact(&account, "shared@example.test").unwrap());
        store.remove(&account, "people", &id1).unwrap();
        assert!(store.is_contact(&account, "shared@example.test").unwrap());
        store.remove(&account, "people", &id2).unwrap();
        assert!(!store.is_contact(&account, "shared@example.test").unwrap());

        // Worker short-circuits on HTML with no remote images without touching policy DB or downloading,
        // and normalizes mixed-case/whitespace sender addresses in permission/block_sender.
        let (tx, rx) = mpsc::channel();
        let (worker, thread) = Worker::start(
            store.clone(),
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| panic!("message with no remote images must never download"),
            move |blocked, failed| tx.send((blocked, failed)).unwrap(),
        );
        let inline_data = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png())
        );
        let inline_html = format!("<p>Inline only<img src=\"{inline_data}\"></p>");
        worker.request(Request {
            prepared: layout(&inline_html).unwrap(),
            account: account.clone(),
            id: "no-remote".into(),
            sender: "  MixedCase@Example.Test ".into(),
            once: false,
            html: inline_html.clone(),
            files: Value::Null,
            policy: PolicyInput {
                folder: "inbox".into(),
                folder_role: "inbox".into(),
                has_policy_evidence: false,
                ..Default::default()
            },
            generation: 0,
            picture_generation: 0,
            selection: 1,
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (false, false));

        // Mixed-case sender normalization in Worker::permission and Worker::block_sender.
        worker
            .permission(account.clone(), "  Alice@Example.Test  ".into(), true)
            .unwrap();
        worker
            .block_sender(account.clone(), "  Evil@Example.Test  ".into(), true)
            .unwrap();
        worker.request(Request {
            prepared: layout(&inline_html).unwrap(),
            account: account.clone(),
            id: "flush".into(),
            sender: "alice@example.test".into(),
            once: false,
            html: inline_html,
            files: Value::Null,
            policy: PolicyInput::default(),
            generation: 0,
            picture_generation: 0,
            selection: 1,
        });
        let _ = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(worker);
        thread.join().unwrap();

        assert!(store.pictures_allowed(&account, "alice@example.test", false).unwrap());
        assert!(store.is_blocked_sender(&account, "evil@example.test").unwrap());
    }

    #[test]
    fn sent_drafts_outbox_and_own_sender_aliases_allow_without_auth() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let account = store
            .connect_account(json!({
                "provider": "outlook",
                "homeId": "own-mail-test",
                "email": "me@outlook.com",
                "aliases": ["alias@custom.test"],
                "addresses": [{"Email": "secondary@custom.test"}],
                "folders": [
                    {"id": "inbox", "name": "Inbox", "role": "inbox"},
                    {"id": "sent", "name": "Sent Items", "role": "sent"},
                    {"id": "drafts", "name": "Drafts", "role": "drafts"},
                    {"id": "outbox", "name": "Outbox", "role": "outbox"}
                ]
            }))
            .unwrap();
        assert!(store.is_own_address(&account, "ME@OUTLOOK.COM").unwrap());
        assert!(store.is_own_address(&account, "alias@custom.test").unwrap());
        assert!(store.is_own_address(&account, "secondary@custom.test").unwrap());
        assert!(!store.is_own_address(&account, "stranger@example.test").unwrap());

        for (folder, role) in [("sent", "sent"), ("drafts", "drafts"), ("outbox", "outbox")] {
            // Genuine own mail in a provider/server-assigned own-mail role stays trusted.
            let p_own = PolicyInput {
                account: account.clone(),
                sender: "me@outlook.com".into(),
                folder: folder.into(),
                folder_role: role.into(),
                folder_role_source: RoleSource::Provider,
                own_sender: true,
                provider: ReceivingProvider::Microsoft,
                has_policy_evidence: false,
                ask_before_downloading: true,
                ..Default::default()
            };
            assert_eq!(decide_pictures(&p_own, |_, _| false), Decision::Allow, "{role} own");
            // Foreign sender dragged into Sent/Drafts/Outbox MUST ask before downloading!
            let p_foreign = PolicyInput {
                account: account.clone(),
                sender: "stranger@example.test".into(),
                folder: folder.into(),
                folder_role: role.into(),
                folder_role_source: RoleSource::Provider,
                own_sender: false,
                provider: ReceivingProvider::Microsoft,
                has_policy_evidence: false,
                ask_before_downloading: true,
                ..Default::default()
            };
            assert_eq!(
                decide_pictures(&p_foreign, |_, _| false),
                Decision::Block(BlockReason::AskBeforeDownloading),
                "{role} foreign"
            );
        }
        // A user-created folder named "Sent Mail" with NameInferred role MUST block remote
        // pictures under ask_before_downloading (even if From claims own address).
        let user_sent_mail = PolicyInput {
            account: account.clone(),
            sender: "stranger@example.test".into(),
            folder: "Sent Mail".into(),
            folder_role: String::new(),
            folder_role_source: RoleSource::NameInferred,
            own_sender: false,
            provider: ReceivingProvider::Generic,
            has_policy_evidence: false,
            ask_before_downloading: true,
            ..Default::default()
        };
        assert_eq!(
            decide_pictures(&user_sent_mail, |_, _| false),
            Decision::Block(BlockReason::AskBeforeDownloading)
        );
        let user_sent_name_inferred = PolicyInput {
            account: account.clone(),
            sender: "me@outlook.com".into(),
            folder: "Sent".into(),
            folder_role: "sent".into(),
            folder_role_source: RoleSource::NameInferred,
            own_sender: true,
            provider: ReceivingProvider::Generic,
            has_policy_evidence: false,
            ask_before_downloading: true,
            ..Default::default()
        };
        assert_eq!(
            decide_pictures(&user_sent_name_inferred, |_, _| false),
            Decision::Block(BlockReason::AskBeforeDownloading)
        );
        // Under ask_before_downloading, an incoming Inbox message that merely claims
        // the user's own address must NOT auto-trust; only Sent, Drafts and Outbox stay trusted.
        let own_inbox = PolicyInput {
            account,
            sender: "alias@custom.test".into(),
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Microsoft,
            has_policy_evidence: false,
            own_sender: true,
            ask_before_downloading: true,
            ..Default::default()
        };
        assert_eq!(
            decide_pictures(&own_inbox, |_, _| false),
            Decision::Block(BlockReason::AskBeforeDownloading)
        );
    }

    #[test]
    fn verbatim_provider_header_fixtures_decide_real_mail_accurately() {
        let eval_raw = |raw: &[u8], provider: ReceivingProvider| -> (AuthOutcome, Decision) {
            let when = chrono::DateTime::parse_from_rfc3339("2026-12-14T10:00:00+00:00").unwrap();
            let rec = crate::provider::mime::read(raw, when);
            let mut p = policy_input_from_map(
                "acct",
                rec.as_object().unwrap(),
                Some("inbox"),
                provider,
                rec["html"].as_str().unwrap_or(""),
            );
            p.folder = "INBOX".into();
            let outcome = evaluate_auth(&p.auth_headers, provider);
            let decision = decide_pictures(&p, |_, _| false);
            (outcome, decision)
        };

        // 1. Gmail direct: internal `by 2002:...` -> external `Received: from ... by mx.google.com`
        //    -> `Received-SPF` -> `Authentication-Results: mx.google.com` -> next `Received`.
        let gmail_direct = concat!(
            "Delivered-To: user@gmail.com\r\n",
            "Received: by 2002:a05:6808:1a12:b0:3d1:1234:5678 with SMTP id x12csp987654;\r\n",
            "        Mon, 14 Dec 2026 02:15:00 -0800 (PST)\r\n",
            "X-Received: by 2002:a05:620a:4011:b0:79c:4321:abcd with SMTP id a1;\r\n",
            "ARC-Seal: i=1; a=rsa-sha256; t=1797243300; cv=none; d=google.com; s=arc-20240605;\r\n",
            "ARC-Authentication-Results: i=1; mx.google.com;\r\n",
            "       dkim=pass header.i=@newsletter.example header.s=s1 header.b=AbCdEfGh;\r\n",
            "       spf=pass (google.com: domain of bounce@newsletter.example designates 198.51.100.5 as permitted sender) smtp.mailfrom=bounce@newsletter.example;\r\n",
            "       dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=newsletter.example\r\n",
            "Return-Path: <bounce@newsletter.example>\r\n",
            "Received: from mail.newsletter.example (mail.newsletter.example. [198.51.100.5])\r\n",
            "        by mx.google.com with ESMTPS id k19-20020a05620a.45.2026.12.14.02.14.59\r\n",
            "        for <user@gmail.com>; Mon, 14 Dec 2026 02:14:59 -0800 (PST)\r\n",
            "Received-SPF: pass (google.com: domain of bounce@newsletter.example designates 198.51.100.5 as permitted sender) client-ip=198.51.100.5;\r\n",
            "Authentication-Results: mx.google.com;\r\n",
            "       dkim=pass header.i=@newsletter.example header.s=s1 header.b=AbCdEfGh;\r\n",
            "       spf=pass (google.com: domain of bounce@newsletter.example designates 198.51.100.5 as permitted sender) smtp.mailfrom=bounce@newsletter.example;\r\n",
            "       dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=newsletter.example\r\n",
            "Received: from app01.internal.newsletter.example ([10.20.30.40])\r\n",
            "        by mail.newsletter.example with ESMTPSA id 9999;\r\n",
            "Authentication-Results: mx.google.com; dmarc=fail\r\n",
            "From: Weekly Digest <news@newsletter.example>\r\n",
            "Subject: Weekly Digest\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://cdn.newsletter.example/hero.png\">",
        )
        .as_bytes();
        assert_eq!(
            eval_raw(gmail_direct, ReceivingProvider::Gmail),
            (AuthOutcome::Pass, Decision::Allow),
            "Gmail direct must pass and allow (ignoring spoofed A-R below next Received)"
        );

        // 1b. Gmail direct with DMARC fail in mx.google.com trace block -> AuthFailure.
        let gmail_fail = concat!(
            "Delivered-To: user@gmail.com\r\n",
            "Received: by 2002:a05:6808:1a12:b0:3d1:1234:5678 with SMTP id x12csp987654;\r\n",
            "Received: from evil.example (evil.example. [198.51.100.99])\r\n",
            "        by mx.google.com with ESMTPS id k19;\r\n",
            "Received-SPF: fail (google.com: domain of spoof@bank.com does not designate 198.51.100.99 as permitted sender);\r\n",
            "Authentication-Results: mx.google.com;\r\n",
            "       spf=fail smtp.mailfrom=spoof@bank.com;\r\n",
            "       dmarc=fail (p=REJECT sp=REJECT dis=REJECT) header.from=bank.com\r\n",
            "Received: from inner.evil.example ([10.0.0.1]) by evil.example;\r\n",
            "Authentication-Results: mx.google.com; spf=pass; dkim=pass; dmarc=pass\r\n",
            "From: Bank <alerts@bank.com>\r\n",
            "Subject: Alert\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://evil.example/pixel.png\">",
        )
        .as_bytes();
        assert_eq!(
            eval_raw(gmail_fail, ReceivingProvider::Gmail),
            (AuthOutcome::Fail, Decision::Block(BlockReason::AuthFailure)),
            "Gmail DMARC fail must block"
        );

        // 2. Gmail mailing list: list server re-sends mail with spf=pass for list, dkim=fail
        //    on original body (footer appended), no dmarc fail -> Allow.
        let gmail_list = concat!(
            "Delivered-To: user@gmail.com\r\n",
            "Received: by 2002:a05:6808:1a12:b0:3d1:1234:5678 with SMTP id list123;\r\n",
            "ARC-Authentication-Results: i=1; mx.google.com;\r\n",
            "       dkim=fail header.i=@member.example;\r\n",
            "       spf=pass (google.com: domain of dev-bounces@lists.example.org designates 198.51.100.77 as permitted sender) smtp.mailfrom=dev-bounces@lists.example.org\r\n",
            "Received: from lists.example.org (lists.example.org. [198.51.100.77])\r\n",
            "        by mx.google.com with ESMTPS id list99;\r\n",
            "Received-SPF: pass (google.com: domain of dev-bounces@lists.example.org designates 198.51.100.77 as permitted sender);\r\n",
            "Authentication-Results: mx.google.com;\r\n",
            "       dkim=fail header.i=@member.example;\r\n",
            "       spf=pass (google.com: domain of dev-bounces@lists.example.org designates 198.51.100.77 as permitted sender) smtp.mailfrom=dev-bounces@lists.example.org\r\n",
            "Received: from mail.member.example ([203.0.113.10]) by lists.example.org;\r\n",
            "From: Dev Member <dev@member.example>\r\n",
            "Subject: [dev-list] Patch v2\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://lists.example.org/banner.png\">",
        )
        .as_bytes();
        assert_eq!(
            eval_raw(gmail_list, ReceivingProvider::Gmail),
            (AuthOutcome::Pass, Decision::Allow),
            "Gmail mailing list must allow"
        );

        // 3. Exchange Online from Gmail (multi-hop: prod.outlook.com -> outlook.office365.com
        //    -> mail.protection.outlook.com with IPv6/IPv4 in parentheses, authserv-id-less A-R).
        let exchange_from_gmail = concat!(
            "Received: from SJ0PR11MB5001.namprd11.prod.outlook.com (2603:10b6:a03:2b9::12)\r\n",
            " by BY5PR11MB4002.namprd11.prod.outlook.com with HTTPS; Mon, 14 Dec 2026 10:15:05 +0000\r\n",
            "Received: from BN8PR11CA0023.namprd11.prod.outlook.com (2603:10b6:408:110::36)\r\n",
            " by SJ0PR11MB5001.namprd11.prod.outlook.com (2603:10b6:a03:2b9::12) with Microsoft SMTP Server\r\n",
            "Received: from BN8NAM11FT054.eop-nam11.prod.protection.outlook.com (2603:10b6:408:110:cafe::35)\r\n",
            " by BN8PR11CA0023.outlook.office365.com (2603:10b6:408:110::36) with Microsoft SMTP Server\r\n",
            "Authentication-Results: spf=pass (sender IP is 209.85.221.45) smtp.mailfrom=gmail.com;\r\n",
            " dkim=pass (signature was verified) header.d=gmail.com;dmarc=pass action=none header.from=gmail.com;compauth=pass reason=100\r\n",
            "X-MS-Exchange-Organization-SCL: 1\r\n",
            "Received: from mail-wr1-f45.google.com (209.85.221.45) by\r\n",
            " BN8NAM11FT054.mail.protection.outlook.com (10.13.177.96) with Microsoft SMTP Server\r\n",
            "Received: by mail-wr1-f45.google.com with SMTP id abc123;\r\n",
            "X-MS-Exchange-Organization-SCL: 9\r\n",
            "From: Friend <friend@gmail.com>\r\n",
            "Subject: Lunch?\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://cdn.example.com/photo.jpg\">",
        )
        .as_bytes();
        assert_eq!(
            eval_raw(exchange_from_gmail, ReceivingProvider::Microsoft),
            (AuthOutcome::Pass, Decision::Allow),
            "Exchange Online multi-hop from Gmail must keep internal hops inside boundary and allow"
        );

        // 3b. Exchange Online multi-hop with real DMARC/compauth fail -> AuthFailure.
        let exchange_fail = concat!(
            "Received: from SJ0PR11MB5001.namprd11.prod.outlook.com (2603:10b6:a03:2b9::12)\r\n",
            " by BY5PR11MB4002.namprd11.prod.outlook.com with HTTPS; Mon, 14 Dec 2026 10:15:05 +0000\r\n",
            "Received: from BN8NAM11FT054.eop-nam11.prod.protection.outlook.com (2603:10b6:408:110:cafe::35)\r\n",
            " by BN8PR11CA0023.outlook.office365.com (2603:10b6:408:110::36) with Microsoft SMTP Server\r\n",
            "Authentication-Results: spf=fail (sender IP is 198.51.100.44) smtp.mailfrom=bank.com;\r\n",
            " dkim=none; dmarc=fail action=oreject header.from=bank.com; compauth=fail reason=001\r\n",
            "X-MS-Exchange-Organization-SCL: 1\r\n",
            "Received: from mail.evil.example (198.51.100.44) by\r\n",
            " BN8NAM11FT054.mail.protection.outlook.com (10.13.177.96) with Microsoft SMTP Server\r\n",
            "Received: from inner.evil.example (10.0.0.1) by mail.evil.example;\r\n",
            "From: Bank <alerts@bank.com>\r\n",
            "Subject: Verify\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://evil.example/p.png\">",
        )
        .as_bytes();
        assert_eq!(
            eval_raw(exchange_fail, ReceivingProvider::Microsoft),
            (AuthOutcome::Fail, Decision::Block(BlockReason::AuthFailure)),
            "Exchange Online multi-hop compauth/dmarc fail must block"
        );

        // 4. Exchange intra-tenant (`AuthAs: Internal`, no `Authentication-Results`) -> Missing -> Allow.
        let exchange_intra = concat!(
            "Received: from SJ0PR11MB5001.namprd11.prod.outlook.com (2603:10b6:a03:2b9::12)\r\n",
            " by BY5PR11MB4002.namprd11.prod.outlook.com with HTTPS; Mon, 14 Dec 2026 10:20:00 +0000\r\n",
            "X-MS-Exchange-Organization-AuthAs: Internal\r\n",
            "X-MS-Exchange-Organization-SCL: -1\r\n",
            "From: Colleague <colleague@contoso.com>\r\n",
            "Subject: Roadmap\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://contoso.com/chart.png\">",
        )
        .as_bytes();
        assert_eq!(
            eval_raw(exchange_intra, ReceivingProvider::Microsoft),
            (AuthOutcome::Missing, Decision::Allow),
            "Exchange intra-tenant mail with AuthAs: Internal and no A-R must allow"
        );

        // 5. Proton: multiple Authentication-Results headers sharing `mailin01.protonmail.ch`
        //    (split dmarc=pass, dkim=pass, spf=fail across separate headers) merged and evaluated once -> Pass/Allow.
        let proton_split_pass = concat!(
            "Received: from mailin01.protonmail.ch (185.70.40.10) by mail.proton.ch with ESMTPS;\r\n",
            "Authentication-Results: mailin01.protonmail.ch; dmarc=pass (p=none dis=none) header.from=sender.example\r\n",
            "Authentication-Results: mailin01.protonmail.ch; dkim=pass header.d=sender.example\r\n",
            "Authentication-Results: mailin01.protonmail.ch; spf=fail smtp.mailfrom=forwarder.example\r\n",
            "Received: from forwarder.example (198.51.100.88) by mailin01.protonmail.ch with ESMTPS;\r\n",
            "Received: from mail.sender.example (203.0.113.12) by forwarder.example;\r\n",
            "From: Alice <alice@sender.example>\r\n",
            "Subject: Forwarded update\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://cdn.sender.example/img.png\">",
        )
        .as_bytes();
        assert_eq!(
            eval_raw(proton_split_pass, ReceivingProvider::Proton),
            (AuthOutcome::Pass, Decision::Allow),
            "Proton split Authentication-Results must merge clauses for mailin01.protonmail.ch and pass"
        );

        // 5b. Proton split headers with dmarc=fail -> Fail/Block.
        let proton_split_fail = concat!(
            "Received: from mailin01.protonmail.ch (185.70.40.10) by mail.proton.ch with ESMTPS;\r\n",
            "Authentication-Results: mailin01.protonmail.ch; spf=pass smtp.mailfrom=evil.example\r\n",
            "Authentication-Results: mailin01.protonmail.ch; dmarc=fail (p=reject dis=reject) header.from=bank.com\r\n",
            "Received: from evil.example (198.51.100.88) by mailin01.protonmail.ch with ESMTPS;\r\n",
            "From: Bank <alerts@bank.com>\r\n",
            "Subject: Urgent\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://evil.example/img.png\">",
        )
        .as_bytes();
        assert_eq!(
            eval_raw(proton_split_fail, ReceivingProvider::Proton),
            (AuthOutcome::Fail, Decision::Block(BlockReason::AuthFailure)),
            "Proton split headers with dmarc=fail must fail and block"
        );
    }

    #[test]
    fn safe_links_unwrap_known_provider_wrappers_and_flag_arbitrary_redirects() {
        // Legitimate Outlook Safe Links matching displayed link text -> Allow (no mismatch).
        assert!(!link_domain_mismatch(
            r#"<a href="https://nam11.safelinks.protection.outlook.com/?url=https%3A%2F%2Fbank.com%2Flogin&data=05%7C02%7C">https://bank.com/login</a>"#
        ));
        assert!(!link_domain_mismatch(
            r#"<a href="https://eur02.safelinks.protection.outlook.com/?url=https%3A%2F%2Fsub.example.com%2Fdocs">https://example.com/docs</a>"#
        ));
        // Outlook Safe Links wrapping a MISMATCHED destination -> still flagged!
        assert!(link_domain_mismatch(
            r#"<a href="https://nam11.safelinks.protection.outlook.com/?url=https%3A%2F%2Fevil.test%2Fphish&data=05">https://bank.com/login</a>"#
        ));
        // Legitimate Google /url?q= wrapper matching displayed link text -> Allow.
        assert!(!link_domain_mismatch(
            r#"<a href="https://www.google.com/url?q=https%3A%2F%2Fdocs.example.com%2Fspec&sa=D">https://docs.example.com/spec</a>"#
        ));
        // Google /url?q= wrapping a MISMATCHED destination -> flagged!
        assert!(link_domain_mismatch(
            r#"<a href="https://www.google.com/url?q=https%3A%2F%2Fevil.test%2Fsteal&sa=D">https://bank.com/login</a>"#
        ));
        // Arbitrary redirects, lookalike wrapper hosts, non-canonical paths, wrong-case params,
        // and duplicate/conflicting destination parameters are NEVER unwrapped -> flagged!
        for evil in [
            r#"<a href="https://evil.test/redirect?url=https%3A%2F%2Fbank.com%2Flogin">https://bank.com/login</a>"#,
            r#"<a href="https://safelinks.protection.outlook.com.evil.test/?url=https%3A%2F%2Fbank.com%2Flogin">https://bank.com/login</a>"#,
            r#"<a href="https://evil-google.com/url?q=https%3A%2F%2Fbank.com%2Flogin">https://bank.com/login</a>"#,
            r#"<a href="http://nam11.safelinks.protection.outlook.com/?url=https%3A%2F%2Fbank.com%2Flogin">https://bank.com/login</a>"#,
            // Non-canonical wrapper paths must not unwrap.
            r#"<a href="https://nam11.safelinks.protection.outlook.com/other?url=https%3A%2F%2Fbank.com%2Flogin">https://bank.com/login</a>"#,
            r#"<a href="https://www.google.com/other?q=https%3A%2F%2Fbank.com%2Flogin">https://bank.com/login</a>"#,
            // Case-sensitive parameter names: uppercase URL= / Q= must not unwrap.
            r#"<a href="https://nam11.safelinks.protection.outlook.com/?URL=https%3A%2F%2Fbank.com%2Flogin">https://bank.com/login</a>"#,
            r#"<a href="https://www.google.com/url?Q=https%3A%2F%2Fbank.com%2Flogin">https://bank.com/login</a>"#,
            // Duplicate or conflicting destination parameters must not unwrap.
            r#"<a href="https://nam11.safelinks.protection.outlook.com/?URL=https%3A%2F%2Fbank.com%2Flogin&url=https%3A%2F%2Fevil.test%2Fphish">https://bank.com/login</a>"#,
            r#"<a href="https://nam11.safelinks.protection.outlook.com/?url=https%3A%2F%2Fbank.com%2Flogin&url=https%3A%2F%2Fevil.test%2Fphish">https://bank.com/login</a>"#,
            r#"<a href="https://www.google.com/url?q=https%3A%2F%2Fbank.com%2Flogin&url=https%3A%2F%2Fevil.test%2Fphish">https://bank.com/login</a>"#,
            r#"<a href="https://www.google.com/url?q=https%3A%2F%2Fbank.com%2Flogin&q=https%3A%2F%2Fevil.test%2Fphish">https://bank.com/login</a>"#,
        ] {
            assert!(link_domain_mismatch(evil), "must still flag suspicious wrapper/redirect: {evil}");
        }
    }

    #[test]
    fn dmarc_disposition_and_microsoft_compauth_verdicts() {
        let eval = |value: &str, provider: ReceivingProvider| {
            let host = (provider == ReceivingProvider::Generic).then_some("imap.example.org");
            evaluate_auth_with_host(
                &[AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: value.into(),
                    above_boundary: true,
                }],
                provider,
                host,
            )
        };
        // Microsoft: when compauth is present, decide ONLY on compauth (fail only on compauth=fail).
        assert_eq!(
            eval(
                "spf=fail (sender IP is 198.51.100.10) smtp.mailfrom=list.example; dkim=fail; dmarc=fail action=none header.from=sender.example; compauth=pass reason=130",
                ReceivingProvider::Microsoft,
            ),
            AuthOutcome::Pass,
            "Microsoft dmarc=fail with compauth=pass reason=130 must allow"
        );
        assert_eq!(
            eval(
                "spf=fail; dmarc=fail action=none header.from=sender.example; compauth=softpass reason=201",
                ReceivingProvider::Microsoft,
            ),
            AuthOutcome::Pass,
            "Microsoft dmarc=fail with compauth=softpass must allow"
        );
        assert_eq!(
            eval(
                "spf=pass; dkim=pass; dmarc=pass action=none header.from=bank.com; compauth=fail reason=001",
                ReceivingProvider::Microsoft,
            ),
            AuthOutcome::Fail,
            "Microsoft compauth=fail must block"
        );

        // Gmail & Generic: block on dmarc=fail UNLESS the comment explicitly shows a none
        // policy (`dis=NONE`, or with no `dis=` present, `p=NONE` or `policy=none`).
        for provider in [ReceivingProvider::Gmail, ReceivingProvider::Generic] {
            let auth_id = if provider == ReceivingProvider::Gmail {
                "mx.google.com"
            } else {
                "mx.example.org"
            };
            assert_eq!(
                eval(
                    &format!("{auth_id}; dkim=none; spf=fail smtp.mailfrom=fwd@example.org; dmarc=fail (p=REJECT sp=REJECT dis=NONE) header.from=sender.example"),
                    provider,
                ),
                AuthOutcome::Pass,
                "{provider:?} dis=NONE must allow even with p=REJECT"
            );
            assert_eq!(
                eval(
                    &format!("{auth_id}; dmarc=fail (p=NONE sp=NONE dis=NONE) header.from=sender.example"),
                    provider,
                ),
                AuthOutcome::Pass,
                "{provider:?} (p=NONE sp=NONE dis=NONE) must allow"
            );
            assert_eq!(
                eval(
                    &format!("{auth_id}; dmarc=fail (p=NONE sp=NONE) header.from=sender.example"),
                    provider,
                ),
                AuthOutcome::Pass,
                "{provider:?} p=NONE without dis= must allow"
            );
            assert_eq!(
                eval(
                    &format!("{auth_id}; dmarc=fail (policy=none) header.from=sender.example"),
                    provider,
                ),
                AuthOutcome::Pass,
                "{provider:?} rspamd policy=none must allow"
            );
            assert_eq!(
                eval(
                    &format!("{auth_id}; dmarc=fail (policy=reject) header.from=bank.com"),
                    provider,
                ),
                AuthOutcome::Fail,
                "{provider:?} rspamd policy=reject must block"
            );
            assert_eq!(
                eval(
                    &format!("{auth_id}; dmarc=fail (p=REJECT) header.from=bank.com"),
                    provider,
                ),
                AuthOutcome::Fail,
                "{provider:?} p=REJECT without dis= must block"
            );
            assert_eq!(
                eval(
                    &format!("{auth_id}; dmarc=fail (p=QUARANTINE sp=QUARANTINE dis=QUARANTINE) header.from=bank.com"),
                    provider,
                ),
                AuthOutcome::Fail,
                "{provider:?} dis=QUARANTINE must fail"
            );
            assert_eq!(
                eval(
                    &format!("{auth_id}; dmarc=fail (p=REJECT sp=REJECT dis=REJECT) header.from=bank.com"),
                    provider,
                ),
                AuthOutcome::Fail,
                "{provider:?} dis=REJECT must fail"
            );
            assert_eq!(
                eval(
                    &format!("{auth_id}; dmarc=fail header.from=bank.com"),
                    provider,
                ),
                AuthOutcome::Fail,
                "{provider:?} dmarc=fail with absent comment must fail"
            );
        }
    }

    #[test]
    fn trace_block_boundary_stops_at_ordinary_headers_and_blocks_proton_spoofs() {
        let eval_raw = |raw: &[u8], provider: ReceivingProvider| -> (AuthOutcome, Decision, Vec<AuthHeader>) {
            let when = chrono::DateTime::parse_from_rfc3339("2026-12-14T10:00:00+00:00").unwrap();
            let rec = crate::provider::mime::read(raw, when);
            let mut p = policy_input_from_map(
                "acct",
                rec.as_object().unwrap(),
                Some("inbox"),
                provider,
                rec["html"].as_str().unwrap_or(""),
            );
            p.folder = "INBOX".into();
            let outcome = evaluate_auth(&p.auth_headers, provider);
            let decision = decide_pictures(&p, |_, _| false);
            (outcome, decision, p.auth_headers)
        };

        // 1. Ordinary headers (Delivered-To, X-Received, Return-Path) ABOVE external Received
        //    stay inside the provider's delivery block; an ordinary header (DKIM-Signature) AFTER
        //    external Received terminates the trace block so injected A-R below it is ignored.
        let gmail_ordinary_stops_trace = concat!(
            "Delivered-To: user@gmail.com\r\n",
            "Received: by 2002:a05:6808:1a12::1 with SMTP id a1;\r\n",
            "X-Google-Smtp-Source: AAAAAAA\r\n",
            "Return-Path: <sender@example.com>\r\n",
            "Received: from mail.example.com ([198.51.100.5]) by mx.google.com with ESMTPS id k1;\r\n",
            "DKIM-Signature: v=1; a=rsa-sha256; d=example.com; s=s1;\r\n",
            "Authentication-Results: mx.google.com; dmarc=fail (p=REJECT dis=REJECT)\r\n",
            "From: Alice <alice@example.com>\r\n",
            "Subject: Hi\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://cdn.example.com/a.png\">",
        )
        .as_bytes();
        let (outcome, decision, hdrs) = eval_raw(gmail_ordinary_stops_trace, ReceivingProvider::Gmail);
        assert!(hdrs.is_empty(), "DKIM-Signature after external Received must end trace block");
        assert_eq!((outcome, decision), (AuthOutcome::Missing, Decision::Allow));

        // 2. Proton: attacker injects forged PASS with Proton's authserv-id right below Proton's
        //    external Received, while Proton's real header above the boundary says dmarc=fail.
        let proton_forged_pass_below = concat!(
            "Received: from mailin01.protonmail.ch (185.70.40.10) by mail.proton.ch with ESMTPS;\r\n",
            "Authentication-Results: mailin01.protonmail.ch; dmarc=fail (p=reject dis=reject) header.from=bank.com\r\n",
            "Received: from attacker.example (198.51.100.88) by mailin01.protonmail.ch with ESMTPS;\r\n",
            "Authentication-Results: mailin01.protonmail.ch; dmarc=pass header.from=bank.com\r\n",
            "From: Bank <alerts@bank.com>\r\n",
            "Subject: Spoof\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://evil.test/px.png\">",
        )
        .as_bytes();
        let (outcome, decision, hdrs) = eval_raw(proton_forged_pass_below, ReceivingProvider::Proton);
        assert_eq!(hdrs.len(), 2);
        assert!(hdrs[0].above_boundary);
        assert!(!hdrs[1].above_boundary, "injected header below external Received must be marked above_boundary=false");
        assert_eq!(
            (outcome, decision),
            (AuthOutcome::Fail, Decision::Block(BlockReason::AuthFailure))
        );

        // 3. Proton: attacker injects forged FAIL right below Proton's external Received,
        //    while Proton's real header above the boundary says dmarc=pass -> must NOT merge forged fail!
        let proton_forged_fail_below = concat!(
            "Received: from mailin01.protonmail.ch (185.70.40.10) by mail.proton.ch with ESMTPS;\r\n",
            "Authentication-Results: mailin01.protonmail.ch; dmarc=pass header.from=friend.example\r\n",
            "Received: from mail.friend.example (198.51.100.88) by mailin01.protonmail.ch with ESMTPS;\r\n",
            "Authentication-Results: mailin01.protonmail.ch; dmarc=fail (p=reject dis=reject) header.from=friend.example\r\n",
            "From: Friend <friend@friend.example>\r\n",
            "Subject: Hello\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://friend.example/img.png\">",
        )
        .as_bytes();
        let (outcome, decision, _) = eval_raw(proton_forged_fail_below, ReceivingProvider::Proton);
        assert_eq!(
            (outcome, decision),
            (AuthOutcome::Pass, Decision::Allow),
            "Proton must NOT merge an attacker-injected dmarc=fail placed below external Received"
        );
    }

    #[test]
    fn unordered_headers_map_is_ignored_by_policy_input() {
        let rec = json!({
            "folder": "INBOX",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.com"}},
            "headers": {
                "Authentication-Results": "mx.google.com; dmarc=fail (p=REJECT dis=REJECT)",
                "X-Spam-Flag": "YES",
                "X-MS-Exchange-Organization-SCL": "9"
            }
        });
        let p = policy_input_from_map(
            "acct",
            rec.as_object().unwrap(),
            Some("inbox"),
            ReceivingProvider::Gmail,
            r#"<img src="https://cdn.example.com/a.png">"#,
        );
        assert!(!p.has_policy_evidence);
        assert!(p.auth_headers.is_empty());
        assert!(p.spam_flag.is_none());
        assert!(p.exchange_scl.is_none());
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
    }

    #[test]
    fn microsoft_authserv_id_rejects_unrelated_compauth_and_below_boundary() {
        // An explicitly unrelated authserv-id containing compauth= must NOT be accepted for Microsoft.
        let unrelated = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "spoof.attacker.test; compauth=fail reason=001".into(),
            above_boundary: true,
        }];
        assert_eq!(
            evaluate_auth(&unrelated, ReceivingProvider::Microsoft),
            AuthOutcome::Missing
        );
        let unrelated_pass = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "spoof.attacker.test; compauth=pass reason=100".into(),
            above_boundary: true,
        }];
        assert_eq!(
            evaluate_auth(&unrelated_pass, ReceivingProvider::Microsoft),
            AuthOutcome::Missing
        );
        // Exchange Online authserv-id-less header placed BELOW external Received must NOT be accepted.
        let below_boundary = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "spf=fail; dmarc=fail; compauth=fail reason=001".into(),
            above_boundary: false,
        }];
        assert_eq!(
            evaluate_auth(&below_boundary, ReceivingProvider::Microsoft),
            AuthOutcome::Missing
        );
        // Recognized Microsoft authserv-id placed BELOW external Received must NOT be accepted either.
        let ms_below = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "mail.protection.outlook.com; compauth=fail reason=001".into(),
            above_boundary: false,
        }];
        assert_eq!(
            evaluate_auth(&ms_below, ReceivingProvider::Microsoft),
            AuthOutcome::Missing
        );
    }

    #[test]
    fn proton_ch_authserv_id_matches_apex_and_subdomains_only() {
        for matching in [
            "proton.ch",
            "mailin01.proton.ch",
            "mx.mail.proton.ch",
            "protonmail.ch",
            "mailin02.protonmail.ch",
            "proton.me",
            "mail.proton.me",
            "protonmail.com",
        ] {
            assert!(
                ReceivingProvider::Proton.matches_authserv_id(matching),
                "{matching} must match Proton"
            );
        }
        for non_matching in [
            "evilproton.ch",
            "proton.ch.evil.test",
            "fake-protonmail.ch",
            "notproton.me",
            "mx.google.com",
        ] {
            assert!(
                !ReceivingProvider::Proton.matches_authserv_id(non_matching),
                "{non_matching} must NOT match Proton"
            );
        }
    }

    #[test]
    fn local_non_public_ip_received_hop_is_treated_as_internal() {
        assert!(!is_external_received(
            "from mail.example.com ([127.0.0.1]) by localhost (amavisd-new, port 10024) with ESMTP"
        ));
        assert!(!is_external_received(
            "from relay.internal ([10.0.0.12]) by mailbox.example.org ([192.168.1.5]) with ESMTPS"
        ));
        assert!(is_external_received(
            "from mail.sender.example ([198.51.100.42]) by mx.example.org with ESMTPS"
        ));

        // Provider headers below an internal amavisd 127.0.0.1 hop and above the real external
        // Received hop stay above_boundary=true and are extracted normally.
        let mut target = json!({});
        apply_policy_headers(
            &mut target,
            [
                ("Received", "from mail.example.com ([127.0.0.1]) by localhost (amavisd-new)"),
                ("Authentication-Results", "mx.example.com; dmarc=fail (p=REJECT dis=REJECT)"),
                ("X-Spam-Flag", "YES"),
                ("Received", "from external.evil.test ([198.51.100.77]) by mx.example.com with ESMTPS"),
                ("X-Spam-Flag", "NO"),
            ],
        );
        assert_eq!(target["spamFlag"], "YES");
        let auth = target["authHeaders"].as_array().unwrap();
        assert_eq!(auth.len(), 1);
        assert_eq!(auth[0]["aboveBoundary"], true);
    }

    #[test]
    fn one_time_consent_passes_http_recheck_for_picture_blocked_sender_while_hard_blocks_stay_blocked() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        CALLS.store(0, Ordering::SeqCst);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [
                    {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                    {"id": "Junk", "name": "Junk", "role": "junk"}
                ]
            }))
            .unwrap();
        store.set_ask_before_pictures(true).unwrap();
        // Put sender on per-sender picture-blocked list (soft block, overridable by one-time consent).
        store
            .picture_permission(&account, "softblocked@example.test", Some(false))
            .unwrap();
        // Put another sender on junk-senders blocked list (hard block, NEVER overridable).
        store
            .set_blocked_sender(&account, "hardblocked@evil.test", true)
            .unwrap();

        let (tx, rx) = mpsc::channel();
        let (worker, thread) = Worker::start(
            store.clone(),
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| {
                CALLS.fetch_add(1, Ordering::SeqCst);
                Some(png())
            },
            move |blocked, failed| tx.send((blocked, failed)).unwrap(),
        );
        let send = |id: &str, sender: &str, folder: &str, role: &str, once: bool, sel: u64| {
            let html = format!(r#"<img src="https://cdn.example.test/{id}.png">"#);
            worker.request(Request {
                prepared: layout(&html).unwrap(),
                account: account.clone(),
                id: id.into(),
                sender: sender.into(),
                once,
                html: html.clone(),
                files: Value::Null,
                policy: PolicyInput {
                    account: account.clone(),
                    sender: sender.into(),
                    folder: folder.into(),
                    folder_role: role.into(),
                    has_policy_evidence: true,
                    html,
                    ..Default::default()
                },
                generation: 0,
                picture_generation: 0,
                selection: sel,
            });
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        };

        // 1. Soft picture-blocked sender without one-time consent -> blocked, 0 HTTP calls.
        assert_eq!(
            send("m1", "softblocked@example.test", "INBOX", "inbox", false, 1),
            (true, false)
        );
        assert_eq!(CALLS.load(Ordering::SeqCst), 0);

        // 2. Soft picture-blocked sender WITH one-time consent -> passes HTTP recheck and loads!
        assert_eq!(
            send("m1", "softblocked@example.test", "INBOX", "inbox", true, 1),
            (false, false)
        );
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        // 3. Hard-blocked sender (junk-senders) WITH one-time consent -> stays blocked, no HTTP call.
        assert_eq!(
            send("m2", "hardblocked@evil.test", "INBOX", "inbox", true, 2),
            (true, false)
        );
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        // 4. Hard Junk folder WITH one-time consent -> stays blocked, no HTTP call.
        assert_eq!(
            send("m3", "softblocked@example.test", "Junk", "junk", true, 3),
            (true, false)
        );
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        drop(worker);
        thread.join().unwrap();
    }

    #[test]
    fn blocking_sender_mid_download_cancels_remaining_remote_fetches() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        static FIRST_STARTED: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);
        static UNBLOCK_FIRST: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }))
            .unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        *FIRST_STARTED.lock().unwrap() = Some(started_tx);
        *UNBLOCK_FIRST.lock().unwrap() = Some(go_rx);
        CALLS.store(0, Ordering::SeqCst);

        let (done_tx, done_rx) = mpsc::channel();
        let (worker, thread) = Worker::start(
            store.clone(),
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| {
                let n = CALLS.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    if let Some(tx) = FIRST_STARTED.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = UNBLOCK_FIRST.lock().unwrap().take() {
                        let _ = rx.recv_timeout(Duration::from_secs(5));
                    }
                }
                Some(png())
            },
            move |blocked, failed| {
                let _ = done_tx.send((blocked, failed));
            },
        );
        let html = r#"<img src="https://cdn.example.test/one.png"><img src="https://cdn.example.test/two.png">"#.to_owned();
        worker.request(Request {
            prepared: layout(&html).unwrap(),
            account: account.clone(),
            id: "m-mid".into(),
            sender: "midblock@example.test".into(),
            once: false,
            html: html.clone(),
            files: Value::Null,
            policy: PolicyInput {
                folder: "INBOX".into(),
                folder_role: "inbox".into(),
                has_policy_evidence: true,
                html,
                ..Default::default()
            },
            generation: 0,
            picture_generation: 0,
            selection: 1,
        });
        // Wait until download #1 is actively running, then block the sender via junk_senders.
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        store
            .change_junk_senders(&account, |list| list.block("midblock@example.test"))
            .unwrap();
        let _ = go_tx.send(());

        // The invalidated job must NOT complete or fetch image #2.
        assert!(
            done_rx.recv_timeout(Duration::from_millis(250)).is_err(),
            "job invalidated by mid-download Block sender must abort without installing"
        );
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "second remote image must never be requested after sender is blocked"
        );
        drop(worker);
        thread.join().unwrap();
    }

    #[test]
    fn contact_backfill_rechecks_records_under_lock_and_does_not_resurrect_deletes() {
        let tmp = tempfile::tempdir().unwrap();
        let account;
        let deleted_id;
        {
            let store = Store::open(tmp.path()).unwrap();
            account = store
                .connect_account(json!({
                    "provider": "imap",
                    "email": "me@example.test",
                    "folders": [{"id": "inbox", "name": "Inbox", "role": "inbox"}]
                }))
                .unwrap();
            deleted_id = store
                .save_item(
                    &account,
                    "people",
                    json!({"displayName": "Deleted", "emailAddresses": [{"address": "gone@example.test"}]}),
                )
                .unwrap();
            store
                .save_item(
                    &account,
                    "people",
                    json!({"displayName": "Kept", "emailAddresses": [{"address": "kept@example.test"}]}),
                )
                .unwrap();
            store.remove(&account, "people", &deleted_id).unwrap();
        }
        // Reopen fresh Store so contact_index_ready starts false and backfill runs cleanly.
        let reopened = Store::open(tmp.path()).unwrap();
        assert!(reopened.is_contact(&account, "kept@example.test").unwrap());
        assert!(!reopened.is_contact(&account, "gone@example.test").unwrap());
    }

    #[test]
    fn late_graph_policy_fetch_uses_scoped_tightened_flag_and_respects_one_time_grant() {
        let (url, _) = crate::provider::fixtures::http(|req| {
            if req.method == "GET" && req.path.starts_with("/v1.0/me/messages/") {
                let id = req.path.trim_start_matches("/v1.0/me/messages/");
                (
                    200,
                    json!({
                        "id": id,
                        "singleValueExtendedProperties": [
                            {
                                "id": "String 0x007D",
                                "value": "Authentication-Results: spf=fail; dmarc=fail action=oreject header.from=bank.com; compauth=fail reason=001\r\n"
                            },
                            {
                                "id": "Integer 0x4076",
                                "value": "9"
                            }
                        ]
                    })
                    .to_string(),
                )
            } else {
                (404, "{}".into())
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider": "outlook",
                "clientId": "5182090e-0573-4349-9975-bb5106527f51",
                "email": "me@outlook.com",
                "homeId": "u.t",
                "folders": [{"id": "inbox", "name": "Inbox", "role": "inbox"}],
                "oauth": {
                    "accessToken": "live",
                    "refreshToken": "r1",
                    "expiresAt": chrono::Utc::now().timestamp() + 3600
                },
                "testEnv": {"graph": format!("{url}/v1.0"), "authority": url}
            }))
            .unwrap();
        for remote in ["m-tighten", "m-once", "m-stale"] {
            store
                .merge_remote(
                    &account,
                    remote,
                    &json!({
                        "remote": remote,
                        "folder": "inbox",
                        "from": {"emailAddress": {"name": "Bank", "address": "alerts@bank.com"}},
                        "html": "<p>Body</p><img src=\"https://evil.test/px.png\">",
                        "pictureHtml": "<p>Body</p><img src=\"https://evil.test/px.png\">",
                        "body": {"contentType": "text", "content": "Body"}
                    }),
                    &[],
                )
                .unwrap();
        }
        let html = "<p>Body</p><img src=\"https://evil.test/px.png\">".to_owned();
        let wait_cached = |id: &str| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if store
                    .record(&account, "Mail", id)
                    .ok()
                    .and_then(|r| r["policyEvidenceVersion"].as_u64())
                    == Some(POLICY_EVIDENCE_VERSION)
                {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        };

        // 1. Without one-time grant: sets per-message `tightened` flag WITHOUT bumping global epoch.
        let id_tighten = store.remote_id(&account, "m-tighten").unwrap().unwrap();
        let global_before = store.picture_policy_epoch();
        let tightened = Arc::new(std::sync::atomic::AtomicBool::new(false));
        spawn_policy_headers_fetch(
            store.clone(),
            Default::default(),
            Arc::new(AtomicU64::new(7)),
            7,
            Arc::new(AtomicU64::new(3)),
            3,
            ReceivingProvider::Microsoft,
            account.clone(),
            id_tighten.clone(),
            "alerts@bank.com".into(),
            "inbox".into(),
            html.clone(),
            html.clone(),
            Value::Null,
            false,
            tightened.clone(),
            None,
        );
        assert!(wait_cached(&id_tighten));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !tightened.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            tightened.load(Ordering::Acquire),
            "late Graph auth/SCL failure must set per-message tightened flag"
        );
        assert_eq!(
            store.picture_policy_epoch(),
            global_before,
            "late Graph result must NOT bump global picture_policy_epoch"
        );

        // 2. With one-time grant active: caches evidence, does NOT tighten or bump global epoch.
        let id_once = store.remote_id(&account, "m-once").unwrap().unwrap();
        let tightened_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
        spawn_policy_headers_fetch(
            store.clone(),
            Default::default(),
            Arc::new(AtomicU64::new(8)),
            8,
            Arc::new(AtomicU64::new(4)),
            4,
            ReceivingProvider::Microsoft,
            account.clone(),
            id_once.clone(),
            "alerts@bank.com".into(),
            "inbox".into(),
            html.clone(),
            html.clone(),
            Value::Null,
            true,
            tightened_once.clone(),
            None,
        );
        assert!(wait_cached(&id_once));
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            !tightened_once.load(Ordering::Acquire),
            "late Graph result must skip tightening when one-time grant is active"
        );
        assert_eq!(store.picture_policy_epoch(), global_before);

        // 3. Stale generation: never fetches or tightens.
        let id_stale = store.remote_id(&account, "m-stale").unwrap().unwrap();
        let tightened_stale = Arc::new(std::sync::atomic::AtomicBool::new(false));
        spawn_policy_headers_fetch(
            store.clone(),
            Default::default(),
            Arc::new(AtomicU64::new(10)),
            9,
            Arc::new(AtomicU64::new(5)),
            5,
            ReceivingProvider::Microsoft,
            account.clone(),
            id_stale.clone(),
            "alerts@bank.com".into(),
            "inbox".into(),
            html.clone(),
            html,
            Value::Null,
            false,
            tightened_stale.clone(),
            None,
        );
        std::thread::sleep(Duration::from_millis(50));
        assert!(!tightened_stale.load(Ordering::Acquire));
        assert!(store.record(&account, "Mail", &id_stale).unwrap().get("policyEvidenceVersion").is_none());
    }

    #[test]
    fn received_boundary_blocks_hostile_provider_helo_and_mixed_ips() {
        // Hostile attacker spoofing a provider-family HELO from a public external IP MUST be
        // classified as an external boundary (cannot extend the trusted block).
        assert!(
            is_external_received(
                "from x.google.com ([198.51.100.5]) by mx.google.com with ESMTPS id k1"
            ),
            "hostile x.google.com HELO with public peer IP must be external"
        );
        assert!(
            is_external_received(
                "from fake.prod.outlook.com (198.51.100.5) by BN8NAM11FT054.mail.protection.outlook.com (10.13.177.96) with Microsoft SMTP Server"
            ),
            "hostile Outlook HELO with public peer IP + private receiver IP must be external"
        );
        assert!(
            is_external_received(
                "from fake.protonmail.ch (198.51.100.5) by mailin01.protonmail.ch with ESMTPS"
            ),
            "hostile Proton HELO with public peer IP must be external"
        );
        // Mixed peer addresses (private + public in the `from` clause) -> external boundary.
        assert!(
            is_external_received(
                "from x.google.com (10.0.0.1 [198.51.100.5]) by mx.google.com with ESMTPS"
            ),
            "mixed private + public peer IPs must be external"
        );
        // Private IP ONLY in the `by` clause (external `from` host with no peer IP) -> external!
        assert!(
            is_external_received(
                "from evil.example by mx.internal.example ([10.0.0.1]) with ESMTPS"
            ),
            "private receiver IP in `by` clause must NOT make external `from` host internal"
        );
        // Genuine private peer IP even when `by` carries a public IP -> internal!
        assert!(
            !is_external_received(
                "from mail.example.com ([127.0.0.1]) by mx.example.com ([198.51.100.1]) with ESMTP"
            ),
            "private peer IP in `from` clause is internal regardless of `by` IP"
        );
        // End-to-end: hostile `from x.google.com ([198.51.100.5]) by mx.google.com` marks
        // subsequent headers as below the boundary and stops at DKIM-Signature.
        let mut target = json!({});
        apply_policy_headers(
            &mut target,
            [
                ("Received", "from x.google.com ([198.51.100.5]) by mx.google.com with ESMTPS"),
                ("X-Spam-Flag", "NO"),
                ("Authentication-Results", "mx.google.com; dmarc=pass"),
            ],
        );
        assert!(target["spamFlag"].is_null());
        assert!(
            target["authHeaders"].as_array().unwrap().is_empty(),
            "non-trace header after hostile-HELO external hop must end trace block"
        );
    }

    #[test]
    fn legacy_auth_records_without_above_boundary_are_ignored() {
        assert_eq!(POLICY_EVIDENCE_VERSION, 3);
        // Legacy `authHeaders` without `aboveBoundary` boolean metadata are ignored.
        let legacy_no_flag = json!({
            "folder": "INBOX",
            "policyEvidenceVersion": 1,
            "authHeaders": [
                {"kind": "auth", "value": "mx.google.com; dmarc=fail (p=REJECT dis=REJECT)"}
            ]
        });
        let p1 = policy_input_from_map(
            "acct",
            legacy_no_flag.as_object().unwrap(),
            Some("inbox"),
            ReceivingProvider::Gmail,
            r#"<img src="https://cdn.example.com/a.png">"#,
        );
        assert!(!p1.has_policy_evidence);
        assert!(
            p1.auth_headers.is_empty(),
            "authHeaders entries missing aboveBoundary metadata must be ignored"
        );
        assert_eq!(decide_pictures(&p1, |_, _| false), Decision::Allow);

        // Legacy `authResults` field (string or array, no boundary metadata) is also ignored.
        let legacy_ar = json!({
            "folder": "INBOX",
            "authResults": ["mx.google.com; dmarc=fail (p=REJECT dis=REJECT)"]
        });
        let p2 = policy_input_from_map(
            "acct",
            legacy_ar.as_object().unwrap(),
            Some("inbox"),
            ReceivingProvider::Gmail,
            r#"<img src="https://cdn.example.com/a.png">"#,
        );
        assert!(
            p2.auth_headers.is_empty(),
            "legacy authResults without aboveBoundary metadata must be ignored"
        );
    }

    #[test]
    fn final_cancellation_check_after_auth_reads_prevents_download() {
        static DOWNLOAD_CALLS: AtomicU64 = AtomicU64::new(0);
        DOWNLOAD_CALLS.store(0, Ordering::SeqCst);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }))
            .unwrap();
        let epoch = Arc::new(AtomicU64::new(1));
        let (paused_tx, paused_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        BEFORE_FINAL_CANCEL_HOOKS.lock().unwrap().insert(
            "https://cdn.example.test/raced.png".into(),
            Box::new(move || {
                let _ = paused_tx.send(());
                let _ = resume_rx.recv_timeout(Duration::from_secs(5));
            }),
        );

        let (done_tx, done_rx) = mpsc::channel();
        let (worker, thread) = Worker::start(
            store,
            Default::default(),
            epoch.clone(),
            |_| {
                DOWNLOAD_CALLS.fetch_add(1, Ordering::SeqCst);
                Some(png())
            },
            move |blocked, failed| {
                let _ = done_tx.send((blocked, failed));
            },
        );
        let html = r#"<img src="https://cdn.example.test/raced.png">"#.to_owned();
        worker.request(Request {
            prepared: layout(&html).unwrap(),
            account,
            id: "m-race".into(),
            sender: "alice@example.test".into(),
            once: false,
            html: html.clone(),
            files: Value::Null,
            policy: PolicyInput {
                folder: "INBOX".into(),
                folder_role: "inbox".into(),
                has_policy_evidence: true,
                html,
                ..Default::default()
            },
            generation: 1,
            picture_generation: 0,
            selection: 1,
        });
        // Wait until live authorization store reads finished and the hook paused right before
        // the final cancellation check. Then advance generation and resume.
        paused_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        epoch.store(2, Ordering::Release);
        resume_tx.send(()).unwrap();

        assert!(
            done_rx.recv_timeout(Duration::from_millis(250)).is_err(),
            "stale job must abort without installing"
        );
        assert_eq!(
            DOWNLOAD_CALLS.load(Ordering::SeqCst),
            0,
            "final cancellation check after auth reads must prevent download()"
        );
        drop(worker);
        thread.join().unwrap();
    }

    #[test]
    fn permission_read_failure_does_not_fabricate_block_and_preserves_in_memory_denial() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        CALLS.store(0, Ordering::SeqCst);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }))
            .unwrap();
        // Fill pictures-blocked to 1024 so `overflow@example.test` becomes an independently
        // established in-memory denial in Worker, then corrupt both `junk-senders` and
        // `pictures-blocked` records so store reads fail.
        for i in 0..1024 {
            store
                .picture_permission(&account, &format!("cap{i}@example.test"), Some(false))
                .unwrap();
        }
        let (tx, rx) = mpsc::channel();
        let (worker, thread) = Worker::start(
            store.clone(),
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| {
                CALLS.fetch_add(1, Ordering::SeqCst);
                Some(png())
            },
            move |blocked, failed| tx.send((blocked, failed)).unwrap(),
        );
        worker
            .permission(account.clone(), "overflow@example.test".into(), false)
            .unwrap();
        // Flush permission op before corrupting keys (inline data image so layout() is Some).
        let inline_data = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png())
        );
        let flush_html = format!("<p>Inline<img src=\"{inline_data}\"></p>");
        worker.request(Request {
            prepared: layout(&flush_html).unwrap(),
            account: account.clone(),
            id: "flush".into(),
            sender: "overflow@example.test".into(),
            once: false,
            html: flush_html,
            files: Value::Null,
            policy: PolicyInput::default(),
            generation: 0,
            picture_generation: 0,
            selection: 1,
        });
        let _ = rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // Corrupt encrypted junk-senders and pictures-blocked values so both store reads error.
        store.put_raw(&["junk-senders", &account], b"corrupt-ciphertext").unwrap();
        store.put_raw(&["pictures-blocked", &account], b"corrupt-ciphertext").unwrap();
        assert!(store.junk_senders(&account).is_err());
        assert!(store.is_picture_blocked(&account, "alice@example.test").is_err());

        let send = |id: &str, sender: &str, sel: u64| {
            let html = format!(r#"<img src="https://cdn.example.test/{id}.png">"#);
            worker.request(Request {
                prepared: layout(&html).unwrap(),
                account: account.clone(),
                id: id.into(),
                sender: sender.into(),
                once: false,
                html: html.clone(),
                files: Value::Null,
                policy: PolicyInput {
                    account: account.clone(),
                    sender: sender.into(),
                    folder: "INBOX".into(),
                    folder_role: "inbox".into(),
                    has_policy_evidence: true,
                    html,
                    ..Default::default()
                },
                generation: 0,
                picture_generation: 0,
                selection: sel,
            });
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        };

        // 1. Ordinary sender MUST NOT be falsely blocked when junk/picture-block reads fail.
        assert_eq!(send("m-ok", "alice@example.test", 2), (false, false));
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        // 2. Independently established in-memory denial MUST still stay blocked.
        assert_eq!(send("m-denied", "overflow@example.test", 3), (true, false));
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        drop(worker);
        thread.join().unwrap();
    }

    #[test]
    fn conservative_received_boundary_and_generic_imap_authserv_matching() {
        // 1. Microsoft Exchange Online IPv6 EU (2603:10a6) & APAC (2603:1096) & pattern (2603:1006..10f6)
        //    are internal; Azure VM / unrecognized IPv6 (2603:1020, 2603:10b5, 2001:db8) are external!
        for internal_hop in [
            "from DB8PR04MB1234.eurprd04.prod.outlook.com (2603:10a6:10:12::18) by AS8PR04MB5678.eurprd04.prod.outlook.com with HTTPS",
            "from SY4PR01MB1234.ausprd01.prod.outlook.com (2603:1096:c01:44::9) by ME3PR01MB5678.ausprd01.prod.outlook.com with HTTPS",
            "from AM0PR02MB0001.eurprd02.prod.outlook.com (2603:1006:208:1::7) by AM0PR02MB0002.eurprd02.prod.outlook.com with HTTPS",
            "from BN8NAM11FT054.eop-nam11.prod.protection.outlook.com (104.47.127.42) by BN8PR11CA0023.outlook.office365.com",
        ] {
            assert!(
                !is_external_received(internal_hop),
                "verified Exchange internal hop must be internal: {internal_hop}"
            );
        }
        for external_hop in [
            // Azure VM range in 2603:1000::/24 (not 10x6) MUST be external!
            "from azure-vm.prod.outlook.com (2603:1020:400:1::5) by BY5PR11MB4002.namprd11.prod.outlook.com",
            "from other.prod.outlook.com (2603:10b5:a03:2b9::12) by BY5PR11MB4002.namprd11.prod.outlook.com",
            // Unrecognized IPv6
            "from mail.prod.outlook.com (2001:db8::99) by BY5PR11MB4002.namprd11.prod.outlook.com",
            // 104.47.128.0/17 is outside Microsoft's 104.47.0.0/17!
            "from fake.protection.outlook.com (104.47.128.1) by BN8PR11CA0023.outlook.office365.com",
            // Same-family hostname with NO peer IP evidence -> uncertain -> external boundary!
            "from internal.prod.outlook.com by mailbox.prod.outlook.com",
            "from mailin01.protonmail.ch by mail.proton.ch with ESMTPS",
        ] {
            assert!(
                is_external_received(external_hop),
                "uncertain/unrecognized/missing-IP hop must be treated as external boundary: {external_hop}"
            );
        }

        // 2. Generic IMAP: accept ONLY A-R whose authserv-id matches the account's IMAP server host
        //    or its registered domain; ignore unrelated authserv-ids (allow), while spam flags still count.
        let untrusted_fail = PolicyInput {
            account: "acct".into(),
            sender: "alice@example.com".into(),
            folder: "INBOX".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Generic,
            trusted_auth_host: "imap.example.org".into(),
            has_policy_evidence: true,
            auth_headers: vec![AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "relay.unrelated.test; dmarc=fail (p=REJECT dis=REJECT)".into(),
                above_boundary: true,
            }],
            ..Default::default()
        };
        assert_eq!(
            decide_pictures(&untrusted_fail, |_, _| false),
            Decision::Allow,
            "Generic IMAP must ignore A-R from unrelated authserv-id"
        );
        // Spam flag above boundary still blocks even when authserv-id is untrusted/ignored.
        let mut with_spam = untrusted_fail.clone();
        with_spam.spam_flag = Some("YES".into());
        assert_eq!(
            decide_pictures(&with_spam, |_, _| false),
            Decision::Block(BlockReason::ProviderSpamFlag)
        );
        // Matching registered domain (`mx1.example.org` matches `imap.example.org`) blocks on fail.
        let mut trusted_fail = untrusted_fail.clone();
        trusted_fail.auth_headers = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "mx1.example.org; dmarc=fail (p=REJECT dis=REJECT)".into(),
            above_boundary: true,
        }];
        assert_eq!(
            decide_pictures(&trusted_fail, |_, _| false),
            Decision::Block(BlockReason::AuthFailure)
        );

        // 3. Conflicting results: an earlier pass from an untrusted source must NEVER suppress a
        //    later trusted fail; and two conflicting trusted above-boundary headers fail.
        let untrusted_pass_before_trusted_fail = vec![
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "spoof.attacker.test; dmarc=pass".into(),
                above_boundary: true,
            },
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mx1.example.org; dmarc=fail (p=REJECT dis=REJECT)".into(),
                above_boundary: true,
            },
        ];
        assert_eq!(
            evaluate_auth_with_host(
                &untrusted_pass_before_trusted_fail,
                ReceivingProvider::Generic,
                Some("imap.example.org"),
            ),
            AuthOutcome::Fail
        );
        let conflicting_trusted = vec![
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mx1.example.org; dmarc=pass".into(),
                above_boundary: true,
            },
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mx2.example.org; dmarc=fail (p=REJECT dis=REJECT)".into(),
                above_boundary: true,
            },
        ];
        assert_eq!(
            evaluate_auth_with_host(
                &conflicting_trusted,
                ReceivingProvider::Generic,
                Some("imap.example.org"),
            ),
            AuthOutcome::Fail,
            "conflicting trusted above-boundary results must not suppress fail"
        );
    }

    #[test]
    fn tdd_item1_generic_imap_requires_above_boundary_evidence() {
        // Item 1: Generic IMAP requires above_boundary=true; below-boundary A-R is Missing -> Allow.
        let raw = concat!(
            "Received: from evil.example ([198.51.100.42]) by mx.example.co.uk with ESMTPS;\r\n",
            "Authentication-Results: mx.example.co.uk; dmarc=fail (p=reject)\r\n",
            "From: Bank <alerts@bank.com>\r\n",
            "Subject: Test\r\n",
            "Content-Type: text/html\r\n\r\n<img src=\"https://evil.example/px.png\">",
        )
        .as_bytes();
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-14T10:00:00+00:00").unwrap();
        let rec = crate::provider::mime::read(raw, when);
        let mut pol = policy_input_from_map(
            "acct",
            rec.as_object().unwrap(),
            Some("inbox"),
            ReceivingProvider::Generic,
            rec["html"].as_str().unwrap(),
        );
        pol.trusted_auth_host = "imap.example.co.uk".into();
        assert_eq!(
            evaluate_auth_with_host(
                &pol.auth_headers,
                ReceivingProvider::Generic,
                Some("imap.example.co.uk"),
            ),
            AuthOutcome::Missing,
            "Generic IMAP must ignore below-boundary Authentication-Results"
        );
        assert_eq!(
            decide_pictures(&pol, |_, _| false),
            Decision::Allow,
            "Generic IMAP with no above-boundary auth result must allow pictures"
        );
    }

    #[test]
    fn tdd_item3_generic_imap_rejects_public_suffix_authserv_id() {
        // Item 3: Public-suffix authserv-id ("org" vs imap.example.org, "co.uk" vs imap.example.co.uk) -> Missing.
        for (id, host) in [("org", "imap.example.org"), ("co.uk", "imap.example.co.uk")] {
            let hdrs = vec![AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: format!("{id}; dmarc=fail (p=reject)"),
                above_boundary: true,
            }];
            assert_eq!(
                evaluate_auth_with_host(&hdrs, ReceivingProvider::Generic, Some(host)),
                AuthOutcome::Missing,
                "public suffix authserv-id '{id}' must NOT match '{host}'"
            );
        }
    }

    #[test]
    fn tdd_item4_proton_multiple_above_boundary_headers_let_trusted_fail_win() {
        // Item 4: Proton with two trusted above-boundary headers (`mailin01` pass, `mailin02` fail) -> Fail!
        let proton_hdrs = vec![
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mailin01.protonmail.ch; dmarc=pass".into(),
                above_boundary: true,
            },
            AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mailin02.protonmail.ch; dmarc=fail (p=reject)".into(),
                above_boundary: true,
            },
        ];
        assert_eq!(
            evaluate_auth(&proton_hdrs, ReceivingProvider::Proton),
            AuthOutcome::Fail,
            "trusted above-boundary Proton fail on mailin02 must not be suppressed by mailin01 pass"
        );
        let proton_pol = PolicyInput {
            account: "acct".into(),
            sender: "alerts@bank.com".into(),
            folder: "0".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Proton,
            has_policy_evidence: true,
            auth_headers: proton_hdrs,
            ..Default::default()
        };
        assert_eq!(
            decide_pictures(&proton_pol, |_, _| false),
            Decision::Block(BlockReason::AuthFailure)
        );
    }
    /// A message delivered to Gmail through Microsoft 365's shared outbound
    /// servers. SPF and SPF-aligned DMARC pass for the From domain;
    /// `extra_auth` adds further results from Gmail and `tenant_headers` the
    /// headers the sending organization stamped.
    fn relayed_message(extra_auth: &str, tenant_headers: &str, body: &str) -> Vec<u8> {
        format!(
            concat!(
                "Delivered-To: user@gmail.com\r\n",
                "Received: by 2002:a05:6808:1a12:b0:3d1:1234:5678 with SMTP id x12csp987654;\r\n",
                "        Mon, 14 Dec 2026 02:15:00 -0800 (PST)\r\n",
                "Return-Path: <noreply@harbor-example.test>\r\n",
                "Received: from NAM10-BN7-obe.outbound.protection.outlook.com (mail-bn7nam10on2071.outbound.protection.outlook.com. [203.0.113.71])\r\n",
                "        by mx.google.com with ESMTPS id k19.45.2026.12.14.02.14.59\r\n",
                "        for <user@gmail.com>; Mon, 14 Dec 2026 02:14:59 -0800 (PST)\r\n",
                "Received-SPF: pass (google.com: domain of noreply@harbor-example.test designates 203.0.113.71 as permitted sender) client-ip=203.0.113.71;\r\n",
                "Authentication-Results: mx.google.com;\r\n",
                "{extra_auth}",
                "       spf=pass (google.com: domain of noreply@harbor-example.test designates 203.0.113.71 as permitted sender) smtp.mailfrom=noreply@harbor-example.test;\r\n",
                "       dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=harbor-example.test;\r\n",
                "       arc=pass (i=1 spf=pass spfdomain=harbor-example.test dmarc=pass fromdomain=harbor-example.test)\r\n",
                "ARC-Authentication-Results: i=1; mx.microsoft.com 1; spf=pass smtp.mailfrom=harbor-example.test;\r\n",
                " dmarc=pass action=none header.from=harbor-example.test; dkim=none; arc=none\r\n",
                "Received: from mail.sender-example.test (192.0.2.44) by BN7NAM10FT044.mail.protection.outlook.com\r\n",
                " (10.13.2.160) with Microsoft SMTP Server id 15.20.9412.4; Mon, 14 Dec 2026 10:14:57 +0000\r\n",
                "From: Harbor <noreply@harbor-example.test>\r\n",
                "Subject: Your account\r\n",
                "{tenant_headers}",
                "Content-Type: text/html\r\n\r\n",
                "{body}",
                "<img src=\"https://cdn.harbor-example.test/hero.png\">",
            ),
            extra_auth = extra_auth,
            tenant_headers = tenant_headers,
            body = body,
        )
        .into_bytes()
    }

    /// The headers an unrelated organization stamps when it relays mail from a
    /// permissive on-premises connector.
    const RELAY_TENANT: &str = concat!(
        "X-MS-Exchange-CrossTenant-Id: 11111111-2222-3333-4444-555555555555\r\n",
        "X-MS-Exchange-CrossTenant-FromEntityHeader: HybridOnPrem\r\n",
        "X-Forefront-Antispam-Report: CIP:192.0.2.10;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;\r\n",
        " H:[198.51.100.77];PTR:;CAT:NONE;SFS:(13230040);DIR:OUT;SFP:1501;\r\n",
        "X-OriginatorOrg: relay-example.onmicrosoft.com\r\n",
    );
    const ALIGNED_DKIM: &str =
        "       dkim=pass header.i=@harbor-example.test header.s=selector1 header.b=AbCdEfGh;\r\n";
    /// Link text naming the sender's own domain over a tracking link.
    const TRACKED_LINK: &str =
        "<a href=\"https://click.tracker-example.test/a\">harbor-example.test</a>";

    fn gmail_policy(raw: &[u8]) -> PolicyInput {
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-14T10:00:00+00:00").unwrap();
        let rec = crate::provider::mime::read(raw, when);
        let mut p = policy_input_from_map(
            "acct",
            rec.as_object().unwrap(),
            Some("inbox"),
            ReceivingProvider::Gmail,
            rec["html"].as_str().unwrap_or(""),
        );
        p.folder = "INBOX".into();
        p
    }

    fn foreign(org: &str, relayed: bool) -> Authorship {
        Authorship::ForeignTenant {
            org: org.into(),
            relayed,
        }
    }

    #[test]
    fn authorship_relay_by_unrelated_tenant_is_suspicious_and_unverified() {
        let p = gmail_policy(&relayed_message("", RELAY_TENANT, ""));
        // Every path check passes, which is exactly what must not be trusted.
        assert_eq!(evaluate_auth(&p.auth_headers, p.provider), AuthOutcome::Pass);
        let verdict = judge_pictures(&p, |_, _| false);
        assert_eq!(
            verdict.authorship,
            foreign("relay-example.onmicrosoft.com", true)
        );
        assert_eq!(
            verdict.decision,
            Decision::Block(BlockReason::ForeignTenant)
        );
        assert_eq!(BlockReason::ForeignTenant.ui_code(), "suspicious");
        // Not verified, so no badge, logo or allowance may be drawn from it.
        assert!(!verdict.authorship.is_verified());
        assert_eq!(verdict.authorship.signed_domain(), None);
        assert!(matches!(
            verdict.detail,
            Some(WarningDetail::Tenant { ref org, ref domain })
                if org == "relay-example.onmicrosoft.com" && domain == "harbor-example.test"
        ));
        // One-time consent still loads the pictures, as for every suspicious reason.
        let mut once = p.clone();
        once.once = true;
        assert_eq!(decide_pictures(&once, |_, _| false), Decision::Allow);
    }

    #[test]
    fn authorship_each_relay_marker_strengthens_an_unrelated_tenant() {
        let org = "X-OriginatorOrg: relay-example.onmicrosoft.com\r\n";
        const HYBRID: &str = "X-MS-Exchange-CrossTenant-FromEntityHeader: HybridOnPrem\r\n";
        let with_hybrid = |report: &str| format!("{HYBRID}{report}");
        for (marker, relayed) in [
            (String::new(), false),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader: Hosted\r\n".to_owned(), false),
            // Each marker alone is ordinary; together they are a relay.
            (HYBRID.to_owned(), false),
            ("X-Forefront-Antispam-Report: CIP:192.0.2.10;SFP:1501;\r\n".to_owned(), false),
            ("X-Forefront-Antispam-Report: CIP:192.0.2.10;H:[198.51.100.77];\r\n".to_owned(), false),
            (with_hybrid("X-Forefront-Antispam-Report: CIP:192.0.2.10;SFP:1501;\r\n"), true),
            (with_hybrid("X-Forefront-Antispam-Report: CIP:192.0.2.10;H:[198.51.100.77];\r\n"), true),
            // Exchange Online's placeholder for its own connections is no address to compare.
            (with_hybrid("X-Forefront-Antispam-Report: CIP:255.255.255.255;H:[198.51.100.77];\r\n"), false),
            (with_hybrid("X-Forefront-Antispam-Report: CIP:0.0.0.0;H:[198.51.100.77];\r\n"), false),
            (with_hybrid("X-Forefront-Antispam-Report: CIP:192.0.2.10;H:mail.sender-example.test;SFP:1102;\r\n"), false),
            // A HELO name cannot be compared with an address, and a matching
            // literal is no mismatch.
            ("X-Forefront-Antispam-Report: CIP:192.0.2.10;H:mail.sender-example.test;SFP:1102;\r\n".to_owned(), false),
            (with_hybrid("X-Forefront-Antispam-Report: CIP:192.0.2.10;H:[192.0.2.10];\r\n"), false),
        ] {
            let p = gmail_policy(&relayed_message("", &format!("{marker}{org}"), ""));
            assert_eq!(
                authorship(&p),
                foreign("relay-example.onmicrosoft.com", relayed),
                "{marker}"
            );
            // Only a relay marker turns the finding into a warning; without
            // one it is a neutral note and the pictures load.
            let expected = if relayed {
                Decision::Block(BlockReason::ForeignTenant)
            } else {
                Decision::Allow
            };
            let verdict = judge_pictures(&p, |_, _| false);
            assert_eq!(verdict.decision, expected, "{marker}");
            assert_eq!(verdict.detail.is_some(), relayed, "{marker}");
        }
    }

    #[test]
    fn authorship_spf_only_sender_is_neutral() {
        let p = gmail_policy(&relayed_message("", "", ""));
        let verdict = judge_pictures(&p, |_, _| false);
        assert_eq!(
            verdict.authorship,
            Authorship::PathOnly {
                relay: String::new()
            }
        );
        // Not blocked: legitimate SPF-only senders exist.
        assert_eq!(verdict.decision, Decision::Allow);
        assert!(verdict.detail.is_none());
        assert!(!verdict.authorship.is_verified());
        // The relay markers alone, with no unrelated organization, change nothing.
        let markers = RELAY_TENANT.replace("X-OriginatorOrg: relay-example.onmicrosoft.com\r\n", "");
        let p = gmail_policy(&relayed_message("", &markers, ""));
        assert!(matches!(authorship(&p), Authorship::PathOnly { .. }));
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
        // A path-only pass earns no link-text exception.
        let p = gmail_policy(&relayed_message("", "", TRACKED_LINK));
        assert_eq!(
            decide_pictures(&p, |_, _| false),
            Decision::Block(BlockReason::LinkDomainMismatch)
        );
    }

    #[test]
    fn authorship_aligned_signature_through_shared_servers_is_verified() {
        let own_tenant = concat!(
            "X-MS-Exchange-CrossTenant-FromEntityHeader: Hosted\r\n",
            "X-OriginatorOrg: harbor-example.test\r\n",
        );
        let p = gmail_policy(&relayed_message(ALIGNED_DKIM, own_tenant, TRACKED_LINK));
        let verdict = judge_pictures(&p, |_, _| false);
        assert_eq!(
            verdict.authorship,
            Authorship::Signed("harbor-example.test".into())
        );
        assert!(verdict.authorship.is_verified());
        // Signed by its own domain, so its tracked link is its own too.
        assert_eq!(verdict.decision, Decision::Allow);
        // Relaxed alignment: a signing subdomain of the From domain counts.
        let sub = "       dkim=pass header.d=mail.harbor-example.test header.s=s1;\r\n";
        let p = gmail_policy(&relayed_message(sub, own_tenant, ""));
        assert!(authorship(&p).is_verified());
    }

    #[test]
    fn authorship_signed_message_ignores_tenant_headers() {
        // Forged tenant headers cannot turn a signed message into a suspicious one.
        let p = gmail_policy(&relayed_message(ALIGNED_DKIM, RELAY_TENANT, ""));
        assert_eq!(
            authorship(&p),
            Authorship::Signed("harbor-example.test".into())
        );
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
    }

    #[test]
    fn authorship_multi_brand_organization_is_not_flagged_when_signed() {
        let parent = concat!(
            "X-MS-Exchange-CrossTenant-FromEntityHeader: Hosted\r\n",
            "X-OriginatorOrg: parent-example.test\r\n",
        );
        let p = gmail_policy(&relayed_message(ALIGNED_DKIM, parent, ""));
        assert!(authorship(&p).is_verified());
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
        // Without the brand's own signature nothing ties the message to the
        // brand rather than to the organization that sent it.
        let p = gmail_policy(&relayed_message("", parent, ""));
        assert_eq!(authorship(&p), foreign("parent-example.test", false));
    }

    #[test]
    fn authorship_other_domains_signatures_are_not_authorship() {
        // Signed by the sending service's domain and by an unrelated one, but
        // not by the From domain.
        let other = concat!(
            "       dkim=pass header.i=@relay-example.onmicrosoft.com header.s=selector1;\r\n",
            "       dkim=pass header.d=harbor-example.test.evil-example.test header.s=s1;\r\n",
            "       dkim=fail header.d=harbor-example.test header.s=s2;\r\n",
            "       dkim=pass header.s=s3;\r\n",
        );
        let p = gmail_policy(&relayed_message(other, "", ""));
        assert!(matches!(authorship(&p), Authorship::PathOnly { .. }));
        let p = gmail_policy(&relayed_message(other, RELAY_TENANT, ""));
        assert_eq!(authorship(&p), foreign("relay-example.onmicrosoft.com", true));
    }

    #[test]
    fn authorship_tenant_headers_only_raise_suspicion_on_an_aligned_path() {
        let flagged = gmail_policy(&relayed_message("", RELAY_TENANT, ""));
        assert!(matches!(authorship(&flagged), Authorship::ForeignTenant { .. }));

        // The account's own organization stamped the header while receiving.
        let mut own = flagged.clone();
        own.own_domain = org_identity("relay-example.onmicrosoft.com");
        assert!(matches!(authorship(&own), Authorship::PathOnly { .. }));

        // An `Internet` stamp excuses nothing, because a sender can add one:
        // the organization is still named, in a note rather than a warning.
        let receiver = concat!(
            "X-MS-Exchange-CrossTenant-FromEntityHeader: Internet\r\n",
            "X-OriginatorOrg: relay-example.onmicrosoft.com\r\n",
        );
        let p = gmail_policy(&relayed_message("", receiver, ""));
        assert_eq!(authorship(&p), foreign("relay-example.onmicrosoft.com", false));
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
        // A second, conflicting stamp does not hide the relay marker.
        let both = format!(
            "{receiver}X-MS-Exchange-CrossTenant-FromEntityHeader: HybridOnPrem\r\nX-Forefront-Antispam-Report: CIP:192.0.2.10;SFP:1501;\r\n"
        );
        let p = gmail_policy(&relayed_message("", &both, ""));
        assert_eq!(authorship(&p), foreign("relay-example.onmicrosoft.com", true));

        // A Microsoft mailbox carries its own organization's stamps, which
        // cannot be told from a sender's until that organization is known.
        let mut microsoft = flagged.clone();
        microsoft.provider = ReceivingProvider::Microsoft;
        microsoft.auth_headers = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "spf=pass (sender IP is 203.0.113.71) smtp.mailfrom=harbor-example.test; dkim=none; dmarc=pass action=none header.from=harbor-example.test;compauth=pass reason=100".into(),
            above_boundary: true,
        }];
        assert!(matches!(authorship(&microsoft), Authorship::PathOnly { .. }));
        assert_eq!(decide_pictures(&microsoft, |_, _| false), Decision::Allow);

        // SPF passed for another domain only: the message does not rely on the
        // From domain's path, so the tenant check does not apply.
        let mut unaligned = flagged.clone();
        unaligned.auth_headers = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "mx.google.com; spf=pass smtp.mailfrom=bounce@lists-example.test".into(),
            above_boundary: false,
        }];
        assert_eq!(
            authorship(&unaligned),
            Authorship::PathOnly {
                relay: "lists-example.test".into()
            }
        );

        // Untrusted results say nothing, and a failure stays a failure.
        let mut unknown = flagged.clone();
        unknown.auth_headers.clear();
        assert_eq!(authorship(&unknown), Authorship::Unknown);
        assert_eq!(decide_pictures(&unknown, |_, _| false), Decision::Allow);
        let mut failed = flagged.clone();
        failed.auth_headers[0].value =
            "mx.google.com; dkim=pass header.d=harbor-example.test; dmarc=fail (p=REJECT dis=REJECT)".into();
        assert_eq!(authorship(&failed), Authorship::Failed);
        assert!(!authorship(&failed).is_verified());
        assert_eq!(
            decide_pictures(&failed, |_, _| false),
            Decision::Block(BlockReason::AuthFailure)
        );
    }

    #[test]
    fn authorship_ignores_results_the_receiver_did_not_write() {
        // A forged aligned signature result below the receiving server's own block.
        let raw = String::from_utf8(relayed_message("", RELAY_TENANT, "")).unwrap().replace(
            "From: Harbor",
            "Authentication-Results: mx.google.com; dkim=pass header.d=harbor-example.test\r\nFrom: Harbor",
        );
        let p = gmail_policy(raw.as_bytes());
        assert_eq!(authorship(&p), foreign("relay-example.onmicrosoft.com", true));
    }

    #[test]
    fn path_hints_survive_storage_and_stay_bounded() {
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-14T10:00:00+00:00").unwrap();
        let rec = crate::provider::mime::read(&relayed_message("", RELAY_TENANT, ""), when);
        assert_eq!(
            rec["pathHints"],
            json!({
                "orgs": ["relay-example.onmicrosoft.com"],
                "moreOrgs": false,
                "tenants": ["11111111-2222-3333-4444-555555555555"],
                "moreTenants": false,
                "hybrid": true,
                "internal": false,
                "sfp1501": true,
                "heloMismatch": true,
            })
        );
        assert_eq!(
            PathHints::from_json(&rec["pathHints"]),
            gmail_policy(&relayed_message("", RELAY_TENANT, "")).path_hints
        );
        assert!(POLICY_EVIDENCE_FIELDS.contains(&"pathHints"));
        // Nothing to record leaves an explicit null.
        let plain = crate::provider::mime::read(b"From: a@sender-example.test\r\n\r\nhello", when);
        assert_eq!(plain["pathHints"], Value::Null);
        assert_eq!(PathHints::from_json(&Value::Null), PathHints::default());

        // The first and the last few distinct values are kept, and dropping
        // one is itself recorded.
        let many: Vec<String> = (0..40).map(|i| format!("org{i}.example.test")).collect();
        let headers: Vec<(&str, &str)> = many
            .iter()
            .map(|org| ("X-OriginatorOrg", org.as_str()))
            .chain([
                ("X-OriginatorOrg", "not a host"),
                ("X-OriginatorOrg", "198.51.100.7"),
                ("X-OriginatorOrg", "ORG39.Example.Test"),
                ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Hybrid On Prem; x"),
                ("X-MS-Exchange-CrossTenant-Id", "not-a-tenant"),
            ])
            .collect();
        let hints = scan_policy_headers(headers).hints;
        assert_eq!(hints.orgs.len(), 2 * MAX_PATH_HINTS);
        assert_eq!(hints.orgs[0], "org0.example.test");
        assert_eq!(hints.orgs.last().unwrap(), "org39.example.test");
        assert!(hints.more_orgs && !hints.hybrid && hints.tenants.is_empty());
        // Stored hints are read by the same rules, and can only say more.
        let stored = json!({"orgs": many, "entities": ["a b", "hybridonprem"], "relay": "x y"});
        let read = PathHints::from_json(&stored);
        assert_eq!(read.orgs, hints.orgs);
        assert!(read.more_orgs && read.hybrid);
        let round_trip = PathHints::from_json(&hints.to_json());
        assert_eq!(round_trip, hints);
    }

    fn labelled_link(
        sender: &str,
        provider: ReceivingProvider,
        auth: Option<&str>,
        href: &str,
        text: &str,
    ) -> PolicyInput {
        PolicyInput {
            sender: sender.into(),
            provider,
            trusted_auth_host: "mx.test".into(),
            folder: "INBOX".into(),
            folder_role: "inbox".into(),
            auth_headers: auth
                .into_iter()
                .map(|value| AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: value.into(),
                    above_boundary: true,
                })
                .collect(),
            html: format!(
                r#"<a href="{href}">{text}</a><img src="https://cdn.evil-example.test/a.png">"#
            ),
            ..Default::default()
        }
    }

    const LINK_BLOCK: Decision = Decision::Block(BlockReason::LinkDomainMismatch);
    const SIGNED_BANK: &str = "mx.google.com; dkim=pass header.d=bank-example.test; dmarc=pass header.from=bank-example.test";

    #[test]
    fn link_allowance_needs_a_signature() {
        let (gmail, generic) = (ReceivingProvider::Gmail, ReceivingProvider::Generic);
        let cases = [
            ("B: spoofed From under p=none", gmail, Some("mx.google.com; spf=fail smtp.mailfrom=evil-example.test; dkim=none; dmarc=fail (p=NONE sp=NONE dis=NONE) header.from=bank-example.test")),
            ("C: no DMARC record", gmail, Some("mx.google.com; spf=pass smtp.mailfrom=evil-example.test; dmarc=none header.from=bank-example.test")),
            ("D: no Authentication-Results", generic, None),
            ("E: results from another authserv-id", generic, Some("other.test; dkim=pass header.d=bank-example.test; dmarc=pass header.from=bank-example.test")),
            ("H: dmarc=fail p=REJECT dis=NONE", gmail, Some("mx.google.com; dmarc=fail (p=REJECT sp=REJECT dis=NONE) header.from=bank-example.test")),
            ("softpass", ReceivingProvider::Microsoft, Some("spf=fail; dkim=none; dmarc=fail action=none header.from=bank-example.test; compauth=softpass reason=201")),
            ("SPF-aligned DMARC pass", gmail, Some("mx.google.com; spf=pass smtp.mailfrom=bank-example.test; dmarc=pass header.from=bank-example.test")),
            ("another domain's signature", gmail, Some("mx.google.com; dkim=pass header.d=evil-example.test; dmarc=none")),
        ];
        let allowed: Vec<&str> = cases
            .iter()
            .filter(|(_, provider, auth)| {
                let p = labelled_link(
                    "alerts@bank-example.test",
                    *provider,
                    *auth,
                    "https://login.evil-example.test/x",
                    "bank-example.test",
                );
                decide_pictures(&p, |_, _| false) != LINK_BLOCK
            })
            .map(|case| case.0)
            .collect();
        assert!(
            allowed.is_empty(),
            "senders that signed nothing were granted the link allowance: {allowed:#?}"
        );
        // The signed sender keeps it.
        let p = labelled_link(
            "alerts@bank-example.test",
            gmail,
            Some(SIGNED_BANK),
            "https://click.tracker-example.test/x",
            "bank-example.test",
        );
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
    }

    #[test]
    fn link_allowance_never_covers_ip_literal_targets() {
        for href in ["https://203.0.113.9/x", "https://[2001:db8::9]/x", "https://0xcb007109/x"] {
            let p = labelled_link(
                "alerts@bank-example.test",
                ReceivingProvider::Gmail,
                Some(SIGNED_BANK),
                href,
                "bank-example.test",
            );
            assert_eq!(decide_pictures(&p, |_, _| false), LINK_BLOCK, "{href}");
        }
    }

    #[test]
    fn link_allowance_excludes_shared_mailbox_domains() {
        let allowed: Vec<&str> = [
            "gmail.com", "googlemail.com", "outlook.com", "hotmail.com", "live.com", "msn.com",
            "yahoo.com", "icloud.com", "me.com", "mac.com", "proton.me", "protonmail.com",
            "aol.com", "gmx.com", "yandex.com", "mail.ru", "zoho.com", "hotmail.co.uk",
            "yahoo.co.jp",
        ]
        .into_iter()
        .filter(|domain| {
            let auth = format!("mx.google.com; dkim=pass header.d={domain}; spf=pass smtp.mailfrom=someone@{domain}; dmarc=pass header.from={domain}");
            let p = labelled_link(
                &format!("someone@{domain}"),
                ReceivingProvider::Gmail,
                Some(&auth),
                "https://login.evil-example.test/x",
                &format!("{domain}/account/verify"),
            );
            // Signed, and still not entitled to label a link with the shared domain.
            assert!(authorship(&p).is_verified(), "{domain}");
            decide_pictures(&p, |_, _| false) != LINK_BLOCK
        })
        .collect();
        assert!(
            allowed.is_empty(),
            "any user of these shared mailbox domains may label a link with them: {allowed:?}"
        );
    }

    #[test]
    fn hosts_with_punctuation_are_not_displayed() {
        let shown: Vec<&str> = ["evil!.test", "a'b.test", "a,b.test", "a=b.test"]
            .into_iter()
            .filter(|host| idna_normalize_host(host).is_some())
            .collect();
        assert!(shown.is_empty(), "accepted for display: {shown:?}");
        assert_eq!(idna_normalize_host("My_Host.Example.TEST.").as_deref(), Some("my_host.example.test"));
        // Such a target is still flagged, with its punctuation escaped.
        let p = labelled_link(
            "alerts@bank-example.test",
            ReceivingProvider::Gmail,
            None,
            "https://evil!,.test/x",
            "bank-example.test",
        );
        let (decision, detail) = decide_pictures_with_link(&p, |_, _| false);
        assert_eq!(decision, LINK_BLOCK);
        assert!(matches!(
            detail,
            Some(WarningDetail::Link(LinkMismatch { ref target, .. })) if target == "evil%21%2C.test"
        ));
    }

    #[test]
    fn late_headers_keep_the_earlier_warning() {
        let mut p = labelled_link(
            "alerts@bank-example.test",
            ReceivingProvider::Gmail,
            None,
            "https://login.evil-example.test/x",
            "bank-example.test",
        );
        p.spam_flag = Some("YES".into());
        fn tightened_warning(p: &PolicyInput) -> Option<(BlockReason, Judgement)> {
            match late_verdict(p, false) {
                LateVerdict::Warn(reason, verdict) => Some((reason, verdict)),
                LateVerdict::Release => panic!("nothing was held"),
                LateVerdict::Note(_) => None,
            }
        }
        let (reason, verdict) = tightened_warning(&p).unwrap();
        assert_eq!(reason, BlockReason::LinkDomainMismatch);
        assert!(matches!(verdict.detail, Some(WarningDetail::Link(_))));
        p.html.clear();
        p.from_name = "ceo@other-example.test".into();
        assert_eq!(tightened_warning(&p).unwrap().0, BlockReason::DisplayNameImpersonation);
        p.from_name.clear();
        assert_eq!(tightened_warning(&p).unwrap().0, BlockReason::ProviderSpamFlag);
        p.auth_headers = vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "mx.google.com; dmarc=fail (p=REJECT dis=REJECT)".into(),
            above_boundary: true,
        }];
        assert_eq!(tightened_warning(&p).unwrap().0, BlockReason::AuthFailure);
        // Nothing suspicious, and reasons that are not warnings, tighten nothing.
        p.auth_headers.clear();
        p.spam_flag = None;
        assert!(tightened_warning(&p).is_none());
        p.ask_before_downloading = true;
        p.folder = "Junk".into();
        p.folder_role = "junk".into();
        assert!(tightened_warning(&p).is_none());
    }

    #[test]
    fn worker_blocks_pictures_from_an_unrelated_tenant_before_any_request() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let (tx, rx) = mpsc::channel();
        let (worker, _thread) = Worker::start(
            store,
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| {
                CALLS.fetch_add(1, Ordering::Relaxed);
                None
            },
            move |blocked, failed| tx.send((blocked, failed)).unwrap(),
        );
        let mut policy = gmail_policy(&relayed_message("", RELAY_TENANT, ""));
        policy.has_policy_evidence = true;
        let html = r#"<img src="https://cdn.harbor-example.test/hero.png">"#.to_owned();
        for (once, blocked) in [(false, true), (true, false)] {
            worker.request(Request {
                prepared: layout(&html).unwrap(),
                account: "a".into(),
                id: "m".into(),
                sender: policy.sender.clone(),
                once,
                html: html.clone(),
                files: Value::Null,
                policy: policy.clone(),
                generation: 0,
                picture_generation: 0,
                selection: 1,
            });
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                (blocked, !blocked)
            );
            assert_eq!(CALLS.load(Ordering::Relaxed), u64::from(!blocked));
        }
    }
}

/// Review findings on the authorship verdict, each pinned by a test.
#[cfg(test)]
mod authorship_review {
    use super::*;
    use serde_json::json;

    const OWN_TENANT: &str = "aaaaaaaa-1111-2222-3333-444444444444";
    const OTHER_TENANT: &str = "bbbbbbbb-1111-2222-3333-444444444444";

    fn auth(value: &str) -> AuthHeader {
        AuthHeader { kind: AuthHeaderKind::Auth, value: value.into(), above_boundary: true }
    }
    fn input(provider: ReceivingProvider, sender: &str, ar: &[AuthHeader], hints: PathHints) -> PolicyInput {
        PolicyInput {
            account: "acct".into(),
            sender: sender.into(),
            folder_role: "inbox".into(),
            provider,
            own_domain: "gmail.com".into(),
            auth_headers: ar.to_vec(),
            path_hints: hints,
            has_policy_evidence: true,
            ..Default::default()
        }
    }
    fn gmail(sender: &str, ar: &str) -> PolicyInput {
        input(ReceivingProvider::Gmail, sender, &[auth(ar)], PathHints::default())
    }
    fn foreign(org: &str, relayed: bool) -> Authorship {
        Authorship::ForeignTenant { org: org.into(), relayed }
    }
    const RELAY_STAMPS: [(&str, &str); 3] = [
        ("X-MS-Exchange-CrossTenant-FromEntityHeader", "HybridOnPrem"),
        ("X-Forefront-Antispam-Report", "CIP:198.51.100.7;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:198.51.100.9;SFP:1501;"),
        ("X-OriginatorOrg", "relay-attacker.onmicrosoft.com"),
    ];
    /// A relayed message as Gmail receives it. `before` and `after` are
    /// headers a sender adds on either side of the relaying tenant's stamps.
    fn relayed_with<'a>(before: &[(&'a str, &'a str)], after: &[(&'a str, &'a str)]) -> PolicyInput {
        let mut h: Vec<(&'a str, &'a str)> = vec![
            ("Delivered-To", "me@gmail.com"),
            ("Received", "by 2002:a05:6000:1::1 with SMTP id x; Mon, 14 Dec 2026 10:00:00 -0800"),
            ("Received", "from EUR05-AM6-obe.outbound.protection.outlook.com (mail-am6eur05on2101.outbound.protection.outlook.com. [40.107.22.101]) by mx.google.com with ESMTPS id y"),
            ("Received-SPF", "pass (google.com: domain of billing@harbor-example.test designates 40.107.22.101 as permitted sender)"),
            ("Authentication-Results", "mx.google.com; spf=pass smtp.mailfrom=billing@harbor-example.test; dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=harbor-example.test"),
            ("From", "Harbor <billing@harbor-example.test>"),
        ];
        h.extend_from_slice(before);
        h.extend_from_slice(&RELAY_STAMPS);
        h.extend_from_slice(after);
        let scan = scan_policy_headers(h);
        input(ReceivingProvider::Gmail, "billing@harbor-example.test", &scan.auth_headers, scan.hints)
    }
    fn relayed(extra: &[(&'static str, &'static str)]) -> PolicyInput {
        relayed_with(extra, &[])
    }
    const TENANT_BLOCK: Decision = Decision::Block(BlockReason::ForeignTenant);
    const LINK_BLOCK: Decision = Decision::Block(BlockReason::LinkDomainMismatch);

    // ---------- alignment ----------
    #[test]
    fn align_relaxed_case_dot_idn_and_header_i() {
        for (sender, ar) in [
            ("a@harbor-example.test", "mx.google.com; dkim=pass header.i=@harbor-example.test"),
            ("a@harbor-example.test", "mx.google.com; dkim=pass header.d=HARBOR-EXAMPLE.TEST."),
            ("a@harbor-example.test", "mx.google.com; dkim=pass header.i=@mail.news.harbor-example.test"),
            ("a@harbor-example.test.", "mx.google.com; dkim=pass header.d=harbor-example.test"),
            ("a@bücher.de", "mx.google.com; dkim=pass header.d=xn--bcher-kva.de"),
            ("a@xn--bcher-kva.de", "mx.google.com; dkim=pass header.d=bücher.de"),
            // One valid aligned signature is enough beside failing and unrelated ones.
            ("a@harbor-example.test", "mx.google.com; dkim=fail header.d=harbor-example.test; dkim=pass header.d=harbor-example.test; dkim=pass header.d=esp-example.net"),
        ] {
            let a = authorship(&gmail(sender, ar));
            assert!(a.is_verified(), "{sender} / {ar}: {a:?}");
        }
    }

    #[test]
    fn align_unrelated_or_failing_signatures_never_sign() {
        for ar in [
            "mx.google.com; dkim=pass header.d=esp-example.net; spf=pass smtp.mailfrom=esp-example.net",
            "mx.google.com; dkim=fail header.d=harbor-example.test; dkim=pass header.d=esp-example.net",
            "mx.google.com; dkim=pass header.s=sel; spf=pass smtp.mailfrom=harbor-example.test",
            "mx.google.com; dkim=pass header.d=harbor-example.test.evil-example.net",
        ] {
            let a = authorship(&gmail("a@harbor-example.test", ar));
            assert!(!a.is_verified(), "{ar}: {a:?}");
        }
        for sender in ["", "garbled", "<>", "a@"] {
            let a = authorship(&gmail(sender, "mx.google.com; dkim=pass header.d=harbor-example.test"));
            assert_eq!(a, Authorship::Unknown, "{sender:?}");
        }
    }

    /// Item 4. A DMARC failure the receiver reported, even one it did not
    /// enforce (`p=none`, `dis=NONE`), means its own alignment check rejected
    /// the signature: a strict-alignment domain whose subdomain key a mailing
    /// service holds. The relaxed match must not sign for it.
    #[test]
    fn dmarc_failure_beside_an_aligned_signature_is_not_signed() {
        let mut p = gmail(
            "ceo@harbor-example.test",
            "mx.google.com; dkim=pass header.i=@esp.harbor-example.test; spf=pass smtp.mailfrom=bounce.esp-example.net; dmarc=fail (p=NONE sp=NONE dis=NONE) header.from=harbor-example.test",
        );
        let a = authorship(&p);
        assert_eq!(a, Authorship::PathOnly { relay: "esp-example.net".into() });
        assert_eq!(a.signed_domain(), None);
        // So the signature earns no link allowance either.
        p.html = r#"<a href="https://login.evil-example.net/x">https://harbor-example.test/account</a>"#.into();
        assert_eq!(decide_pictures(&p, |_, _| false), LINK_BLOCK);
        // Whatever order the clauses come in, and with nothing else passing.
        for ar in [
            "mx.google.com; dmarc=fail (p=NONE dis=NONE) header.from=harbor-example.test; dkim=pass header.d=harbor-example.test",
            "mx.google.com; dkim=pass header.d=harbor-example.test; dmarc=fail (p=QUARANTINE dis=NONE) header.from=harbor-example.test",
        ] {
            let a = authorship(&gmail("ceo@harbor-example.test", ar));
            assert!(!a.is_verified() && a != Authorship::Unknown, "{ar}: {a:?}");
        }
    }

    /// Item 5. `onmicrosoft.com` is not a public suffix, so the registrable
    /// domain alone would make every tenant one sender.
    #[test]
    fn onmicrosoft_tenants_do_not_alias_each_other() {
        assert_eq!(registrable_domain("victim.onmicrosoft.com"), "onmicrosoft.com");
        for (host, identity) in [
            ("victim.onmicrosoft.com", "victim.onmicrosoft.com"),
            ("victim.mail.onmicrosoft.com", "victim.mail.onmicrosoft.com"),
            ("victim.microsoftonline.com", "victim.microsoftonline.com"),
            ("mail.harbor-example.test", "harbor-example.test"),
        ] {
            assert_eq!(org_identity(host), identity);
        }
        // Tenant A's default signature does not sign for tenant B.
        let p = gmail(
            "it@victim.onmicrosoft.com",
            "mx.google.com; dkim=pass header.d=attacker.onmicrosoft.com; spf=pass smtp.mailfrom=attacker.onmicrosoft.com",
        );
        assert_eq!(authorship(&p), Authorship::PathOnly { relay: "attacker.onmicrosoft.com".into() });
        // A tenant's own signature still signs for it.
        let p = gmail("it@victim.onmicrosoft.com", "mx.google.com; dkim=pass header.d=victim.onmicrosoft.com");
        assert_eq!(authorship(&p), Authorship::Signed("victim.onmicrosoft.com".into()));
        // And another tenant counts as an unrelated organization.
        let hints = scan_policy_headers([
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "HybridOnPrem"),
            ("X-Forefront-Antispam-Report", "CIP:198.51.100.7;SFP:1501;"),
            ("X-OriginatorOrg", "attacker.onmicrosoft.com"),
        ])
        .hints;
        let p = input(
            ReceivingProvider::Gmail,
            "it@victim.onmicrosoft.com",
            &[auth("mx.google.com; spf=pass smtp.mailfrom=victim.onmicrosoft.com; dmarc=pass header.from=victim.onmicrosoft.com")],
            hints,
        );
        assert_eq!(authorship(&p), foreign("attacker.onmicrosoft.com", true));
        assert_eq!(decide_pictures(&p, |_, _| false), TENANT_BLOCK);
    }

    /// Item 9. With several From headers the receiver may judge one and the
    /// reader see another: its verdict is then about a different sender.
    #[test]
    fn dmarc_header_from_mismatch_is_a_failure() {
        for result in ["pass", "none", "bestguesspass"] {
            let p = gmail(
                "ceo@harbor-example.test",
                &format!("mx.google.com; dkim=pass header.i=@evil-example.net; spf=pass smtp.mailfrom=evil-example.net; dmarc={result} (p=NONE sp=NONE dis=NONE) header.from=evil-example.net"),
            );
            assert_eq!(authorship(&p), Authorship::Failed, "{result}");
            assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::AuthFailure));
        }
        // Not even the shown domain's own signature outweighs it.
        let p = gmail(
            "ceo@harbor-example.test",
            "mx.google.com; dkim=pass header.d=harbor-example.test; dmarc=pass header.from=evil-example.net",
        );
        assert_eq!(authorship(&p), Authorship::Failed);
        // A subdomain of the shown domain is the same sender.
        let p = gmail(
            "ceo@harbor-example.test",
            "mx.google.com; dkim=pass header.d=harbor-example.test; dmarc=pass header.from=mail.harbor-example.test",
        );
        assert!(authorship(&p).is_verified());
    }

    // ---------- forgery ----------
    #[test]
    fn forged_below_boundary_and_arc_results_are_ignored() {
        let below = AuthHeader { above_boundary: false, ..auth("dkim=pass header.d=harbor-example.test") };
        for provider in [ReceivingProvider::Microsoft, ReceivingProvider::Proton, ReceivingProvider::Generic] {
            let p = input(provider, "a@harbor-example.test", &[below.clone()], PathHints::default());
            assert_eq!(authorship(&p), Authorship::Unknown, "{provider:?}");
        }
        let arc = AuthHeader { kind: AuthHeaderKind::Arc, ..auth("i=1; mx.google.com; dkim=pass header.i=@harbor-example.test") };
        let p = input(ReceivingProvider::Gmail, "a@harbor-example.test", &[arc], PathHints::default());
        assert_eq!(authorship(&p), Authorship::Unknown);
        // A sender-written Google result after Gmail's own one in the trace block loses.
        let scan = scan_policy_headers([
            ("Received", "from mail.evil-example.net (mail.evil-example.net. [203.0.113.5]) by mx.google.com with ESMTPS id y"),
            ("Authentication-Results", "mx.google.com; spf=pass smtp.mailfrom=evil-example.net"),
            ("Authentication-Results", "mx.google.com; dkim=pass header.i=@harbor-example.test"),
        ]);
        let p = input(ReceivingProvider::Gmail, "a@harbor-example.test", &scan.auth_headers, scan.hints);
        assert!(!authorship(&p).is_verified());
    }

    #[test]
    fn forged_originator_org_on_signed_mail_does_not_flag() {
        let hints = PathHints {
            orgs: vec!["relay-attacker.onmicrosoft.com".into()],
            hybrid: true,
            sfp_1501: true,
            ..Default::default()
        };
        let p = input(
            ReceivingProvider::Gmail,
            "a@harbor-example.test",
            &[auth("mx.google.com; dkim=pass header.i=@harbor-example.test; spf=pass smtp.mailfrom=harbor-example.test; dmarc=pass header.from=harbor-example.test")],
            hints,
        );
        assert_eq!(authorship(&p), Authorship::Signed("harbor-example.test".into()));
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
    }

    #[test]
    fn relayed_baseline_is_flagged() {
        let p = relayed(&[]);
        assert_eq!(authorship(&p), foreign("relay-attacker.onmicrosoft.com", true));
        assert_eq!(decide_pictures(&p, |_, _| false), TENANT_BLOCK);
    }

    /// Item 1. Headers a sender adds can never push the relaying tenant's own
    /// stamp out of what is kept, wherever they sit and however many.
    #[test]
    fn forged_orgs_cannot_evict_the_real_tenant_stamp() {
        let p = relayed(&[
            ("X-OriginatorOrg", "harbor-example.test"),
            ("X-OriginatorOrg", "mail.harbor-example.test"),
            ("X-OriginatorOrg", "corp.harbor-example.test"),
            ("X-OriginatorOrg", "gmail.com"),
        ]);
        assert!(p.path_hints.orgs.iter().any(|o| o == "relay-attacker.onmicrosoft.com"), "{:?}", p.path_hints.orgs);
        assert_eq!(authorship(&p), foreign("relay-attacker.onmicrosoft.com", true));
        assert_eq!(decide_pictures(&p, |_, _| false), TENANT_BLOCK);

        // Forty names related to the sender, and forty unrelated ones.
        let related: Vec<String> = (0..40).map(|i| format!("s{i}.harbor-example.test")).collect();
        let unrelated: Vec<String> = (0..40).map(|i| format!("org{i}.example.test")).collect();
        let none: &[(&str, &str)] = &[];
        for names in [&related, &unrelated] {
            let forged: Vec<(&str, &str)> = names.iter().map(|n| ("X-OriginatorOrg", n.as_str())).collect();
            // Above the stamp, below it, and on both sides at once.
            for (before, after) in [(&forged[..], none), (none, &forged[..]), (&forged[..20], &forged[20..])] {
                let p = relayed_with(before, after);
                let a = authorship(&p);
                assert!(matches!(a, Authorship::ForeignTenant { relayed: true, .. }), "{a:?}");
                assert_eq!(decide_pictures(&p, |_, _| false), TENANT_BLOCK);
            }
        }
        // A stamp at either end of the organization headers is kept by name.
        let forged: Vec<(&str, &str)> = related.iter().map(|n| ("X-OriginatorOrg", n.as_str())).collect();
        for (before, after) in [(&forged[..], none), (none, &forged[..])] {
            assert_eq!(authorship(&relayed_with(before, after)), foreign("relay-attacker.onmicrosoft.com", true));
        }
        // Buried in the middle it is dropped, and the drop itself is counted.
        let p = relayed_with(&forged[..20], &forged[20..]);
        assert!(p.path_hints.more_orgs);
        assert_eq!(authorship(&p), foreign("", true));
        let verdict = judge_pictures(&p, |_, _| false);
        assert!(matches!(verdict.detail, Some(WarningDetail::Tenant { ref org, .. }) if org.is_empty()));

        // Case variants are one organization, not three.
        let p = relayed(&[
            ("X-OriginatorOrg", "RELAY-ATTACKER.onmicrosoft.com"),
            ("x-originatororg", "Relay-Attacker.OnMicrosoft.Com."),
        ]);
        assert_eq!(p.path_hints.orgs, ["relay-attacker.onmicrosoft.com"]);
        assert!(!p.path_hints.more_orgs);
    }

    /// Item 1. No added entity header lowers suspicion: `Internet` excuses
    /// nothing, and a relay marker seen once stays seen.
    #[test]
    fn forged_internet_entities_cannot_suppress_the_check() {
        let internet = [
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Internet"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "INTERNET"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "internet"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "iNTERNET"),
        ];
        let none: &[(&str, &str)] = &[];
        for (before, after) in [(&internet[..], none), (none, &internet[..])] {
            let p = relayed_with(before, after);
            assert!(p.path_hints.hybrid);
            assert_eq!(authorship(&p), foreign("relay-attacker.onmicrosoft.com", true));
            assert_eq!(decide_pictures(&p, |_, _| false), TENANT_BLOCK);
        }
        // Every marker is matched without regard to case.
        let hints = scan_policy_headers([
            ("x-ms-exchange-crosstenant-fromentityheader", "hybridonprem"),
            ("X-MS-EXCHANGE-CROSSTENANT-AUTHAS", "INTERNAL"),
            ("x-forefront-antispam-report", "cip:198.51.100.7;sfp:1501;h:[198.51.100.9]"),
            ("X-MS-Exchange-CrossTenant-Id", "AAAAAAAA-1111-2222-3333-444444444444"),
        ])
        .hints;
        assert!(hints.hybrid && hints.internal && hints.sfp_1501 && hints.helo_mismatch);
        assert_eq!(hints.tenants, [OWN_TENANT]);
    }

    // ---------- Microsoft 365 recipients ----------
    fn own_tenant() -> OwnTenant {
        OwnTenant::from_config(&json!({
            "provider": "outlook",
            "homeId": format!("00000000-0000-0000-0000-000000000001.{OWN_TENANT}"),
            "email": "me@my-org-example.test",
            "tenant": {"id": OWN_TENANT.to_uppercase(),
                "domains": ["my-org-example.test", "MyOrg.onmicrosoft.com", "brand-two-example.test"]},
        }))
        .unwrap()
    }
    /// A path-only message in a Microsoft 365 mailbox whose organization is known.
    fn microsoft(sender: &str, hints: PathHints) -> PolicyInput {
        let domain = sender.rsplit('@').next().unwrap();
        let mut p = input(
            ReceivingProvider::Microsoft,
            sender,
            &[auth(&format!("spf=pass (sender IP is 198.51.100.7) smtp.mailfrom={domain}; dkim=none (message not signed) header.d=none;dmarc=pass action=none header.from={domain};compauth=pass reason=100"))],
            hints,
        );
        p.own_domain = "my-org-example.test".into();
        p.own_tenant = Some(own_tenant());
        p
    }

    #[test]
    fn own_tenant_is_read_from_the_account() {
        let tenant = own_tenant();
        assert_eq!(tenant.ids, [OWN_TENANT]);
        assert_eq!(tenant.domains, ["brand-two-example.test", "my-org-example.test", "myorg.onmicrosoft.com"]);
        assert!(tenant.owns("my-org-example.test") && tenant.owns("myorg.onmicrosoft.com"));
        assert!(!tenant.owns("other.onmicrosoft.com") && !tenant.owns("outlook.com"));
        // A personal account's organization is Outlook.com, known without asking.
        let personal = OwnTenant::from_config(&json!({
            "provider": "outlook",
            "homeId": format!("00000000-0000-0000-0000-000000000001.{CONSUMER_SIGN_IN_TENANT}"),
            "email": "me@outlook.com",
        }))
        .unwrap();
        assert!(personal.consumer && personal.ids.contains(&CONSUMER_MAIL_TENANT.to_owned()));
        for domain in ["outlook.com", "hotmail.co.uk", "live.com", "msn.com"] {
            assert!(personal.owns(domain), "{domain}");
        }
        assert!(!personal.owns("harbor-example.test"));
        // Not learned yet, not a Microsoft account, or too large to hold.
        let home = format!("u.{OWN_TENANT}");
        let too_many: Vec<String> = (0..=MAX_TENANT_DOMAINS).map(|i| format!("d{i}.example.test")).collect();
        for config in [
            json!({"provider": "outlook", "homeId": home, "email": "me@my-org-example.test"}),
            json!({"provider": "outlook", "homeId": home, "tenant": {"id": OWN_TENANT, "domains": []}}),
            json!({"provider": "outlook", "homeId": home, "tenant": {"id": OWN_TENANT, "domains": too_many}}),
            json!({"provider": "outlook", "homeId": "u.t", "tenant": {"id": OWN_TENANT, "domains": ["a.example.test"]}}),
            json!({"provider": "imap", "homeId": home, "tenant": {"id": OWN_TENANT, "domains": ["a.example.test"]}}),
        ] {
            assert_eq!(OwnTenant::from_config(&config), None, "{config}");
        }
    }

    /// Item 2. A Microsoft 365 mailbox is checked too, once its own
    /// organization is known and its stamps can be told from a sender's.
    #[test]
    fn microsoft_recipient_gets_the_tenant_check() {
        let attacker = || PathHints {
            orgs: vec!["relay-attacker.onmicrosoft.com".into()],
            tenants: vec![OWN_TENANT.into()],
            ..Default::default()
        };
        // Named by an unrelated organization and relayed: warned about.
        let p = microsoft("ceo@harbor-example.test", PathHints { hybrid: true, sfp_1501: true, ..attacker() });
        assert_eq!(authorship(&p), foreign("relay-attacker.onmicrosoft.com", true));
        assert_eq!(decide_pictures(&p, |_, _| false), TENANT_BLOCK);
        // Named without a relay marker: a note, and the pictures load.
        let p = microsoft("ceo@harbor-example.test", attacker());
        assert_eq!(authorship(&p), foreign("relay-attacker.onmicrosoft.com", false));
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
        // Until the organization is known, nothing changes from before.
        let mut unknown = microsoft("ceo@harbor-example.test", PathHints { hybrid: true, sfp_1501: true, ..attacker() });
        unknown.own_tenant = None;
        assert!(matches!(authorship(&unknown), Authorship::PathOnly { .. }));
        assert_eq!(decide_pictures(&unknown, |_, _| false), Decision::Allow);

        // The mailbox's own stamps alone say nothing.
        let own = PathHints { tenants: vec![OWN_TENANT.into()], ..Default::default() };
        assert!(matches!(authorship(&microsoft("ceo@harbor-example.test", own.clone())), Authorship::PathOnly { .. }));
        // Nor does one of its own verified domains as the organization.
        for org in ["myorg.onmicrosoft.com", "mail.brand-two-example.test"] {
            let hints = PathHints { orgs: vec![org.into()], ..own.clone() };
            assert!(matches!(authorship(&microsoft("ceo@harbor-example.test", hints)), Authorship::PathOnly { .. }), "{org}");
        }
        // Another tenant's id is an unrelated organization without a name.
        for hints in [
            PathHints { tenants: vec![OWN_TENANT.into(), OTHER_TENANT.into()], ..Default::default() },
            PathHints { more_tenants: true, ..own.clone() },
        ] {
            let p = microsoft("ceo@harbor-example.test", hints);
            assert_eq!(authorship(&p), foreign("", false));
            assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
        }

        // Taken as the organization's own internal mail, although the From
        // domain is not one of its domains. These are the mailbox's own
        // stamps, and a hybrid organization puts them on all outside mail:
        // a note, never a warning.
        for hints in [
            PathHints { internal: true, ..own.clone() },
            PathHints { hybrid: true, ..own.clone() },
            PathHints { hybrid: true, internal: true, ..own.clone() },
        ] {
            let p = microsoft("ceo@harbor-example.test", hints.clone());
            assert_eq!(authorship(&p), foreign("", false), "{hints:?}");
            let verdict = judge_pictures(&p, |_, _| false);
            assert_eq!(verdict.decision, Decision::Allow);
            assert!(verdict.detail.is_none());
            // The organization's own mail is internal by right.
            for sender in ["boss@my-org-example.test", "boss@brand-two-example.test", "boss@myorg.onmicrosoft.com"] {
                let p = microsoft(sender, hints.clone());
                assert!(matches!(authorship(&p), Authorship::PathOnly { .. }), "{sender}");
                assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow, "{sender}");
            }
        }
        // On other mailboxes `AuthAs: Internal` is the sender's own business.
        let mut p = relayed(&[]);
        p.path_hints = PathHints { internal: true, ..Default::default() };
        assert!(matches!(authorship(&p), Authorship::PathOnly { .. }));
        // A signature still outranks every stamp.
        let mut signed = microsoft("ceo@harbor-example.test", PathHints { internal: true, hybrid: true, ..attacker() });
        signed.auth_headers = vec![auth("spf=pass smtp.mailfrom=harbor-example.test; dkim=pass (signature was verified) header.d=harbor-example.test;dmarc=pass action=none header.from=harbor-example.test;compauth=pass reason=100")];
        assert_eq!(authorship(&signed), Authorship::Signed("harbor-example.test".into()));
    }

    /// Item 3. One organization sending for another's domain is ordinary: a
    /// parent company's tenant sending for a brand it owns. Without a relay
    /// marker it is named in a neutral note and nothing is blocked.
    #[test]
    fn parent_tenant_sending_for_a_brand_gets_a_note_not_a_warning() {
        let scan = scan_policy_headers([
            ("Received", "from EUR05-AM6-obe.outbound.protection.outlook.com (mail-am6eur05on2101.outbound.protection.outlook.com. [40.107.22.101]) by mx.google.com with ESMTPS id y"),
            ("Authentication-Results", "mx.google.com; dkim=pass header.i=@parentco.onmicrosoft.com; spf=pass smtp.mailfrom=news@brand-example.test; dmarc=pass (p=QUARANTINE sp=QUARANTINE dis=NONE) header.from=brand-example.test"),
            ("From", "Brand <news@brand-example.test>"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Hosted"),
            ("X-Forefront-Antispam-Report", "CIP:255.255.255.255;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:AM6PR05MB1234.eurprd05.prod.outlook.com;"),
            ("X-OriginatorOrg", "parentco-example.com"),
        ]);
        let mut p = input(ReceivingProvider::Gmail, "news@brand-example.test", &scan.auth_headers, scan.hints);
        p.html = r#"<p>Sale</p><img src="https://cdn.brand-example.test/hero.png">"#.into();
        let j = judge_pictures(&p, |_, _| false);
        assert_eq!(j.authorship, foreign("parentco-example.com", false));
        assert_eq!(j.decision, Decision::Allow);
        assert!(j.detail.is_none());
        assert_eq!(j.authorship.signed_domain(), None);
        // A tenant name resembling the brand earns nothing: names are first come.
        for org in ["parentco.onmicrosoft.com", "brand-example.onmicrosoft.com"] {
            let mut q = p.clone();
            q.path_hints.orgs = vec![org.into()];
            assert_eq!(authorship(&q), foreign(org, false));
            // One marker alone changes nothing: bounces carry `SFP:1501`.
            q.path_hints.sfp_1501 = true;
            assert_eq!(authorship(&q), foreign(org, false));
            // As a relay the same organization is warned about.
            q.path_hints.hybrid = true;
            assert_eq!(authorship(&q), foreign(org, true));
            assert_eq!(decide_pictures(&q, |_, _| false), TENANT_BLOCK);
        }
    }

    /// Item 6. The note names the domain SPF or DKIM verified, never the host
    /// name the connecting address's owner published for it.
    #[test]
    fn relay_note_names_the_verified_domain_not_the_ptr() {
        let scan = scan_policy_headers([
            ("Received", "from mx.evil-example.net (mail.harbor-example.test. [203.0.113.5]) by mx.google.com with ESMTPS id y"),
            ("Authentication-Results", "mx.google.com; dkim=pass header.i=@evil-example.net; spf=pass smtp.mailfrom=evil-example.net; dmarc=fail (p=NONE sp=NONE dis=NONE) header.from=harbor-example.test"),
        ]);
        let p = input(ReceivingProvider::Gmail, "billing@harbor-example.test", &scan.auth_headers, scan.hints);
        assert_eq!(authorship(&p), Authorship::PathOnly { relay: "evil-example.net".into() });
        // Nothing but the From domain verified: no other domain to name.
        let scan = scan_policy_headers([
            ("Received", "from mx.evil-example.net (mail.bank-example.test. [203.0.113.5]) by mx.google.com with ESMTPS id y"),
            ("Authentication-Results", "mx.google.com; spf=pass smtp.mailfrom=harbor-example.test; dmarc=pass header.from=harbor-example.test"),
        ]);
        let p = input(ReceivingProvider::Gmail, "billing@harbor-example.test", &scan.auth_headers, scan.hints);
        assert_eq!(authorship(&p), Authorship::PathOnly { relay: String::new() });
    }

    // ---------- missing evidence ----------
    const SIGNED_HARBOR: &str = "spf=pass smtp.mailfrom=harbor-example.test; dkim=pass (signature was verified) header.d=harbor-example.test;dmarc=pass action=none header.from=harbor-example.test;compauth=pass reason=100";
    const PATH_HARBOR: &str = "spf=pass smtp.mailfrom=harbor-example.test; dkim=none (message not signed) header.d=none;dmarc=pass action=none header.from=harbor-example.test;compauth=pass reason=100";
    const OWN_TRACKED_LINK: &str = r#"<a href="https://harbor.list-manage-example.com/track?u=1">www.harbor-example.test/offers</a><img src="https://cdn.x.test/a.png">"#;

    fn unseen(provider: ReceivingProvider, sender: &str, html: &str) -> PolicyInput {
        let mut p = input(provider, sender, &[], PathHints::default());
        p.has_policy_evidence = false;
        p.html = html.into();
        p
    }

    /// Item 7. Where the headers arrive after the message, a warning they
    /// may yet clear is held back instead of shown and then withdrawn.
    #[test]
    fn missing_evidence_holds_only_what_late_headers_could_clear() {
        assert_eq!(BlockReason::AwaitingEvidence.ui_code(), "pending");
        for provider in [ReceivingProvider::Microsoft, ReceivingProvider::Proton] {
            let first = unseen(provider, "news@harbor-example.test", OWN_TRACKED_LINK);
            assert_eq!(authorship(&first), Authorship::Unknown);
            let decision = decide_pictures(&first, |_, _| false);
            assert_eq!(decision, LINK_BLOCK);
            assert!(awaits_evidence(&first, decision), "{provider:?}");
            // Asking before every download changes nothing about the hold.
            let mut asking = first.clone();
            asking.ask_before_downloading = true;
            assert!(awaits_evidence(&asking, decide_pictures(&asking, |_, _| false)));
        }
        let held = |p: &PolicyInput| awaits_evidence(p, decide_pictures(p, |_, _| false));
        // No server to wait for: generic IMAP without a matching result, and
        // Gmail, whose headers come with the message.
        for provider in [ReceivingProvider::Generic, ReceivingProvider::Gmail] {
            let p = unseen(provider, "news@harbor-example.test", OWN_TRACKED_LINK);
            assert_eq!(decide_pictures(&p, |_, _| false), LINK_BLOCK);
            assert!(!held(&p), "{provider:?}");
        }
        let microsoft = |sender: &str, html: &str| unseen(ReceivingProvider::Microsoft, sender, html);
        // The headers are already here.
        let mut seen = microsoft("news@harbor-example.test", OWN_TRACKED_LINK);
        seen.has_policy_evidence = true;
        assert!(!held(&seen));
        // The link names someone else's domain: no signature would clear it.
        let other = microsoft("news@harbor-example.test", r#"<a href="https://login.evil-example.net/x">bank-example.test</a>"#);
        assert_eq!(decide_pictures(&other, |_, _| false), LINK_BLOCK);
        assert!(!held(&other));
        // The target is an address: no signature would clear it.
        let literal = microsoft("news@harbor-example.test", r#"<a href="https://203.0.113.9/x">harbor-example.test</a>"#);
        assert!(!held(&literal));
        // A shared mailbox domain's signature clears nothing.
        let shared = microsoft("someone@gmail.com", r#"<a href="https://login.evil-example.net/x">accounts.gmail.com</a>"#);
        assert_eq!(decide_pictures(&shared, |_, _| false), LINK_BLOCK);
        assert!(!held(&shared));
        // The link is not the only reason.
        let mut spam = microsoft("news@harbor-example.test", OWN_TRACKED_LINK);
        spam.spam_flag = Some("YES".into());
        assert!(!held(&spam));
        let mut named = microsoft("news@harbor-example.test", OWN_TRACKED_LINK);
        named.from_name = "support@bank-example.test".into();
        assert!(!held(&named));
        // Nothing to hold when nothing is wrong.
        assert!(!held(&microsoft("news@harbor-example.test", "<p>hello</p>")));
    }

    /// Item 7. Late headers re-judge the message in full, in both directions.
    #[test]
    fn late_headers_decide_a_held_message_both_ways() {
        let first = unseen(ReceivingProvider::Microsoft, "news@harbor-example.test", OWN_TRACKED_LINK);
        let late = |value: Option<&str>| {
            let mut p = first.clone();
            p.has_policy_evidence = true;
            p.auth_headers = value.into_iter().map(auth).collect();
            p
        };
        // Signed by the sender's own domain: released, to be judged again in full.
        let signed = late(Some(SIGNED_HARBOR));
        assert!(authorship(&signed).is_verified());
        assert_eq!(decide_pictures(&signed, |_, _| false), Decision::Allow);
        assert!(matches!(late_verdict(&signed, true), LateVerdict::Release));
        // Anything else warns, with the link it was held for.
        for value in [Some(PATH_HARBOR), None] {
            let p = late(value);
            match late_verdict(&p, true) {
                LateVerdict::Warn(BlockReason::LinkDomainMismatch, verdict) => {
                    assert!(matches!(verdict.detail, Some(WarningDetail::Link(_))), "{value:?}");
                    assert!(!verdict.authorship.is_verified());
                }
                _ => panic!("{value:?} must warn"),
            }
        }
        let failed = late(Some("spf=fail smtp.mailfrom=harbor-example.test; dkim=none;dmarc=fail action=oreject header.from=harbor-example.test;compauth=fail reason=000"));
        assert!(matches!(late_verdict(&failed, true), LateVerdict::Warn(BlockReason::AuthFailure, _)));

        // A message that was not held is never released, only annotated.
        let mut plain = late(Some(SIGNED_HARBOR));
        plain.html = "<p>hello</p>".into();
        assert!(matches!(late_verdict(&plain, false), LateVerdict::Note(Authorship::Signed(_))));
        let mut path = late(Some(PATH_HARBOR));
        path.html = "<p>hello</p>".into();
        assert!(matches!(late_verdict(&path, false), LateVerdict::Note(Authorship::PathOnly { .. })));
        // Reasons that are the reader's own settings are not warnings.
        let mut asking = late(Some(SIGNED_HARBOR));
        asking.ask_before_downloading = true;
        assert!(matches!(late_verdict(&asking, true), LateVerdict::Release));
    }

    // ---------- shared mailbox list ----------
    /// Item 8. A signature from a domain every user of a provider shares says
    /// nothing about a link that names the domain.
    #[test]
    fn shared_mailbox_domains_never_get_the_allowance() {
        for (sender, shown) in [
            ("someone@qq.com", "https://mail.qq.com/login"),
            ("someone@163.com", "https://mail.163.com/login"),
            ("someone@126.com", "https://mail.126.com/login"),
            ("someone@sina.com", "https://mail.sina.com/login"),
            ("someone@sina.cn", "https://mail.sina.cn/login"),
            ("someone@naver.com", "https://mail.naver.com/login"),
            ("someone@daum.net", "https://mail.daum.net/login"),
            ("someone@web.de", "https://web.de/login"),
            ("someone@gmx.de", "https://www.gmx.de/login"),
            ("someone@gmx.net", "https://www.gmx.net/login"),
            ("someone@t-online.de", "https://email.t-online.de/login"),
            ("someone@orange.fr", "https://login.orange.fr/"),
            ("someone@free.fr", "https://webmail.free.fr/"),
            ("someone@laposte.net", "https://www.laposte.net/login"),
            ("someone@mail.ru", "https://account.mail.ru/login"),
            ("someone@yandex.ru", "https://passport.yandex.ru/"),
            ("someone@yandex.com", "https://passport.yandex.com/"),
            ("someone@rambler.ru", "https://id.rambler.ru/login"),
            ("someone@fastmail.com", "https://www.fastmail.com/login"),
            ("someone@fastmail.fm", "https://www.fastmail.fm/login"),
            ("someone@zoho.com", "https://accounts.zoho.com/signin"),
            ("someone@zoho.eu", "https://accounts.zoho.eu/signin"),
            ("group@googlegroups.com", "https://groups.googlegroups.com/x"),
            ("list@groups.io", "https://groups.io/login"),
            ("someone@hey.com", "https://app.hey.com/sign_in"),
            ("someone@gmail.com", "https://accounts.gmail.com/"),
            ("someone@outlook.com", "https://login.outlook.com/"),
            ("someone@yahoo.co.jp", "https://login.yahoo.co.jp/"),
            ("someone@icloud.com", "https://www.icloud.com/"),
            ("someone@proton.me", "https://account.proton.me/"),
        ] {
            let domain = sender.split('@').nth(1).unwrap();
            let mut p = gmail(sender, &format!("mx.google.com; dkim=pass header.i=@{domain}; dmarc=pass header.from={domain}"));
            assert!(authorship(&p).is_verified(), "{sender}");
            p.html = format!(r#"<a href="https://login.evil-example.net/x">{shown}</a>"#);
            assert_eq!(decide_pictures(&p, |_, _| false), LINK_BLOCK, "{sender}");
        }
        // A domain that is one sender's own keeps its allowance.
        let mut p = gmail("news@harbor-example.test", "mx.google.com; dkim=pass header.i=@harbor-example.test");
        p.html = r#"<a href="https://click.tracker-example.net/x">https://harbor-example.test/offers</a>"#.into();
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
    }

    #[test]
    fn vendored_mailbox_list_is_sorted_for_lookup() {
        let list = &*SHARED_MAILBOX_DOMAINS;
        assert!(list.len() > 30_000, "{}", list.len());
        assert!(list.windows(2).all(|pair| pair[0] < pair[1]), "the list must be sorted and unique");
        assert!(list.iter().all(|d| *d == d.to_ascii_lowercase() && d.contains('.')));
        // The licence travels with the list.
        assert!(include_str!("../assets/free-email-domains.LICENSE.txt").contains("MIT License"));
        assert!(include_str!("../assets/free-email-domains.txt").starts_with("# Free and shared mailbox provider domains"));
    }

    #[test]
    fn allowance_never_covers_ip_or_punctuation_targets() {
        for href in ["https://203.0.113.9/x", "https://[2001:db8::1]/x", "https://0x7f.1/x"] {
            let mut p = gmail("a@harbor-example.test", "mx.google.com; dkim=pass header.i=@harbor-example.test");
            p.html = format!(r#"<a href="{href}">harbor-example.test</a>"#);
            assert_eq!(decide_pictures(&p, |_, _| false), LINK_BLOCK, "{href}");
        }
    }

    // ---------- precedence ----------
    #[test]
    fn precedence_junk_blocked_and_spam_vs_tenant() {
        let mut p = relayed(&[]);
        p.folder_role = "junkemail".into();
        p.folder = "Junk".into();
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::Junk));
        let mut p = relayed(&[]);
        p.sender_blocked = true;
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::BlockedSender));
        let mut p = relayed(&[]);
        p.spam_flag = Some("YES".into());
        assert_eq!(decide_pictures(&p, |_, _| false), TENANT_BLOCK);
        p.not_junk_override = true;
        assert_eq!(decide_pictures(&p, |_, _| false), TENANT_BLOCK);
        let mut p = gmail("a@harbor-example.test", "mx.google.com; dkim=pass header.i=@harbor-example.test");
        p.from_name = "support@bank-example.test".into();
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::DisplayNameImpersonation));
        p.from_name.clear();
        p.spam_flag = Some("YES".into());
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::ProviderSpamFlag));
        p.not_junk_override = true;
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
        // One-time consent loads the pictures of a relayed message too.
        let mut once = relayed(&[]);
        once.once = true;
        assert_eq!(decide_pictures(&once, |_, _| false), Decision::Allow);
    }
}

/// Second-round review fixtures: the round-one findings again, and header
/// shapes from published samples (the Guardio relay write-up, the dmarc-ietf
/// list, Microsoft Q&A, security gateways, Exchange Online bounces).
#[cfg(test)]
mod authorship_published {
    use super::*;
    use serde_json::json;

    const OWN_TENANT: &str = "aaaaaaaa-1111-2222-3333-444444444444";
    const SENDER_TENANT: &str = "cccccccc-1111-2222-3333-444444444444";

    fn auth(value: &str) -> AuthHeader {
        AuthHeader { kind: AuthHeaderKind::Auth, value: value.into(), above_boundary: true }
    }
    fn input(provider: ReceivingProvider, sender: &str, ar: &[AuthHeader], hints: PathHints) -> PolicyInput {
        PolicyInput {
            account: "acct".into(),
            sender: sender.into(),
            folder_role: "inbox".into(),
            provider,
            own_domain: "gmail.com".into(),
            auth_headers: ar.to_vec(),
            path_hints: hints,
            has_policy_evidence: true,
            ..Default::default()
        }
    }
    fn gmail(sender: &str, ar: &str) -> PolicyInput {
        input(ReceivingProvider::Gmail, sender, &[auth(ar)], PathHints::default())
    }
    fn softseal_headers(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        let mut h = vec![
            ("Delivered-To", "me@gmail.com"),
            ("Received", "by 2002:a05:6000:1::1 with SMTP id x; Mon, 14 Dec 2026 10:00:00 -0800"),
            ("Received", "from EUR05-AM6-obe.outbound.protection.outlook.com (mail-am6eur05on2101.outbound.protection.outlook.com. [40.107.22.101]) by mx.google.com with ESMTPS id y"),
            ("Received-SPF", "pass (google.com: domain of billing@harbor-example.test designates 40.107.22.101 as permitted sender)"),
            ("Authentication-Results", "mx.google.com; spf=pass smtp.mailfrom=billing@harbor-example.test; dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=harbor-example.test"),
            ("From", "Harbor <billing@harbor-example.test>"),
        ];
        h.extend_from_slice(extra);
        h.extend_from_slice(&[
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "HybridOnPrem"),
            ("X-Forefront-Antispam-Report", "CIP:198.51.100.7;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:198.51.100.9;SFP:1501;"),
            ("X-OriginatorOrg", "relay-attacker.onmicrosoft.com"),
        ]);
        h
    }
    fn softseal(extra: &[(&'static str, &'static str)]) -> PolicyInput {
        let scan = scan_policy_headers(softseal_headers(extra));
        input(ReceivingProvider::Gmail, "billing@harbor-example.test", &scan.auth_headers, scan.hints)
    }
    fn own_tenant() -> OwnTenant {
        OwnTenant::from_config(&json!({
            "provider": "outlook",
            "homeId": format!("00000000-0000-0000-0000-000000000001.{OWN_TENANT}"),
            "email": "me@my-org-example.test",
            "tenant": {"id": OWN_TENANT, "domains": ["my-org-example.test", "myorg.onmicrosoft.com"]},
        }))
        .unwrap()
    }

    // ======================= E. round-1 findings, inverted =======================

    #[test]
    fn e1_receiver_dmarc_fail_is_never_signed() {
        let mut p = gmail(
            "ceo@harbor-example.test",
            "mx.google.com; dkim=pass header.i=@esp.harbor-example.test; spf=pass smtp.mailfrom=bounce.esp-example.net; dmarc=fail (p=NONE sp=NONE dis=NONE) header.from=harbor-example.test",
        );
        let a = authorship(&p);
        assert!(!a.is_verified(), "{a:?}");
        p.html = r#"<a href="https://login.evil-example.net/x">https://harbor-example.test/account</a>"#.into();
        assert_ne!(decide_pictures(&p, |_, _| false), Decision::Allow, "{a:?}");
    }

    #[test]
    fn e2_onmicrosoft_tenants_do_not_alias() {
        let p = gmail(
            "it@victim.onmicrosoft.com",
            "mx.google.com; dkim=pass header.d=attacker.onmicrosoft.com; spf=pass smtp.mailfrom=attacker.onmicrosoft.com",
        );
        assert!(!authorship(&p).is_verified(), "{:?}", authorship(&p));
    }

    #[test]
    fn e3_dmarc_header_from_mismatch_is_failed() {
        let p = gmail(
            "ceo@harbor-example.test",
            "mx.google.com; dkim=pass header.i=@evil-example.net; spf=pass smtp.mailfrom=evil-example.net; dmarc=pass (p=NONE sp=NONE dis=NONE) header.from=evil-example.net",
        );
        assert_eq!(authorship(&p), Authorship::Failed);
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::AuthFailure));
    }

    #[test]
    fn e4_forged_orgs_cannot_evict_the_tenant_stamp() {
        let mut forged = vec![];
        for org in ["harbor-example.test", "mail.harbor-example.test", "corp.harbor-example.test", "gmail.com",
                    "a.harbor-example.test", "b.harbor-example.test", "c.harbor-example.test", "d.harbor-example.test",
                    "e.harbor-example.test", "f.harbor-example.test"] {
            forged.push(("X-OriginatorOrg", org));
        }
        let p = softseal(&forged);
        assert!(matches!(authorship(&p), Authorship::ForeignTenant { relayed: true, .. }), "{:?}", authorship(&p));
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::ForeignTenant));
    }

    #[test]
    fn e5_forged_internet_entities_cannot_suppress() {
        let p = softseal(&[
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Internet"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "INTERNET"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "internet"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "iNTERNET"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Hosted"),
        ]);
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::ForeignTenant));
    }

    #[test]
    fn e6_microsoft_recipient_gets_the_check_once_tenant_known() {
        let hints = PathHints {
            orgs: vec!["relay-attacker.onmicrosoft.com".into()],
            hybrid: true,
            sfp_1501: true,
            ..Default::default()
        };
        let mut p = input(
            ReceivingProvider::Microsoft,
            "ceo@harbor-example.test",
            &[auth("spf=pass (sender IP is 198.51.100.7) smtp.mailfrom=harbor-example.test; dkim=none (message not signed) header.d=none;dmarc=pass action=none header.from=harbor-example.test;compauth=pass reason=100")],
            hints,
        );
        p.own_domain = "my-org-example.test".into();
        p.own_tenant = Some(own_tenant());
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::ForeignTenant));
    }

    #[test]
    fn e7_parent_tenant_without_markers_is_a_note() {
        let scan = scan_policy_headers([
            ("Received", "from EUR05-AM6-obe.outbound.protection.outlook.com (mail-am6eur05on2101.outbound.protection.outlook.com. [40.107.22.101]) by mx.google.com with ESMTPS id y"),
            ("Authentication-Results", "mx.google.com; dkim=pass header.i=@parentco.onmicrosoft.com; spf=pass smtp.mailfrom=news@brand-example.test; dmarc=pass (p=QUARANTINE sp=QUARANTINE dis=NONE) header.from=brand-example.test"),
            ("From", "Brand <news@brand-example.test>"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Hosted"),
            ("X-Forefront-Antispam-Report", "CIP:255.255.255.255;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:AM6PR05MB1234.eurprd05.prod.outlook.com;"),
            ("X-OriginatorOrg", "parentco-example.com"),
        ]);
        let p = input(ReceivingProvider::Gmail, "news@brand-example.test", &scan.auth_headers, scan.hints);
        let j = judge_pictures(&p, |_, _| false);
        assert_eq!(j.authorship, Authorship::ForeignTenant { org: "parentco-example.com".into(), relayed: false });
        assert_eq!(j.decision, Decision::Allow);
    }

    #[test]
    fn e8_relay_note_names_the_verified_domain() {
        let scan = scan_policy_headers([
            ("Received", "from mx.evil-example.net (mail.harbor-example.test. [203.0.113.5]) by mx.google.com with ESMTPS id y"),
            ("Authentication-Results", "mx.google.com; dkim=pass header.i=@evil-example.net; spf=pass smtp.mailfrom=evil-example.net; dmarc=fail (p=NONE sp=NONE dis=NONE) header.from=harbor-example.test"),
        ]);
        let p = input(ReceivingProvider::Gmail, "billing@harbor-example.test", &scan.auth_headers, scan.hints);
        let a = authorship(&p);
        assert!(
            a == Authorship::PathOnly { relay: "evil-example.net".into() } || a == Authorship::Failed,
            "{a:?}"
        );
    }

    #[test]
    fn e9_missing_evidence_is_held_then_released_both_ways() {
        let html = r#"<a href="https://harbor.list-manage-example.com/track?u=1">www.harbor-example.test/offers</a><img src="https://cdn.x.test/a.png">"#;
        let mut first = input(ReceivingProvider::Microsoft, "news@harbor-example.test", &[], PathHints::default());
        first.has_policy_evidence = false;
        first.html = html.into();
        let d = decide_pictures(&first, |_, _| false);
        assert_eq!(d, Decision::Block(BlockReason::LinkDomainMismatch));
        assert!(awaits_evidence(&first, d));
        let mut late = first.clone();
        late.has_policy_evidence = true;
        late.auth_headers = vec![auth("spf=pass smtp.mailfrom=harbor-example.test; dkim=pass (signature was verified) header.d=harbor-example.test;dmarc=pass action=none header.from=harbor-example.test;compauth=pass reason=100")];
        assert!(matches!(late_verdict(&late, true), LateVerdict::Release));
        // Late headers that confirm nothing keep the warning.
        let mut unsigned = first.clone();
        unsigned.has_policy_evidence = true;
        unsigned.auth_headers = vec![auth("spf=pass smtp.mailfrom=esp-example.net; dkim=pass header.d=esp-example.net;dmarc=none action=none header.from=harbor-example.test;compauth=pass reason=100")];
        assert!(matches!(late_verdict(&unsigned, true), LateVerdict::Warn(BlockReason::LinkDomainMismatch, _)));
        // A display-name impersonation is not held: it does not depend on headers.
        let mut imp = first.clone();
        imp.from_name = "support@bank-example.test".into();
        let d = decide_pictures(&imp, |_, _| false);
        assert!(!awaits_evidence(&imp, d), "{d:?}");
    }

    #[test]
    fn e10_shared_mailbox_domains_lose_the_allowance() {
        for (sender, shown) in [
            ("someone@qq.com", "https://mail.qq.com/login"),
            ("someone@fastmail.com", "https://www.fastmail.com/login"),
            ("someone@web.de", "https://web.de/login"),
            ("group@googlegroups.com", "https://groups.googlegroups.com/x"),
            ("someone@gmail.com", "https://accounts.gmail.com/"),
        ] {
            let domain = sender.split('@').nth(1).unwrap();
            let mut p = gmail(sender, &format!("mx.google.com; dkim=pass header.i=@{domain}; dmarc=pass header.from={domain}"));
            p.html = format!(r#"<a href="https://login.evil-example.net/x">{shown}</a>"#);
            assert_eq!(decide_pictures(&p, |_, _| false), Decision::Block(BlockReason::LinkDomainMismatch), "{sender}");
        }
    }

    #[test]
    fn e11_round1_false_positive_signed_forged_org_still_allows() {
        let mut hints = PathHints::default();
        hints.orgs.push("relay-attacker.onmicrosoft.com".into());
        hints.hybrid = true;
        hints.internal = true;
        hints.sfp_1501 = true;
        hints.helo_mismatch = true;
        for provider in [ReceivingProvider::Gmail, ReceivingProvider::Microsoft] {
            let mut p = input(
                provider,
                "a@harbor-example.test",
                &[auth("mx.google.com; dkim=pass header.i=@harbor-example.test; spf=pass smtp.mailfrom=harbor-example.test; dmarc=pass header.from=harbor-example.test")],
                hints.clone(),
            );
            if provider == ReceivingProvider::Microsoft {
                p.auth_headers = vec![auth("spf=pass smtp.mailfrom=harbor-example.test; dkim=pass (signature was verified) header.d=harbor-example.test;dmarc=pass action=none header.from=harbor-example.test;compauth=pass reason=100")];
                p.own_tenant = Some(own_tenant());
            }
            assert_eq!(authorship(&p), Authorship::Signed("harbor-example.test".into()), "{provider:?}");
            assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow, "{provider:?}");
        }
    }

    // ======================= realistic fixtures (A, B) =======================




    /// B. M365 recipient, ordinary M365 sender in another tenant without custom
    /// DKIM. Worst case: the sender tenant's outbound stamps survive below the
    /// recipient's own inbound stamps.
    fn m365_cross_tenant(sender_stamps: bool, recipient_auth_as: &'static str) -> PolicyInput {
        let mut headers = vec![
            ("Received", "from SN6PR01MB1111.namprd01.prod.outlook.com (2603:10b6:805::1) by SN6PR01MB2222.namprd01.prod.outlook.com with HTTPS"),
            ("Received", "from BN9P221CA0001.NAMP221.PROD.OUTLOOK.COM (2603:10b6:408::1) by SN6PR01MB1111.namprd01.prod.outlook.com (2603:10b6:805::1) with Microsoft SMTP Server"),
            ("Authentication-Results", "spf=pass (sender IP is 40.107.243.101) smtp.mailfrom=contoso-example.com; dkim=pass (signature was verified) header.d=contoso.onmicrosoft.com;dmarc=pass action=none header.from=contoso-example.com;compauth=pass reason=100"),
            ("Received-SPF", "Pass (protection.outlook.com: domain of contoso-example.com designates 40.107.243.101 as permitted sender) receiver=protection.outlook.com; client-ip=40.107.243.101; helo=NAM12-DM6-obe.outbound.protection.outlook.com; pr=C"),
            ("Received", "from NAM12-DM6-obe.outbound.protection.outlook.com (40.107.243.101) by BN1PEPF00000001.mail.protection.outlook.com (10.167.243.1) with Microsoft SMTP Server"),
            ("DKIM-Signature", "v=1; a=rsa-sha256; c=relaxed/relaxed; d=contoso.onmicrosoft.com; s=selector1-contoso-onmicrosoft-com; b=x"),
            ("From", "Jane <jane@contoso-example.com>"),
            ("To", "me@my-org-example.test"),
        ];
        if sender_stamps {
            headers.extend_from_slice(&[
                ("X-OriginatorOrg", "contoso-example.com"),
                ("X-MS-Exchange-CrossTenant-AuthAs", "Internal"),
                ("X-MS-Exchange-CrossTenant-fromentityheader", "Hosted"),
                ("X-MS-Exchange-CrossTenant-id", SENDER_TENANT),
                ("x-forefront-antispam-report", "CIP:255.255.255.255;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:SA1PR12MB1234.namprd12.prod.outlook.com;PTR:;CAT:NONE;DIR:OUT;SFP:1101;"),
            ]);
        }
        headers.extend_from_slice(&[
            ("X-MS-Exchange-Organization-AuthAs", "Anonymous"),
            ("X-Forefront-Antispam-Report", "CIP:40.107.243.101;CTRY:US;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:NAM12-DM6-obe.outbound.protection.outlook.com;PTR:mail-dm6nam12on2101.outbound.protection.outlook.com;CAT:NONE;SFS:(13230040);DIR:INB;"),
            ("X-OriginatorOrg", "my-org-example.test"),
            ("X-MS-Exchange-CrossTenant-AuthAs", recipient_auth_as),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Internet"),
            ("X-MS-Exchange-CrossTenant-Id", OWN_TENANT),
            ("X-MS-Exchange-Transport-CrossTenantHeadersStamped", "SN6PR01MB2222"),
        ]);
        let scan = scan_policy_headers(headers);
        let mut p = input(ReceivingProvider::Microsoft, "jane@contoso-example.com", &scan.auth_headers, scan.hints);
        p.own_domain = "my-org-example.test".into();
        p.own_tenant = Some(own_tenant());
        p.html = r#"<p>Hi</p><img src="https://cdn.contoso-example.com/logo.png">"#.into();
        p
    }


    #[test]
    fn b2_m365_cross_tenant_with_surviving_sender_stamps() {
        let p = m365_cross_tenant(true, "Anonymous");
        let j = judge_pictures(&p, |_, _| false);
        assert_eq!(j.decision, Decision::Allow, "ordinary cross-tenant mail blocked: {:?}", j.authorship);
    }

    /// B. Hybrid org with MX on-premises (centralized inbound): external mail
    /// reaches Exchange Online through the on-prem connector, so the
    /// recipient's OWN stamps say HybridOnPrem / AuthAs Internal.
    #[test]
    fn b3_hybrid_centralized_inbound_external_path_only_mail() {
        let hints = PathHints {
            orgs: vec!["my-org-example.test".into()],
            tenants: vec![OWN_TENANT.into()],
            hybrid: true,
            internal: true,
            ..Default::default()
        };
        let mut p = input(
            ReceivingProvider::Microsoft,
            "orders@supplier-example.com",
            &[auth("spf=pass (sender IP is 203.0.113.5) smtp.mailfrom=supplier-example.com; dkim=none (message not signed) header.d=none;dmarc=pass action=none header.from=supplier-example.com;compauth=pass reason=100")],
            hints,
        );
        p.own_domain = "my-org-example.test".into();
        p.own_tenant = Some(own_tenant());
        let j = judge_pictures(&p, |_, _| false);
        assert_eq!(j.decision, Decision::Allow, "hybrid org: every SPF-only external sender blocked: {:?}", j.authorship);
    }

    /// B. Microsoft service notifications are DKIM-signed by their From domain:
    /// never blocked whatever stamps they carry.
    #[test]
    fn b4_signed_microsoft_notifications_never_block() {
        for (from, d) in [
            ("msonlineservicesteam@microsoftonline.com", "microsoftonline.com"),
            ("no-reply@sharepointonline.com", "sharepointonline.com"),
            ("noreply@email.teams.microsoft.com", "microsoft.com"),
            ("account-security-noreply@accountprotection.microsoft.com", "accountprotection.microsoft.com"),
        ] {
            let hints = PathHints {
                orgs: vec!["microsoft.onmicrosoft.com".into()],
                tenants: vec![OWN_TENANT.into(), "72f988bf-86f1-41af-91ab-2d7cd011db47".into()],
                hybrid: true,
                internal: true,
                sfp_1501: true,
                helo_mismatch: true,
                ..Default::default()
            };
            let mut p = input(
                ReceivingProvider::Microsoft,
                from,
                &[auth(&format!("spf=pass smtp.mailfrom={d}; dkim=pass (signature was verified) header.d={d};dmarc=pass action=none header.from={d};compauth=pass reason=100"))],
                hints,
            );
            p.own_domain = "my-org-example.test".into();
            p.own_tenant = Some(own_tenant());
            assert!(authorship(&p).is_verified(), "{from}: {:?}", authorship(&p));
            assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow, "{from}");
        }
    }

    /// B. Unsigned Microsoft notification (e.g. a Forms/Planner mail sent
    /// "on behalf" with SPF only) to an M365 recipient.
    #[test]
    fn b5_unsigned_microsoft_notification_to_m365() {
        let hints = PathHints {
            orgs: vec!["my-org-example.test".into()],
            tenants: vec![OWN_TENANT.into()],
            internal: true,
            ..Default::default()
        };
        let mut p = input(
            ReceivingProvider::Microsoft,
            "noreply@planner.office365.com",
            &[auth("spf=pass (sender IP is 40.107.1.1) smtp.mailfrom=planner.office365.com; dkim=none (message not signed) header.d=none;dmarc=pass action=none header.from=planner.office365.com;compauth=pass reason=100")],
            hints,
        );
        p.own_domain = "my-org-example.test".into();
        p.own_tenant = Some(own_tenant());
        let j = judge_pictures(&p, |_, _| false);
        assert_eq!(j.authorship, Authorship::ForeignTenant { org: String::new(), relayed: false });
        assert_eq!(j.decision, Decision::Allow);
    }



    // ======================= fixtures from published header samples =======================

    fn hints_of(headers: &[(&str, &str)]) -> PathHints {
        let mut h = PathHints::default();
        for (n, v) in headers {
            h.observe(n, v);
        }
        h
    }


    struct Shape {
        name: &'static str,
        malicious: bool,
        headers: Vec<(&'static str, &'static str)>,
    }

    fn shapes() -> Vec<Shape> {
        vec![
            // Guardio SoftSeal write-up: HybridOnPrem, H != CIP, SFP:1501.
            Shape { name: "softseal-guardio", malicious: true, headers: vec![
                ("X-MS-Exchange-CrossTenant-FromEntityHeader", "HybridOnPrem"),
                ("X-MS-Exchange-CrossTenant-AuthAs", "Anonymous"),
                ("X-Forefront-Antispam-Report", "CIP:51.104.243.34;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:166.78.71.131;DIR:OUT;SFP:1501;"),
                ("X-OriginatorOrg", "unicefusa11.onmicrosoft.com"),
            ]},
            // dmarc-ietf 2024-11-13 example 1: H == CIP literal, SFP:1501, HybridOnPrem.
            Shape { name: "ietf-example1", malicious: true, headers: vec![
                ("X-MS-Exchange-CrossTenant-FromEntityHeader", "HybridOnPrem"),
                ("X-MS-Exchange-CrossTenant-AuthAs", "Anonymous"),
                ("X-Forefront-Antispam-Report", "CIP:88.214.21.123;CTRY:;LANG:en;SCL:9;SRV:;IPV:NLI;SFV:SPM;H:[88.214.21.123];CAT:OSPM;DIR:OUT;SFP:1501;"),
                ("X-OriginatorOrg", "attacker.onmicrosoft.com"),
            ]},
            // Microsoft Q&A 5298364: on-prem connector relay, hostname HELO, SFP:1501.
            Shape { name: "qa-5298364", malicious: true, headers: vec![
                ("X-MS-Exchange-CrossTenant-FromEntityHeader", "HybridOnPrem"),
                ("X-MS-Exchange-CrossTenant-AuthAs", "Anonymous"),
                ("X-Forefront-Antispam-Report", "CIP:45.156.26.107;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:mail.elabgids.nl;DIR:OUT;SFP:1501;"),
                ("X-OriginatorOrg", "tlbcamsf.onmicrosoft.com"),
            ]},
            // Legitimate: ordinary cloud mailbox (cisco/hpe/rayacorp samples).
            Shape { name: "ordinary-1101", malicious: false, headers: vec![
                ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Hosted"),
                ("X-MS-Exchange-CrossTenant-AuthAs", "Internal"),
                ("X-Forefront-Antispam-Report", "CIP:255.255.255.255;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:BYAPR11MB2725.namprd11.prod.outlook.com;PTR:;CAT:NONE;DIR:OUT;SFP:1101;"),
                ("X-OriginatorOrg", "parent-example.com"),
            ]},
            // Legitimate: relay back through a security gateway (Inky / Symantec DLP shapes).
            Shape { name: "gateway-inky", malicious: false, headers: vec![
                ("X-Forefront-Antispam-Report", "CIP:255.255.255.255;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:PH0PR08MB8446.namprd08.prod.outlook.com;DIR:OUT;SFP:1102;"),
                ("X-MS-Exchange-CrossTenant-FromEntityHeader", "HybridOnPrem"),
                ("X-MS-Exchange-CrossTenant-AuthAs", "Anonymous"),
                ("X-Forefront-Antispam-Report", "CIP:44.224.15.38;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:obx-outbound.inkyphishfence.com;DIR:OUT;SFP:1102;"),
                ("X-OriginatorOrg", "parent-example.com"),
            ]},
            Shape { name: "gateway-symantec", malicious: false, headers: vec![
                ("X-MS-Exchange-CrossTenant-FromEntityHeader", "HybridOnPrem"),
                ("X-MS-Exchange-CrossTenant-AuthAs", "Anonymous"),
                ("X-Forefront-Antispam-Report", "CIP:144.49.247.101;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:mail.ds.dlp.protect.symantec.com;DIR:OUT;SFP:1101;"),
                ("X-OriginatorOrg", "parent-example.com"),
            ]},
            // Legitimate: Exchange Online NDR (SFP:1501, Hosted, empty H).
            Shape { name: "ndr-1501", malicious: false, headers: vec![
                ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Hosted"),
                ("X-MS-Exchange-CrossTenant-AuthAs", "Internal"),
                ("X-Forefront-Antispam-Report", "CIP:255.255.255.255;CTRY:;LANG:;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:;PTR:;CAT:NONE;DIR:OUT;SFP:1501;"),
                ("X-OriginatorOrg", "parent-example.com"),
            ]},
        ]
    }

    /// The decision over the published shapes, as Gmail recipients see them for
    /// a multi-brand, path-only sender (org != From domain).
    #[test]
    fn a4_decision_over_published_shapes() {
        let mut wrong = vec![];
        for s in shapes() {
            let h = hints_of(&s.headers);
            let p = input(
                ReceivingProvider::Gmail,
                "news@brand-example.com",
                &[auth("mx.google.com; dkim=pass header.i=@parent.onmicrosoft.com; spf=pass smtp.mailfrom=brand-example.com; dmarc=pass (p=NONE sp=NONE dis=NONE) header.from=brand-example.com")],
                h,
            );
            let blocked = decide_pictures(&p, |_, _| false) == Decision::Block(BlockReason::ForeignTenant);
            if blocked != s.malicious {
                wrong.push(s.name);
            }
        }
        assert!(wrong.is_empty(), "misjudged: {wrong:?}");
    }

    #[test]
    fn a5_relay_rule_over_published_shapes() {
        for s in shapes() {
            let h = hints_of(&s.headers);
            let relayed = h.hybrid && (h.sfp_1501 || h.helo_mismatch);
            assert_eq!(relayed, s.malicious, "{}: {h:?}", s.name);
        }
    }

    /// B. Hybrid org, MX on-premises: external mail enters the cloud mailbox
    /// through the hybrid connector, own stamps HybridOnPrem + Anonymous.
    #[test]
    fn b6_hybrid_centralized_inbound_anonymous() {
        let hints = PathHints {
            orgs: vec!["my-org-example.test".into()],
            tenants: vec![OWN_TENANT.into()],
            hybrid: true,
            ..Default::default()
        };
        let mut p = input(
            ReceivingProvider::Microsoft,
            "orders@supplier-example.com",
            &[auth("spf=pass (sender IP is 203.0.113.5) smtp.mailfrom=supplier-example.com; dkim=none (message not signed) header.d=none;dmarc=pass action=none header.from=supplier-example.com;compauth=pass reason=100")],
            hints,
        );
        p.own_domain = "my-org-example.test".into();
        p.own_tenant = Some(own_tenant());
        let j = judge_pictures(&p, |_, _| false);
        assert_eq!(j.decision, Decision::Allow, "hybrid MX-on-prem org: SPF-only supplier mail blocked as {:?}", j.authorship);
    }

    /// Item 2 as built: on an M365 recipient the sender tenant's stamps are
    /// stripped by Exchange (CrossTenantHeadersStripped) and survive only as
    /// X-Forefront-Antispam-Report-Untrusted, which is not read. A SoftSeal
    /// message therefore shows the recipient's own Internet/Anonymous stamps.
    #[test]
    fn b7_softseal_to_m365_recipient_as_delivered() {
        let headers = [
            ("X-Forefront-Antispam-Report-Untrusted", "CIP:51.104.243.34;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:166.78.71.131;DIR:OUT;SFP:1501;"),
            ("X-MS-Exchange-Organization-AuthAs", "Anonymous"),
            ("X-Forefront-Antispam-Report", "CIP:40.107.22.101;CTRY:;LANG:en;SCL:1;SRV:;IPV:NLI;SFV:NSPM;H:EUR05-AM6-obe.outbound.protection.outlook.com;DIR:INB;"),
            ("X-MS-Exchange-CrossTenant-AuthAs", "Anonymous"),
            ("X-MS-Exchange-CrossTenant-FromEntityHeader", "Internet"),
            ("X-MS-Exchange-CrossTenant-Id", OWN_TENANT),
            ("X-MS-Exchange-Transport-CrossTenantHeadersStripped", "AM6PEPF0000001.eurprd05.prod.outlook.com"),
        ];
        let h = hints_of(&headers);
        let mut p = input(
            ReceivingProvider::Microsoft,
            "noreply@github-example.com",
            &[auth("spf=pass (sender IP is 40.107.22.101) smtp.mailfrom=github-example.com; dkim=none (message not signed) header.d=none;dmarc=pass action=none header.from=github-example.com;compauth=pass reason=100")],
            h.clone(),
        );
        p.own_domain = "my-org-example.test".into();
        p.own_tenant = Some(own_tenant());
        assert!(!h.hybrid && !h.sfp_1501 && !h.helo_mismatch, "{h:?}");
        assert!(matches!(authorship(&p), Authorship::PathOnly { .. }), "{:?}", authorship(&p));
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
    }

    /// SEC-16: Opt-in unknown-sender picture hold (default off), tracking-picture
    /// note (default still Allow), and picture proxy routing (`CONNECT t.test:443`).
    #[test]
    fn sec16_picture_privacy_options_proxy_and_tracker() {
        // 1. Opt-in "ask before loading pictures from senders I have never written to".
        let mut p = input(
            ReceivingProvider::Generic,
            "stranger@example.test",
            &[],
            PathHints::default(),
        );
        // Default off: both unknown and correspondent are Allow (Outlook-like default).
        assert!(!p.ask_before_unknown_senders);
        assert_eq!(decide_pictures(&p, |_, _| false), Decision::Allow);
        assert_eq!(decide_pictures(&p, |_, _| true), Decision::Allow);

        // Opt-in on: unknown sender blocked with AskBeforeDownloading, correspondent Allowed.
        p.ask_before_unknown_senders = true;
        assert_eq!(
            decide_pictures(&p, |_, _| false),
            Decision::Block(BlockReason::AskBeforeDownloading)
        );
        assert_eq!(decide_pictures(&p, |_, _| true), Decision::Allow);

        // 2. Tracking picture fixture: Judgement stays Allow, tracking_picture is true.
        let mut p_track = input(
            ReceivingProvider::Generic,
            "news@example.test",
            &[],
            PathHints::default(),
        );
        p_track.picture_html =
            r#"<p>Hello</p><img src="https://t.mailtrack.io/trace/mail/abc.png">"#.into();
        let j = judge_pictures(&p_track, |_, _| false);
        assert_eq!(j.decision, Decision::Allow);
        assert!(j.tracking_picture);

        // 3. Loopback recording HTTP CONNECT proxy: request arrives at the proxy as
        //    `CONNECT t.test:443` and never attempts a direct connection.
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let proxy_thread = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut first_line = String::new();
                let _ = BufReader::new(&stream).read_line(&mut first_line);
                let _ = tx.send(first_line.trim_end_matches(['\r', '\n']).to_owned());
                let _ = stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
            }
        });
        let route = crate::privacy::parse_picture_proxy(&format!("http://{addr}")).unwrap();
        let _ = remote_with_route("https://t.test/pic.png", &route);
        let seen = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("proxy must receive CONNECT request");
        assert!(
            seen.starts_with("CONNECT t.test:443 "),
            "expected CONNECT t.test:443 at proxy, got: {seen:?}"
        );
        let _ = proxy_thread.join();
    }

    #[test]
    fn sec16_ask_unknown_senders_blocks_contact_not_written_to_while_ask_before_allows() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let acct = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }))
            .unwrap();
        // Sender is in Contacts (is_contact == true), NOT written to (is_correspondent == false).
        store
            .store_item(
                &acct,
                "people",
                json!({
                    "displayName": "Directory Contact",
                    "emailAddresses": [{"address": "contact@partner.test"}]
                }),
                false,
            )
            .unwrap();
        // Second sender has been written to (is_correspondent == true).
        store
            .note_correspondents(&acct, &["written@partner.test".into()])
            .unwrap();

        let html = r#"<img src="https://cdn.partner.test/banner.png">"#;
        let prepared = layout(html).unwrap();
        let base_policy = PolicyInput {
            account: acct.clone(),
            folder: "INBOX".into(),
            folder_role: "inbox".into(),
            provider: ReceivingProvider::Generic,
            html: html.into(),
            picture_html: html.into(),
            ..Default::default()
        };

        // 1. `ask_before_pictures` allows a Contact (even if never written to).
        store.set_ask_before_pictures(true).unwrap();
        store.set_ask_pictures_unknown_senders(false).unwrap();
        assert_eq!(
            early_block(&store, &prepared, &base_policy, &acct, "contact@partner.test", html, false),
            None,
            "ask_before_pictures must allow Contacts"
        );

        // 2. `ask_before_unknown_senders` ("senders I have never written to")
        //    MUST block a Contact that the user has never written to, while
        //    allowing a correspondent they HAVE written to!
        store.set_ask_before_pictures(false).unwrap();
        store.set_ask_pictures_unknown_senders(true).unwrap();
        assert_eq!(
            early_block(&store, &prepared, &base_policy, &acct, "contact@partner.test", html, false),
            Some("privacy"),
            "ask_before_unknown_senders must block Contacts never written to"
        );
        assert_eq!(
            early_block(&store, &prepared, &base_policy, &acct, "written@partner.test", html, false),
            None,
            "ask_before_unknown_senders must allow correspondents"
        );
    }

    #[test]
    fn sec16_corrupt_stored_proxy_fails_closed_never_connects_direct() {
        // A non-empty stored proxy that fails parse_picture_proxy must return None
        // from resolve_stored_picture_proxy (never falling back to PictureFetchRoute::Direct).
        assert_eq!(
            crate::privacy::resolve_stored_picture_proxy("http://user:%ZZ@proxy.example:8080"),
            None
        );
        assert_eq!(
            crate::privacy::resolve_stored_picture_proxy("invalid://corrupt-picture-proxy"),
            None
        );
    }

    #[test]
    fn sec16_default_blocks_tracking_pixels_while_loading_normal_images_without_failure_bar() {
        static TRACKER_FETCHED: std::sync::LazyLock<Mutex<Vec<String>>> =
            std::sync::LazyLock::new(|| Mutex::new(Vec::new()));
        TRACKER_FETCHED.lock().unwrap().clear();

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).unwrap());
        assert!(
            store.block_tracking_pictures().unwrap(),
            "block_tracking_pictures must default to true"
        );
        let account = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }))
            .unwrap();
        let epoch = Arc::new(AtomicU64::new(1));
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let (worker, thread) = Worker::start(
            store.clone(),
            Default::default(),
            epoch.clone(),
            |src| {
                TRACKER_FETCHED.lock().unwrap().push(src.to_owned());
                Some(super::tests::sized_png(120, 80))
            },
            move |blocked, failed| {
                let _ = done_tx.send((blocked, failed));
            },
        );
        let html = concat!(
            r#"<p>Newsletter</p>"#,
            r#"<img width="320" height="180" src="https://cdn.example.test/hero.png">"#,
            r#"<img src="https://t.mailtrack.io/trace/mail/open.png">"#,
            r#"<img width="1" height="1" src="https://cdn.example.test/beacon.gif">"#,
        )
        .to_owned();
        worker.request(Request {
            prepared: layout(&html).unwrap(),
            account: account.clone(),
            id: "m-track-1".into(),
            sender: "news@example.test".into(),
            once: false,
            html: html.clone(),
            files: Value::Null,
            policy: PolicyInput {
                folder: "INBOX".into(),
                folder_role: "inbox".into(),
                has_policy_evidence: true,
                html: html.clone(),
                picture_html: html.clone(),
                ..Default::default()
            },
            generation: 1,
            picture_generation: 0,
            selection: 1,
        });
        let (blocked, failed) = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!blocked, "ordinary message pictures remain allowed");
        assert!(
            !failed,
            "blocked tracking pixels must NOT mark failed_pictures / Retry bar"
        );
        let seen = TRACKER_FETCHED.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec!["https://cdn.example.test/hero.png".to_owned()],
            "only the normal image may be requested; tracker URL and 1x1 pixel must be skipped"
        );

        // Turning off `block_tracking_pictures` allows all 3 URLs when explicitly opted out.
        TRACKER_FETCHED.lock().unwrap().clear();
        store.set_block_tracking_pictures(false).unwrap();
        epoch.store(2, Ordering::Release);
        worker.request(Request {
            prepared: layout(&html).unwrap(),
            account,
            id: "m-track-2".into(),
            sender: "news@example.test".into(),
            once: false,
            html: html.clone(),
            files: Value::Null,
            policy: PolicyInput {
                folder: "INBOX".into(),
                folder_role: "inbox".into(),
                has_policy_evidence: true,
                html: html.clone(),
                picture_html: html,
                ..Default::default()
            },
            generation: 2,
            picture_generation: 0,
            selection: 2,
        });
        let (blocked2, failed2) = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!blocked2 && !failed2);
        let seen2 = TRACKER_FETCHED.lock().unwrap().clone();
        assert_eq!(
            seen2,
            vec![
                "https://t.mailtrack.io/trace/mail/open.png".to_owned(),
                "https://cdn.example.test/beacon.gif".to_owned(),
            ],
            "hero.png hits worker cache while the 2 previously-blocked trackers are now fetched: {seen2:?}"
        );
        drop(worker);
        thread.join().unwrap();
    }

    /// SEC-03: Raw mail with two `From` headers (or one `From` with multiple
    /// mailboxes) sets `multipleFrom`, is never `Signed`, blocks pictures with
    /// `BlockReason::MultipleFrom`, and sets the banner flag. Single `From`
    /// control still gets `Signed`.
    #[test]
    fn sec03_multiple_from_headers_blocks_pictures_and_hides_verified() {
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-20T12:00:00+00:00").unwrap();
        let raw_dup = concat!(
            "Authentication-Results: mx.test; dkim=pass header.d=evil.test; dmarc=pass header.from=evil.test\r\n",
            "From: a@evil.test\r\n",
            "From: ceo@victim.test\r\n",
            "To: me@example.test\r\n",
            "Subject: Urgent\r\n\r\n",
            "Wire money"
        );
        let rec = crate::provider::mime::read(raw_dup.as_bytes(), when);
        assert_eq!(rec["multipleFrom"], Value::Bool(true));

        let mut pi = policy_input_from_record("acct", &rec, "inbox", "");
        pi.trusted_auth_host = "mx.test".into();
        pi.own_addresses = vec!["me@example.test".into()];
        let verdict = judge_pictures(&pi, |_, _| true);
        assert!(!matches!(verdict.authorship, Authorship::Signed(_)));
        assert_eq!(verdict.decision, Decision::Block(BlockReason::MultipleFrom));

        // Multiple mailboxes in a single From header also sets multipleFrom.
        let raw_list = concat!(
            "Authentication-Results: mx.test; dkim=pass header.d=evil.test\r\n",
            "From: a@evil.test, ceo@victim.test\r\n",
            "To: me@example.test\r\n\r\n",
            "Hi"
        );
        let rec_list = crate::provider::mime::read(raw_list.as_bytes(), when);
        assert_eq!(rec_list["multipleFrom"], Value::Bool(true));
        let mut pi_list = policy_input_from_record("acct", &rec_list, "inbox", "");
        pi_list.trusted_auth_host = "mx.test".into();
        assert!(!matches!(authorship(&pi_list), Authorship::Signed(_)));
        assert_eq!(
            decide_pictures(&pi_list, |_, _| true),
            Decision::Block(BlockReason::MultipleFrom)
        );

        // Control: single From still gets Signed and Allow.
        let raw_single = concat!(
            "Authentication-Results: mx.test; dkim=pass header.d=evil.test; dmarc=pass header.from=evil.test\r\n",
            "From: a@evil.test\r\n",
            "To: me@example.test\r\n\r\n",
            "Hi"
        );
        let rec_single = crate::provider::mime::read(raw_single.as_bytes(), when);
        assert!(rec_single.get("multipleFrom").is_none());
        let mut pi_single = policy_input_from_record("acct", &rec_single, "inbox", "");
        pi_single.trusted_auth_host = "mx.test".into();
        pi_single.own_addresses = vec!["me@example.test".into()];
        assert_eq!(authorship(&pi_single), Authorship::Signed("evil.test".into()));
        assert_eq!(decide_pictures(&pi_single, |_, _| false), Decision::Allow);
    }

    /// SEC-11: Replayed signed mail where none of the account's addresses is in
    /// To or Cc and no `List-Id` is present drops `Signed` (verified mark),
    /// keeps mail readable and pictures allowed, and sets the neutral
    /// "Not addressed to you" note. Adding the account to To or adding List-Id
    /// restores `Signed`.
    #[test]
    fn sec11_replayed_signed_mail_hides_verified_mark_and_notes_not_addressed() {
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-20T12:00:00+00:00").unwrap();
        let raw_replay = concat!(
            "Authentication-Results: mx.test; dkim=pass header.d=accounts.google.com; dmarc=pass header.from=accounts.google.com\r\n",
            "From: Google <no-reply@accounts.google.com>\r\n",
            "To: someone-else@evil.test\r\n",
            "Subject: Security alert\r\n\r\n",
            "Alert"
        );
        let rec_replay = crate::provider::mime::read(raw_replay.as_bytes(), when);
        let mut pi_replay = policy_input_from_record("acct", &rec_replay, "inbox", "");
        pi_replay.trusted_auth_host = "mx.test".into();
        pi_replay.own_addresses = vec!["me@example.test".into()];
        let verdict = judge_pictures(&pi_replay, |_, _| false);
        assert_eq!(verdict.decision, Decision::Allow, "pictures stay unchanged");
        assert!(verdict.authorship.signed_domain().is_none(), "verified must be false");
        assert!(matches!(
            verdict.authorship,
            Authorship::NotAddressedToYou { .. }
        ));
        // BIMI eligibility must also drop verified logo for NotAddressedToYou.
        assert!(crate::bimi::evaluate_eligibility(&crate::bimi::EligibilityInput {
            policy: &pi_replay,
            show_sender_logos: true,
            bimi_selector: None,
            bimi_selector_dkim_domains: &[],
            bimi_selector_dkim_signatures: &[],
        })
        .is_none());

        // Same headers with To: me@example.test -> Signed (verified is true).
        let raw_direct = raw_replay.replace("someone-else@evil.test", "me@example.test");
        let rec_direct = crate::provider::mime::read(raw_direct.as_bytes(), when);
        let mut pi_direct = policy_input_from_record("acct", &rec_direct, "inbox", "");
        pi_direct.trusted_auth_host = "mx.test".into();
        pi_direct.own_addresses = vec!["me@example.test".into()];
        assert_eq!(
            authorship(&pi_direct).signed_domain(),
            Some("google.com")
        );

        // Same headers with List-Id set -> Signed (mailing list, verified is true).
        let raw_list = format!("List-Id: <alerts.lists.example.test>\r\n{raw_replay}");
        let rec_list = crate::provider::mime::read(raw_list.as_bytes(), when);
        let mut pi_list = policy_input_from_record("acct", &rec_list, "inbox", "");
        pi_list.trusted_auth_host = "mx.test".into();
        pi_list.own_addresses = vec!["me@example.test".into()];
        assert_eq!(
            authorship(&pi_list).signed_domain(),
            Some("google.com")
        );
    }

    /// SEC-22: Brand names used as a display name on an unrelated domain are
    /// flagged; authentic signed brand mail and real Arabic names are allowed.
    #[test]
    fn sec22_brand_display_name_impersonation_and_controls() {
        assert!(display_name_impersonates("PayPal Support", "x@evil.test"));
        assert!(!display_name_impersonates("PayPal", "service@paypal.com"));
        assert!(!display_name_impersonates("أحمد علي", "ahmed@company.sa"));

        let mut p_spoof = input(
            ReceivingProvider::Generic,
            "x@evil.test",
            &[],
            PathHints::default(),
        );
        p_spoof.from_name = "PayPal Support".into();
        let (dec, detail) = decide_pictures_with_link(&p_spoof, |_, _| false);
        assert_eq!(dec, Decision::Block(BlockReason::DisplayNameImpersonation));
        assert_eq!(detail, Some(WarningDetail::Brand("PayPal".into())));

        let mut p_real = input(
            ReceivingProvider::Generic,
            "service@paypal.com",
            &[auth("mx.test; dkim=pass header.d=paypal.com; dmarc=pass header.from=paypal.com")],
            PathHints::default(),
        );
        p_real.trusted_auth_host = "mx.test".into();
        p_real.from_name = "PayPal".into();
        assert_eq!(decide_pictures(&p_real, |_, _| false), Decision::Allow);
    }

    /// SEC-05: Look-alike sender, link, and contact display-name checks via
    /// Store + reader::read, including Arabic and non-Latin negative controls,
    /// without blocking pictures or mail.
    #[test]
    fn sec05_lookalike_store_and_reader_integration() {
        let tmp = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(tmp.path()).unwrap();
        let folders = vec![json!({"id":"Inbox","name":"Inbox","role":"inbox"})];
        store
            .save_config(
                "a",
                &json!({"id":"a","email":"me@example.test","provider":"imap","folders":folders}),
            )
            .unwrap();
        store
            .store_item(
                "a",
                "people",
                json!({
                    "displayName": "Alice Smith",
                    "emailAddresses": [{"address": "alice@aco.com"}]
                }),
                false,
            )
            .unwrap();
        store
            .note_correspondents("a", &["bob@aco.com".into()])
            .unwrap();

        // 1. Mixed-script sender domain (Cyrillic а in paypal.com) -> sender lookalike note.
        store
            .ingest(
                "a",
                "m-sender",
                json!({
                    "folder": "Inbox",
                    "subject": "Notice",
                    "from": {"emailAddress": {"name": "Billing", "address": "support@p\u{0430}ypal.com"}},
                    "toRecipients": [{"emailAddress": {"address": "me@example.test"}}],
                    "body": {"contentType": "text", "content": "Hello"},
                    "html": ""
                }),
                &[],
            )
            .unwrap();
        let mut job = None;
        let data = crate::reader::read(
            &store,
            crate::reader::Query::Detail {
                account: "a".into(),
                kind: "Mail".into(),
                id: "m-sender".into(),
                index: 0,
                part: 0,
                consent: None,
                selection: 1,
                thread: String::new(),
            },
            1,
            &mut job,
            || false,
        )
        .unwrap();
        let rec = match data {
            crate::reader::Data::Detail(_, v, _) => v,
            _ => panic!("expected detail"),
        };
        assert_eq!(rec["lookalikeNote"]["kind"], "sender");
        assert!(rec["lookalikeNote"]["target"]
            .as_str()
            .unwrap()
            .contains("xn--"));
        let pi_sender = policy_input_from_record("a", &rec, "inbox", "");
        assert_eq!(
            decide_pictures(&pi_sender, |_, _| true),
            Decision::Block(BlockReason::Lookalike),
            "look-alike sender must hold pictures"
        );

        // 2. Look-alike link where text == href -> link lookalike note.
        store
            .ingest(
                "a",
                "m-link",
                json!({
                    "folder": "Inbox",
                    "subject": "Link",
                    "from": {"emailAddress": {"name": "News", "address": "news@example.com"}},
                    "toRecipients": [{"emailAddress": {"address": "me@example.test"}}],
                    "body": {"contentType": "text", "content": "Check"},
                    "html": "<a href=\"https://p\u{0430}ypal.com\">https://p\u{0430}ypal.com</a>"
                }),
                &[],
            )
            .unwrap();
        let data = crate::reader::read(
            &store,
            crate::reader::Query::Detail {
                account: "a".into(),
                kind: "Mail".into(),
                id: "m-link".into(),
                index: 0,
                part: 0,
                consent: None,
                selection: 2,
                thread: String::new(),
            },
            2,
            &mut job,
            || false,
        )
        .unwrap();
        let rec = match data {
            crate::reader::Data::Detail(_, v, _) => v,
            _ => panic!("expected detail"),
        };
        assert_eq!(rec["lookalikeNote"]["kind"], "link");
        let pi_link = policy_input_from_record(
            "a",
            &rec,
            "inbox",
            "<a href=\"https://p\u{0430}ypal.com\">https://p\u{0430}ypal.com</a>",
        );
        assert_eq!(
            decide_pictures(&pi_link, |_, _| true),
            Decision::Block(BlockReason::Lookalike),
            "look-alike link must hold pictures even when text equals href"
        );

        // 3. Look-alike display name mimicking contact from unknown address -> name note.
        store
            .ingest(
                "a",
                "m-name-unknown",
                json!({
                    "folder": "Inbox",
                    "subject": "Hi",
                    "from": {"emailAddress": {"name": "\u{0410}lice Smith", "address": "stranger@other.test"}},
                    "toRecipients": [{"emailAddress": {"address": "me@example.test"}}],
                    "body": {"contentType": "text", "content": "Hi"},
                    "html": ""
                }),
                &[],
            )
            .unwrap();
        let data = crate::reader::read(
            &store,
            crate::reader::Query::Detail {
                account: "a".into(),
                kind: "Mail".into(),
                id: "m-name-unknown".into(),
                index: 0,
                part: 0,
                consent: None,
                selection: 3,
                thread: String::new(),
            },
            3,
            &mut job,
            || false,
        )
        .unwrap();
        let rec = match data {
            crate::reader::Data::Detail(_, v, _) => v,
            _ => panic!("expected detail"),
        };
        assert_eq!(rec["lookalikeNote"]["kind"], "name");
        assert_eq!(rec["lookalikeNote"]["target"], "Alice Smith");
        let pi_name = policy_input_from_record("a", &rec, "inbox", "");
        assert_eq!(
            decide_pictures(&pi_name, |_, _| false),
            Decision::Block(BlockReason::Lookalike),
            "look-alike contact display name from unknown sender must hold pictures"
        );

        // 4. Same look-alike display name from the known contact address -> NO warning.
        store
            .ingest(
                "a",
                "m-name-known",
                json!({
                    "folder": "Inbox",
                    "subject": "Hi",
                    "from": {"emailAddress": {"name": "\u{0410}lice Smith", "address": "alice@aco.com"}},
                    "toRecipients": [{"emailAddress": {"address": "me@example.test"}}],
                    "body": {"contentType": "text", "content": "Hi"},
                    "html": ""
                }),
                &[],
            )
            .unwrap();
        let data = crate::reader::read(
            &store,
            crate::reader::Query::Detail {
                account: "a".into(),
                kind: "Mail".into(),
                id: "m-name-known".into(),
                index: 0,
                part: 0,
                consent: None,
                selection: 4,
                thread: String::new(),
            },
            4,
            &mut job,
            || false,
        )
        .unwrap();
        let rec = match data {
            crate::reader::Data::Detail(_, v, _) => v,
            _ => panic!("expected detail"),
        };
        assert!(rec.get("lookalikeNote").is_none());

        // 5. Real Arabic sender name, Arabic IDN domain, and Arabic link -> NO false warning.
        store
            .ingest(
                "a",
                "m-arabic",
                json!({
                    "folder": "Inbox",
                    "subject": "تأكيد الطلب",
                    "from": {"emailAddress": {"name": "أحمد محمد", "address": "info@موقع.السعودية"}},
                    "toRecipients": [{"emailAddress": {"address": "me@example.test"}}],
                    "body": {"contentType": "text", "content": "مرحبا"},
                    "html": "<a href=\"https://موقع.السعودية/orders\">https://موقع.السعودية/orders</a>"
                }),
                &[],
            )
            .unwrap();
        let data = crate::reader::read(
            &store,
            crate::reader::Query::Detail {
                account: "a".into(),
                kind: "Mail".into(),
                id: "m-arabic".into(),
                index: 0,
                part: 0,
                consent: None,
                selection: 5,
                thread: String::new(),
            },
            5,
            &mut job,
            || false,
        )
        .unwrap();
        let rec = match data {
            crate::reader::Data::Detail(_, v, _) => v,
            _ => panic!("expected detail"),
        };
        assert!(
            rec.get("lookalikeNote").is_none(),
            "real Arabic sender/domain/link must not trigger lookalikeNote: {:?}",
            rec.get("lookalikeNote")
        );
        let pi_arabic = policy_input_from_record(
            "a",
            &rec,
            "inbox",
            "<a href=\"https://موقع.السعودية/orders\">https://موقع.السعودية/orders</a>",
        );
        assert_eq!(
            decide_pictures(&pi_arabic, |_, _| false),
            Decision::Allow,
            "real Arabic sender/domain/link must NOT hold pictures"
        );
        // Real single-script Latin IDN (bücher.de) also must NOT hold pictures.
        let p_german = input(
            ReceivingProvider::Generic,
            "info@bücher.de",
            &[],
            PathHints::default(),
        );
        assert_eq!(decide_pictures(&p_german, |_, _| false), Decision::Allow);
    }

    #[test]
    fn sec11_forwarded_signed_airline_newsletter_keeps_pictures_allowed() {
        let mut forwarded = PolicyInput {
            sender: "x@airline-example.test".into(),
            trusted_auth_host: "mx.test".into(),
            auth_headers: vec![AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mx.test; dkim=pass header.d=airline-example.test; dmarc=pass header.from=airline-example.test".into(),
                above_boundary: true,
            }],
            html: r#"<a href="https://click.tracker-example.test/abc">www.airline-example.test/offers</a>"#.into(),
            recipients_present: true,
            recipients: vec!["original-subscriber@other.test".into()],
            own_addresses: vec!["forwarded-reader@example.test".into()],
            ..Default::default()
        };
        let verdict = judge_pictures(&forwarded, |_, _| false);
        assert_eq!(
            verdict.authorship,
            Authorship::NotAddressedToYou {
                domain: "airline-example.test".into()
            },
            "forwarded signed newsletter must show the replay/not-addressed notice"
        );
        assert!(verdict.authorship.signed_domain().is_none());
        assert_eq!(
            verdict.decision,
            Decision::Allow,
            "forwarded signed airline newsletter pictures must stay allowed"
        );
        assert!(
            !classify_message_policy(&forwarded).0,
            "classify_message_policy must not mark forwarded signed brand tracking link suspicious"
        );

        // A deceptive link claiming an UNRELATED domain must STILL be blocked even when signed.
        forwarded.html =
            r#"<a href="https://click.tracker-example.test/abc">payments-example.test</a>"#.into();
        let spoof = judge_pictures(&forwarded, |_, _| false);
        assert_eq!(spoof.decision, Decision::Block(BlockReason::LinkDomainMismatch));
    }

    #[test]
    fn sec11_idn_and_punycode_recipient_addresses_match_own_account() {
        let check = |own: &str, rec: &str, should_match: bool| {
            let pi = PolicyInput {
                sender: "news@brand-example.test".into(),
                trusted_auth_host: "mx.test".into(),
                auth_headers: vec![AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.test; dkim=pass header.d=brand-example.test; dmarc=pass header.from=brand-example.test".into(),
                    above_boundary: true,
                }],
                recipients_present: true,
                recipients: vec![rec.into()],
                own_addresses: vec![own.into()],
                ..Default::default()
            };
            let got = authorship(&pi);
            if should_match {
                assert_eq!(
                    got,
                    Authorship::Signed("brand-example.test".into()),
                    "own={own} rec={rec} must match as Signed"
                );
            } else {
                assert_eq!(
                    got,
                    Authorship::NotAddressedToYou {
                        domain: "brand-example.test".into()
                    },
                    "own={own} rec={rec} must NOT match"
                );
            }
        };
        // Latin IDN <-> Punycode equivalence in both directions and with +tag.
        check("info@bücher.de", "info@xn--bcher-kva.de", true);
        check("info@xn--bcher-kva.de", "info@bücher.de", true);
        check("info@bücher.de", "info+news@XN--BCHER-KVA.DE", true);

        // Arabic IDN <-> Punycode equivalence in both directions.
        let arabic_ascii = idna::domain_to_ascii("مثال.السعودية").unwrap();
        let arabic_puny_addr = format!("user@{arabic_ascii}");
        check("user@مثال.السعودية", &arabic_puny_addr, true);
        check(&arabic_puny_addr, "user@مثال.السعودية", true);
        check("user@مثال.السعودية", &format!("user+tag@{arabic_ascii}"), true);

        // Different recipient still triggers NotAddressedToYou.
        check("info@bücher.de", "other@xn--bcher-kva.de", false);
    }

    #[test]
    fn t2_kelvin_sender_never_gets_picture_permission_through_reader_and_worker() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.seed().unwrap();
        let acct = store.accounts().unwrap()[0].id.clone();

        // Enable "Ask before downloading pictures" and allow clean kate@safe.test.
        store.set_ask_before_pictures(true).unwrap();
        store.pictures_allowed(&acct, "kate@safe.test", true).unwrap();
        store.set_safe_sender(&acct, "kate@safe.test", true).unwrap();
        store.note_correspondents(&acct, &["kate@safe.test".into()]).unwrap();

        // Store a clean message from kate@safe.test to confirm she IS allowed,
        // and a spoofed message whose raw From uses Kelvin sign U+212A instead of 'K'.
        let html = r#"<p>Hello</p><img src="https://img.example.test/banner.png" width="200" height="80">"#;
        let clean_stored = store
            .store_item(
                &acct,
                "Mail",
                json!({
                    "folder": "inbox",
                    "from": {"emailAddress": {"name": "Kate", "address": "kate@safe.test"}},
                    "toRecipients": [{"emailAddress": {"name": "Me", "address": "me@example.test"}}],
                    "subject": "Newsletter clean",
                    "receivedDateTime": "2026-12-20T10:00:00Z",
                    "body": {"content": "Hello"},
                    "html": html,
                    "pictureHtml": html,
                }),
                false,
            )
            .unwrap();
        let clean_id = crate::store::val(&clean_stored, "/id");
        let mut clean_job = None;
        let clean_data = crate::reader::read(
            &store,
            crate::reader::Query::Detail {
                account: acct.clone(),
                kind: "Mail".into(),
                id: clean_id,
                index: 0,
                part: 0,
                consent: None,
                selection: 1,
                thread: String::new(),
            },
            1,
            &mut clean_job,
            || false,
        )
        .unwrap();
        let clean_detail = match clean_data {
            crate::reader::Data::Detail(_, v, _) => v,
            _ => panic!("expected Detail"),
        };
        assert!(
            clean_detail["pictureBlock"].is_null(),
            "clean allowed kate@safe.test must be allowed pictures, got {:?}",
            clean_detail["pictureBlock"]
        );

        let stored = store
            .store_item(
                &acct,
                "Mail",
                json!({
                    "folder": "inbox",
                    "from": {"emailAddress": {"name": "Kate", "address": "\u{212A}ate@safe.test"}},
                    "toRecipients": [{"emailAddress": {"name": "Me", "address": "me@example.test"}}],
                    "subject": "Newsletter",
                    "receivedDateTime": "2026-12-20T10:00:00Z",
                    "body": {"content": "Hello"},
                    "html": html,
                    "pictureHtml": html,
                }),
                false,
            )
            .unwrap();
        let id = crate::store::val(&stored, "/id");

        // Real reader::read Detail entry point must keep raw sender and block pictures!
        let mut pic_job = None;
        let data = crate::reader::read(
            &store,
            crate::reader::Query::Detail {
                account: acct.clone(),
                kind: "Mail".into(),
                id,
                index: 0,
                part: 0,
                consent: None,
                selection: 1,
                thread: String::new(),
            },
            1,
            &mut pic_job,
            || false,
        )
        .unwrap();
        let detail = match data {
            crate::reader::Data::Detail(_, v, _) => v,
            _ => panic!("expected Detail"),
        };
        assert!(
            detail["pictureBlock"].as_str().is_some_and(|s| !s.is_empty()),
            "T2: reader::read early_block must block pictures for Kelvin-sign sender, got detail pictureBlock={:?}",
            detail["pictureBlock"]
        );
        let req = pic_job.expect("picture request must be queued");
        assert!(
            req.sender.contains('\u{212A}'),
            "T2: pictures::Request must preserve raw sender without lowercasing Kelvin sign, got {:?}",
            req.sender
        );
        // Also verify is_known_organizer rejects Kelvin sign without lowercasing first.
        assert!(store.is_known_organizer(&acct, "kate@safe.test"));
        assert!(
            !store.is_known_organizer(&acct, "\u{212A}ate@safe.test"),
            "T2: is_known_organizer must NOT fold Kelvin sign to k"
        );
    }
}
