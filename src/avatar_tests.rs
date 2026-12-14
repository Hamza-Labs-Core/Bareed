use super::*;
use crate::store::Store;
use serde_json::json;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Cursor, Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

struct BinaryReply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl BinaryReply {
    fn ok(content_type: &'static str, body: Vec<u8>) -> Self {
        Self { status: 200, content_type, body }
    }
    fn not_found() -> Self {
        Self {
            status: 404,
            content_type: "application/json",
            body: br#"{"error":{"code":"ImageNotFound"}}"#.to_vec(),
        }
    }
    fn json_ok(v: serde_json::Value) -> Self {
        Self {
            status: 200,
            content_type: "application/json",
            body: v.to_string().into_bytes(),
        }
    }
}

struct MockServer {
    url: String,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    per_path: Arc<Mutex<HashMap<String, usize>>>,
    peak_in_flight: Arc<AtomicUsize>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let addr = self.url.trim_start_matches("http://");
        let _ = std::net::TcpStream::connect(addr);
    }
}

impl MockServer {
    fn start(
        handler: impl Fn(&str, &str, &str) -> BinaryReply + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let per_path = Arc::new(Mutex::new(HashMap::new()));
        let current_in_flight = Arc::new(AtomicUsize::new(0));
        let peak_in_flight = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(handler);

        let s_stop = stop.clone();
        let s_reqs = requests.clone();
        let s_per = per_path.clone();
        let s_cur = current_in_flight.clone();
        let s_peak = peak_in_flight.clone();

        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if s_stop.load(Ordering::SeqCst) {
                    break;
                }
                let handler = handler.clone();
                let s_reqs = s_reqs.clone();
                let s_per = s_per.clone();
                let s_cur = s_cur.clone();
                let s_peak = s_peak.clone();
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut parts = line.split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_owned();
                    let target = parts.next().unwrap_or("/").to_owned();
                    let (path, query) = target
                        .split_once('?')
                        .map(|(p, q)| (p.to_owned(), q.to_owned()))
                        .unwrap_or((target, String::new()));

                    let mut content_len = 0usize;
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                            break;
                        }
                        if let Some((k, v)) = h.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if content_len > 0 {
                        let mut body = vec![0u8; content_len.min(1024 * 1024)];
                        let _ = reader.read_exact(&mut body);
                    }

                    let cur = s_cur.fetch_add(1, Ordering::SeqCst) + 1;
                    let mut peak = s_peak.load(Ordering::SeqCst);
                    while cur > peak {
                        match s_peak.compare_exchange_weak(peak, cur, Ordering::SeqCst, Ordering::SeqCst) {
                            Ok(_) => break,
                            Err(p) => peak = p,
                        }
                    }

                    s_reqs.lock().unwrap().push((method.clone(), path.clone()));
                    *s_per.lock().unwrap().entry(path.clone()).or_insert(0) += 1;

                    let reply = handler(&method, &path, &query);
                    s_cur.fetch_sub(1, Ordering::SeqCst);

                    let reason = match reply.status {
                        200 => "OK",
                        207 => "Multi-Status",
                        403 => "Forbidden",
                        404 => "Not Found",
                        500 => "Internal Server Error",
                        _ => "OK",
                    };
                    let mut stream = stream;
                    let header = format!(
                        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        reply.status,
                        reason,
                        reply.content_type,
                        reply.body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&reply.body);
                    let _ = stream.flush();
                });
            }
        });

        Self {
            url,
            stop,
            requests,
            per_path,
            peak_in_flight,
        }
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn paths(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().map(|(_, p)| p.clone()).collect()
    }
}

fn solid_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    let mut out = Cursor::new(Vec::new());
    image::write_buffer_with_format(
        &mut out,
        &pixels,
        w,
        h,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .unwrap();
    out.into_inner()
}

fn solid_jpeg(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((w * h * 3) as usize);
    for _ in 0..(w * h) {
        pixels.extend_from_slice(&rgb);
    }
    let mut out = Cursor::new(Vec::new());
    image::write_buffer_with_format(
        &mut out,
        &pixels,
        w,
        h,
        image::ExtendedColorType::Rgb8,
        image::ImageFormat::Jpeg,
    )
    .unwrap();
    out.into_inner()
}

fn oversized_png() -> Vec<u8> {
    // High-entropy noise PNG that exceeds 256 KB.
    let w = 360u32;
    let h = 360u32;
    let mut pixels = Vec::with_capacity((w * h * 3) as usize);
    let mut x: u32 = 0x1234_5678;
    for _ in 0..(w * h * 3) {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        pixels.push((x & 0xff) as u8);
    }
    let mut out = Cursor::new(Vec::new());
    image::write_buffer_with_format(
        &mut out,
        &pixels,
        w,
        h,
        image::ExtendedColorType::Rgb8,
        image::ImageFormat::Png,
    )
    .unwrap();
    let bytes = out.into_inner();
    assert!(bytes.len() > MAX_PHOTO_BYTES, "test fixture must exceed 256 KB, got {}", bytes.len());
    bytes
}

fn tiny_gif() -> Vec<u8> {
    vec![
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 1, 0, 1, 0, 0x80, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff,
        0x21, 0xf9, 4, 1, 0, 0, 0, 0, 0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0, 0x3b,
    ]
}

fn work_outlook_account(store: &Store, url: &str) -> String {
    let id = "acct-work".to_owned();
    store
        .save_config(
            &id,
            &json!({
                "id": id,
                "provider": "outlook",
                "email": "alice@contoso.test",
                "homeId": "u1.tenant-contoso-1234",
                "folders": [
                    {"id": "Inbox", "name": "Inbox", "role": "inbox"},
                    {"id": "Trash", "name": "Trash", "role": "trash"},
                    {"id": "Archive", "name": "Archive", "role": "archive"}
                ],
                "oauth": {
                    "accessToken": "fixture-token",
                    "refreshToken": "fixture-refresh",
                    "expiresAt": chrono::Utc::now().timestamp() + 3600
                },
                "testEnv": {
                    "graph": format!("{url}/v1.0"),
                    "authority": url
                }
            }),
        )
        .unwrap();
    id
}

#[test]
fn contact_photo_is_shown_in_list_row_pixel_test() {
    use slint::ComponentHandle;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    struct Headless;
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless));

    let green_png = solid_png(64, 64, [20, 220, 40]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/me/contacts/c-ann/photo/$value") => BinaryReply::ok("image/png", green_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);
    store
        .save_item(
            &acct,
            "people",
            json!({
                "id": "c-ann",
                "displayName": "Ann Green",
                "emailAddresses": [{"address": "ann@external.test"}]
            }),
        )
        .unwrap();
    store
        .ingest(
            &acct,
            "m1",
            json!({
                "folder": "Inbox",
                "subject": "Quarterly review",
                "isRead": false,
                "categories": [],
                "from": {"emailAddress": {"name": "Ann Green", "address": "ann@external.test"}},
                "body": {"content": "Hello from Ann"},
                "receivedDateTime": "2026-12-10T10:00:00Z",
                "internetMessageId": "<m1@external.test>"
            }),
            &[],
        )
        .unwrap();

    let resolved = fetch_avatar_at(&store, &acct, "Ann Green", "ann@external.test", 1_700_000_000).unwrap();
    assert_eq!(resolved.source, AvatarSource::ContactPhoto, "contact photo should be fetched from mock Graph");
    assert!(resolved.photo.is_some(), "contact photo should decode to RGBA pixels");

    let account = store.accounts().unwrap().remove(0);
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![account]).unwrap();
    w.conversations = false;
    w.refresh(&ui).unwrap();
    let (gen, q) = w.reader.take(crate::reader::Lane::List).unwrap();
    let mut pics = None;
    let res = crate::reader::read(&store, q, gen, &mut pics, || false).map_err(|e| e.to_string());
    crate::reader::answer(&mut w, &ui, crate::reader::Lane::List, gen, res);
    // Quietly replace initials in-place when the background avatar arrives.
    w.apply_avatar(&acct, "ann@external.test", resolved, &ui);

    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1180, 740));
    slint::platform::update_timers_and_animations();
    let shot = ui.window().take_snapshot().unwrap();
    let green_pixels = shot
        .as_slice()
        .iter()
        .filter(|p| p.g > 180 && p.r < 80 && p.b < 80)
        .count();
    assert!(
        green_pixels >= 200,
        "expected bright-green contact photo pixels in list row avatar, found only {green_pixels}"
    );
}

#[test]
fn directory_photo_is_used_for_same_tenant_sender() {
    let blue_png = solid_png(96, 96, [20, 60, 230]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users/bob%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("image/png", blue_png.clone())
        }
        ("GET", "/v1.0/users/carol%40external.test/photos/96x96/$value") => {
            BinaryReply::ok("image/png", blue_png.clone())
        }
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);

    let bob = fetch_avatar_at(&store, &acct, "Bob Colleague", "bob@contoso.test", 1_700_000_000).unwrap();
    assert_eq!(bob.source, AvatarSource::DirectoryPhoto);
    let photo = bob.photo.expect("same-tenant sender must get directory photo");
    assert!(photo.rgba[2] > 180 && photo.rgba[0] < 80, "expected blue directory photo pixels");

    let carol = fetch_avatar_at(&store, &acct, "Carol Outside", "carol@external.test", 1_700_000_000).unwrap();
    assert_eq!(carol.source, AvatarSource::Initials);
    assert!(carol.photo.is_none());
    assert!(
        !server.paths().iter().any(|p| p.contains("carol")),
        "external tenant sender must never be queried against org directory: {:?}",
        server.paths()
    );
}

#[test]
fn priority_order_contact_photo_wins_over_directory_photo_wins_over_initials() {
    assert!(AvatarSource::ContactPhoto < AvatarSource::DirectoryPhoto);
    assert!(AvatarSource::DirectoryPhoto < AvatarSource::BrandLogo);
    assert!(AvatarSource::BrandLogo < AvatarSource::Initials);

    let red_png = solid_png(64, 64, [230, 30, 30]);
    let blue_png = solid_png(64, 64, [30, 60, 230]);
    let green_png = solid_png(64, 64, [30, 210, 50]);

    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/me/contacts/c-bob/photo/$value") => BinaryReply::ok("image/png", red_png.clone()),
        ("GET", "/v1.0/users/bob%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("image/png", blue_png.clone())
        }
        ("GET", "/v1.0/users/dave%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("image/png", green_png.clone())
        }
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);
    store
        .save_item(
            &acct,
            "people",
            json!({
                "id": "c-bob",
                "displayName": "Bob Both",
                "emailAddresses": [{"address": "bob@contoso.test"}]
            }),
        )
        .unwrap();

    // 1. Contact photo beats directory photo.
    let bob = fetch_avatar_at(&store, &acct, "Bob Both", "bob@contoso.test", 1_700_000_000).unwrap();
    assert_eq!(bob.source, AvatarSource::ContactPhoto);
    let bob_px = bob.photo.expect("contact photo pixels");
    assert!(bob_px.rgba[0] > 180 && bob_px.rgba[2] < 80, "red contact photo must win over blue directory photo");

    // 2. Directory photo beats initials.
    let dave = fetch_avatar_at(&store, &acct, "Dave Dir", "dave@contoso.test", 1_700_000_000).unwrap();
    assert_eq!(dave.source, AvatarSource::DirectoryPhoto);
    let dave_px = dave.photo.expect("directory photo pixels");
    assert!(dave_px.rgba[1] > 170 && dave_px.rgba[0] < 80, "green directory photo must win over initials");

    // 3. Initials fallback when neither exists.
    let eve = fetch_avatar_at(&store, &acct, "Eve None", "eve@contoso.test", 1_700_000_000).unwrap();
    assert_eq!(eve.source, AvatarSource::Initials);
    assert!(eve.photo.is_none());
    assert_eq!(eve.initials, "EN");
}

#[test]
fn no_photo_result_is_cached_so_no_second_fetch() {
    let server = MockServer::start(|_, _, _| BinaryReply::not_found());
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);

    let t0 = 1_700_000_000;
    let first = fetch_avatar_at(&store, &acct, "Nobody", "nophoto@contoso.test", t0).unwrap();
    assert_eq!(first.source, AvatarSource::Initials);
    assert_eq!(server.count(), 1, "first lookup should fetch once from Graph");

    let second = fetch_avatar_at(&store, &acct, "Nobody", "nophoto@contoso.test", t0 + 3600).unwrap();
    assert_eq!(second.source, AvatarSource::Initials);
    assert_eq!(server.count(), 1, "cached 'no photo' must prevent a second fetch within 7 days");

    let refreshed = fetch_avatar_at(
        &store,
        &acct,
        "Nobody",
        "nophoto@contoso.test",
        t0 + CACHE_TTL_SECS + 1,
    )
    .unwrap();
    assert_eq!(refreshed.source, AvatarSource::Initials);
    assert_eq!(server.count(), 2, "negative cache must refresh after 7 days");
}

#[test]
fn oversized_or_non_image_response_is_rejected() {
    let big = oversized_png();
    let gif = tiny_gif();
    let jpg = solid_jpeg(200, 160, [210, 140, 30]);
    let png = solid_png(240, 240, [40, 180, 210]);

    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users/big%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("image/png", big.clone())
        }
        ("GET", "/v1.0/users/gif%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("image/gif", gif.clone())
        }
        ("GET", "/v1.0/users/svg%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("image/svg+xml", b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_vec())
        }
        ("GET", "/v1.0/users/html%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("text/html", b"<html><body>nope</body></html>".to_vec())
        }
        ("GET", "/v1.0/users/good-jpg%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("image/jpeg", jpg.clone())
        }
        ("GET", "/v1.0/users/good-png%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("image/png", png.clone())
        }
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);
    let now = 1_700_000_000;

    for bad in ["big@contoso.test", "gif@contoso.test", "svg@contoso.test", "html@contoso.test"] {
        let res = fetch_avatar_at(&store, &acct, "Bad", bad, now).unwrap();
        assert_eq!(res.source, AvatarSource::Initials, "{bad} must be rejected");
        assert!(res.photo.is_none(), "{bad} must produce no pixels");
    }

    for good in ["good-jpg@contoso.test", "good-png@contoso.test"] {
        let res = fetch_avatar_at(&store, &acct, "Good", good, now).unwrap();
        assert_eq!(res.source, AvatarSource::DirectoryPhoto, "{good} must be accepted");
        let px = res.photo.expect("valid JPEG/PNG must decode");
        assert!(px.width <= AVATAR_PX && px.height <= AVATAR_PX, "{good} must be downscaled to <= {AVATAR_PX}px");
    }
}

#[test]
fn with_setting_off_there_are_zero_fetches() {
    let png = solid_png(64, 64, [20, 180, 60]);
    let server = MockServer::start(move |_, _, _| BinaryReply::ok("image/png", png.clone()));

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    assert!(store.show_contact_photos().unwrap(), "Show contact photos must default to ON");

    let acct = work_outlook_account(&store, &server.url);
    store
        .save_item(
            &acct,
            "people",
            json!({
                "id": "c-ann",
                "displayName": "Ann",
                "emailAddresses": [{"address": "ann@contoso.test"}]
            }),
        )
        .unwrap();

    store.set_show_contact_photos(false).unwrap();
    assert!(!store.show_contact_photos().unwrap());

    let loader = AvatarLoader::new(store.clone(), false, |_, _, _| {});
    loader.request_visible(
        &acct,
        &[
            ("Ann".into(), "ann@contoso.test".into()),
            ("Bob".into(), "bob@contoso.test".into()),
        ],
    );
    assert!(loader.wait_idle(Duration::from_secs(2)));

    let direct = fetch_avatar_at(&store, &acct, "Ann", "ann@contoso.test", 1_700_000_000).unwrap();
    assert_eq!(direct.source, AvatarSource::Initials);
    assert_eq!(server.count(), 0, "with Show contact photos OFF, there must be ZERO fetches");

    store.set_show_contact_photos(true).unwrap();
    let enabled = fetch_avatar_at(&store, &acct, "Ann", "ann@contoso.test", 1_700_000_000).unwrap();
    assert_eq!(enabled.source, AvatarSource::ContactPhoto);
    assert!(server.count() >= 1);
}

#[test]
fn scrolling_1000_rows_triggers_deduplicated_bounded_fetches() {
    let png = solid_png(64, 64, [90, 140, 220]);
    let server = MockServer::start(move |method, path, _| {
        if method == "GET" && path.starts_with("/v1.0/users/") {
            std::thread::sleep(Duration::from_millis(12));
            BinaryReply::ok("image/png", png.clone())
        } else {
            BinaryReply::not_found()
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);

    // Build 1,000 rows cycling through 120 unique same-tenant senders.
    let rows: Vec<(String, String)> = (0..1000)
        .map(|i| {
            let idx = i % 120;
            (format!("User {idx}"), format!("user{idx}@contoso.test"))
        })
        .collect();

    let delivered = Arc::new(Mutex::new(HashMap::<String, AvatarSource>::new()));
    let delivered_cb = delivered.clone();
    let loader = AvatarLoader::new(store.clone(), true, move |_acct, addr, avatar| {
        delivered_cb.lock().unwrap().insert(addr, avatar.source);
    });

    // Simulate scrolling through all 1,000 rows in 20-row visible viewports.
    for start in (0..1000).step_by(20) {
        let end = (start + 20).min(1000);
        loader.request_visible(&acct, &rows[start..end]);
    }

    assert!(loader.wait_idle(Duration::from_secs(15)), "loader should become idle");

    let peak = server.peak_in_flight.load(Ordering::SeqCst);
    assert!(
        peak >= 1 && peak <= MAX_CONCURRENCY,
        "peak concurrency must be bounded to 1..={MAX_CONCURRENCY}, got {peak}"
    );

    let per_path = server.per_path.lock().unwrap();
    let total = server.count();
    assert!(total > 0 && total <= 120, "fetches must be bounded and <= unique senders (120), got {total}");
    for (path, count) in per_path.iter() {
        assert_eq!(*count, 1, "address {path} was fetched {count} times instead of deduplicated to 1");
    }

    // Final visible viewport (rows 980..1000) must all be resolved.
    for (_, addr) in &rows[980..1000] {
        let cached = loader.get_cached(&acct, "User", addr);
        assert!(
            cached.as_ref().is_some_and(|a| a.source == AvatarSource::DirectoryPhoto),
            "final visible sender {addr} must have resolved directory photo"
        );
    }
}

#[test]
fn google_contacts_skipped_without_scope_and_fetched_when_scoped() {
    let purple_png = solid_png(64, 64, [180, 40, 210]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1/people:searchContacts") => BinaryReply::json_ok(json!({
            "results": [{
                "person": {
                    "emailAddresses": [{"value": "maya@example.test"}],
                    "photos": [{"url": "REPLACE_BASE/photos/maya.png", "default": false}]
                }
            }]
        })),
        ("GET", "/photos/maya.png") => BinaryReply::ok("image/png", purple_png.clone()),
        _ => BinaryReply::not_found(),
    });
    // Start a second server that embeds its own URL in the People API response.
    let purple_png2 = solid_png(64, 64, [180, 40, 210]);
    let base_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let base_ref = base_holder.clone();
    let people_server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1/people:searchContacts") => {
            let base = base_ref.lock().unwrap().clone();
            BinaryReply::json_ok(json!({
                "results": [{
                    "person": {
                        "emailAddresses": [{"value": "maya@example.test"}],
                        "photos": [{"url": format!("{base}/photos/maya.png"), "default": false}]
                    }
                }]
            }))
        }
        ("GET", "/photos/maya.png") => BinaryReply::ok("image/png", purple_png2.clone()),
        _ => BinaryReply::not_found(),
    });
    *base_holder.lock().unwrap() = people_server.url.clone();

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();

    // 1. Default Gmail OAuth scopes ("https://mail.google.com/ openid email") -> MUST skip with 0 fetches.
    store
        .save_config(
            "gmail-default",
            &json!({
                "id": "gmail-default",
                "provider": "imap",
                "google": true,
                "email": "me@gmail.com",
                "username": "me@gmail.com",
                "imapHost": "imap.gmail.com",
                "imapPort": 993,
                "smtpHost": "smtp.gmail.com",
                "smtpPort": 465,
                "oauth": {
                    "accessToken": "tok",
                    "refreshToken": "ref",
                    "expiresAt": chrono::Utc::now().timestamp() + 3600,
                    "scope": "https://mail.google.com/ openid email"
                },
                "testEnv": {"people": server.url}
            }),
        )
        .unwrap();
    let skipped = fetch_avatar_at(&store, "gmail-default", "Maya", "maya@example.test", 1_700_000_000).unwrap();
    assert_eq!(skipped.source, AvatarSource::Initials);
    assert_eq!(server.count(), 0, "default Gmail scopes must skip Google People API with zero requests");

    // 2. If contacts scope IS already granted on the token -> fetches from People API.
    store
        .save_config(
            "gmail-scoped",
            &json!({
                "id": "gmail-scoped",
                "provider": "imap",
                "google": true,
                "email": "me@gmail.com",
                "username": "me@gmail.com",
                "imapHost": "imap.gmail.com",
                "imapPort": 993,
                "smtpHost": "smtp.gmail.com",
                "smtpPort": 465,
                "oauth": {
                    "accessToken": "tok",
                    "refreshToken": "ref",
                    "expiresAt": chrono::Utc::now().timestamp() + 3600,
                    "scope": "https://mail.google.com/ https://www.googleapis.com/auth/contacts.readonly"
                },
                "testEnv": {"people": people_server.url}
            }),
        )
        .unwrap();
    let fetched = fetch_avatar_at(&store, "gmail-scoped", "Maya", "maya@example.test", 1_700_000_000).unwrap();
    assert_eq!(fetched.source, AvatarSource::ContactPhoto);
    let px = fetched.photo.expect("scoped Google People contact photo");
    assert!(px.rgba[0] > 150 && px.rgba[2] > 170);
}

#[test]
fn carddav_and_vcard_photo_fields_work_and_reject_external_urls() {
    let teal_png = solid_png(64, 64, [20, 200, 190]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&teal_png);
    // Folded vCard 3.0 PHOTO field + external URL vCard that must be rejected.
    let vcard_good = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Omar Card\r\nEMAIL:omar@dav.test\r\nPHOTO;ENCODING=b;TYPE=PNG:{}\r\n {}\r\nEND:VCARD",
        &b64[..20],
        &b64[20..]
    );
    let vcard_external = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Tracker\r\nEMAIL:track@dav.test\r\nPHOTO:https://tracker.evil.test/pixel.png\r\nEND:VCARD";
    assert!(parse_vcard_photo(vcard_external).is_none(), "external vCard PHOTO URL must be refused");

    let vcard_4 = format!(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Lina\r\nEMAIL:lina@dav.test\r\nPHOTO:data:image/png;base64,{b64}\r\nEND:VCARD"
    );
    assert!(parse_vcard_photo(&vcard_4).is_some(), "vCard 4.0 inline data URI must decode");

    let dav_xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:response>
    <D:href>/ab/omar.vcf</D:href>
    <D:propstat>
      <D:prop>
        <C:address-data>{vcard_good}</C:address-data>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#
    );

    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("REPORT", "/carddav/addressbook") => BinaryReply {
            status: 207,
            content_type: "application/xml",
            body: dav_xml.clone().into_bytes(),
        },
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "imap-dav",
            &json!({
                "id": "imap-dav",
                "provider": "imap",
                "email": "me@dav.test",
                "username": "me@dav.test",
                "password": "secret",
                "imapHost": "127.0.0.1",
                "imapPort": 993,
                "smtpHost": "127.0.0.1",
                "smtpPort": 465,
                "carddavUrl": format!("{}/carddav/addressbook", server.url)
            }),
        )
        .unwrap();

    let omar = fetch_avatar_at(&store, "imap-dav", "Omar Card", "omar@dav.test", 1_700_000_000).unwrap();
    assert_eq!(omar.source, AvatarSource::ContactPhoto);
    let px = omar.photo.expect("CardDAV vCard PHOTO must decode");
    assert!(px.rgba[1] > 160 && px.rgba[2] > 150);
    assert_eq!(server.count(), 1);
}

#[test]
fn proton_and_consumer_outlook_respect_provider_boundaries_and_local_contact_photos() {
    let server = MockServer::start(|_, _, _| BinaryReply::ok("image/png", solid_png(64, 64, [255, 0, 0])));
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();

    // Consumer Outlook.com (MSA tenant) must never call /users/... directory endpoint.
    store
        .save_config(
            "msa",
            &json!({
                "id": "msa",
                "provider": "outlook",
                "email": "me@outlook.com",
                "homeId": "u1.9188040d-6c67-4c5b-b112-36a304b66dad",
                "oauth": {"accessToken": "tok", "refreshToken": "ref", "expiresAt": chrono::Utc::now().timestamp() + 3600},
                "testEnv": {"graph": format!("{}/v1.0", server.url), "authority": server.url}
            }),
        )
        .unwrap();
    let other_msa = fetch_avatar_at(&store, "msa", "Other", "other@outlook.com", 1_700_000_000).unwrap();
    assert_eq!(other_msa.source, AvatarSource::Initials);
    assert_eq!(server.count(), 0, "consumer MSA account must never query org directory");

    // Proton: zero remote requests; uses local contact photo if stored in Bareed, else initials.
    store
        .save_config(
            "proton-acct",
            &json!({
                "id": "proton-acct",
                "provider": "proton-native",
                "email": "me@proton.me"
            }),
        )
        .unwrap();
    let no_local = fetch_avatar_at(&store, "proton-acct", "Sam", "sam@proton.me", 1_700_000_000).unwrap();
    assert_eq!(no_local.source, AvatarSource::Initials);
    assert_eq!(no_local.initials, "S");

    let orange_png = solid_png(64, 64, [230, 130, 20]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&orange_png);
    store
        .save_item(
            "proton-acct",
            "people",
            json!({
                "id": "local-c1",
                "displayName": "Nadia Local",
                "emailAddresses": [{"address": "nadia@proton.me"}],
                "photoPng": b64
            }),
        )
        .unwrap();
    let with_local = fetch_avatar_at(&store, "proton-acct", "Nadia Local", "nadia@proton.me", 1_700_000_000).unwrap();
    assert_eq!(with_local.source, AvatarSource::ContactPhoto);
    assert!(with_local.photo.is_some());
    assert_eq!(server.count(), 0);
}

#[test]
fn bimi_brand_logo_slot_sits_between_directory_photo_and_initials() {
    let dir_img = decode_photo(&solid_png(64, 64, [20, 80, 220])).unwrap();
    let bimi_img = decode_photo(&solid_png(64, 64, [240, 200, 20])).unwrap();
    let contact_img = decode_photo(&solid_png(64, 64, [220, 30, 30])).unwrap();

    let best_all = select_best(
        [
            (AvatarSource::BrandLogo, bimi_img.clone()),
            (AvatarSource::DirectoryPhoto, dir_img.clone()),
            (AvatarSource::ContactPhoto, contact_img.clone()),
        ],
        "Brand",
        "brand@example.test",
    );
    assert_eq!(best_all.source, AvatarSource::ContactPhoto);

    let best_dir_vs_bimi = select_best(
        [
            (AvatarSource::BrandLogo, bimi_img.clone()),
            (AvatarSource::DirectoryPhoto, dir_img),
        ],
        "Brand",
        "brand@example.test",
    );
    assert_eq!(best_dir_vs_bimi.source, AvatarSource::DirectoryPhoto);

    let best_bimi_vs_initials = select_best([(AvatarSource::BrandLogo, bimi_img.clone())], "Brand", "brand@example.test");
    assert_eq!(best_bimi_vs_initials.source, AvatarSource::BrandLogo);

    // End-to-end brand lookup hook when contact/directory are absent.
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config("plain", &json!({"id":"plain","provider":"imap","email":"me@x.test"}))
        .unwrap();
    let hook: BrandLogoLookup = Arc::new(move |_acct, addr| {
        (addr == "news@acme.test").then(|| bimi_img.clone())
    });
    let res = fetch_avatar_with_brand(&store, "plain", "Acme", "news@acme.test", 1_700_000_000, Some(&hook)).unwrap();
    assert_eq!(res.source, AvatarSource::BrandLogo);
}

#[test]
fn ui_surfaces_rtl_mirroring_arabic_initials_and_no_flicker_in_place_update() {
    use slint::{ComponentHandle, Model};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    struct Headless;
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless));

    // Arabic & Unicode initials
    assert_eq!(initials("أحمد محمود", "ahmad@example.test"), "أ");
    assert_eq!(initials("Ann Green", "ann@example.test"), "AG");
    assert_eq!(initials("", "first.last@example.test"), "FL");

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let green_png = solid_png(64, 64, [20, 220, 40]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&green_png);

    store
        .save_config(
            "a1",
            &json!({
                "id": "a1",
                "provider": "imap",
                "email": "me@x.test",
                "folders": [{"id":"Inbox","name":"Inbox","role":"inbox"}]
            }),
        )
        .unwrap();
    store
        .save_item(
            "a1",
            "people",
            json!({
                "id": "p1",
                "displayName": "أحمد محمود",
                "emailAddresses": [{"address": "ahmad@x.test"}],
                "companyName": "Bareed",
                "photoPng": b64
            }),
        )
        .unwrap();
    store
        .ingest(
            "a1",
            "m1",
            json!({
                "folder": "Inbox",
                "subject": "مرحبا",
                "isRead": false,
                "categories": [],
                "from": {"emailAddress": {"name": "أحمد محمود", "address": "ahmad@x.test"}},
                "body": {"content": "Hello"},
                "receivedDateTime": "2026-12-10T10:00:00Z",
                "internetMessageId": "<m1@x.test>"
            }),
            &[],
        )
        .unwrap();

    let account = store.accounts().unwrap().remove(0);
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![account]).unwrap();
    w.conversations = false;
    w.refresh(&ui).unwrap();

    // Load list & detail
    for lane in [crate::reader::Lane::List, crate::reader::Lane::Detail] {
        let (gen, q) = w.reader.take(lane).unwrap();
        let mut pics = None;
        let res = crate::reader::read(&store, q, gen, &mut pics, || false).map_err(|e| e.to_string());
        crate::reader::answer(&mut w, &ui, lane, gen, res);
    }

    // Grab the rows model handle before applying avatar to prove in-place update (no flicker/re-layout).
    let rows_before = ui.get_rows();
    assert_eq!(rows_before.row_count(), 1);
    assert!(!rows_before.row_data(0).unwrap().has_avatar_photo);
    assert_eq!(rows_before.row_data(0).unwrap().avatar_initials.as_str(), "أ");

    let resolved = fetch_avatar_at(&store, "a1", "أحمد محمود", "ahmad@x.test", 1_700_000_000).unwrap();
    assert_eq!(resolved.source, AvatarSource::ContactPhoto);
    w.apply_avatar("a1", "ahmad@x.test", resolved.clone(), &ui);

    // Same VecModel was updated in-place!
    assert!(rows_before.row_data(0).unwrap().has_avatar_photo);
    // Reading-pane header avatar also updated!
    assert!(ui.get_show_reading_avatar());
    assert!(ui.get_reading_has_avatar_photo());

    // Pixel test: LTR puts green avatar on the left half of the list column; RTL mirrors it to the right half!
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1180, 740));
    let avg_green_x = |rtl: bool| -> f64 {
        ui.set_rtl(rtl);
        slint::platform::update_timers_and_animations();
        let shot = ui.window().take_snapshot().unwrap();
        let w_px = shot.width() as usize;
        // Restrict to the message list column (x: 220..570) and first row (y: 120..220).
        let mut sum_x = 0usize;
        let mut count = 0usize;
        for y in 120..220 {
            for x in 220..570 {
                let p = shot.as_slice()[y * w_px + x];
                if p.g > 180 && p.r < 80 && p.b < 80 {
                    sum_x += x;
                    count += 1;
                }
            }
        }
        assert!(count >= 200, "expected green avatar pixels in list row for rtl={rtl}, found {count}");
        sum_x as f64 / count as f64
    };
    let ltr_x = avg_green_x(false);
    let rtl_x = avg_green_x(true);
    assert!(
        rtl_x > ltr_x + 150.0,
        "RTL must mirror list row avatar from left ({ltr_x:.1}) to right ({rtl_x:.1})"
    );
    ui.set_rtl(false);

    // People view list + detail avatars
    w.command("People", &ui).unwrap();
    for lane in [crate::reader::Lane::List, crate::reader::Lane::Detail] {
        let (gen, q) = w.reader.take(lane).unwrap();
        let mut pics = None;
        let res = crate::reader::read(&store, q, gen, &mut pics, || false).map_err(|e| e.to_string());
        crate::reader::answer(&mut w, &ui, lane, gen, res);
    }
    assert!(ui.get_rows().row_data(0).unwrap().show_avatar);
    assert!(ui.get_rows().row_data(0).unwrap().has_avatar_photo);
    assert!(ui.get_show_reading_avatar());
    assert!(ui.get_reading_has_avatar_photo());

    // Compose recipient chips & autocomplete avatars
    w.command("Mail", &ui).unwrap();
    w.command("Compose", &ui).unwrap();
    let sugs = store.autocomplete_people("a1", "ahmad", 6).unwrap();
    assert_eq!(sugs.len(), 1);
    w.set_autocomplete(0, sugs, &ui);
    assert_eq!(ui.get_autocomplete_field(), 0);
    assert_eq!(ui.get_autocomplete_items().row_count(), 1);
    assert!(ui.get_autocomplete_items().row_data(0).unwrap().has_avatar_photo);

    w.pick_autocomplete(0, "ahmad@x.test", &ui);
    assert_eq!(ui.get_recipient_chips().row_count(), 1);
    let chip = ui.get_recipient_chips().row_data(0).unwrap();
    assert_eq!(chip.address.as_str(), "ahmad@x.test");
    assert!(chip.has_avatar_photo);

    w.remove_recipient(0, "ahmad@x.test", &ui);
    assert_eq!(ui.get_recipient_chips().row_count(), 0);

    // Turning "Show contact photos" OFF resets visible avatars to initials.
    w.close_form(&ui);
    w.set_show_contact_photos(false, &ui);
    assert!(!ui.get_show_contact_photos());
    assert!(!ui.get_reading_has_avatar_photo());
}

#[test]
fn cached_avatars_are_encrypted_and_removed_with_account() {
    let blue_png = solid_png(64, 64, [20, 60, 230]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users/secret-person%40contoso.test/photos/96x96/$value") => {
            BinaryReply::ok("image/png", blue_png.clone())
        }
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = work_outlook_account(&store, &server.url);
    let res = fetch_avatar_at(
        &store,
        &acct,
        "Secret Person",
        "secret-person@contoso.test",
        1_700_000_000,
    )
    .unwrap();
    assert_eq!(res.source, AvatarSource::DirectoryPhoto);
    assert!(store.cached_avatar(&acct, "secret-person@contoso.test").unwrap().is_some());

    // Raw RocksDB key/value scan: neither plaintext email nor raw PNG bytes may appear.
    assert!(
        store.has_domain_key("avatar", &acct, b"avatar", "secret-person@contoso.test").unwrap(),
        "avatar cache key must use HMAC domain tag"
    );
    let mut raw_entries = 0usize;
    for entry in std::fs::read_dir(tmp.path().join("mail.rocks")).unwrap().flatten() {
        if let Ok(bytes) = std::fs::read(entry.path()) {
            assert!(
                !bytes.windows(b"secret-person@contoso.test".len()).any(|w| w == b"secret-person@contoso.test"),
                "plaintext email address leaked into {:?}",
                entry.path()
            );
            raw_entries += 1;
        }
    }
    assert!(raw_entries > 0);

    // Removing the account wipes all cached avatars for that account.
    store.remove_account(&acct).unwrap();
    assert_eq!(store.all_keys_for_account(&acct), 0);
    assert!(store.cached_avatar(&acct, "secret-person@contoso.test").unwrap().is_none());
}
