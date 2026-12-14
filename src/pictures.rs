//! Only the picture worker resolves image sources. It has a single replaceable
//! pending request, independent of the mailbox reader and the event loop.
mod clipboard;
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
        return Err("Picture exceeds 8192 pixels per side or 12 megapixels.".into());
    }
    Ok(())
}

// Extended WebP can hide a much larger VP8 frame inside a small VP8X
// canvas. Accept only a single simple bitstream, including its RIFF padding.
fn simple_webp(bytes: &[u8]) -> Result<()> {
    let header = bytes.get(..20).ok_or("Truncated WebP")?;
    let size = u32::from_le_bytes(header[16..20].try_into()?) as usize;
    if u32::from_le_bytes(header[4..8].try_into()?) as usize != bytes.len() - 8
        || size > BYTES
        || size.next_multiple_of(2) != bytes.len() - 20
    {
        return Err("Invalid WebP length.".into());
    }
    let frame = &bytes[20..20 + size];
    match &header[12..16] {
        b"VP8 " if frame.len() >= 10 && frame[0] & 1 == 0 && frame[3..6] == [157, 1, 42] => {
            dimensions(
                u16::from_le_bytes(frame[6..8].try_into()?) as u32 & 0x3fff,
                u16::from_le_bytes(frame[8..10].try_into()?) as u32 & 0x3fff,
            )
        }
        _ => Err("Use a simple lossy WebP or PNG picture.".into()),
    }
}

// A GIF's screen can be 1x1 while its first frame, the one decoded, is far
// larger: only frames that fit inside a screen within limits are accepted.
fn gif_frame(bytes: &[u8]) -> Result<()> {
    const BAD: &str = "Invalid GIF.";
    let u16_at = |i: usize| -> Result<u32> {
        Ok(u32::from(u16::from_le_bytes(bytes.get(i..i + 2).ok_or(BAD)?.try_into()?)))
    };
    let (w, h) = (u16_at(6)?, u16_at(8)?);
    dimensions(w, h)?;
    let packed = *bytes.get(10).ok_or(BAD)?;
    let mut i = 13;
    if packed & 0x80 != 0 {
        i += 3 << ((packed & 7) + 1);
    }
    loop {
        match *bytes.get(i).ok_or(BAD)? {
            0x21 => {
                // Extension: label, then sub-blocks until an empty one.
                i += 2;
                loop {
                    let n = usize::from(*bytes.get(i).ok_or(BAD)?);
                    i += 1 + n;
                    if n == 0 {
                        break;
                    }
                }
            }
            0x2c => {
                let (left, top, fw, fh) = (u16_at(i + 1)?, u16_at(i + 3)?, u16_at(i + 5)?, u16_at(i + 7)?);
                if fw == 0 || fh == 0 || left + fw > w || top + fh > h {
                    return Err("GIF frame lies outside its picture.".into());
                }
                return Ok(());
            }
            _ => return Err(BAD.into()),
        }
    }
}

fn read_image(bytes: &[u8], format: ImageFormat) -> Result<image::DynamicImage> {
    if bytes.len() > BYTES {
        return Err("Picture exceeds 8 MB.".into());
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
        return Err("This message's pictures are too large to show.".into());
    }
    PIXELS_LEFT.with(|p| p.set(left - needed));
    if decoder.total_bytes() > 96 << 20 {
        return Err("Picture is too large.".into());
    }
    Ok(image::DynamicImage::from_decoder(decoder)?)
}

fn decode(bytes: &[u8]) -> Result<(Pixels, ImageFormat)> {
    if bytes.len() > BYTES {
        return Err("Pictures must be 8 MB or smaller.".into());
    }
    let format = image::guess_format(bytes)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return Err("Choose a PNG, JPEG, GIF or WebP picture.".into());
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
        .map_err(|_| "Could not insert picture.".to_owned())?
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
struct Cache(VecDeque<(String, Pixels)>);
impl Cache {
    fn load(&mut self, files: &Value, src: &str, allowed: bool, scope: &str) -> Option<Pixels> {
        self.load_with(files, src, allowed, scope, || remote(src))
    }
    fn load_with(
        &mut self,
        files: &Value,
        src: &str,
        allowed: bool,
        scope: &str,
        download: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<Pixels> {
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
        let (pixels, _) = decode(&bytes).ok()?;
        if self.0.len() >= COUNT {
            self.0.pop_front();
        }
        self.0.push_back((key, pixels.clone()));
        Some(pixels)
    }
}

pub struct Block {
    text: String,
    is_markdown: bool,
    src: String,
    pixels: Option<Pixels>,
    font_px: i32,
    failed: bool,
    label: String,
}
impl Block {
    fn resolve(&mut self, load: impl FnOnce(&str) -> Option<Pixels>) {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load(&self.src))) {
            Ok(pixels) => self.pixels = pixels,
            // A local (cid: or data:) picture cannot be retried over HTTPS.
            Err(_) => self.failed = https(&self.src),
        }
    }

    pub fn display(self) -> crate::BodyBlock {
        let text = self
            .is_markdown
            .then(|| slint::StyledText::from_markdown(&self.text).ok())
            .flatten()
            .unwrap_or_else(|| slint::StyledText::from_plain_text(&self.text));
        crate::BodyBlock {
            text,
            picture: self
                .pixels
                .map(slint::Image::from_rgba8)
                .unwrap_or_default(),
            has_text: !self.text.is_empty(),
            label: self.label.into(),
            font_px: self.font_px,
            failed: self.failed,
        }
    }
    pub fn plain(text: String) -> Self {
        Self {
            label: text.clone(),
            text,
            font_px: 14,
            failed: false,
            is_markdown: false,
            src: String::new(),
            pixels: None,
        }
    }
    #[cfg(test)]
    pub fn has_picture(&self) -> bool {
        self.pixels.is_some()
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
pub fn layout(html: &str) -> Option<Vec<Block>> {
    split_blocks(html, false)
}

// Slint 1.19 supports one base size per StyledText. Split preview runs
// at size changes, retaining the open emphasis/link stack on each side.
fn split_blocks(html: &str, preview: bool) -> Option<Vec<Block>> {
    if html.len() > HTML_LIMIT {
        return None;
    }
    let mut stack: Vec<(String, String)> = vec![];
    let mut part = String::new();
    let mut parts = vec![];
    let mut sizes = vec![14];
    let mut images = 0;
    let mut deep = false;
    tokens(html, |token| {
        if deep {
            return;
        }
        match token {
            Token::CharacterTokens(t) => {
                part.push_str(&t.replace('&', "&amp;").replace('<', "&lt;"))
            }
            Token::TagToken(tag) => {
                let name = &*tag.name;
                let resize = preview && name == "font";
                let picture = source(&tag).filter(|_| images < COUNT);
                if resize || picture.is_some() {
                    if parts.len() >= 128 {
                        deep = true;
                        return;
                    }
                    for (n, _) in stack.iter().rev() {
                        part.push_str(&format!("</{n}>"));
                    }
                    parts.push((
                        std::mem::take(&mut part),
                        picture.unwrap_or_default().to_owned(),
                        *sizes.last().unwrap(),
                    ));
                    for (_, open) in &stack {
                        part.push_str(open);
                    }
                    if resize {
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
                    open.push('>');
                    part.push_str(&open);
                    if !matches!(name, "br" | "hr") {
                        stack.push((name.to_owned(), open));
                        deep = stack.len() > 128;
                    }
                } else {
                    part.push_str(&format!("</{name}>"));
                    stack.pop();
                }
            }
            _ => {}
        }
    });
    if deep || parts.is_empty() {
        return None;
    }
    parts.push((part, String::new(), *sizes.last().unwrap()));
    let (mut bytes, mut lines) = (0, 0);
    let mut blocks = vec![];
    for (fragment, src, font_px) in parts {
        let markdown = crate::rich::markdown(&fragment);
        let is_markdown = markdown.is_some();
        let text = markdown.unwrap_or_else(|| crate::rich::plain(&fragment));
        if preview && text.is_empty() && src.is_empty() {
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
        blocks.push(Block {
            label: crate::rich::plain(&fragment),
            failed: false,
            font_px,
            text,
            is_markdown,
            src,
            pixels: None,
        });
    }
    Some(blocks)
}

/// Compose previews share the bounded decoder, but can never access the network.
pub fn preview(html: &str, files: &Value) -> Vec<Block> {
    if html.trim().is_empty() {
        return vec![];
    }
    let mut blocks = split_blocks(html, true)
        .or_else(|| layout(html))
        .unwrap_or_else(|| {
            vec![Block {
                label: String::new(),
                font_px: 14,
                failed: false,
                is_markdown: true,
                text: crate::rich::markdown(html).unwrap_or_else(|| "Preview too long.".into()),
                src: String::new(),
                pixels: None,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockReason {
    Junk,
    BlockedSender,
    AuthFailure,
    DisplayNameImpersonation,
    LinkDomainMismatch,
    ProviderSpamFlag,
    AskBeforeDownloading,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Block(BlockReason),
}

#[derive(Clone, Debug, Default)]
pub struct PolicyInput {
    pub account: String,
    pub sender: String,
    pub from_name: String,
    pub folder: String,
    pub folder_role: String,
    pub html: String,
    pub is_junk: bool,
    pub auth_results: Vec<String>,
    pub spam_flag: Option<String>,
    pub exchange_scl: Option<i64>,
    pub labels: Vec<String>,
    pub once: bool,
    pub sender_blocked: bool,
    pub ask_before_downloading: bool,
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn policy_input_from_record(
    account: &str,
    record: &Value,
    folder_role: &str,
    html: &str,
) -> PolicyInput {
    match record.as_object() {
        Some(map) => policy_input_from_map(account, map, folder_role, html),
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
    folder_role: &str,
    html: &str,
) -> PolicyInput {
    let sender = fields
        .get("from")
        .and_then(|v| v.pointer("/emailAddress/address"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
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
    let mut auth_results = Vec::new();
    let mut spam_flag: Option<String> = fields
        .get("spamFlag")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut exchange_scl: Option<i64> = fields.get("exchangeScl").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    });

    if let Some(arr) = fields.get("authResults").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                auth_results.push(s.to_owned());
            }
        }
    } else if let Some(s) = fields
        .get("authResults")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        auth_results.push(s.to_owned());
    }

    let mut visit_header = |name: &str, val: &str| {
        let val = val.trim();
        if val.is_empty() {
            return;
        }
        if name.eq_ignore_ascii_case("Authentication-Results")
            || name.eq_ignore_ascii_case("ARC-Authentication-Results")
        {
            if auth_results.len() < 16 {
                auth_results.push(val.to_owned());
            }
        } else if name.eq_ignore_ascii_case("X-Spam-Flag") && spam_flag.is_none() {
            spam_flag = Some(val.to_owned());
        } else if name.eq_ignore_ascii_case("X-MS-Exchange-Organization-SCL")
            && exchange_scl.is_none()
        {
            exchange_scl = val.parse::<i64>().ok();
        }
    };

    if let Some(headers) = fields
        .get("internetMessageHeaders")
        .and_then(Value::as_array)
    {
        for h in headers {
            if let (Some(n), Some(v)) = (h["name"].as_str(), h["value"].as_str()) {
                visit_header(n, v);
            }
        }
    }
    if let Some(headers) = fields.get("headers").and_then(Value::as_object) {
        for (name, v) in headers {
            match v {
                Value::String(s) => visit_header(name, s),
                Value::Array(arr) => {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            visit_header(name, s);
                        }
                    }
                }
                _ => {}
            }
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

    PolicyInput {
        account: account.to_owned(),
        sender,
        from_name,
        folder,
        folder_role: folder_role.to_owned(),
        html: html.to_owned(),
        is_junk,
        auth_results,
        spam_flag,
        exchange_scl,
        labels,
        once: false,
        sender_blocked: false,
        ask_before_downloading: false,
    }
}

pub fn is_junk_folder(folder: &str, role: &str) -> bool {
    if role.eq_ignore_ascii_case("junk") || role.eq_ignore_ascii_case("spam") {
        return true;
    }
    matches!(
        folder.trim().to_ascii_lowercase().as_str(),
        "junk" | "junkemail" | "junk email" | "spam" | "[gmail]/spam" | "[gmail]/junk"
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

/// True if any Authentication-Results or ARC-Authentication-Results header
/// reports an explicit SPF, DKIM, or DMARC failure.
pub fn auth_results_failed(headers: &[String]) -> bool {
    for raw in headers {
        let clean = strip_rfc822_comments(raw);
        for clause in clean.split(';') {
            let clause = clause.trim();
            let Some((lhs, rhs)) = clause.split_once('=') else {
                continue;
            };
            let method = lhs.trim().to_ascii_lowercase();
            if !matches!(method.as_str(), "spf" | "dkim" | "dmarc") {
                continue;
            }
            let result: String = rhs
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
                .to_ascii_lowercase();
            if matches!(result.as_str(), "fail" | "hardfail") {
                return true;
            }
        }
    }
    false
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
    tld.len() >= 2 && tld.len() <= 24 && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

/// True if the From display name embeds an email address that differs from the
/// actual From address (a common phishing impersonation pattern).
pub fn display_name_impersonates(display_name: &str, sender_address: &str) -> bool {
    let actual = sender_address.trim().to_ascii_lowercase();
    if display_name.trim().is_empty() {
        return false;
    }
    for token in display_name.split(|c: char| {
        c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '"' | '\'')
    }) {
        let token = token.trim_matches(|c: char| matches!(c, '.' | '!' | '?'));
        let Some((local, domain)) = token.split_once('@') else {
            continue;
        };
        if local.is_empty() || domain.contains('@') {
            continue;
        }
        let local_ok = local.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&b)
        });
        if local_ok && valid_domain_labels(domain) {
            if token.to_ascii_lowercase() != actual {
                return true;
            }
        }
    }
    false
}

fn registrable_domain(host: &str) -> String {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let last2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    let multi_part_tld = matches!(
        last2.as_str(),
        "co.uk"
            | "org.uk"
            | "ac.uk"
            | "gov.uk"
            | "com.au"
            | "net.au"
            | "org.au"
            | "co.jp"
            | "ne.jp"
            | "or.jp"
            | "co.nz"
            | "com.br"
            | "com.mx"
            | "co.in"
            | "com.cn"
            | "co.za"
            | "co.kr"
            | "com.sg"
            | "com.hk"
            | "com.tr"
            | "com.ar"
            | "com.eg"
            | "com.sa"
            | "co.il"
            | "com.tw"
            | "com.ua"
            | "com.pl"
            | "com.my"
            | "com.ph"
            | "co.th"
            | "com.vn"
            | "co.id"
            | "com.ng"
            | "co.ke"
    );
    let take = if multi_part_tld && labels.len() >= 3 { 3 } else { 2 };
    labels[labels.len() - take..].join(".")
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

fn is_known_tld(tld: &str) -> bool {
    if tld.len() == 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return !matches!(tld, "rs" | "py" | "js" | "ts" | "md" | "gz" | "7z");
    }
    matches!(
        tld,
        "com" | "org" | "net" | "edu" | "gov" | "mil" | "int" | "info" | "biz"
            | "app" | "dev" | "cloud" | "bank" | "pay" | "shop" | "site" | "online"
            | "store" | "tech" | "mail" | "email" | "news" | "blog" | "live" | "pro"
            | "xyz" | "top" | "vip" | "win" | "link" | "click" | "support" | "security"
            | "test" | "example" | "invalid" | "localhost" | "aero" | "coop" | "museum"
            | "name" | "mobi" | "jobs" | "travel" | "asia" | "cat" | "tel" | "post"
    )
}

fn extract_hosts_from_link_text(text: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for raw in text.split_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';' | '"' | '\'' | '!' | '?')
        });
        let tok = tok.trim_end_matches('.');
        if tok.is_empty() {
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            if let Ok(u) = url::Url::parse(tok) {
                if let Some(h) = u.host_str() {
                    hosts.push(h.to_ascii_lowercase());
                }
            }
            continue;
        }
        if lower.starts_with("www.") {
            if let Ok(u) = url::Url::parse(&format!("https://{tok}")) {
                if let Some(h) = u.host_str() {
                    hosts.push(h.to_ascii_lowercase());
                }
            }
            continue;
        }
        if tok.contains('@') || tok.contains("://") {
            continue;
        }
        let has_path = tok.contains('/');
        let host_part = tok
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .trim_end_matches(':');
        let host_lower = host_part.to_ascii_lowercase();
        if !valid_domain_labels(&host_lower) {
            continue;
        }
        let tld = host_lower.rsplit('.').next().unwrap_or("");
        if is_file_extension(tld) {
            continue;
        }
        if has_path || is_known_tld(tld) {
            hosts.push(host_lower);
        }
    }
    hosts
}

/// True if any HTML `<a>` tag's visible text displays a URL or domain whose
/// registrable domain does not match the `href` target domain.
pub fn link_domain_mismatch(html: &str) -> bool {
    if !html.to_ascii_lowercase().contains("<a") {
        return false;
    }
    let mut current_href_host: Option<String> = None;
    let mut link_text = String::new();
    let mut mismatch = false;
    tokens(html, |token| {
        if mismatch {
            return;
        }
        match token {
            Token::TagToken(tag) if &*tag.name == "a" => {
                if tag.kind == StartTag {
                    current_href_host = tag
                        .attrs
                        .iter()
                        .find(|a| &*a.name.local == "href")
                        .and_then(|a| url::Url::parse(&a.value).ok())
                        .filter(|u| matches!(u.scheme(), "http" | "https"))
                        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()));
                    link_text.clear();
                } else {
                    if let Some(href_host) = current_href_host.take() {
                        let href_dom = registrable_domain(&href_host);
                        for shown_host in extract_hosts_from_link_text(&link_text) {
                            if registrable_domain(&shown_host) != href_dom {
                                mismatch = true;
                                break;
                            }
                        }
                    }
                    link_text.clear();
                }
            }
            Token::CharacterTokens(t) if current_href_host.is_some() => {
                if link_text.len() < 2048 {
                    link_text.push_str(&t);
                }
            }
            _ => {}
        }
    });
    mismatch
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
    labels.iter().any(|l| {
        matches!(
            l.trim().to_ascii_lowercase().as_str(),
            "\\junk" | "$junk" | "junk" | "spam"
        )
    })
}

/// Evaluates whether remote HTTPS pictures should load automatically or be
/// blocked for this message.
///
/// `trusted_sender` is the extension hook for trusted-sender sources (explicitly
/// allowed senders, user contacts, sent-to correspondents, and future synced
/// safe-senders lists).
pub fn decide_pictures(
    input: &PolicyInput,
    trusted_sender: impl FnOnce(&str, &str) -> bool,
) -> Decision {
    if input.once {
        return Decision::Allow;
    }
    if input.is_junk || is_junk_folder(&input.folder, &input.folder_role) {
        return Decision::Block(BlockReason::Junk);
    }
    if input.sender_blocked {
        return Decision::Block(BlockReason::BlockedSender);
    }
    if auth_results_failed(&input.auth_results) {
        return Decision::Block(BlockReason::AuthFailure);
    }
    if display_name_impersonates(&input.from_name, &input.sender) {
        return Decision::Block(BlockReason::DisplayNameImpersonation);
    }
    if link_domain_mismatch(&input.html) {
        return Decision::Block(BlockReason::LinkDomainMismatch);
    }
    if has_provider_spam_flag(
        input.spam_flag.as_deref(),
        input.exchange_scl,
        &input.labels,
    ) {
        return Decision::Block(BlockReason::ProviderSpamFlag);
    }
    if input.ask_before_downloading {
        if trusted_sender(&input.account, &input.sender) {
            return Decision::Allow;
        }
        return Decision::Block(BlockReason::AskBeforeDownloading);
    }
    Decision::Allow
}

pub struct Request {
    pub account: String,
    pub id: String,
    pub sender: String,
    pub once: bool,
    pub html: String,
    pub files: Value,
    pub policy: PolicyInput,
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
                        Ok(_) => "Check the sender address or the 1024-sender limit.".to_owned(),
                        Err(e) => e.to_string(),
                    };
                    if !allow {
                        denied.insert(key);
                    }
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        ui.set_status(format!("Could not save picture permission. {error}").into());
                    });
                }
                let Some(mut job) = job else { continue };
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let generation = job.generation;
                    let stale = || epoch.load(Ordering::Acquire) != generation;
                    if stale() {
                        return;
                    }
                    let Some(mut blocks) = layout(&job.html) else {
                        return;
                    };
                    let scope = (job.account.clone(), job.id.clone(), job.sender.clone());
                    if job.once && !grants.contains(&scope) {
                        if grants.len() >= 128 {
                            grants.pop_front();
                        }
                        grants.push_back(scope.clone());
                    }
                    let mut read_error = None::<String>;
                    let mut report_err = |e: Box<dyn std::error::Error>| {
                        if read_error.is_none() {
                            read_error = Some(format!("Could not read picture permission. {e}"));
                        }
                    };
                    let explicitly_allowed = !denied.contains(&(job.account.clone(), job.sender.clone()))
                        && store
                            .pictures_allowed(&job.account, &job.sender, false)
                            .unwrap_or_else(|e| {
                                report_err(e);
                                false
                            });
                    let sender_blocked = denied.contains(&(job.account.clone(), job.sender.clone()))
                        || store
                            .is_blocked_sender(&job.account, &job.sender)
                            .unwrap_or_else(|e| {
                                report_err(e);
                                true
                            })
                        || store
                            .is_picture_blocked(&job.account, &job.sender)
                            .unwrap_or_else(|e| {
                                report_err(e);
                                true
                            });
                    let ask_before = store.ask_before_pictures().unwrap_or_else(|e| {
                        report_err(e);
                        true
                    });
                    let mut policy = job.policy.clone();
                    policy.account = job.account.clone();
                    policy.sender = job.sender.clone();
                    if policy.html.is_empty() {
                        policy.html = job.html.clone();
                    }
                    policy.once = grants.contains(&scope);
                    policy.sender_blocked = sender_blocked;
                    policy.ask_before_downloading = ask_before;
                    let decision = decide_pictures(&policy, |acct, addr| {
                        !denied.contains(&(acct.to_owned(), addr.to_owned()))
                            && store.trusted_sender(acct, addr).unwrap_or_else(|e| {
                                report_err(e);
                                false
                            })
                    });
                    if let Some(error) = read_error {
                        let _ = ui.upgrade_in_event_loop(move |ui| ui.set_status(error.into()));
                    }
                    let allowed = matches!(decision, Decision::Allow);
                    let has_remote = blocks.iter().any(|b| https(&b.src));
                    let blocked = !allowed && has_remote;
                    let trusted = explicitly_allowed && allowed && has_remote;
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
                            ui.set_picture_sender(job.sender.into());
                            if blocks.iter().any(|b| b.pixels.is_some() || b.failed) {
                                ui.set_body_blocks(crate::workspace::model(
                                    blocks.into_iter().map(Block::display).collect(),
                                ));
                                ui.set_text_next(false);
                            }
                        });
                    });
                }));
                if outcome.is_err() {
                    completed(false, true);
                    let _ = ui.upgrade_in_event_loop(|ui| {
                        ui.set_status("Could not display picture.".into())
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
            .map_err(|_| "Picture worker unavailable.")?;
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
    fn png() -> Vec<u8> {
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
        let mut blocks = layout(&html).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "Before");
        assert_eq!(blocks[1].text, "After");
        let mut cache = Cache::default();
        let b = blocks.remove(0);
        let picture = cache.load(&files, &b.src, false, "").unwrap();
        assert_eq!((picture.width(), picture.height()), (1, 1));
        assert!(cache.load(&files, &b.src, false, "").is_some());
        assert_eq!(cache.0.len(), 1);
        assert!(cache.load(&Value::Null, &b.src, true, "").is_none());
        assert!(inline_id(&json!({"contentId":"bad\r\nBcc: x","isInline":true})).is_none());
    }
    #[test]
    fn blocked_remote_sources_cannot_use_network_or_cached_pixels() {
        let mut cache = Cache::default();
        let url = "https://example.test/beacon.png";
        let pixels = decode(&png()).unwrap().0;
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
        let mut blocks = layout(r#"<img src="https://x.test/a.png"><img src="cid:b"><img src="cid:c">"#).unwrap();
        blocks[0].resolve(|_| panic!("codec"));
        blocks[1].resolve(|_| Some(decode(&png()).unwrap().0));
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
        let request = |generation| Request {
            account: account.clone(),
            id: "m".into(),
            sender: "a@test".into(),
            once: false,
            html: r#"<img src="HTTPS://example.test/test">"#.into(),
            files: Value::Null,
            policy: PolicyInput::default(),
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
            worker.request(Request {
                account: "a".into(),
                id: "m".into(),
                sender: "a@test".into(),
                once,
                html: "<img src=\"https://example.test/beacon\">".into(),
                files: Value::Null,
                policy: PolicyInput::default(),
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
    fn newsletter_preserves_inline_context_and_aggregate_budget() {
        let html=format!("<blockquote><a href=\"https://example.test\"><b>Before<img src=\"cid:a\">After</b></a></blockquote>{}","<span></span>".repeat(6000));
        let parts = layout(&html).unwrap();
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
        let plain = layout(&literal).unwrap();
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
        assert_eq!(layout(&clean).unwrap()[0].src, src);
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
        let req = |generation, id: &str| Request {
            account: "a".into(),
            id: id.into(),
            sender: "a@test".into(),
            once: false,
            html: r#"<img src="https://example.test/beacon.png">"#.into(),
            files: Value::Null,
            policy: PolicyInput::default(),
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

    #[test]
    fn picture_policy_decisions_cover_all_rules() {
        let base = || PolicyInput {
            account: "acct".into(),
            sender: "alice@example.com".into(),
            from_name: "Alice Smith".into(),
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            html: r#"<p>Hello <a href="https://www.example.com/news">https://example.com/news</a></p><img src="https://cdn.example.com/pic.png">"#.into(),
            auth_results: vec![
                "mx.example.test; spf=pass smtp.mailfrom=alice@example.com; dkim=pass; dmarc=pass".into(),
            ],
            ..Default::default()
        };

        // 1. Normal Inbox message loads automatically by default.
        assert_eq!(decide_pictures(&base(), |_, _| false), Decision::Allow);

        // 2. Junk folder or classified as junk always blocks (even if trusted).
        for (folder, role, is_junk) in [
            ("junkemail", "junk", false),
            ("4", "junk", false),
            ("Spam", "spam", false),
            ("[Gmail]/Spam", "", false),
            ("inbox", "inbox", true),
        ] {
            let mut p = base();
            p.folder = folder.into();
            p.folder_role = role.into();
            p.is_junk = is_junk;
            assert_eq!(
                decide_pictures(&p, |_, _| true),
                Decision::Block(BlockReason::Junk),
                "folder={folder} role={role} is_junk={is_junk}"
            );
        }

        // 3. Blocked sender always blocks (even if trusted).
        let mut p = base();
        p.sender_blocked = true;
        assert_eq!(
            decide_pictures(&p, |_, _| true),
            Decision::Block(BlockReason::BlockedSender)
        );

        // 4. SPF / DKIM / DMARC failure in Authentication-Results or ARC blocks.
        for header in [
            "mx.test; spf=fail (sender IP) smtp.mailfrom=alice@example.com; dkim=pass; dmarc=pass",
            "mx.test; spf=hardfail; dkim=pass; dmarc=pass",
            "mx.test; spf=pass; dkim=fail header.i=@example.com; dmarc=pass",
            "i=1; mx.test; spf=pass; dkim=pass; dmarc=fail (p=REJECT) header.from=example.com",
        ] {
            let mut p = base();
            p.auth_results = vec![header.into()];
            assert_eq!(
                decide_pictures(&p, |_, _| true),
                Decision::Block(BlockReason::AuthFailure),
                "{header}"
            );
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

        let mut gmail_junk = base();
        gmail_junk.labels = vec!["\\Inbox".into(), "\\Junk".into()];
        assert_eq!(
            decide_pictures(&gmail_junk, |_, _| true),
            Decision::Block(BlockReason::ProviderSpamFlag)
        );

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

        // 9. Explicit one-time consent allows downloading for that message.
        let mut once = base();
        once.folder_role = "junk".into();
        once.once = true;
        assert_eq!(decide_pictures(&once, |_, _| false), Decision::Allow);
    }

    #[test]
    fn store_trusted_sender_contacts_correspondents_blocked_and_worker_default_load() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider": "outlook",
                "homeId": "policy-test",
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
        // - Inbox default loads automatically (download called once).
        // - Junk never calls download.
        // - Blocked sender never calls download.
        // - Global ask-before-pictures ON blocks stranger, allows contact & sent-to.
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
            let mut policy = PolicyInput {
                account: account.clone(),
                sender: sender.into(),
                folder: folder.into(),
                folder_role: role.into(),
                html: html.clone(),
                ..Default::default()
            };
            policy.from_name = "Normal Sender".into();
            worker.request(Request {
                account: account.clone(),
                id: id.into(),
                sender: sender.into(),
                once: false,
                html,
                files: Value::Null,
                policy,
                generation: 0,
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
Authentication-Results: mx.test; spf=fail smtp.mailfrom=spoof@evil.test\r\n\
ARC-Authentication-Results: i=1; mx.test; dkim=fail\r\n\
X-Spam-Flag: YES\r\n\
X-MS-Exchange-Organization-SCL: 6\r\n\
Content-Type: text/html\r\n\r\n\
<p><a href=\"https://evil.test/pay\">https://company.com/pay</a><img src=\"https://evil.test/px.png\"></p>";
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-14T10:00:00+00:00").unwrap();
        let rec = crate::provider::mime::read(raw, when);
        let input = policy_input_from_record("a", &rec, "inbox", rec["html"].as_str().unwrap());
        assert_eq!(input.auth_results.len(), 2);
        assert_eq!(input.spam_flag.as_deref(), Some("YES"));
        assert_eq!(input.exchange_scl, Some(6));
        assert!(auth_results_failed(&input.auth_results));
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
}
