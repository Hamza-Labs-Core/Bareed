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
                    let full_key = if query.is_empty() {
                        path.clone()
                    } else {
                        format!("{path}?{query}")
                    };
                    *s_per.lock().unwrap().entry(full_key).or_insert(0) += 1;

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
                "clientId": "11111111-1111-1111-1111-111111111111",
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
    // Realistic Graph response: `/v1.0/users?$filter=...` returns empty list (no directory user/photo).
    let server = MockServer::start(|method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": []})),
        _ => BinaryReply::not_found(),
    });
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

    let loader = AvatarLoader::new(store.clone(), false, |_, _, _, _| {});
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
    let loader = AvatarLoader::new(store.clone(), true, move |_acct, addr, avatar, _ts| {
        delivered_cb.lock().unwrap().insert(addr, avatar.source);
    });

    // Note: in `scrolling_1000_rows_triggers_deduplicated_bounded_fetches`,
    // `request_visible` replaces the viewport queue, so simulate realistic scrolling where each
    // viewport triggers bounded deduplicated fetches without repeating any address.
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
    let photo_fetches: usize = per_path
        .iter()
        .filter(|(p, _)| p.starts_with("/v1.0/users/"))
        .map(|(_, c)| *c)
        .sum();
    assert!(photo_fetches > 0 && photo_fetches <= 120, "fetches must be bounded and <= unique senders (120), got {photo_fetches}");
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

// ============================================================================
// Review round TDD tests (Astra #1-#13, extra tests, Claude C1/C4/C6/C7 + Nits)
// ============================================================================

#[test]
fn review_01_clear_detail_clears_reading_avatar_across_account_switch() {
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

    let png = solid_png(64, 64, [20, 120, 220]);
    let server2 = MockServer::start(move |_, _, _| BinaryReply::ok("image/png", png.clone()));

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    store
        .save_config(
            "acct1",
            &json!({
                "id": "acct1",
                "provider": "imap",
                "email": "me@one.test",
                "folders": [{"id":"Inbox","name":"Inbox","role":"inbox"}]
            }),
        )
        .unwrap();
    store
        .save_config(
            "acct2",
            &json!({
                "id": "acct2",
                "provider": "outlook",
                "email": "me@two.test",
                "homeId": "u2.tenant-two-9999",
                "folders": [{"id":"Inbox","name":"Inbox","role":"inbox"}],
                "oauth": {"accessToken":"tok","refreshToken":"ref","expiresAt":chrono::Utc::now().timestamp() + 3600},
                "testEnv": {"graph": format!("{}/v1.0", server2.url), "authority": server2.url}
            }),
        )
        .unwrap();
    store
        .ingest(
            "acct1",
            "m1",
            json!({
                "folder": "Inbox",
                "subject": "From one",
                "isRead": false,
                "categories": [],
                "from": {"emailAddress": {"name": "Colleague", "address": "colleague@two.test"}},
                "body": {"content": "Hi"},
                "receivedDateTime": "2026-12-10T10:00:00Z",
                "internetMessageId": "<m1@one.test>"
            }),
            &[],
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    w.conversations = false;
    w.refresh(&ui).unwrap();
    for lane in [crate::reader::Lane::List, crate::reader::Lane::Detail] {
        if let Some((gen, q)) = w.reader.take(lane) {
            let mut pics = None;
            let res = crate::reader::read(&store, q, gen, &mut pics, || false).map_err(|e| e.to_string());
            crate::reader::answer(&mut w, &ui, lane, gen, res);
        }
    }
    assert!(ui.get_show_reading_avatar());

    // Switch to account 2 (triggers clear_detail). Requesting visible avatars on acct2 must NOT
    // leak acct1's previous reading-pane sender (colleague@two.test) to acct2's Graph provider!
    let idx2 = w.accounts.iter().position(|a| a.id == "acct2").unwrap();
    w.switch_account(idx2, &ui).unwrap();
    w.request_visible_avatars();
    assert!(loader.wait_idle(Duration::from_secs(3)));
    assert!(!ui.get_show_reading_avatar(), "clear_detail must hide reading avatar on account switch");
    assert_eq!(
        server2.count(),
        0,
        "previous account's reading-pane sender must never be fetched on the new account's provider: {:?}",
        server2.paths()
    );
}

#[test]
fn review_02_picture_policy_blocks_remote_photos_for_junk_suspicious_and_blocked_senders() {
    let png = solid_png(64, 64, [20, 200, 80]);
    let server = MockServer::start(move |_, _, _| BinaryReply::ok("image/png", png.clone()));
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = work_outlook_account(&store, &server.url);

    // Block pictures from blocked@contoso.test, and add junkblock@contoso.test to junk blocked list.
    store.picture_permission(&acct, "blocked@contoso.test", Some(false)).unwrap();
    store.set_blocked_sender(&acct, "junkblock@contoso.test", true).unwrap();

    // Local contact photo for a sender in Junk must still work with ZERO remote calls.
    let local_b64 = base64::engine::general_purpose::STANDARD.encode(solid_png(64, 64, [220, 120, 20]));
    store
        .save_item(
            &acct,
            "people",
            json!({
                "id": "local-junk-contact",
                "displayName": "Local Friend",
                "emailAddresses": [{"address": "localjunk@contoso.test"}],
                "photoPng": local_b64
            }),
        )
        .unwrap();

    let now = 1_700_000_000;
    // Blocked-picture sender must make zero remote fetches even in Inbox.
    let r_blocked = fetch_avatar_at(&store, &acct, "Blocked", "blocked@contoso.test", now).unwrap();
    assert_eq!(r_blocked.source, AvatarSource::Initials, "blocked-picture sender must not fetch remote photo");
    assert_eq!(server.count(), 0, "blocked-picture sender must trigger 0 remote fetches");

    // Junk blocked sender must make zero remote fetches.
    let r_jblock = fetch_avatar_at(&store, &acct, "Spammer", "junkblock@contoso.test", now).unwrap();
    assert_eq!(r_jblock.source, AvatarSource::Initials, "junk-blocked sender must not fetch remote photo");
    assert_eq!(server.count(), 0, "junk-blocked sender must trigger 0 remote fetches");

    // Display-name impersonation ("ceo@paypal.com" claiming a different domain) is suspicious -> 0 remote fetches.
    let r_susp = fetch_avatar_at(&store, &acct, "ceo@paypal.com", "spoof@contoso.test", now).unwrap();
    assert_eq!(r_susp.source, AvatarSource::Initials, "suspicious impersonating sender must not fetch remote photo");
    assert_eq!(server.count(), 0, "suspicious sender must trigger 0 remote fetches");

    // Local contact photo still resolves without touching network.
    let r_local = fetch_avatar_at(&store, &acct, "Local Friend", "localjunk@contoso.test", now).unwrap();
    assert_eq!(r_local.source, AvatarSource::ContactPhoto);
    assert_eq!(server.count(), 0);

    // Junk folder policy blocks remote fetch even for an otherwise-clean same-tenant sender,
    // while still allowing local contact photos in Junk!
    let junk_policy = AvatarPolicy {
        folder: "Junk Email".into(),
        folder_role: "junk".into(),
        suspicious: false,
        pictures_allowed: true,
    };
    let r_junk_folder = resolve_avatar(
        &store,
        &acct,
        "Colleague",
        "colleague@contoso.test",
        now,
        &junk_policy,
        None,
        &|| false,
    )
    .unwrap()
    .into_resolved("Colleague", "colleague@contoso.test");
    assert_eq!(r_junk_folder.source, AvatarSource::Initials);
    assert_eq!(server.count(), 0, "Junk folder must trigger 0 remote fetches");

    let r_local_in_junk = resolve_avatar(
        &store,
        &acct,
        "Local Friend",
        "localjunk@contoso.test",
        now,
        &junk_policy,
        None,
        &|| false,
    )
    .unwrap()
    .into_resolved("Local Friend", "localjunk@contoso.test");
    assert_eq!(r_local_in_junk.source, AvatarSource::ContactPhoto);
    assert_eq!(server.count(), 0);
}

#[test]
fn review_03_turning_setting_off_stops_workers_before_provider_dispatch() {
    let png = solid_png(64, 64, [20, 90, 210]);
    let hits = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let g_srv = gate.clone();
    let h_srv = hits.clone();
    let server = MockServer::start(move |_, _, _| {
        let count = h_srv.fetch_add(1, Ordering::SeqCst) + 1;
        if count <= MAX_CONCURRENCY {
            let (lock, cv) = &*g_srv;
            let open = lock.lock().unwrap();
            let _ = cv.wait_timeout_while(open, Duration::from_secs(2), |o| !*o);
        }
        BinaryReply::ok("image/png", png.clone())
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);
    let delivered_after_off = Arc::new(AtomicUsize::new(0));
    let off_flag = Arc::new(AtomicBool::new(false));
    let d_cb = delivered_after_off.clone();
    let o_cb = off_flag.clone();
    let loader = AvatarLoader::new(store.clone(), true, move |_, _, _, _| {
        if o_cb.load(Ordering::SeqCst) {
            d_cb.fetch_add(1, Ordering::SeqCst);
        }
    });

    let batch: Vec<(String, String)> = (0..20)
        .map(|i| (format!("U{i}"), format!("u{i}@contoso.test")))
        .collect();
    loader.request_visible(&acct, &batch);

    // Wait until workers are actively inside the mock server.
    let start = std::time::Instant::now();
    while hits.load(Ordering::SeqCst) < MAX_CONCURRENCY && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(5));
    }

    // Turn setting OFF while workers are running!
    store.set_show_contact_photos(false).unwrap();
    off_flag.store(true, Ordering::SeqCst);
    loader.set_enabled(false);

    // Release gate so in-flight requests return.
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));

    assert!(
        hits.load(Ordering::SeqCst) <= MAX_CONCURRENCY,
        "no queued job may dispatch after setting turned off; got {} hits",
        hits.load(Ordering::SeqCst)
    );
    assert_eq!(
        delivered_after_off.load(Ordering::SeqCst),
        0,
        "no callback may fire after setting turned off"
    );
}

#[test]
fn review_04_google_photo_download_omits_bearer_token_and_restricts_host() {
    // Capture Authorization headers on photo download via raw TcpListener.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let photo_auth_seen = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let png = solid_png(64, 64, [180, 40, 210]);

    let p_auth = photo_auth_seen.clone();
    let p_stop = stop.clone();
    let base_srv = base.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if p_stop.load(Ordering::SeqCst) {
                break;
            }
            let p_auth = p_auth.clone();
            let png = png.clone();
            let base_srv = base_srv.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let mut has_auth = false;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                    if h.to_ascii_lowercase().starts_with("authorization:") {
                        has_auth = true;
                    }
                }
                let (ct, body) = if target.starts_with("/v1/people:searchContacts") {
                    (
                        "application/json",
                        json!({
                            "results": [{
                                "person": {
                                    "emailAddresses": [{"value": "maya@example.test"}],
                                    "photos": [{"url": format!("{base_srv}/photos/maya.png"), "default": false}]
                                }
                            }]
                        })
                        .to_string()
                        .into_bytes(),
                    )
                } else {
                    if has_auth {
                        p_auth.store(true, Ordering::SeqCst);
                    }
                    ("image/png", png)
                };
                let mut s = stream;
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(hdr.as_bytes());
                let _ = s.write_all(&body);
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "g1",
            &json!({
                "id": "g1",
                "provider": "imap",
                "google": true,
                "email": "me@gmail.com",
                "oauth": {
                    "accessToken": "secret-mail-bearer",
                    "refreshToken": "ref",
                    "expiresAt": chrono::Utc::now().timestamp() + 3600,
                    "scope": "https://mail.google.com/ https://www.googleapis.com/auth/contacts.readonly"
                },
                "testEnv": {"people": base}
            }),
        )
        .unwrap();

    let res = fetch_avatar_at(&store, "g1", "Maya", "maya@example.test", 1_700_000_000).unwrap();
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);

    assert_eq!(res.source, AvatarSource::ContactPhoto);
    assert!(
        !photo_auth_seen.load(Ordering::SeqCst),
        "Google photo download MUST NOT send mail Bearer Authorization header!"
    );
    // Restrict host check to exact Google People photo hosts only.
    assert!(crate::provider::google::is_allowed_photo_url(
        "https://lh3.googleusercontent.com/a/photo=s96-c",
        true,
        ""
    ));
    assert!(!crate::provider::google::is_allowed_photo_url(
        "https://doc-00-00-docs.googleusercontent.com/docs/securesc/evil",
        true,
        ""
    ));
    assert!(!crate::provider::google::is_allowed_photo_url(
        "https://evil.googleusercontent.com/steal",
        true,
        ""
    ));
}

#[test]
fn review_06_transient_503_is_not_cached_for_7_days_in_memory() {
    let png = solid_png(64, 64, [20, 200, 120]);
    let attempt = Arc::new(AtomicUsize::new(0));
    let a_srv = attempt.clone();
    let server = MockServer::start(move |_, _, _| {
        let n = a_srv.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            BinaryReply {
                status: 503,
                content_type: "application/json",
                body: br#"{"error":{"code":"ServiceUnavailable"}}"#.to_vec(),
            }
        } else {
            BinaryReply::ok("image/png", png.clone())
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);
    let loader = AvatarLoader::new(store.clone(), true, |_, _, _, _| {});

    loader.request_visible(&acct, &[("Flaky".into(), "flaky@contoso.test".into())]);
    assert!(loader.wait_idle(Duration::from_secs(3)));
    assert_eq!(attempt.load(Ordering::SeqCst), 1);
    assert!(
        store.cached_avatar(&acct, "flaky@contoso.test").unwrap().is_none(),
        "503 must not write disk negative cache"
    );
    // In-memory cache MUST NOT hold a 7-day negative entry after 503.
    assert!(
        loader.get_cached(&acct, "Flaky", "flaky@contoso.test").is_none(),
        "503 transient failure must not be cached as a 7-day no-photo result in memory"
    );
}

#[test]
fn review_07_disk_to_memory_promotion_preserves_original_fetched_at() {
    let png = solid_png(64, 64, [20, 80, 220]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let server = MockServer::start(|_, _, _| BinaryReply::not_found());

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);
    let now = chrono::Utc::now().timestamp();
    // Entry was fetched 6 days ago (expires in 1 day, NOT 7 days from now!).
    let original_ts = now - (CACHE_TTL_SECS - 3600);
    store
        .put_cached_avatar(
            &acct,
            "aging@contoso.test",
            &AvatarCacheEntry {
                source: Some(AvatarSource::DirectoryPhoto),
                png: Some(b64),
                fetched_at: original_ts,
                had_contact: false,
            },
        )
        .unwrap();

    let loader = AvatarLoader::new(store.clone(), true, |_, _, _, _| {});
    loader.request_visible(&acct, &[("Aging".into(), "aging@contoso.test".into())]);
    assert!(loader.wait_idle(Duration::from_secs(3)));
    assert_eq!(server.count(), 0, "fresh disk entry should not refetch");

    // Check internal timestamp preserved (not renewed to `now`):
    // At `now + 7200` (past original 7-day TTL, only 2 hours after promotion), it MUST be expired!
    let still_fresh_after_2h = loader.get_cached_at(&acct, "Aging", "aging@contoso.test", now + 7200);
    assert!(
        still_fresh_after_2h.is_none(),
        "promoting disk cache entry to memory must preserve original fetched_at, not renew it"
    );
}

#[test]
fn review_08_outlook_organizer_refresh_preserves_local_photo_png() {
    let server = MockServer::start(|method, path, _| match (method, path) {
        ("GET", "/v1.0/me/contacts") => BinaryReply::json_ok(json!({
            "value": [{
                "id": "c1",
                "displayName": "Ann Updated",
                "companyName": "Contoso",
                "emailAddresses": [{"address": "ann@example.test"}]
            }]
        })),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = work_outlook_account(&store, &server.url);
    let local_b64 = base64::engine::general_purpose::STANDARD.encode(solid_png(64, 64, [200, 50, 50]));
    store
        .save_item(
            &acct,
            "people",
            json!({
                "id": "c1",
                "displayName": "Ann",
                "companyName": "Contoso",
                "emailAddresses": [{"address": "ann@example.test"}],
                "photoPng": local_b64
            }),
        )
        .unwrap();

    crate::jobs::execute(&store, &acct, json!({"op":"refresh-organizer","kind":"people"})).unwrap();
    let merged = store.record(&acct, "people", "c1").unwrap();
    assert_eq!(merged["displayName"], "Ann Updated");
    assert_eq!(
        merged["photoPng"].as_str(),
        Some(local_b64.as_str()),
        "Outlook organizer refresh must preserve local photoPng on synced contacts"
    );
}

#[test]
fn review_09_turning_setting_off_clears_thread_cards_and_autocomplete() {
    use slint::Model;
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

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(solid_png(64, 64, [40, 200, 60]));
    store
        .save_config(
            "a1",
            &json!({"id":"a1","provider":"imap","email":"me@x.test","folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]}),
        )
        .unwrap();
    store
        .save_item(
            "a1",
            "people",
            json!({"id":"p1","displayName":"Ann","emailAddresses":[{"address":"ann@x.test"}],"photoPng":b64}),
        )
        .unwrap();
    for (id, at, msg_id, reply) in [
        ("m1", "2026-12-10T09:00:00Z", "<m1@x.test>", ""),
        ("m2", "2026-12-10T10:00:00Z", "<m2@x.test>", "<m1@x.test>"),
    ] {
        store
            .ingest(
                "a1",
                id,
                json!({
                    "folder": "Inbox",
                    "subject": "Thread",
                    "isRead": false,
                    "categories": [],
                    "from": {"emailAddress": {"name": "Ann", "address": "ann@x.test"}},
                    "body": {"content": "Msg"},
                    "receivedDateTime": at,
                    "internetMessageId": msg_id,
                    "inReplyTo": reply,
                    "references": reply
                }),
                &[],
            )
            .unwrap();
    }

    let account = store.accounts().unwrap().remove(0);
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![account]).unwrap();
    w.conversations = true;
    w.refresh(&ui).unwrap();
    for lane in [crate::reader::Lane::List, crate::reader::Lane::Detail] {
        if let Some((gen, q)) = w.reader.take(lane) {
            let mut pics = None;
            let res = crate::reader::read(&store, q, gen, &mut pics, || false).map_err(|e| e.to_string());
            crate::reader::answer(&mut w, &ui, lane, gen, res);
        }
    }
    let resolved = fetch_avatar_at(&store, "a1", "Ann", "ann@x.test", 1_700_000_000).unwrap();
    w.apply_avatar("a1", "ann@x.test", resolved, &ui);
    assert!(
        ui.get_thread_after().row_data(0).unwrap().has_avatar_photo,
        "thread card should have photo before toggle off"
    );

    // Open compose and populate autocomplete with photo.
    w.command("Compose", &ui).unwrap();
    w.set_autocomplete(0, vec![("Ann".into(), "ann@x.test".into())], &ui);
    assert!(ui.get_autocomplete_items().row_data(0).unwrap().has_avatar_photo);

    // Turn setting OFF -> BOTH thread cards AND autocomplete items must clear back to initials!
    w.set_show_contact_photos(false, &ui);
    assert!(
        !ui.get_thread_after().row_data(0).unwrap().has_avatar_photo,
        "turning setting off must clear thread card avatars"
    );
    assert!(
        !ui.get_autocomplete_items().row_data(0).unwrap().has_avatar_photo,
        "turning setting off must clear compose autocomplete avatars"
    );
}

#[test]
fn review_11_oauth_credentials_preserves_scope_across_signin_and_refresh() {
    let reply = json!({
        "access_token": "acc1",
        "refresh_token": "ref1",
        "expires_in": 3600,
        "scope": "https://mail.google.com/ https://www.googleapis.com/auth/contacts.readonly"
    });
    let creds = crate::provider::oauth::credentials_with_scope(&reply, None, None).unwrap();
    assert_eq!(
        creds["scope"].as_str(),
        Some("https://mail.google.com/ https://www.googleapis.com/auth/contacts.readonly")
    );
    // Refresh response omits scope -> previous scope must be preserved.
    let refresh_reply = json!({"access_token": "acc2", "expires_in": 3600});
    let refreshed = crate::provider::oauth::credentials_with_scope(
        &refresh_reply,
        Some("ref1"),
        creds["scope"].as_str(),
    )
    .unwrap();
    assert_eq!(
        refreshed["scope"].as_str(),
        Some("https://mail.google.com/ https://www.googleapis.com/auth/contacts.readonly")
    );
}

#[test]
fn review_13_tenant_detection_fails_closed_without_tenant_id() {
    // No homeId tenant part and no tenantId -> MUST NOT assume work tenant!
    let no_tenant = json!({
        "provider": "outlook",
        "email": "alice@contoso.com"
    });
    assert!(
        !is_microsoft_work_account(&no_tenant),
        "tenant detection must fail closed when no tenantId/homeId tenant is present"
    );
    assert!(!is_same_tenant_sender(&no_tenant, "bob@contoso.com"));

    // Positive non-MSA tenantId -> allowed.
    let with_tenant = json!({
        "provider": "outlook",
        "email": "alice@contoso.com",
        "homeId": "uid-1.tenant-guid-1234"
    });
    assert!(is_microsoft_work_account(&with_tenant));
    assert!(is_same_tenant_sender(&with_tenant, "bob@contoso.com"));
}

#[test]
fn review_c1_store_off_loader_on_never_caches_disabled_result() {
    let png = solid_png(64, 64, [20, 140, 230]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-bob"}]})),
        ("GET", "/v1.0/users/u-bob/photos/96x96/$value") => BinaryReply::ok("image/png", png.clone()),
        _ => BinaryReply::not_found(),
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);

    // Repro: store off, loader on -> request -> wait_idle -> store on -> request -> wait_idle.
    store.set_show_contact_photos(false).unwrap();
    let loader = AvatarLoader::new(store.clone(), true, |_, _, _, _| {});
    loader.request_visible(&acct, &[("Bob".into(), "bob@contoso.test".into())]);
    assert!(loader.wait_idle(Duration::from_secs(3)));
    assert_eq!(server.count(), 0, "store off must make zero fetches");

    store.set_show_contact_photos(true).unwrap();
    loader.request_visible(&acct, &[("Bob".into(), "bob@contoso.test".into())]);
    assert!(loader.wait_idle(Duration::from_secs(3)));
    assert!(server.count() >= 1, "turning store back on must trigger fetch");
    let cached = loader.get_cached(&acct, "Bob", "bob@contoso.test");
    assert_eq!(
        cached.map(|a| a.source),
        Some(AvatarSource::DirectoryPhoto),
        "result after store turned on must be DirectoryPhoto, not stale cached initials"
    );
}

#[test]
fn review_c4_directory_tier_incremental_scope_and_proxy_address_lookup() {
    let blue_png = solid_png(96, 96, [20, 70, 235]);
    let token_scopes = Arc::new(Mutex::new(Vec::<String>::new()));
    let ts = token_scopes.clone();
    let grant_directory = Arc::new(AtomicBool::new(false));
    let gd = grant_directory.clone();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let stop = Arc::new(AtomicBool::new(false));
    let p_stop = stop.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if p_stop.load(Ordering::SeqCst) {
                break;
            }
            let ts = ts.clone();
            let gd = gd.clone();
            let blue_png = blue_png.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_owned();
                let target = parts.next().unwrap_or("/").to_owned();
                let mut auth = String::new();
                let mut consistency = String::new();
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("authorization") {
                            auth = v.trim().to_owned();
                        } else if k.trim().eq_ignore_ascii_case("consistencylevel") {
                            consistency = v.trim().to_owned();
                        } else if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut req_body = vec![0u8; content_len.min(65536)];
                if content_len > 0 {
                    let _ = reader.read_exact(&mut req_body);
                }
                let req_text = String::from_utf8_lossy(&req_body).into_owned();

                let (status, ct, body) = if method == "POST" && target == "/token" {
                    ts.lock().unwrap().push(req_text.clone());
                    if req_text.contains("User.ReadBasic.All") && gd.load(Ordering::SeqCst) {
                        (
                            200u16,
                            "application/json",
                            json!({
                                "access_token": "dir-scoped-token",
                                "refresh_token": "ref-2",
                                "expires_in": 3600,
                                "scope": "User.Read User.ReadBasic.All"
                            })
                            .to_string()
                            .into_bytes(),
                        )
                    } else {
                        (
                            400,
                            "application/json",
                            json!({"error": "invalid_grant", "error_description": "AADSTS65001 consent required"})
                                .to_string()
                                .into_bytes(),
                        )
                    }
                } else if target.starts_with("/v1.0/users?") {
                    if auth != "Bearer dir-scoped-token" {
                        (403, "application/json", json!({"error":{"code":"Authorization_RequestDenied"}}).to_string().into_bytes())
                    } else if !consistency.eq_ignore_ascii_case("eventual") {
                        (400, "application/json", json!({"error":{"code":"Request_UnsupportedQuery"}}).to_string().into_bytes())
                    } else {
                        // Resolve SMTP alias -> directory user object ID (distinct from SMTP alias!)
                        (200, "application/json", json!({"value":[{"id":"aad-user-obj-42"}]}).to_string().into_bytes())
                    }
                } else if target == "/v1.0/users/aad-user-obj-42/photos/96x96/$value" {
                    if auth != "Bearer dir-scoped-token" {
                        (403, "application/json", json!({"error":{"code":"Authorization_RequestDenied"}}).to_string().into_bytes())
                    } else {
                        (200, "image/png", blue_png)
                    }
                } else {
                    (404, "application/json", json!({"error":{"code":"ImageNotFound"}}).to_string().into_bytes())
                };
                let mut s = stream;
                let hdr = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(hdr.as_bytes());
                let _ = s.write_all(&body);
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = work_outlook_account(&store, &base);

    // 1. Without consent granted: 403 triggers incremental User.ReadBasic.All refresh, fails gracefully,
    // marks directoryConsentMissing, and MUST NOT write a 7-day negative cache entry!
    let r1 = fetch_avatar_at(&store, &acct, "Alias", "alias@contoso.test", 1_700_000_000).unwrap();
    assert_eq!(r1.source, AvatarSource::Initials);
    assert!(
        token_scopes.lock().unwrap().iter().any(|b| b.contains("User.ReadBasic.All")),
        "directory lookup must request User.ReadBasic.All incrementally"
    );
    assert_eq!(
        store.config(&acct).unwrap()["directoryConsentMissing"],
        true,
        "missing directory consent must be persisted cleanly on account config"
    );
    assert!(
        store.cached_avatar(&acct, "alias@contoso.test").unwrap().is_none(),
        "403 / missing consent must NEVER be written to the 7-day negative cache"
    );

    // 2. After user re-consents (directoryConsentMissing cleared & token server grants User.ReadBasic.All):
    grant_directory.store(true, Ordering::SeqCst);
    store
        .merge_credentials(
            &acct,
            &json!({"directoryConsentMissing": false}),
            Some("fixture-refresh"),
        )
        .unwrap();
    let r2 = fetch_avatar_at(&store, &acct, "Alias", "alias@contoso.test", 1_700_000_010).unwrap();
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);

    assert_eq!(
        r2.source,
        AvatarSource::DirectoryPhoto,
        "directory lookup must resolve user via mail/proxyAddresses filter and fetch photo by resolved user id"
    );
}

#[test]
fn review_c6_c7_noncontact_no_negative_cache_and_multi_email_invalidation() {
    let red_png = solid_png(64, 64, [230, 30, 30]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/me/contacts/c-multi/photo/$value") => BinaryReply::ok("image/png", red_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = work_outlook_account(&store, &server.url);
    let now = 1_700_000_000;

    // 1. External non-contact makes 0 requests AND must NOT write a 7-day negative cache entry!
    let before = fetch_avatar_at(&store, &acct, "Ext", "second@external.test", now).unwrap();
    assert_eq!(before.source, AvatarSource::Initials);
    assert_eq!(server.count(), 0);
    assert!(
        store.cached_avatar(&acct, "second@external.test").unwrap().is_none(),
        "non-contact that made no request must NOT write a 7-day negative cache entry"
    );

    // 2. Later becomes a contact with multiple addresses (second@external.test is emailAddresses[1]!).
    store
        .save_item(
            &acct,
            "people",
            json!({
                "id": "c-multi",
                "displayName": "Ext Multi",
                "emailAddresses": [
                    {"address": "first@external.test"},
                    {"address": "second@external.test"}
                ]
            }),
        )
        .unwrap();
    let after = fetch_avatar_at(&store, &acct, "Ext Multi", "second@external.test", now + 60).unwrap();
    assert_eq!(after.source, AvatarSource::ContactPhoto, "new contact must immediately resolve photo");

    // 3. Updating contact's emails must invalidate BOTH old and new addresses in Store!
    store
        .save_item(
            &acct,
            "people",
            json!({
                "id": "c-multi",
                "displayName": "Ext Multi",
                "emailAddresses": [
                    {"address": "first@external.test"},
                    {"address": "third@external.test"}
                ]
            }),
        )
        .unwrap();
    assert!(
        store.cached_avatar(&acct, "second@external.test").unwrap().is_none(),
        "old removed emailAddresses[1] must be invalidated on contact update"
    );

    // 4. Deleting contact must invalidate ALL its addresses.
    let _ = fetch_avatar_at(&store, &acct, "Ext Multi", "third@external.test", now + 120).unwrap();
    assert!(store.cached_avatar(&acct, "third@external.test").unwrap().is_some());
    store.remove(&acct, "people", "c-multi").unwrap();
    assert!(
        store.cached_avatar(&acct, "third@external.test").unwrap().is_none(),
        "deleting contact must invalidate all its email addresses"
    );
}

#[test]
fn review_extra_chunked_response_over_limit_is_rejected() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let stop = Arc::new(AtomicBool::new(false));
    let p_stop = stop.clone();
    let big = oversized_png();

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if p_stop.load(Ordering::SeqCst) {
                break;
            }
            let big = big.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                }
                let mut s = stream;
                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(hdr.as_bytes());
                for chunk in big.chunks(16384) {
                    let _ = write!(s, "{:x}\r\n", chunk.len());
                    let _ = s.write_all(chunk);
                    let _ = s.write_all(b"\r\n");
                }
                let _ = s.write_all(b"0\r\n\r\n");
                let _ = s.flush();
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = work_outlook_account(&store, &url);
    store
        .save_item(
            &acct,
            "people",
            json!({"id":"c-chunk","displayName":"Chunky","emailAddresses":[{"address":"chunk@external.test"}]}),
        )
        .unwrap();

    let res = fetch_avatar_at(&store, &acct, "Chunky", "chunk@external.test", 1_700_000_000).unwrap();
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);

    assert_eq!(res.source, AvatarSource::Initials, "chunked response > 256 KB without Content-Length must be rejected");
    assert!(res.photo.is_none());
}

#[test]
fn review_05_workspace_cache_bounded_purged_on_account_removal_and_drops_late_callbacks() {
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

    let png = solid_png(64, 64, [30, 150, 220]);
    let server = MockServer::start(move |_, _, _| BinaryReply::ok("image/png", png.clone()));
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct1 = work_outlook_account(&store, &server.url);
    store
        .save_config(
            "acct2",
            &json!({"id":"acct2","provider":"imap","email":"me@two.test","folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]}),
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    let idx1 = w.accounts.iter().position(|a| a.id == acct1).unwrap();
    w.switch_account(idx1, &ui).unwrap();

    let decoded = decode_photo(&solid_png(32, 32, [10, 200, 10])).unwrap();
    // 1. Insert 600 distinct entries -> workspace cache must stay bounded <= 512!
    for i in 0..600 {
        let addr = format!("p{i}@contoso.test");
        w.apply_avatar(
            &acct1,
            &addr,
            ResolvedAvatar::with_photo(AvatarSource::DirectoryPhoto, decoded.clone(), "P", &addr),
            &ui,
        );
    }
    assert!(
        w.avatar_cache_len() <= 512,
        "workspace avatar_cache must be bounded to <= 512 entries, got {}",
        w.avatar_cache_len()
    );

    // 2. Late callback for non-current account must be dropped (not stored in workspace cache!).
    let idx2 = w.accounts.iter().position(|a| a.id == "acct2").unwrap();
    w.switch_account(idx2, &ui).unwrap();
    w.purge_account_avatars(&acct1);
    loader.purge_account(&acct1);
    assert_eq!(w.avatar_cache_len(), 0, "purging removed account must clear its workspace avatar cache");
    assert!(
        loader.get_cached(&acct1, "P", "p0@contoso.test").is_none(),
        "purging removed account must clear worker memory cache"
    );

    // Late callback for acct1 arrives while acct2 is current -> MUST be ignored!
    w.apply_avatar(
        &acct1,
        "late@contoso.test",
        ResolvedAvatar::with_photo(AvatarSource::DirectoryPhoto, decoded, "Late", "late@contoso.test"),
        &ui,
    );
    assert_eq!(
        w.avatar_cache_len(),
        0,
        "late callback for non-current/removed account must be dropped and not cached"
    );
}

#[test]
fn review_10_viewport_change_cancels_stale_pending_jobs_and_promotes_visible() {
    let png = solid_png(64, 64, [40, 180, 90]);
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let g_srv = gate.clone();
    let hits = Arc::new(AtomicUsize::new(0));
    let h_srv = hits.clone();
    let server = MockServer::start(move |_, _, _| {
        let n = h_srv.fetch_add(1, Ordering::SeqCst) + 1;
        if n <= MAX_CONCURRENCY {
            let (lock, cv) = &*g_srv;
            let guard = lock.lock().unwrap();
            let _ = cv.wait_timeout_while(guard, Duration::from_secs(2), |o| !*o);
        }
        BinaryReply::ok("image/png", png.clone())
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = work_outlook_account(&store, &server.url);
    let loader = AvatarLoader::new(store.clone(), true, |_, _, _, _| {});

    // Viewport 1: a0..a19 (4 workers pick up first 4, remaining 16 sit in pending).
    let vp1: Vec<(String, String)> = (0..20)
        .map(|i| (format!("A{i}"), format!("a{i}@contoso.test")))
        .collect();
    loader.request_visible(&acct, &vp1);
    let start = std::time::Instant::now();
    while hits.load(Ordering::SeqCst) < MAX_CONCURRENCY && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(5));
    }

    // Viewport 2 replaces viewport 1 with ONLY b0..b2 (3 items).
    // Stale a4..a19 pending jobs MUST be cancelled so pending queue contains only b0..b2!
    let vp2: Vec<(String, String)> = (0..3)
        .map(|i| (format!("B{i}"), format!("b{i}@contoso.test")))
        .collect();
    loader.request_visible(&acct, &vp2);
    let pending_after_vp2 = loader.pending_count();

    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));

    assert!(
        pending_after_vp2 <= 3,
        "viewport change must cancel stale pending jobs from earlier viewport; pending was {pending_after_vp2}"
    );
    let fetched = server.paths();
    assert!(
        fetched.len() <= MAX_CONCURRENCY + 3,
        "stale jobs from earlier viewport must not run after viewport changed; fetched {}: {:?}",
        fetched.len(),
        fetched
    );
}

#[test]
fn review_12_autocomplete_single_debounced_worker_drops_stale_and_cleared_queries() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    store
        .save_config("a1", &json!({"id":"a1","provider":"imap","email":"me@x.test"}))
        .unwrap();
    store
        .save_item(
            "a1",
            "people",
            json!({"id":"c1","displayName":"Alice Anderson","emailAddresses":[{"address":"alice@x.test"}]}),
        )
        .unwrap();
    store
        .save_item(
            "a1",
            "people",
            json!({"id":"c2","displayName":"Alan Baker","emailAddresses":[{"address":"alan@x.test"}]}),
        )
        .unwrap();

    let delivered = Arc::new(Mutex::new(Vec::<(u64, String, Vec<(String, String)>)>::new()));
    let d_cb = delivered.clone();
    let worker = AutocompleteWorker::new(store.clone(), Duration::from_millis(35), move |gen, _acct, _f, q, items| {
        d_cb.lock().unwrap().push((gen, q, items));
    });

    // Rapid keystrokes: "a", "al", "ali" -> debounced to only the final query "ali"!
    let _g1 = worker.submit("a1".into(), 0, "a".into());
    let _g2 = worker.submit("a1".into(), 0, "al".into());
    let g3 = worker.submit("a1".into(), 0, "ali".into());
    assert!(worker.wait_idle(Duration::from_secs(3)));

    let list = delivered.lock().unwrap().clone();
    assert_eq!(list.len(), 1, "debounced worker should coalesce rapid keystrokes into 1 query");
    assert_eq!(list[0].0, g3);
    assert_eq!(list[0].1, "ali");
    assert_eq!(list[0].2.len(), 1);
    assert_eq!(list[0].2[0].1, "alice@x.test");

    // Clearing the query bumps generation and cancels any pending query so zero stale results fire.
    delivered.lock().unwrap().clear();
    let _g4 = worker.submit("a1".into(), 0, "al".into());
    let g_clear = worker.clear();
    assert!(g_clear > _g4);
    assert!(worker.wait_idle(Duration::from_secs(3)));
    assert!(
        delivered.lock().unwrap().is_empty(),
        "clearing autocomplete query must cancel pending lookup"
    );
}

#[test]
fn review_nit_carddav_well_known_discovery_and_indexed_contact_lookup() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let stop = Arc::new(AtomicBool::new(false));
    let p_stop = stop.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if p_stop.load(Ordering::SeqCst) {
                break;
            }
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                }
                let mut s = stream;
                if target == "/.well-known/carddav" {
                    let resp = "HTTP/1.1 301 Moved Permanently\r\nLocation: /dav/addressbook\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(resp.as_bytes());
                } else if target == "/dav/addressbook" {
                    let xml = r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:response><D:href>/dav/addressbook</D:href><D:propstat><D:prop><D:resourcetype><D:collection/><C:addressbook/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
                    let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                    let _ = s.write_all(resp.as_bytes());
                } else {
                    let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(resp.as_bytes());
                }
            });
        }
    });

    let env = crate::provider::Env {
        https_only: false,
        ..Default::default()
    };
    let discovered = crate::provider::discover_carddav(&base, "user", "pass", &env);
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);
    assert_eq!(discovered.as_deref(), Some(format!("{base}/dav/addressbook").as_str()));

    // Indexed contact_for_email lookup works across multi-email contacts via HMAC contact index.
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config("a1", &json!({"id":"a1","provider":"imap","email":"me@x.test"}))
        .unwrap();
    store
        .save_item(
            "a1",
            "people",
            json!({
                "id": "c-idx",
                "displayName": "Indexed Person",
                "emailAddresses": [
                    {"address": "primary@x.test"},
                    {"address": "secondary@x.test"}
                ]
            }),
        )
        .unwrap();
    let (found, own) = store.contact_for_email("a1", "SECONDARY@X.TEST").unwrap().unwrap();
    assert!(own);
    assert_eq!(found["id"], "c-idx");
    assert!(store.contact_for_email("a1", "missing@x.test").unwrap().is_none());
}

// =========================================================================
// Round 2 re-review TDD tests (Astra + Claude on f75d635): P1–P3, O1–O2,
// C1–C3, Q1–Q8. Written first against production code paths.
// =========================================================================

fn ensure_headless_slint() {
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
}

fn r2_work_outlook_cfg(id: &str, url: &str) -> Value {
    json!({
        "id": id,
        "provider": "outlook",
        "clientId": "11111111-1111-1111-1111-111111111111",
        "email": "me@contoso.test",
        "homeId": "u1.tenant-contoso-1234",
        "folders": [
            {"id": "inbox", "name": "Inbox", "role": "inbox"},
            {"id": "junkemail", "name": "Junk Email", "role": "junk"}
        ],
        "oauth": {
            "accessToken": "fixture-token",
            "refreshToken": "fixture-refresh",
            "expiresAt": chrono::Utc::now().timestamp() + 3600,
            "scope": crate::provider::oauth::DIRECTORY_SCOPES
        },
        "testEnv": {
            "graph": format!("{url}/v1.0"),
            "authority": url
        }
    })
}

fn r2_pump_reader(w: &mut crate::workspace::Workspace, store: &Store, ui: &crate::Desktop) {
    for lane in [crate::reader::Lane::List, crate::reader::Lane::Detail] {
        if let Some((gen, q)) = w.reader.take(lane) {
            let mut pics = None;
            let res = crate::reader::read(store, q, gen, &mut pics, || false).map_err(|e| e.to_string());
            crate::reader::answer(w, ui, lane, gen, res);
        }
    }
}

#[test]
fn r2_p1_reading_pane_holds_remote_lookup_until_picture_verdict() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [40, 120, 230]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-susp"}]})),
        ("GET", "/v1.0/users/u-susp/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r2-p1-work";
    store.save_config(acct, &r2_work_outlook_cfg(acct, &server.url)).unwrap();

    let delivered: Arc<Mutex<Vec<(String, AvatarSource)>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, move |_, addr, av, _| {
        del_ref.lock().unwrap().push((addr, av.source));
    }));

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    w.conversations = false;
    let entry_susp = crate::store::Entry {
        id: "m-susp".into(),
        title: "Urgent wire".into(),
        subtitle: "Colleague".into(),
        address: "spoofed@contoso.test".into(),
        sender_name: "Colleague".into(),
        folder: "inbox".into(),
        ..Default::default()
    };
    w.present(vec![entry_susp], accounts.clone(), vec![], (0, 0), &ui).unwrap();

    // Open an Inbox message with an HTML pictureKey whose auth verdict arrives later via install_with_banner.
    let detail = json!({
        "id": "m-susp",
        "folder": "inbox",
        "subject": "Urgent wire",
        "pictureKey": "sha256-pending-verdict",
        "from": {"emailAddress": {"name": "Colleague", "address": "spoofed@contoso.test"}},
        "receivedDateTime": "2026-06-01T10:00:00Z",
        "body": {"content": "Click here"}
    });
    w.show_detail(0, detail, &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        server.count(),
        0,
        "P1: reading pane must hold remote /users lookup until picture verdict arrives"
    );

    // Now install_with_banner delivers a suspicious verdict: STILL must make 0 remote lookups.
    crate::pictures::install_with_banner(
        &mut w,
        &ui,
        crate::pictures::BannerState {
            blocked: true,
            trusted: false,
            known_sender: true,
            sender: "spoofed@contoso.test".into(),
            block_reason: "suspicious",
            is_junk: false,
            failed_pictures: false,
            enriched_policy: None,
        },
        [1u8; 32],
        false,
        vec![],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        server.count(),
        0,
        "P1: suspicious banner verdict must keep remote /users lookups at 0"
    );

    // Open a clean message with a pictureKey, hold until clean verdict, then allow fetch.
    let entry_clean = crate::store::Entry {
        id: "m-clean".into(),
        title: "Weekly update".into(),
        subtitle: "Clean Colleague".into(),
        address: "clean@contoso.test".into(),
        sender_name: "Clean Colleague".into(),
        folder: "inbox".into(),
        ..Default::default()
    };
    w.present(vec![entry_clean], accounts, vec![], (0, 0), &ui).unwrap();
    let clean_detail = json!({
        "id": "m-clean",
        "folder": "inbox",
        "subject": "Weekly update",
        "pictureKey": "sha256-clean-verdict",
        "from": {"emailAddress": {"name": "Clean Colleague", "address": "clean@contoso.test"}},
        "receivedDateTime": "2026-06-01T11:00:00Z",
        "body": {"content": "Hello"}
    });
    w.show_detail(0, clean_detail, &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(server.count(), 0, "P1: clean message also holds remote lookup until verdict arrives");

    crate::pictures::install_with_banner(
        &mut w,
        &ui,
        crate::pictures::BannerState {
            blocked: false,
            trusted: true,
            known_sender: true,
            sender: "clean@contoso.test".into(),
            block_reason: "",
            is_junk: false,
            failed_pictures: false,
            enriched_policy: None,
        },
        [2u8; 32],
        false,
        vec![],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        server.count() > 0,
        "P1: once clean verdict arrives, reading pane must recompute policy and fetch remote photo"
    );
}

#[test]
fn r2_p2_strict_policy_wins_on_duplicate_address_and_suspicious_list_row_never_fetches() {
    let dir_png = solid_png(64, 64, [20, 140, 220]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-dup"}]})),
        ("GET", "/v1.0/users/u-dup/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r2-p2-work";
    store.save_config(acct, &r2_work_outlook_cfg(acct, &server.url)).unwrap();

    let loader = AvatarLoader::new(store.clone(), true, |_, _, _, _| {});

    // Exact reviewer repro: [reading{suspicious:true, pictures_allowed:false}, row{permissive}]
    loader.set_visible(
        acct,
        &[
            AvatarRequest {
                account: acct.into(),
                name: "Attacker".into(),
                address: "same@contoso.test".into(),
                policy: AvatarPolicy {
                    folder: "inbox".into(),
                    folder_role: "inbox".into(),
                    suspicious: true,
                    pictures_allowed: false,
                },
            },
            AvatarRequest {
                account: acct.into(),
                name: "Attacker".into(),
                address: "same@contoso.test".into(),
                policy: AvatarPolicy {
                    folder: "inbox".into(),
                    folder_role: "inbox".into(),
                    suspicious: false,
                    pictures_allowed: true,
                },
            },
        ],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        server.count(),
        0,
        "P2: strictest policy must win when duplicate address appears in set_visible"
    );

    // Part 2: A suspicious Inbox message stored in RocksDB must propagate its suspicious verdict
    // into list Entry so list rows NEVER trigger remote lookups for suspicious mail.
    store
        .ingest(
            acct,
            "m-auth-fail",
            json!({
                "folder": "inbox",
                "subject": "Spoofed payroll",
                "from": {"emailAddress": {"name": "Payroll", "address": "payroll@contoso.test"}},
                "receivedDateTime": "2026-06-01T09:00:00Z",
                "policyEvidenceVersion": 2,
                "authHeaders": [{
                    "kind": "auth",
                    "aboveBoundary": true,
                    "value": "mx.protection.outlook.com; spf=fail; dkim=fail; dmarc=fail"
                }],
                "body": {"content": "Open invoice"},
                "internetMessageId": "<m-auth-fail@contoso.test>"
            }),
            &[],
        )
        .unwrap();

    ensure_headless_slint();
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let loader2 = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    w.set_avatars(loader2.clone(), true, &ui);
    w.conversations = false;
    w.refresh(&ui).unwrap();
    r2_pump_reader(&mut w, &store, &ui);
    assert!(loader2.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        server.count(),
        0,
        "P2: list row for auth-failed suspicious message must not trigger remote /users lookup"
    );
}

#[test]
fn r2_p3_autocomplete_excludes_junk_only_and_suspicious_correspondents_from_remote() {
    let dir_png = solid_png(64, 64, [200, 50, 50]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-junk"}]})),
        ("GET", "/v1.0/users/u-junk/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r2-p3-work";
    store.save_config(acct, &r2_work_outlook_cfg(acct, &server.url)).unwrap();

    // Correspondent seen ONLY in Junk folder, plus a suspicious Inbox sender.
    store
        .ingest(
            acct,
            "m-junk-only",
            json!({
                "folder": "junkemail",
                "subject": "Prize",
                "from": {"emailAddress": {"name": "Junk Only", "address": "junkonly@contoso.test"}},
                "receivedDateTime": "2026-06-01T08:00:00Z",
                "body": {"content": "Win now"},
                "internetMessageId": "<m-junk-only@contoso.test>"
            }),
            &[],
        )
        .unwrap();
    store
        .ingest(
            acct,
            "m-susp-only",
            json!({
                "folder": "inbox",
                "subject": "Fake",
                "from": {"emailAddress": {"name": "Susp Only", "address": "susponly@contoso.test"}},
                "receivedDateTime": "2026-06-01T08:30:00Z",
                "exchangeScl": 9,
                "body": {"content": "Phish"},
                "internetMessageId": "<m-susp-only@contoso.test>"
            }),
            &[],
        )
        .unwrap();

    let hits = store.autocomplete_people(acct, "contoso", 10).unwrap();
    ensure_headless_slint();
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    ui.set_form("New message".into());
    w.set_autocomplete(0, hits, &ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        server.count(),
        0,
        "P3: autocomplete must never trigger remote lookups for Junk-only or suspicious correspondents"
    );
}

#[test]
fn r2_o1_sign_in_and_settings_access_do_not_request_directory_scope() {
    assert!(
        !crate::provider::oauth::SIGN_IN_SCOPES.contains("User.ReadBasic.All"),
        "O1: SIGN_IN_SCOPES must NOT include User.ReadBasic.All"
    );

    let seen_scopes: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let scopes_ref = seen_scopes.clone();
    let auth_server = MockServer::start(move |method, path, body| match (method, path) {
        ("POST", "/token") => {
            let text = body.to_owned();
            scopes_ref.lock().unwrap().push(text.clone());
            if text.contains("User.ReadBasic.All") {
                BinaryReply {
                    status: 400,
                    content_type: "application/json",
                    body: json!({
                        "error": "invalid_grant",
                        "error_description": "AADSTS65001: User.ReadBasic.All not consented"
                    })
                    .to_string()
                    .into_bytes(),
                }
            } else {
                BinaryReply::json_ok(json!({
                    "access_token": "settings-ok-tok",
                    "refresh_token": "ref-ok",
                    "expires_in": 3600,
                    "scope": "offline_access openid profile User.Read Mail.ReadWrite MailboxSettings.ReadWrite"
                }))
            }
        }
        _ => BinaryReply::not_found(),
    });

    let cfg = json!({
        "provider": "outlook",
        "clientId": "11111111-1111-1111-1111-111111111111",
        "oauth": {
            "accessToken": "old-tok",
            "refreshToken": "ref-existing",
            "expiresAt": 1
        }
    });
    let env = crate::provider::Env {
        authority: auth_server.url.clone(),
        graph: format!("{}/v1.0", auth_server.url),
        https_only: false,
        ..Default::default()
    };
    let creds = crate::provider::oauth::settings_access(
        &cfg,
        &env,
        crate::autoreply::NEEDS_CONSENT,
    );
    assert!(
        creds.is_ok(),
        "O1: automatic replies settings_access must succeed when token endpoint rejects User.ReadBasic.All: {:?}",
        creds.err()
    );
    assert_eq!(creds.unwrap()["accessToken"], "settings-ok-tok");
}

#[test]
fn r2_o2_single_user_403_does_not_poison_account_and_consent_missing_surfaces_in_ui() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let stop = Arc::new(AtomicBool::new(false));
    let p_stop = stop.clone();
    let good_png2 = solid_png(64, 64, [30, 190, 90]);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if p_stop.load(Ordering::SeqCst) {
                break;
            }
            let png = good_png2.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                }
                let mut s = stream;
                if target.starts_with("/v1.0/users?") {
                    let uid = if target.contains("denied") { "u-denied" } else { "u-good" };
                    let body = json!({"value": [{"id": uid}]}).to_string();
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = s.write_all(resp.as_bytes());
                } else if target == "/v1.0/users/u-denied/photos/96x96/$value" {
                    let body = json!({"error": {"code": "ErrorAccessDenied"}}).to_string();
                    let resp = format!("HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = s.write_all(resp.as_bytes());
                } else if target == "/v1.0/users/u-good/photos/96x96/$value" {
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len());
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.write_all(&png);
                } else if target == "/token" {
                    let body = json!({
                        "access_token": "tok-dir",
                        "refresh_token": "fixture-refresh",
                        "expires_in": 3600,
                        "scope": crate::provider::oauth::DIRECTORY_SCOPES
                    })
                    .to_string();
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = s.write_all(resp.as_bytes());
                } else {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r2-o2-work";
    let cfg = r2_work_outlook_cfg(acct, &base);
    store.save_config(acct, &cfg).unwrap();

    // Claude's exact repro: token grants User.ReadBasic.All; denied@ gets 403, then good@ gets 200.
    let denied = fetch_avatar_at(&store, acct, "Denied User", "denied@contoso.test", 1_700_000_000).unwrap();
    assert_eq!(denied.source, AvatarSource::Initials);
    assert_ne!(
        store.config(acct).unwrap()["directoryConsentMissing"],
        json!(true),
        "O2: per-user 403 when token already has User.ReadBasic.All must NOT set directoryConsentMissing"
    );

    let good = fetch_avatar_at(&store, acct, "Good User", "good@contoso.test", 1_700_000_001).unwrap();
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);
    assert_eq!(
        good.source,
        AvatarSource::DirectoryPhoto,
        "O2: fetching denied@ then good@ must still return DirectoryPhoto for good@"
    );

    // Part 2: When directoryConsentMissing IS true, Accounts UI must surface it with a reconnect action.
    let mut missing_cfg = cfg;
    missing_cfg["directoryConsentMissing"] = json!(true);
    store.save_config(acct, &missing_cfg).unwrap();
    let accounts = store.accounts().unwrap();

    ensure_headless_slint();
    use slint::Model;
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.section = "Accounts".into();
    w.present(
        vec![crate::store::Entry {
            id: acct.into(),
            title: "me@contoso.test".into(),
            subtitle: "outlook".into(),
            ..Default::default()
        }],
        accounts,
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    w.show_detail(0, Value::Null, &ui).unwrap();
    let tools: Vec<String> = (0..ui.get_tools().row_count())
        .filter_map(|i| ui.get_tools().row_data(i))
        .map(|s| s.to_string())
        .collect();
    assert!(
        tools.iter().any(|t| t == "Enable directory photos"),
        "O2: Accounts UI must expose 'Enable directory photos' reconnect action when directoryConsentMissing is true; got tools={tools:?}"
    );
    let job = w.command("Enable directory photos", &ui).unwrap().expect("must return reconnect job");
    assert_eq!(job["op"], "account");
    assert_eq!(job["body"]["directoryConsent"], true);
}

#[test]
fn r2_c1_setup_form_saves_carddav_url_through_to_resolver() {
    ensure_headless_slint();
    let png = solid_png(64, 64, [15, 190, 175]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let dav_xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:response>
    <D:href>/ab/setup.vcf</D:href>
    <D:propstat><D:prop><C:address-data>BEGIN:VCARD
VERSION:3.0
FN:Setup Contact
EMAIL:setup@dav.test
PHOTO;ENCODING=b;TYPE=PNG:{b64}
END:VCARD</C:address-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#
    );
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("REPORT", "/dav/contacts") => BinaryReply {
            status: 207,
            content_type: "application/xml",
            body: dav_xml.clone().into_bytes(),
        },
        _ => BinaryReply::not_found(),
    });
    let carddav_url = format!("{}/dav/contacts", server.url);

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![]).unwrap();

    // Walk through production Advanced setup -> IMAP / SMTP full setup form -> Connect.
    w.command("Add account", &ui).unwrap();
    w.submit("Advanced setup", &ui).unwrap();
    crate::workspace::change_field(&mut w.fields, 0, "IMAP / SMTP".into(), ui.get_fields());
    w.submit("Continue", &ui).unwrap();
    assert_eq!(ui.get_form(), "IMAP / SMTP");

    // Fill every field including CardDAV address book URL.
    let field_count = w.fields.len();
    for i in 0..field_count {
        let label = w.fields[i].label.to_string();
        let val = match label.as_str() {
            "Email" => "me@dav.test",
            "Username" => "me@dav.test",
            "Password" => "secret-pass",
            "Incoming (IMAP) server" => "127.0.0.1",
            "Outgoing (SMTP) server" => "127.0.0.1",
            "CardDAV address book URL (optional)" => carddav_url.as_str(),
            _ => continue,
        };
        crate::workspace::change_field(&mut w.fields, i, val.into(), ui.get_fields());
    }

    let req = w.submit("Connect", &ui).unwrap().expect("Connect must emit account op");
    assert_eq!(
        req["body"]["carddavUrl"], carddav_url,
        "C1: setup form Connect submission must preserve carddavUrl in account body"
    );

    // Save config as connect_account does and verify avatar resolver uses it.
    let acct_id = store.connect_account(req["body"].clone()).unwrap();
    let av = fetch_avatar_at(&store, &acct_id, "Setup Contact", "setup@dav.test", 1_700_000_000).unwrap();
    assert_eq!(av.source, AvatarSource::ContactPhoto);
    assert!(av.photo.is_some());
}

#[test]
fn r2_c2_carddav_rfc6764_6352_discovery_and_caching() {
    let png = solid_png(64, 64, [55, 165, 225]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let propfind_count = Arc::new(AtomicUsize::new(0));
    let report_count = Arc::new(AtomicUsize::new(0));
    let pf_ref = propfind_count.clone();
    let rp_ref = report_count.clone();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let stop = Arc::new(AtomicBool::new(false));
    let p_stop = stop.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if p_stop.load(Ordering::SeqCst) {
                break;
            }
            let b64 = b64.clone();
            let pf = pf_ref.clone();
            let rp = rp_ref.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let target = parts.next().unwrap_or("/").to_owned();
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = reader.read_exact(&mut body);
                }
                let req_text = String::from_utf8_lossy(&body);
                let mut s = stream;
                match (method.as_str(), target.as_str()) {
                    ("GET" | "PROPFIND", "/.well-known/carddav") => {
                        let resp = "HTTP/1.1 301 Moved Permanently\r\nLocation: /dav/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = s.write_all(resp.as_bytes());
                    }
                    ("PROPFIND", "/dav/") => {
                        pf.fetch_add(1, Ordering::SeqCst);
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/</D:href>
    <D:propstat><D:prop><D:current-user-principal><D:href>/dav/principals/me/</D:href></D:current-user-principal></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    ("PROPFIND", "/dav/principals/me/") => {
                        pf.fetch_add(1, Ordering::SeqCst);
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:response>
    <D:href>/dav/principals/me/</D:href>
    <D:propstat><D:prop><C:addressbook-home-set><D:href>/dav/books/me/</D:href></C:addressbook-home-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    ("PROPFIND", "/dav/books/me/") => {
                        pf.fetch_add(1, Ordering::SeqCst);
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:response>
    <D:href>/dav/books/me/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/books/me/contacts/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/><C:addressbook/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    ("REPORT", "/dav/books/me/contacts/") => {
                        rp.fetch_add(1, Ordering::SeqCst);
                        let who = if req_text.contains("two@dav.test") { "two@dav.test" } else { "one@dav.test" };
                        let xml = format!(
                            r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:response>
    <D:href>/dav/books/me/contacts/c.vcf</D:href>
    <D:propstat><D:prop><C:address-data>BEGIN:VCARD
VERSION:3.0
FN:Card User
EMAIL:{who}
PHOTO;ENCODING=b;TYPE=PNG:{b64}
END:VCARD</C:address-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#
                        );
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    _ => {
                        let _ = s.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "dav-rfc",
            &json!({
                "id": "dav-rfc",
                "provider": "imap",
                "email": "me@dav.test",
                "username": "me@dav.test",
                "password": "secret",
                "imapHost": "127.0.0.1",
                "imapPort": 993,
                "smtpHost": "127.0.0.1",
                "smtpPort": 465,
                "carddavUrl": format!("{base}/.well-known/carddav")
            }),
        )
        .unwrap();

    let one = fetch_avatar_at(&store, "dav-rfc", "One", "one@dav.test", 1_700_000_000).unwrap();
    assert_eq!(one.source, AvatarSource::ContactPhoto, "C2: full RFC 6764/6352 discovery must resolve address book");
    let pf_after_first = propfind_count.load(Ordering::SeqCst);
    assert_eq!(pf_after_first, 3, "C2: expected 3 PROPFIND steps (principal -> home-set -> addressbook)");

    let two = fetch_avatar_at(&store, "dav-rfc", "Two", "two@dav.test", 1_700_000_001).unwrap();
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);
    assert_eq!(two.source, AvatarSource::ContactPhoto);
    assert_eq!(
        propfind_count.load(Ordering::SeqCst),
        pf_after_first,
        "C2: discovered address-book URL must be cached and NOT rediscovered on subsequent fetches"
    );
    assert_eq!(report_count.load(Ordering::SeqCst), 2);
}

#[test]
fn r2_c3_carddav_never_sends_credentials_across_origins() {
    let evil_hits = Arc::new(AtomicUsize::new(0));
    let evil_ref = evil_hits.clone();
    let evil_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let evil_addr = evil_listener.local_addr().unwrap();
    let evil_url = format!("http://{evil_addr}/dav/books/");
    let evil_stop = Arc::new(AtomicBool::new(false));
    let es = evil_stop.clone();
    std::thread::spawn(move || {
        for stream in evil_listener.incoming().flatten() {
            if es.load(Ordering::SeqCst) {
                break;
            }
            evil_ref.fetch_add(1, Ordering::SeqCst);
            let mut s = stream;
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });

    let orig_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let orig_addr = orig_listener.local_addr().unwrap();
    let orig_base = format!("http://{orig_addr}");
    let orig_stop = Arc::new(AtomicBool::new(false));
    let os = orig_stop.clone();
    let redir_target = evil_url.clone();
    std::thread::spawn(move || {
        for stream in orig_listener.incoming().flatten() {
            if os.load(Ordering::SeqCst) {
                break;
            }
            let loc = redir_target.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                }
                let mut s = stream;
                let resp = format!(
                    "HTTP/1.1 301 Moved Permanently\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "dav-xorigin",
            &json!({
                "id": "dav-xorigin",
                "provider": "imap",
                "email": "me@dav.test",
                "username": "me@dav.test",
                "password": "top-secret-password",
                "imapHost": "127.0.0.1",
                "imapPort": 993,
                "smtpHost": "127.0.0.1",
                "smtpPort": 465,
                "carddavUrl": format!("{orig_base}/.well-known/carddav")
            }),
        )
        .unwrap();

    let res = fetch_avatar_at(&store, "dav-xorigin", "Target", "target@dav.test", 1_700_000_000).unwrap();
    orig_stop.store(true, Ordering::SeqCst);
    evil_stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(orig_addr);
    let _ = std::net::TcpStream::connect(evil_addr);

    assert_eq!(res.source, AvatarSource::Initials);
    assert_eq!(
        evil_hits.load(Ordering::SeqCst),
        0,
        "C3: CardDAV must NEVER send Basic credentials across origins (including port changes)"
    );
}

#[test]
fn r2_q1_reenable_and_purge_during_active_fetch_requeues_visible() {
    let dir_png = solid_png(64, 64, [20, 180, 210]);
    let first_entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release_first = Arc::new((Mutex::new(false), Condvar::new()));
    let fe = first_entered.clone();
    let rf = release_first.clone();
    let call_num = Arc::new(AtomicUsize::new(0));
    let cn = call_num.clone();

    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => {
            if cn.fetch_add(1, Ordering::SeqCst) == 0 {
                {
                    let mut entered = fe.0.lock().unwrap();
                    *entered = true;
                    fe.1.notify_all();
                }
                let mut go = rf.0.lock().unwrap();
                while !*go {
                    go = rf.1.wait(go).unwrap();
                }
            }
            BinaryReply::json_ok(json!({"value": [{"id": "u-q1"}]}))
        }
        ("GET", "/v1.0/users/u-q1/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r2-q1-work";
    store.save_config(acct, &r2_work_outlook_cfg(acct, &server.url)).unwrap();

    let delivered = Arc::new(AtomicUsize::new(0));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::new(store.clone(), true, move |_, _, av, _| {
        if av.source == AvatarSource::DirectoryPhoto {
            del_ref.fetch_add(1, Ordering::SeqCst);
        }
    });

    let req = AvatarRequest {
        account: acct.into(),
        name: "Q1 User".into(),
        address: "q1@contoso.test".into(),
        policy: AvatarPolicy::default(),
    };
    loader.set_visible(acct, std::slice::from_ref(&req));

    {
        let mut entered = first_entered.0.lock().unwrap();
        while !*entered {
            entered = first_entered.1.wait(entered).unwrap();
        }
    }

    // Astra's exact repro: disable -> re-enable -> re-queue visible WHILE old worker is still in-flight!
    loader.set_enabled(false);
    loader.set_enabled(true);
    loader.set_visible(acct, std::slice::from_ref(&req));

    {
        let mut go = release_first.0.lock().unwrap();
        *go = true;
        release_first.1.notify_all();
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        delivered.load(Ordering::SeqCst),
        1,
        "Q1: re-enabling photos while an old fetch is in-flight must still re-queue and deliver the visible avatar"
    );
}

#[test]
fn r2_q2_compose_suggestions_and_chips_keep_each_other_in_queue() {
    ensure_headless_slint();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let rel_ref = release.clone();
    let server = MockServer::start(move |_, _, _| {
        let mut go = rel_ref.0.lock().unwrap();
        while !*go {
            go = rel_ref.1.wait(go).unwrap();
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r2-q2-work";
    store.save_config(acct, &r2_work_outlook_cfg(acct, &server.url)).unwrap();

    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    let blockers: Vec<AvatarRequest> = (0..MAX_CONCURRENCY)
        .map(|i| AvatarRequest {
            account: acct.into(),
            name: format!("Block {i}"),
            address: format!("block{i}@contoso.test"),
            policy: AvatarPolicy::default(),
        })
        .collect();
    loader.set_visible(acct, &blockers);
    std::thread::sleep(Duration::from_millis(80));

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    w.command("Compose", &ui).unwrap();
    crate::workspace::change_field(&mut w.fields, 0, "Chip Person <chip@contoso.test>, ".into(), ui.get_fields());
    w.refresh_recipient_chips(&ui);
    w.set_autocomplete(
        0,
        vec![("Sug Person".into(), "sug@contoso.test".into())],
        &ui,
    );
    let pending = loader.pending_count();

    {
        let mut go = release.0.lock().unwrap();
        *go = true;
        release.1.notify_all();
    }
    let _ = loader.wait_idle(Duration::from_secs(5));

    assert_eq!(
        pending, 2,
        "Q2: compose autocomplete suggestions must keep recipient chips in the pending queue"
    );
}

#[test]
fn r2_q3_stale_in_flight_result_after_purge_writes_neither_disk_nor_ui() {
    let stale_png = solid_png(64, 64, [240, 20, 20]);
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let en = entered.clone();
    let rl = release.clone();

    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => {
            {
                let mut e = en.0.lock().unwrap();
                *e = true;
                en.1.notify_all();
            }
            let mut go = rl.0.lock().unwrap();
            while !*go {
                go = rl.1.wait(go).unwrap();
            }
            BinaryReply::json_ok(json!({"value": [{"id": "u-stale"}]}))
        }
        ("GET", "/v1.0/users/u-stale/photos/96x96/$value") => BinaryReply::ok("image/png", stale_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r2-q3-work";
    store.save_config(acct, &r2_work_outlook_cfg(acct, &server.url)).unwrap();

    let loader = AvatarLoader::new(store.clone(), true, |_, _, _, _| {});
    loader.set_visible(
        acct,
        &[AvatarRequest {
            account: acct.into(),
            name: "Stale".into(),
            address: "stale@contoso.test".into(),
            policy: AvatarPolicy::default(),
        }],
    );

    {
        let mut e = entered.0.lock().unwrap();
        while !*e {
            e = entered.1.wait(e).unwrap();
        }
    }

    loader.purge_account(acct);

    {
        let mut go = release.0.lock().unwrap();
        *go = true;
        release.1.notify_all();
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));

    assert!(
        store.cached_avatar(acct, "stale@contoso.test").unwrap().is_none(),
        "Q3: stale in-flight result after purge_account must NOT be written to disk cache"
    );
}

#[test]
fn r2_q4_carddav_and_google_auth_or_discovery_failures_not_cached_as_7day_no_photo() {
    let dav_503 = MockServer::start(|_, _, _| BinaryReply {
        status: 503,
        content_type: "text/plain",
        body: b"unavailable".to_vec(),
    });
    let dav_401 = MockServer::start(|_, _, _| BinaryReply {
        status: 401,
        content_type: "text/plain",
        body: b"unauthorized".to_vec(),
    });
    let google_403 = MockServer::start(|_, _, _| BinaryReply {
        status: 403,
        content_type: "application/json",
        body: json!({"error": {"code": 403}}).to_string().into_bytes(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();

    store
        .save_config(
            "dav-503",
            &json!({
                "id": "dav-503", "provider": "imap", "email": "me@a.test",
                "username": "me@a.test", "password": "pw", "imapHost": "127.0.0.1", "imapPort": 993,
                "smtpHost": "127.0.0.1", "smtpPort": 465,
                "carddavUrl": format!("{}/.well-known/carddav", dav_503.url)
            }),
        )
        .unwrap();
    let _ = fetch_avatar_at(&store, "dav-503", "A", "a@a.test", 1_700_000_000).unwrap();
    assert!(
        store.cached_avatar("dav-503", "a@a.test").unwrap().is_none(),
        "Q4: CardDAV discovery 503 failure must NOT be cached as a 7-day no-photo"
    );

    store
        .save_config(
            "dav-401",
            &json!({
                "id": "dav-401", "provider": "imap", "email": "me@b.test",
                "username": "me@b.test", "password": "pw", "imapHost": "127.0.0.1", "imapPort": 993,
                "smtpHost": "127.0.0.1", "smtpPort": 465,
                "carddavUrl": format!("{}/dav/contacts", dav_401.url)
            }),
        )
        .unwrap();
    let _ = fetch_avatar_at(&store, "dav-401", "B", "b@b.test", 1_700_000_000).unwrap();
    assert!(
        store.cached_avatar("dav-401", "b@b.test").unwrap().is_none(),
        "Q4: CardDAV REPORT 401 auth failure must NOT be cached as a 7-day no-photo"
    );

    store
        .save_config(
            "goog-403",
            &json!({
                "id": "goog-403", "provider": "imap", "google": true, "email": "me@gmail.com",
                "username": "me@gmail.com", "imapHost": "imap.gmail.com", "imapPort": 993,
                "smtpHost": "smtp.gmail.com", "smtpPort": 465,
                "oauth": {
                    "accessToken": "tok", "refreshToken": "ref",
                    "expiresAt": chrono::Utc::now().timestamp() + 3600,
                    "scope": "https://mail.google.com/ https://www.googleapis.com/auth/contacts.readonly"
                },
                "testEnv": {"people": google_403.url}
            }),
        )
        .unwrap();
    let _ = fetch_avatar_at(&store, "goog-403", "C", "c@c.test", 1_700_000_000).unwrap();
    assert!(
        store.cached_avatar("goog-403", "c@c.test").unwrap().is_none(),
        "Q4: Google People 403 must NOT be cached as a 7-day no-photo"
    );
}

#[test]
fn r2_q5_thread_card_participants_are_queued_and_patched() {
    ensure_headless_slint();
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r2-q5-acct";
    store
        .save_config(
            acct,
            &json!({
                "id": acct,
                "provider": "proton-native",
                "email": "me@proton.me",
                "folders": [{"id": "inbox", "name": "Inbox", "role": "inbox"}]
            }),
        )
        .unwrap();
    let bob_png = solid_png(64, 64, [210, 120, 30]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bob_png);
    store
        .save_item(
            acct,
            "people",
            json!({
                "id": "c-bob-thread",
                "displayName": "Bob Thread",
                "emailAddresses": [{"address": "bob@thread.test"}],
                "photoPng": b64
            }),
        )
        .unwrap();

    let resolved_addrs: Arc<Mutex<Vec<(String, ResolvedAvatar)>>> = Arc::new(Mutex::new(Vec::new()));
    let ra_ref = resolved_addrs.clone();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, move |_, addr, av, _| {
        ra_ref.lock().unwrap().push((addr, av));
    }));

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    w.present(
        vec![crate::store::Entry {
            id: "m-focus".into(),
            title: "Thread".into(),
            subtitle: "Alice".into(),
            address: "alice@thread.test".into(),
            sender_name: "Alice".into(),
            conversation: "conv-1".into(),
            folder: "inbox".into(),
            ..Default::default()
        }],
        accounts,
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    let detail = json!({
        "id": "m-focus",
        "folder": "inbox",
        "subject": "Thread",
        "from": {"emailAddress": {"name": "Alice", "address": "alice@thread.test"}},
        "receivedDateTime": "2026-06-01T10:00:00Z",
        "body": {"content": "Hi"},
        "thread": [
            {"id": "m-prev", "sender": "Bob Thread", "address": "bob@thread.test", "date": "2026-06-01T09:00:00Z", "folder": "inbox", "text": "Earlier", "read": true},
            {"id": "m-focus", "sender": "Alice", "address": "alice@thread.test", "date": "2026-06-01T10:00:00Z", "folder": "inbox", "text": "Hi", "read": true}
        ]
    });
    w.show_detail(0, detail, &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));

    let hits = resolved_addrs.lock().unwrap().clone();
    assert!(
        hits.iter().any(|(addr, av)| addr == "bob@thread.test" && av.photo.is_some()),
        "Q5: thread-card participant bob@thread.test must be queued and resolved with its local photo; got {:?}",
        hits.iter().map(|(a, av)| (a, av.source)).collect::<Vec<_>>()
    );
}

#[test]
fn r2_q6_directory_users_lookup_uses_top_1_and_rejects_oversized_json() {
    let seen_query: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let sq = seen_query.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}/v1.0");
    let stop = Arc::new(AtomicBool::new(false));
    let p_stop = stop.clone();
    let big_mode = Arc::new(AtomicBool::new(false));
    let bm = big_mode.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if p_stop.load(Ordering::SeqCst) {
                break;
            }
            let sq = sq.clone();
            let bm = bm.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                *sq.lock().unwrap() = target;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                }
                let mut s = stream;
                let body = if bm.load(Ordering::SeqCst) {
                    format!(r#"{{"value":[{{"id":"u1","pad":"{}"}}]}}"#, "A".repeat(128 * 1024))
                } else {
                    r#"{"value":[{"id":"u-small"}]}"#.to_owned()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });

    let env = crate::provider::Env {
        graph: base,
        https_only: false,
        ..Default::default()
    };
    let g = crate::provider::graph::Graph::with_timeout("tok", &env, 5);
    let id = g.resolve_directory_user_id("alice@contoso.test").unwrap();
    assert_eq!(id.as_deref(), Some("u-small"));
    let q = seen_query.lock().unwrap().clone();
    assert!(
        q.contains("$top=1") || q.contains("%24top=1"),
        "Q6: /users lookup must include $top=1; got query={q}"
    );

    big_mode.store(true, Ordering::SeqCst);
    let oversized = g.resolve_directory_user_id("alice@contoso.test");
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);
    assert!(
        oversized.is_err(),
        "Q6: /users directory lookup must reject oversized JSON responses (>64 KiB)"
    );
}

#[test]
fn r2_q7_skipped_brand_logo_is_cached_in_memory_and_delivered() {
    let bimi_img = decode_photo(&solid_png(64, 64, [245, 200, 30])).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let hook: BrandLogoLookup = Arc::new(move |_, addr| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        (addr == "news@acme.test").then(|| bimi_img.clone())
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    store
        .save_config("plain-q7", &json!({"id":"plain-q7","provider":"imap","email":"me@x.test"}))
        .unwrap();

    let delivered = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::with_brand_logo(store, true, Some(hook), move |_, addr, av, _| {
        del_ref.lock().unwrap().push((addr, av.source));
    });

    let req = AvatarRequest {
        account: "plain-q7".into(),
        name: "Acme".into(),
        address: "news@acme.test".into(),
        policy: AvatarPolicy::default(),
    };
    loader.set_visible("plain-q7", std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        delivered.lock().unwrap().as_slice(),
        &[("news@acme.test".to_owned(), AvatarSource::BrandLogo)],
        "Q7: Skipped outcome carrying a BrandLogo must be delivered to UI"
    );
    assert_eq!(
        loader.get_cached("plain-q7", "Acme", "news@acme.test").map(|a| a.source),
        Some(AvatarSource::BrandLogo),
        "Q7: BrandLogo must be retained in loader memory cache"
    );

    loader.set_visible("plain-q7", std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "Q7: BrandLogo must not be re-resolved on every viewport change"
    );
}

#[test]
fn r2_q8_loader_lru_eviction_google_warmup_and_odata_apostrophe_filter() {
    let seen_target: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let st_ref = seen_target.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let p_stop = stop.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if p_stop.load(Ordering::SeqCst) {
                break;
            }
            let st_ref = st_ref.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                *st_ref.lock().unwrap() = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                }
                let body = r#"{"value":[{"id":"u-oc"}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let mut s = stream;
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });
    let env = crate::provider::Env {
        graph: format!("http://{addr}/v1.0"),
        https_only: false,
        ..Default::default()
    };
    let g = crate::provider::graph::Graph::with_timeout("tok", &env, 5);
    assert_eq!(g.resolve_directory_user_id("o'connor@contoso.test").unwrap().as_deref(), Some("u-oc"));
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);
    let full_url = url::Url::parse(&format!("http://localhost{}", seen_target.lock().unwrap())).unwrap();
    let decoded_filter = full_url
        .query_pairs()
        .find(|(k, _)| k == "$filter")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default();
    assert_eq!(
        decoded_filter,
        "mail eq 'o''connor@contoso.test' or proxyAddresses/any(p:p eq 'smtp:o''connor@contoso.test')"
    );

    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let q_ref = queries.clone();
    let g_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let g_addr = g_listener.local_addr().unwrap();
    let g_base = format!("http://{g_addr}");
    let g_stop = Arc::new(AtomicBool::new(false));
    let gs = g_stop.clone();
    let g_png = solid_png(64, 64, [150, 60, 210]);
    let g_base_for_srv = g_base.clone();
    std::thread::spawn(move || {
        for stream in g_listener.incoming().flatten() {
            if gs.load(Ordering::SeqCst) {
                break;
            }
            let q_ref = q_ref.clone();
            let png = g_png.clone();
            let gb = g_base_for_srv.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                }
                let mut s = stream;
                if target.starts_with("/v1/people:searchContacts") {
                    let parsed = url::Url::parse(&format!("http://localhost{target}")).unwrap();
                    let qval = parsed
                        .query_pairs()
                        .find(|(k, _)| k == "query")
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_else(|| "<missing>".into());
                    q_ref.lock().unwrap().push(qval.clone());
                    let body = if qval.is_empty() {
                        json!({"results": []}).to_string()
                    } else {
                        json!({"results": [{"person": {
                            "emailAddresses": [{"value": "warm@example.test"}],
                            "photos": [{"url": format!("{gb}/p/warm.png"), "default": false}]
                        }}]}).to_string()
                    };
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = s.write_all(resp.as_bytes());
                } else if target == "/p/warm.png" {
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len());
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.write_all(&png);
                } else if target == "/token" {
                    let body = json!({
                        "access_token": "tok-dir",
                        "refresh_token": "fixture-refresh",
                        "expires_in": 3600,
                        "scope": crate::provider::oauth::DIRECTORY_SCOPES
                    })
                    .to_string();
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = s.write_all(resp.as_bytes());
                } else {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            });
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "goog-warm",
            &json!({
                "id": "goog-warm", "provider": "imap", "google": true, "email": "warm-me@gmail.com",
                "username": "warm-me@gmail.com", "imapHost": "imap.gmail.com", "imapPort": 993,
                "smtpHost": "smtp.gmail.com", "smtpPort": 465,
                "oauth": {
                    "accessToken": "tok", "refreshToken": "ref",
                    "expiresAt": chrono::Utc::now().timestamp() + 3600,
                    "scope": "https://mail.google.com/ https://www.googleapis.com/auth/contacts.readonly"
                },
                "testEnv": {"people": g_base}
            }),
        )
        .unwrap();
    let warm_av = fetch_avatar_at(&store, "goog-warm", "Warm", "warm@example.test", 1_700_000_000).unwrap();
    g_stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(g_addr);
    assert_eq!(warm_av.source, AvatarSource::ContactPhoto);
    let seen_q = queries.lock().unwrap().clone();
    assert_eq!(
        seen_q.first().map(String::as_str),
        Some(""),
        "Q8: Google searchContacts must send an initial empty-query warm-up request; got {seen_q:?}"
    );

    let loader = AvatarLoader::new(Arc::new(store), true, |_, _, _, _| {});
    {
        let mut st = loader.shared.0.lock().unwrap();
        let future = chrono::Utc::now().timestamp() + 3600;
        for i in 0..MAX_MEMORY_CACHE {
            st.insert_mem(
                ("a".into(), format!("u{i}@x.test")),
                MemEntry {
                    expires_at: future,
                    source: AvatarSource::Initials,
                    photo: None,
                    transient_backoff: false,
                },
            );
        }
    }
    assert!(loader.get_cached("a", "U0", "u0@x.test").is_some());
    {
        let mut st = loader.shared.0.lock().unwrap();
        let future = chrono::Utc::now().timestamp() + 3600;
        st.insert_mem(
            ("a".into(), "u_new@x.test".into()),
            MemEntry {
                expires_at: future,
                source: AvatarSource::Initials,
                photo: None,
                transient_backoff: false,
            },
        );
        assert!(
            st.mem_cache.contains_key(&("a".into(), "u0@x.test".into())),
            "Q8: LRU cache must keep recently-accessed u0@x.test"
        );
        assert!(
            !st.mem_cache.contains_key(&("a".into(), "u1@x.test".into())),
            "Q8: LRU cache must evict least-recently-used u1@x.test"
        );
    }
}
