//! Only the picture worker resolves image sources. It has a single replaceable
//! pending request, independent of the mailbox reader and the event loop.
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
    let img = image::DynamicImage::from_decoder(decoder)?;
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
    let bytes = if let Some(path) = path {
        use std::io::Read;
        let mut bytes = vec![];
        std::fs::File::open(path)?
            .take(BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        bytes
    } else {
        let img = arboard::Clipboard::new()?.get_image()?;
        dimensions(img.width.try_into()?, img.height.try_into()?)?;
        let mut png = Cursor::new(Vec::new());
        image::write_buffer_with_format(
            &mut png,
            &img.bytes,
            img.width as u32,
            img.height as u32,
            image::ExtendedColorType::Rgba8,
            ImageFormat::Png,
        )?;
        png.into_inner()
    };
    let (_, format) = decode(&bytes)?;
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
    if !matches!(url.scheme(), "https" | "http")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(6)))
        .build();
    let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), PublicOnly);
    let mut response = agent.get(url.as_str()).call().ok()?;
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
        .filter(|s| s.len() <= BYTES.div_ceil(3) * 4)
}

#[derive(Default)]
struct Cache(VecDeque<(String, Pixels)>);
impl Cache {
    fn load(&mut self, files: &Value, src: &str, allowed: bool, scope: &str) -> Option<Pixels> {
        use sha2::{Digest, Sha256};
        let embedded = src.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("cid:"));
        let (key, data) = if embedded {
            let data = cid(files, src)?;
            (format!("{:x}", Sha256::digest(data)), Some(data))
        } else if allowed {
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
            None => remote(src)?,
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
    src: String,
    pixels: Option<Pixels>,
}
impl Block {
    pub fn display(self) -> crate::BodyBlock {
        let text = slint::StyledText::from_markdown(&self.text)
            .unwrap_or_else(|_| slint::StyledText::from_plain_text(&self.text));
        crate::BodyBlock {
            text,
            picture: self
                .pixels
                .map(slint::Image::from_rgba8)
                .unwrap_or_default(),
            has_text: !self.text.is_empty(),
        }
    }
}
pub fn layout(html: &str) -> Option<Vec<Block>> {
    if !html.contains("<img ") || html.len() > crate::rich::MAX_LEN {
        return None;
    }
    let mut blocks = vec![];
    let mut rest = html;
    let mut total = 0;
    loop {
        let (before, src) = if let Some((prefix, tail)) =
            rest.split_once("<img ").filter(|_| blocks.len() < COUNT)
        {
            let (attrs, after) = tail.split_once('>')?;
            rest = after;
            (
                prefix,
                crate::rich::attribute(attrs, "src").unwrap_or_default(),
            )
        } else {
            (rest, String::new())
        };
        let text = crate::rich::markdown(before).unwrap_or_else(|| crate::rich::plain(before));
        total += text.len();
        if total > crate::rich::MAX_LEN || text.matches('\n').count() > crate::rich::MAX_LINES {
            return None;
        }
        let done = src.is_empty();
        blocks.push(Block {
            text,
            src,
            pixels: None,
        });
        if done {
            break;
        }
    }
    Some(blocks)
}

/// Compose previews share the bounded decoder, but can never access the network.
pub fn preview(html: &str, files: &Value) -> Vec<Block> {
    let mut blocks = layout(html).unwrap_or_else(|| {
        vec![Block {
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

pub struct Request {
    pub account: String,
    pub id: String,
    pub sender: String,
    pub always: bool,
    pub once: bool,
    pub html: String,
    pub files: Value,
    pub generation: u64,
}
pub struct Worker {
    pending: Arc<Mutex<Option<Request>>>,
    wake: mpsc::SyncSender<()>,
}
impl Worker {
    pub fn new(store: Arc<Store>, ui: slint::Weak<Desktop>, epoch: Arc<AtomicU64>) -> Self {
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
                if job.once && !grants.contains(&scope) {
                    if grants.len() >= 128 {
                        grants.pop_front();
                    }
                    grants.push_back(scope.clone());
                }
                let allowed = (!job.always && grants.contains(&scope))
                    || store
                        .pictures_allowed(&job.account, &job.sender, job.always)
                        .unwrap_or(false);
                let blocked = !allowed
                    && blocks
                        .iter()
                        .any(|b| b.src.to_ascii_lowercase().starts_with("http"));
                if job.files.is_null()
                    && blocks
                        .iter()
                        .any(|b| b.src.to_ascii_lowercase().starts_with("cid:"))
                    && !stale()
                {
                    if let Ok(files) = crate::jobs::inline_pictures(&store, &job.account, &job.id) {
                        job.files = files
                    }
                }
                let start = std::time::Instant::now();
                for block in &mut blocks {
                    if stale() || start.elapsed() > Duration::from_secs(15) {
                        break;
                    }
                    if !block.src.is_empty() {
                        block.pixels = cache.load(&job.files, &block.src, allowed, &job.account);
                    }
                }
                if stale() {
                    continue;
                }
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
                        ui.set_known_sender(!job.sender.is_empty());
                        if blocks.iter().any(|b| b.pixels.is_some()) {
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
        let files =
            json!([{"contentId":"<hero@example.test>","isInline":true,"contentBytes":data}]);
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
        for bad in [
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
        tiny[6..10].copy_from_slice(&[255; 4]);
        assert!(decode(&tiny).is_err());
    }
}
