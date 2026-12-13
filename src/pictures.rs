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
        b"VP8L" if frame.len() >= 5 && frame[0] == 47 => {
            let bits = u32::from_le_bytes(frame[1..5].try_into()?);
            dimensions((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
        }
        _ => Err("Use a simple, non-extended WebP or PNG picture.".into()),
    }
}

fn read_image(bytes: &[u8], format: ImageFormat) -> Result<image::DynamicImage> {
    if bytes.len() > BYTES {
        return Err("Picture exceeds 8 MB.".into());
    }
    if format == ImageFormat::WebP {
        simple_webp(bytes)?;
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
        let (key, data) = if embedded {
            let data = cid(files, src)?;
            (format!("{:x}", Sha256::digest(data)), Some(data))
        } else if allowed
            && src
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        {
            (format!("{scope}:{src}"), None)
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
    for b in &mut blocks {
        if !b.src.is_empty() {
            b.pixels = cache.load(files, &b.src, false, "");
        }
    }
    blocks
}

#[derive(Clone, Copy, PartialEq)]
pub enum Consent {
    Once,
    Always,
    Revoke,
}
pub struct Request {
    pub account: String,
    pub id: String,
    pub sender: String,
    pub consent: Option<Consent>,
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
pub struct Worker {
    pending: Arc<Mutex<Option<Request>>>,
    wake: mpsc::SyncSender<()>,
}
impl Worker {
    pub fn new(store: Arc<Store>, ui: slint::Weak<Desktop>, epoch: Arc<AtomicU64>) -> Self {
        Self::start(store, ui, epoch, remote, |_, _| {})
    }
    fn start(
        store: Arc<Store>,
        ui: slint::Weak<Desktop>,
        epoch: Arc<AtomicU64>,
        download: fn(&str) -> Option<Vec<u8>>,
        completed: impl Fn(bool, bool) + Send + 'static,
    ) -> Self {
        let pending = Arc::new(Mutex::new(None::<Request>));
        let next = pending.clone();
        let (wake, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut cache = Cache::default();
            // Remember a message grant for this session only. Bind it to the
            // sender and mailbox as well as the local message identifier.
            let mut grants = VecDeque::new();
            while rx.recv().is_ok() {
                let job = next.lock().unwrap().take();
                let Some(mut job) = job else { continue };
                let generation = job.generation;
                let stale = || epoch.load(Ordering::Acquire) != generation;
                if stale() {
                    continue;
                }
                let Some(mut blocks) = layout(&job.html) else {
                    continue;
                };
                let scope = (job.account.clone(), job.id.clone(), job.sender.clone());
                if job.consent == Some(Consent::Revoke) {
                    grants.retain(|(a, _, s)| a != &job.account || s != &job.sender);
                }
                if job.consent == Some(Consent::Once) && !grants.contains(&scope) {
                    if grants.len() >= 128 {
                        grants.pop_front();
                    }
                    grants.push_back(scope.clone());
                }
                let trusted = match job.consent {
                    Some(Consent::Revoke) => {
                        store.picture_permission(&job.account, &job.sender, Some(false))
                    }
                    other => store.pictures_allowed(
                        &job.account,
                        &job.sender,
                        other == Some(Consent::Always),
                    ),
                }
                .unwrap_or(false);
                let allowed = trusted || grants.contains(&scope);
                let blocked = !allowed
                    && blocks
                        .iter()
                        .any(|b| b.src.to_ascii_lowercase().starts_with("http"));
                // Old Outlook attachment caches may predate Content-ID.
                if blocks.iter().any(|b| {
                    b.src
                        .get(..4)
                        .is_some_and(|p| p.eq_ignore_ascii_case("cid:"))
                        && cid(&job.files, &b.src).is_none()
                }) && !stale()
                {
                    let (store, account, id) = (store.clone(), job.account.clone(), job.id.clone());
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
                for block in &mut blocks {
                    if stale() || start.elapsed() > Duration::from_secs(15) {
                        break;
                    }
                    if !block.src.is_empty() {
                        block.pixels =
                            cache.load_with(&job.files, &block.src, allowed, &job.account, || {
                                let src = block.src.clone();
                                network(stale, move || download(&src))
                            });
                    }
                }
                if stale() {
                    continue;
                }
                for b in &mut blocks {
                    b.failed = allowed
                        && b.pixels.is_none()
                        && b.src.to_ascii_lowercase().starts_with("http");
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
                        {
                            return;
                        }
                        ui.set_blocked_pictures(blocked);
                        ui.set_trusted_pictures(trusted);
                        ui.set_known_sender(!job.sender.is_empty());
                        if blocks.iter().any(|b| b.pixels.is_some() || b.failed) {
                            ui.set_body_blocks(crate::workspace::model(
                                blocks.into_iter().map(Block::display).collect(),
                            ));
                            ui.set_text_next(false);
                        }
                    });
                });
            }
        });
        Self { pending, wake }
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
    fn worker_requires_consent_before_http() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let (tx, rx) = mpsc::channel();
        let worker = Worker::start(
            store,
            Default::default(),
            Arc::new(AtomicU64::new(0)),
            |_| {
                CALLS.fetch_add(1, Ordering::Relaxed);
                None
            },
            move |blocked, failed| tx.send((blocked, failed)).unwrap(),
        );
        for (consent, calls) in [
            (None, 0),
            (Some(Consent::Once), 1),
            (Some(Consent::Once), 2),
            (Some(Consent::Revoke), 2),
        ] {
            worker.request(Request {
                account: "a".into(),
                id: "m".into(),
                sender: "a@test".into(),
                consent,
                html: "<img src=\"https://example.test/beacon\">".into(),
                files: Value::Null,
                generation: 0,
            });
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                (
                    consent != Some(Consent::Once),
                    consent == Some(Consent::Once)
                )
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
            assert!(decode(&bytes).is_ok());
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
}
