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
    resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
    transport::{DefaultConnector, NextTimeout},
};

pub const BYTES: usize = 8 << 20;
pub const HTML_LIMIT: usize = 512 * 1024;
const PIXELS: u64 = 12_000_000;
const COUNT: usize = 16;
/// Pixels all of one message's pictures may decode to, before thumbnails.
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

fn decode(bytes: &[u8]) -> Result<(Pixels, ImageFormat)> {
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
    let img = if w > 1024 || h > 768 {
        img.thumbnail(1024, 768)
    } else {
        img
    }
    .into_rgba8();
    Ok((
        Pixels::clone_from_slice(img.as_raw(), img.width(), img.height()),
        format,
    ))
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
        let addresses = DefaultResolver::default().resolve(uri, config, timeout)?;
        if addresses.iter().any(|a| match a.ip().to_canonical() {
            std::net::IpAddr::V4(ip) => {
                ip.is_private()
                    || ip.is_loopback()
                    || ip.is_link_local()
                    || ip.is_documentation()
                    || ip.octets()[0] == 0
                    || ip.octets()[0] >= 224
                    || matches!(
                        ip.octets(),
                        [100, 64..=127, _, _] | [198, 18..=19, _, _] | [192, 0, 0, _]
                    )
            }
            std::net::IpAddr::V6(ip) => {
                ip.segments()[0] & 0xe000 != 0x2000
                    || matches!(ip.segments(), [0x2002, ..] | [0x2001, 0, ..])
            }
        }) {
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
    let url = url::Url::parse(src).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let config = remote_config();
    let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), PublicOnly);
    fetch(&agent, url.as_str())
}
fn remote_config() -> ureq::config::Config {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(6)))
        .build()
}
fn fetch(agent: &ureq::Agent, url: &str) -> Option<Vec<u8>> {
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
    style: mail::Style,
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
        let text = self
            .is_markdown
            .then(|| slint::StyledText::from_markdown(&raw_text).ok())
            .flatten()
            .unwrap_or_else(|| slint::StyledText::from_plain_text(&raw_text));
        crate::BodyBlock {
            gap: 0,
            cells: Default::default(),
            text,
            picture: self
                .pixels
                .map(|image| slint::Image::from_rgba8(image.pixels))
                .unwrap_or_default(),
            has_text: !raw_text.is_empty(),
            label: label.into(),
            font_px: self.font_px,
            failed: self.failed,
            rtl: self.rtl,
        }
    }
    pub fn plain_with_rtl(text: String, rtl: bool) -> Self {
        Self {
            style: Default::default(),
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
pub fn references(html: &str) -> std::collections::HashSet<String> {
    let mut ids = std::collections::HashSet::new();
    tokens(html, |token| {
        if let Token::TagToken(tag) = token {
            if let Some(src) =
                source(&tag).filter(|s| s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("cid:")))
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
    /// Send only textual runs in the detail answer. The worker owns the
    /// original layout and resolves all sources, including local images.
    pub(crate) fn interim(&self) -> Option<Vec<Block>> {
        self.structured.then(|| {
            self.blocks.iter().filter(|b| !b.text.is_empty()).cloned().collect()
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
        let label = crate::rich::plain(&piece.fragment);
        blocks.push(Block {
            style: Default::default(),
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
                style: Default::default(),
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
        ui.set_body_blocks(crate::workspace::model(mail::rows(blocks)));
        ui.set_text_next(false);
    } else {
        if structured && w.structured_text.is_none() {
            w.install_interim(ui, blocks);
        }
        w.hide_pictures(ui);
    }
    w.picture_version = Some(version);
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
        ui.set_blocked_pictures(blocks.iter().any(|b| https(&b.src)));
        install(w, ui, version(html, &blocks), structured, blocks);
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
    pub generation: u64,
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
#[derive(Clone)]
pub struct Worker {
    changes: mpsc::Sender<(String, String, bool)>,
    pending: Arc<Mutex<Option<Request>>>,
    wake: mpsc::SyncSender<()>,
}
impl Worker {
    pub fn new(
        store: Arc<Store>,
        ui: slint::Weak<Desktop>,
        epoch: Arc<AtomicU64>,
    ) -> (Self, std::thread::JoinHandle<()>) {
        Self::start(store, ui, epoch, remote, |_, _| {})
    }
    fn start(
        store: Arc<Store>,
        ui: slint::Weak<Desktop>,
        epoch: Arc<AtomicU64>,
        download: fn(&str) -> Option<Vec<u8>>,
        completed: impl Fn(bool, bool) + Send + 'static,
    ) -> (Self, std::thread::JoinHandle<()>) {
        let pending = Arc::new(Mutex::new(None::<Request>));
        let next = pending.clone();
        let (changes, permissions) = mpsc::channel::<(String, String, bool)>();
        let (wake, rx) = mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || {
            let mut cache = Cache::default();
            // Remember a message grant for this session only. Bind it to the
            // sender and mailbox as well as the local message identifier.
            let mut grants = VecDeque::new();
            // A failed revoke must not reload the old grant from disk for this session.
            let mut denied = std::collections::HashSet::new();
            while rx.recv().is_ok() {
                let job = next.lock().unwrap().take();
                // Take the replaceable job first. All changes queued before it
                // must be committed even if navigation has already cancelled it.
                for (account, sender, allow) in permissions.try_iter() {
                    if !allow {
                        grants.retain(|(a, _, s)| a != &account || s != &sender);
                    }
                    let result = store.picture_permission(&account, &sender, Some(allow));
                    let key = (account, sender);
                    let error = match result {
                        Ok(saved) if saved == allow => {
                            denied.remove(&key);
                            continue;
                        }
                        Ok(_) => crate::i18n::tr("Check the sender address or the 1024-sender limit.").to_owned(),
                        Err(e) => e.to_string(),
                    };
                    if !allow {
                        denied.insert(key);
                    }
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        ui.set_status(crate::i18n::tr1("Could not save picture permission. {}", &error).into());
                    });
                }
                let Some(mut job) = job else { continue };
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let generation = job.generation;
                    let stale = || epoch.load(Ordering::Acquire) != generation;
                    if stale() {
                        return;
                    }
                    let Layout { mut blocks, structured } = job.prepared;
                    let scope = (job.account.clone(), job.id.clone(), job.sender.clone());
                    if job.once && !grants.contains(&scope) {
                        if grants.len() >= 128 {
                            grants.pop_front();
                        }
                        grants.push_back(scope.clone());
                    }
                    let trusted = !denied.contains(&(job.account.clone(), job.sender.clone()))
                        && store
                            .pictures_allowed(&job.account, &job.sender, false)
                            .unwrap_or_else(|e| {
                                let error = crate::i18n::tr1("Could not read picture permission. {}", &e);
                                let _ =
                                    ui.upgrade_in_event_loop(move |ui| ui.set_status(error.into()));
                                false
                            });
                    let allowed = trusted || grants.contains(&scope);
                    let blocked = !allowed && blocks.iter().any(|b| https(&b.src));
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
                    let start = std::time::Instant::now();
                    per_message(|| {
                        for block in &mut blocks {
                            if stale() || start.elapsed() > Duration::from_secs(15) {
                                break;
                            }
                            if !block.src.is_empty() {
                                block.resolve(|src| {
                                    cache.load_with(&job.files, src, allowed, &job.account, || {
                                        let src = src.to_owned();
                                        network(stale, move || download(&src))
                                    })
                                });
                            }
                        }
                    });
                    if stale() {
                        return;
                    }
                    for b in &mut blocks {
                        b.failed |= allowed && b.pixels.is_none() && https(&b.src);
                    }
                    completed(blocked, blocks.iter().any(|b| b.failed));
                    // A CID can gain pixels without any change to the message HTML.
                    let version = version(&job.html, &blocks);
                    let current = epoch.clone();
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        if current.load(Ordering::Acquire) != generation {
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
                            ui.set_blocked_pictures(blocked);
                            ui.set_trusted_pictures(trusted);
                            ui.set_known_sender(!job.sender.is_empty());
                            install(w, &ui, version, structured, blocks);
                        });
                    });
                }));
                if outcome.is_err() {
                    completed(false, true);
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
        self.changes
            .send((account, sender, allow))
            .map_err(|_| crate::i18n::tr("Picture worker unavailable."))?;
        let _ = self.wake.try_send(());
        Ok(())
    }
    pub fn request(&self, job: Request) {
        *self.pending.lock().unwrap() = Some(job);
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
    fn sized_png(w: u32, h: u32) -> Vec<u8> {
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
            generation,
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
                generation: 0,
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
        for (content, structured) in [(table(35), true), (table(70), false), (deep, false)] {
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
            generation,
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
}
