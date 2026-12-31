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
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                "authHeaders": [{
                    "kind": "auth",
                    "aboveBoundary": true,
                    "value": "spf=pass smtp.mailfrom=external.test; dkim=pass header.d=external.test; dmarc=pass header.from=external.test"
                }],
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
    let hook: BrandLogoLookup = Arc::new(move |_acct, addr, _policy| {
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
                "imapHost": "mail.x.test",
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
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                "authHeaders": [{
                    "kind": "auth",
                    "aboveBoundary": true,
                    "value": "mail.x.test; spf=pass smtp.mailfrom=x.test; dkim=pass header.d=x.test; dmarc=pass header.from=x.test"
                }],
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

    // Pixel test: LTR puts green avatar on the left edge of the list column; RTL mirrors
    // both the list column and the avatar inside it to the right edge!
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1180, 740));
    let avg_green_offset_in_list = |rtl: bool| -> f64 {
        ui.set_rtl(rtl);
        slint::platform::update_timers_and_animations();
        let shot = ui.window().take_snapshot().unwrap();
        let w_px = shot.width() as usize;
        // In 1180px window: LTR list column sits at x=278..602; RTL list column sits at x=578..902.
        let (x_start, x_end) = if rtl { (575usize, 905usize) } else { (275usize, 605usize) };
        let mut sum_x = 0usize;
        let mut count = 0usize;
        for y in 120..240 {
            for x in x_start..x_end {
                let p = shot.as_slice()[y * w_px + x];
                if p.g > 180 && p.r < 80 && p.b < 80 {
                    sum_x += x - x_start;
                    count += 1;
                }
            }
        }
        assert!(count >= 200, "expected green avatar pixels in list row for rtl={rtl}, found {count}");
        sum_x as f64 / count as f64
    };
    let ltr_off = avg_green_offset_in_list(false);
    let rtl_off = avg_green_offset_in_list(true);
    assert!(
        rtl_off > ltr_off + 150.0,
        "RTL must mirror list row avatar from left ({ltr_off:.1}) to right ({rtl_off:.1}) inside the list column"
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
        ..AvatarPolicy::trusted_surface()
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
            &json!({"id":"a1","provider":"imap","email":"me@x.test","imapHost":"mail.x.test","folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]}),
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
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                    "authHeaders": [{
                        "kind": "auth",
                        "aboveBoundary": true,
                        "value": "mail.x.test; spf=pass smtp.mailfrom=x.test; dkim=pass header.d=x.test; dmarc=pass header.from=x.test"
                    }],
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

    let delivered = Arc::new(Mutex::new(Vec::<(u64, String, Vec<(String, String, bool)>)>::new()));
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
            block_reason: Some(crate::pictures::BlockReason::AuthFailure),
            detail: None,
            authorship: crate::pictures::Authorship::Failed,
            is_junk: false,
            failed_pictures: false,
            enriched_policy: None,
            enrichment_pending: false,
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
            block_reason: None,
            detail: None,
            authorship: crate::pictures::Authorship::Signed("contoso.test".into()),
            is_junk: false,
            failed_pictures: false,
            enriched_policy: None,
            enrichment_pending: false,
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
                    ..Default::default()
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
                    ..Default::default()
                },
            },
        ],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        server.count(),
        0,
        "P2: when all visible slots for an address are suspicious or unverified, 0 remote lookups run"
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
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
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
            "Incoming (IMAP) server" => "127.0.0.1",
            "Outgoing (SMTP) server" => "127.0.0.1",
            "CardDAV address book URL (optional)" => carddav_url.as_str(),
            _ => continue,
        };
        crate::workspace::change_field(&mut w.fields, i, val.into(), ui.get_fields());
    }

    assert!(!w.fields.iter().any(|field| field.secret));
    w.submit("Continue", &ui).unwrap();
    let secret = uuid::Uuid::new_v4().to_string();
    w.fields.iter_mut().find(|field| field.secret).unwrap().value = secret.into();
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
        policy: AvatarPolicy::trusted_surface(),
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
            policy: AvatarPolicy::trusted_surface(),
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
            policy: AvatarPolicy::trusted_surface(),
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
            {"id": "m-prev", "sender": "Bob Thread", "address": "bob@thread.test", "date": "2026-06-01T09:00:00Z", "folder": "inbox", "text": "Earlier", "read": true, "verdictKnown": true, "authorship": "signed"},
            {"id": "m-focus", "sender": "Alice", "address": "alice@thread.test", "date": "2026-06-01T10:00:00Z", "folder": "inbox", "text": "Hi", "read": true, "verdictKnown": true, "authorship": "signed"}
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
    let hook: BrandLogoLookup = Arc::new(move |_, addr, _policy| {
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
        policy: AvatarPolicy::trusted_surface(),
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
                    serve_until: future,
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
                serve_until: future,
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

// =========================================================================
// Round 3 real-boundary TDD tests (Astra + Claude on 710114d): Items 1–12
// and LOW. Written first against production boundaries using example.test.
// =========================================================================

fn r3_work_outlook_cfg(id: &str, url: &str) -> Value {
    json!({
        "id": id,
        "provider": "outlook",
        "clientId": "11111111-1111-1111-1111-111111111111",
        "email": "me@example.test",
        "homeId": "u1.tenant-example-1234",
        "folders": [
            {"id": "inbox", "name": "Inbox", "role": "inbox"},
            {"id": "sentitems", "name": "Sent Items", "role": "sent"},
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

/// Item 1 (Claude F1): Switching from an allowed message to a 2-message suspicious
/// conversation must NOT leak message A's reading_avatar_policy through show_thread.
#[test]
fn r3_01_switching_from_allowed_message_leaks_previous_policy_to_new_selection() {
    ensure_headless_slint();
    let png = solid_png(64, 64, [40, 120, 230]);
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_h = seen.clone();
    let server = MockServer::start(move |method, path, query| {
        seen_h.lock().unwrap().push(format!("{method} {path}?{query}"));
        match (method, path) {
            ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u1"}]})),
            ("GET", p) if p.ends_with("/$value") => BinaryReply::ok("image/png", png.clone()),
            _ => BinaryReply::not_found(),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-hold";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    w.conversations = false;
    let clean = crate::store::Entry {
        id: "m-clean".into(),
        title: "Hi".into(),
        subtitle: "Clean".into(),
        address: "clean@example.test".into(),
        sender_name: "Clean".into(),
        folder: "inbox".into(),
        verdict_known: true,
        ..Default::default()
    };
    let susp = crate::store::Entry {
        id: "m-susp".into(),
        title: "Wire".into(),
        subtitle: "Boss".into(),
        address: "spoofed@example.test".into(),
        sender_name: "Boss".into(),
        folder: "inbox".into(),
        suspicious: true,
        verdict_known: true,
        ..Default::default()
    };
    w.present(vec![clean, susp], accounts, vec![], (0, 0), &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    w.show_detail(
        0,
        json!({
            "id": "m-clean", "folder": "inbox", "subject": "Hi", "pictureKey": "k1",
            "from": {"emailAddress": {"name": "Clean", "address": "clean@example.test"}},
            "receivedDateTime": "2026-06-01T10:00:00Z", "body": {"content": "x"}
        }),
        &ui,
    )
    .unwrap();
    crate::pictures::install_with_banner(
        &mut w,
        &ui,
        crate::pictures::BannerState {
            blocked: false,
            trusted: true,
            known_sender: true,
            sender: "clean@example.test".into(),
            block_reason: None,
            detail: None,
            authorship: crate::pictures::Authorship::Signed("example.test".into()),
            is_junk: false,
            failed_pictures: false,
            enriched_policy: None,
            enrichment_pending: false,
        },
        [1u8; 32],
        false,
        vec![],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        seen.lock().unwrap().iter().any(|r| r.contains("clean")),
        "sanity: clean verdict fetched"
    );
    seen.lock().unwrap().clear();

    // Open the suspicious 2-message conversation; its verdict has not arrived yet.
    w.show_detail(
        1,
        json!({
            "id": "m-susp", "folder": "inbox", "subject": "Wire", "pictureKey": "k2",
            "from": {"emailAddress": {"name": "Boss", "address": "spoofed@example.test"}},
            "receivedDateTime": "2026-06-01T11:00:00Z", "body": {"content": "y"},
            "thread": [
                {"id": "m-old", "sender": "Me", "address": "me@example.test", "folder": "sentitems", "date": "2026-06-01T10:30:00Z", "text": "a", "read": true},
                {"id": "m-susp", "sender": "Boss", "address": "spoofed@example.test", "folder": "inbox", "date": "2026-06-01T11:00:00Z", "text": "y", "read": true}
            ]
        }),
        &ui,
    )
    .unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    let leaked: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.contains("spoofed"))
        .cloned()
        .collect();
    assert!(
        leaked.is_empty(),
        "R3-1: suspicious sender looked up before its verdict: {leaked:?}"
    );
}

/// Item 2 (Astra 1): Generic IMAP auth failures from the account's trusted IMAP host
/// must mark briefs & reading-pane records suspicious and block remote avatar lookups.
#[test]
fn r3_02_generic_imap_auth_fail_blocks_remote_avatar() {
    ensure_headless_slint();
    let png = solid_png(64, 64, [20, 180, 150]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let dav_xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:response><D:href>/dav/s.vcf</D:href><D:propstat><D:prop><C:address-data>BEGIN:VCARD
VERSION:3.0
FN:Spoof IMAP
EMAIL:spoof-imap@example.test
PHOTO;ENCODING=b;TYPE=PNG:{b64}
END:VCARD</C:address-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>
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

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-imap-auth";
    store
        .save_config(
            acct,
            &json!({
                "id": acct,
                "provider": "imap",
                "email": "me@example.test",
                "username": "me@example.test",
                "password": "pw",
                "imapHost": "mail.example.test",
                "imapPort": 993,
                "smtpHost": "smtp.example.test",
                "smtpPort": 465,
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}],
                "carddavUrl": format!("{}/dav/contacts", server.url)
            }),
        )
        .unwrap();

    store
        .ingest(
            acct,
            "m-imap-fail",
            json!({
                "folder": "INBOX",
                "subject": "Spoofed Generic IMAP",
                "from": {"emailAddress": {"name": "Spoof IMAP", "address": "spoof-imap@example.test"}},
                "receivedDateTime": "2026-06-01T10:00:00Z",
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                "authHeaders": [{
                    "kind": "auth",
                    "aboveBoundary": true,
                    "value": "mail.example.test; spf=fail; dkim=fail; dmarc=fail"
                }],
                "body": {"content": "Pay now"},
                "internetMessageId": "<m-imap-fail@example.test>"
            }),
            &[],
        )
        .unwrap();

    let entries = store.mail(acct, "INBOX", "", 0, false, false, &|| false).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0].suspicious,
        "R3-2: Generic IMAP message with failing Authentication-Results from imapHost must set Entry.suspicious=true"
    );

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    w.conversations = false;
    w.refresh(&ui).unwrap();
    r2_pump_reader(&mut w, &store, &ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        server.count(),
        0,
        "R3-2: Generic IMAP auth-failed sender must make 0 remote CardDAV photo lookups"
    );

    // Also verify the authorship verdict plug-in hook for t3/authorship:
    // PathOnly and ForeignTenant MUST block same-tenant directory photo lookups; Signed allows them.
    let dir_png = solid_png(64, 64, [20, 120, 220]);
    let dir_srv = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-auth"}]})),
        ("GET", "/v1.0/users/u-auth/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });
    let dir_acct = "r3-authorship";
    store.save_config(dir_acct, &r3_work_outlook_cfg(dir_acct, &dir_srv.url)).unwrap();
    for bad_verdict in [AuthorshipVerdict::PathOnly, AuthorshipVerdict::ForeignTenant] {
        let pol = AvatarPolicy {
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            suspicious: false,
            pictures_allowed: true,
            authorship: bad_verdict,
        };
        let out = resolve_avatar(
            &store,
            dir_acct,
            "Colleague",
            "colleague@example.test",
            1_700_000_000,
            &pol,
            None,
            &|| false,
        )
        .unwrap();
        assert_eq!(out.into_resolved("Colleague", "colleague@example.test").source, AvatarSource::Initials);
    }
    assert_eq!(
        dir_srv.count(),
        0,
        "R3-2: PathOnly and ForeignTenant authorship verdicts must make 0 same-tenant directory lookups"
    );
    let signed_pol = AvatarPolicy {
        folder: "inbox".into(),
        folder_role: "inbox".into(),
        suspicious: false,
        pictures_allowed: true,
        authorship: AuthorshipVerdict::Signed,
    };
    let signed_out = resolve_avatar(
        &store,
        dir_acct,
        "Colleague",
        "colleague@example.test",
        1_700_000_001,
        &signed_pol,
        None,
        &|| false,
    )
    .unwrap();
    assert_eq!(
        signed_out.into_resolved("Colleague", "colleague@example.test").source,
        AvatarSource::DirectoryPhoto,
        "R3-2: Signed authorship verdict must allow same-tenant directory photo lookup"
    );
}

/// Item 3 (Astra 2): A preliminary picture decision while Microsoft policy-header
/// enrichment is still pending must NOT release remote avatar lookups until enrichment settles.
#[test]
fn r3_03_preliminary_picture_verdict_holds_avatar_until_policy_headers_enrichment_settles() {
    let dir_png = solid_png(64, 64, [30, 130, 230]);
    let headers_entered = Arc::new((Mutex::new(false), Condvar::new()));
    let headers_release = Arc::new((Mutex::new(false), Condvar::new()));
    let he = headers_entered.clone();
    let hr = headers_release.clone();
    let dir_calls = Arc::new(AtomicUsize::new(0));
    let dc = dir_calls.clone();

    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/me/messages/remote-delayed") => {
            {
                let mut e = he.0.lock().unwrap();
                *e = true;
                he.1.notify_all();
            }
            let mut go = hr.0.lock().unwrap();
            while !*go {
                go = hr.1.wait(go).unwrap();
            }
            BinaryReply::json_ok(json!({
                "internetMessageHeaders": [
                    {"name": "Authentication-Results", "value": "mx.protection.outlook.com; spf=fail; dkim=fail; dmarc=fail"},
                    {"name": "X-Forefront-Antispam-Report", "value": "SCL:9;"}
                ]
            }))
        }
        ("GET", "/v1.0/users") => {
            dc.fetch_add(1, Ordering::SeqCst);
            BinaryReply::json_ok(json!({"value": [{"id": "u-delay"}]}))
        }
        ("GET", "/v1.0/users/u-delay/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-p3-enrich";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();
    store
        .ingest(
            acct,
            "m-delay",
            json!({
                "remote": "remote-delayed",
                "folder": "inbox",
                "subject": "Delayed header check",
                "from": {"emailAddress": {"name": "Delayed Spoof", "address": "delayed@example.test"}},
                "receivedDateTime": "2026-06-01T10:00:00Z",
                "body": {"content": "Hello"},
                "html": "<p>Hello</p><img src=\"https://cdn.example.test/x.png\">",
                "internetMessageId": "<m-delay@example.test>"
            }),
            &[],
        )
        .unwrap();

    // Real reader::read produces the real pictures::Request (without policyEvidenceVersion).
    let mut pic_job = None;
    let data = crate::reader::read(
        &store,
        crate::reader::Query::Detail {
            account: acct.into(),
            kind: "Mail".into(),
            id: "m-delay".into(),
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
    let req = pic_job.expect("HTML message must emit a real pictures::Request");
    assert!(!req.policy.has_policy_evidence, "sanity: message lacks policyEvidenceVersion");

    let detail_record = match data {
        crate::reader::Data::Detail(_, v, _) => v,
        _ => panic!("expected Detail"),
    };

    ensure_headless_slint();
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    w.conversations = false;
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    w.show_detail(0, detail_record, &ui).unwrap();

    // Run the REAL pictures::Worker and capture the exact `enrichment_pending` flag it emits
    // while `spawn_policy_headers_fetch` is STILL blocked on the delayed Graph server!
    let (banner_tx, banner_rx) = std::sync::mpsc::channel::<(bool, bool, bool)>();
    let (worker, _handle) = crate::pictures::Worker::start_with_banner_sink(
        store.clone(),
        Default::default(),
        Arc::new(AtomicU64::new(1)),
        Arc::new(AtomicU64::new(0)),
        move |blocked, failed, enrich_pending| {
            let _ = banner_tx.send((blocked, failed, enrich_pending));
        },
    );
    worker.request(req);

    // Wait until the real worker has spawned policy-headers fetch and hit our delayed server.
    {
        let mut e = headers_entered.0.lock().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !*e {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            let (guard, _) = headers_entered.1.wait_timeout(e, rem).unwrap();
            e = guard;
        }
        assert!(*e, "real pictures::Worker must have dispatched policy-headers fetch");
    }

    let (prelim_blocked, prelim_failed, prelim_enrichment_pending) = banner_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("real pictures::Worker must emit preliminary banner");
    assert!(
        prelim_enrichment_pending,
        "R3-3: real pictures::Worker must mark enrichment_pending=true while policy-headers is in flight"
    );

    // Deliver the exact preliminary banner produced by the real worker to Workspace.
    crate::pictures::install_with_banner(
        &mut w,
        &ui,
        crate::pictures::BannerState {
            blocked: prelim_blocked,
            trusted: false,
            known_sender: true,
            sender: "delayed@example.test".into(),
            block_reason: None,
            detail: None,
            authorship: crate::pictures::Authorship::Unknown,
            is_junk: false,
            failed_pictures: prelim_failed,
            enriched_policy: None,
            enrichment_pending: prelim_enrichment_pending,
        },
        [9u8; 32],
        false,
        vec![],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    let calls_before_enrichment = dir_calls.load(Ordering::SeqCst);

    // Release delayed policy-headers so background thread finishes cleanly.
    {
        let mut go = headers_release.0.lock().unwrap();
        *go = true;
        headers_release.1.notify_all();
    }
    drop(worker);

    assert_eq!(
        calls_before_enrichment, 0,
        "R3-3: preliminary install_with_banner while policy-headers enrichment is pending must NOT fire remote /users lookup"
    );
}

/// Item 4 (Astra 3): merge_conservative must keep non-own-mail folder restriction
/// regardless of order ([Sent, Inbox] vs [Inbox, Sent]) under ask_before_pictures.
#[test]
fn r3_04_merge_conservative_keeps_inbox_restriction_regardless_of_order() {
    let dir_png = solid_png(64, 64, [20, 120, 220]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-ord"}]})),
        ("GET", "/v1.0/users/u-ord/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-order";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();
    store.set_ask_before_pictures(true).unwrap();

    let sent_policy = AvatarPolicy {
        folder: "sentitems".into(),
        folder_role: "sent".into(),
        suspicious: false,
        pictures_allowed: true,
        authorship: AuthorshipVerdict::Signed,
    };
    let inbox_policy = AvatarPolicy {
        folder: "inbox".into(),
        folder_role: "inbox".into(),
        suspicious: false,
        pictures_allowed: true,
        authorship: AuthorshipVerdict::Signed,
    };

    let loader = AvatarLoader::new(store.clone(), true, |_, _, _, _| {});
    // Order A: Sent FIRST, Inbox SECOND -> must NOT keep Sent and bypass ask_before_pictures!
    loader.set_visible(
        acct,
        &[
            AvatarRequest {
                account: acct.into(),
                name: "Untrusted".into(),
                address: "untrusted-a@example.test".into(),
                policy: sent_policy.clone(),
            },
            AvatarRequest {
                account: acct.into(),
                name: "Untrusted".into(),
                address: "untrusted-a@example.test".into(),
                policy: inbox_policy.clone(),
            },
        ],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        server.count(),
        0,
        "R3-4: [Sent, Inbox] merge must preserve Inbox restriction under ask_before_pictures"
    );

    // Order B: Inbox FIRST, Sent SECOND -> must also block!
    loader.set_visible(
        acct,
        &[
            AvatarRequest {
                account: acct.into(),
                name: "Untrusted".into(),
                address: "untrusted-b@example.test".into(),
                policy: inbox_policy,
            },
            AvatarRequest {
                account: acct.into(),
                name: "Untrusted".into(),
                address: "untrusted-b@example.test".into(),
                policy: sent_policy,
            },
        ],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        server.count(),
        0,
        "R3-4: [Inbox, Sent] merge must preserve Inbox restriction under ask_before_pictures"
    );
}

/// Item 5 (Astra 5): In-flight dedup must track per-address policy revisions,
/// supersede stale in-flight workers, and requeue when policy changes.
#[test]
fn r3_05_in_flight_dedup_supersedes_and_requeues_when_policy_changes() {
    let dir_png = solid_png(64, 64, [20, 200, 100]);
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
            BinaryReply::json_ok(json!({"value": [{"id": "u-pol"}]}))
        }
        ("GET", "/v1.0/users/u-pol/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-polrev";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();

    let delivered = Arc::new(AtomicUsize::new(0));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::new(store.clone(), true, move |_, _, av, _| {
        if av.photo.is_some() {
            del_ref.fetch_add(1, Ordering::SeqCst);
        }
    });

    // Start an allowed fetch for policy-change@example.test.
    loader.set_visible(
        acct,
        &[AvatarRequest {
            account: acct.into(),
            name: "Policy User".into(),
            address: "policy-change@example.test".into(),
            policy: AvatarPolicy {
                folder: "inbox".into(),
                folder_role: "inbox".into(),
                suspicious: false,
                pictures_allowed: true,
                authorship: AuthorshipVerdict::Signed,
            },
        }],
    );

    // Wait until worker is in-flight inside mock Graph.
    {
        let mut e = entered.0.lock().unwrap();
        while !*e {
            e = entered.1.wait(e).unwrap();
        }
    }

    // Policy tightens to suspicious=true, pictures_allowed=false WHILE worker is in-flight!
    loader.set_visible(
        acct,
        &[AvatarRequest {
            account: acct.into(),
            name: "Policy User".into(),
            address: "policy-change@example.test".into(),
            policy: AvatarPolicy {
                folder: "inbox".into(),
                folder_role: "inbox".into(),
                suspicious: true,
                pictures_allowed: false,
                ..Default::default()
            },
        }],
    );

    // Release old worker: it MUST be superseded (0 delivered photos, 0 disk cache writes).
    {
        let mut go = release.0.lock().unwrap();
        *go = true;
        release.1.notify_all();
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        delivered.load(Ordering::SeqCst),
        0,
        "R3-5: stale in-flight worker must be superseded when address policy tightens"
    );
    assert!(
        store.cached_avatar(acct, "policy-change@example.test").unwrap().is_none(),
        "R3-5: superseded worker must not write to disk cache"
    );
}

/// Item 6 (Astra 4, Claude F4): Legacy briefs without `suspicious`/`verdictKnown`
/// must NOT leak suspicious senders into autocomplete, and resumable backfill must classify them.
#[test]
fn r3_06_legacy_briefs_excluded_until_classified_and_backfilled_resumably() {
    let dir_png = solid_png(64, 64, [50, 150, 230]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-leg"}]})),
        ("GET", "/v1.0/users/u-leg/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-legacy";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();

    // Ingest one suspicious message and one clean message, then overwrite their `brief`
    // records with legacy format (omitting `suspicious`, `verdictKnown`, `policyClassified`)
    // just like a mailbox upgraded from <= 0.6.29!
    store
        .ingest(
            acct,
            "m-leg-susp",
            json!({
                "folder": "inbox",
                "subject": "Old Phish",
                "from": {"emailAddress": {"name": "Legacy Phish", "address": "leg-phish@example.test"}},
                "receivedDateTime": "2026-05-01T10:00:00Z",
                "exchangeScl": 9,
                "body": {"content": "Click"},
                "internetMessageId": "<m-leg-susp@example.test>"
            }),
            &[],
        )
        .unwrap();
    store
        .ingest(
            acct,
            "m-leg-clean",
            json!({
                "folder": "inbox",
                "subject": "Old Clean",
                "from": {"emailAddress": {"name": "Legacy Clean", "address": "leg-clean@example.test"}},
                "receivedDateTime": "2026-05-02T10:00:00Z",
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                "authHeaders": [{
                    "kind": "auth",
                    "aboveBoundary": true,
                    "value": "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                }],
                "body": {"content": "Hi"},
                "internetMessageId": "<m-leg-clean@example.test>"
            }),
            &[],
        )
        .unwrap();

    // Strip the new policy fields from briefs to simulate legacy on-disk briefs.
    for (id, name, addr) in [
        ("m-leg-susp", "Legacy Phish", "leg-phish@example.test"),
        ("m-leg-clean", "Legacy Clean", "leg-clean@example.test"),
    ] {
        let legacy_brief = json!({
            "id": id,
            "title": "Old",
            "sender": name,
            "address": addr,
            "date": "2026-05-01T10:00:00Z",
            "read": true,
            "flagged": false,
            "preview": "Old",
            "categories": [],
            "tab": "focused",
            "folder": "inbox"
        });
        store.put_raw_brief_for_test(acct, id, &legacy_brief).unwrap();
    }

    // BEFORE backfill: unclassified legacy brief is NOT avatar-eligible (0 remote lookups)!
    let hits = store
        .autocomplete_people_with_eligibility(acct, "leg-phish", 10)
        .unwrap();
    assert!(
        hits.iter().all(|(_, _, eligible)| !eligible),
        "R3-6: unclassified legacy brief must NOT be remote-avatar-eligible before backfill; got {hits:?}"
    );
    let before_entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    assert!(
        before_entries.iter().all(|e| !e.verdict_known),
        "R3-6: legacy briefs have verdict_known=false before backfill"
    );

    // Run bounded, resumable backfill 1 batch of 1 at a time until complete!
    store.reset_brief_policy_index_for_test().unwrap();
    assert!(store.index_brief_policy_in(1, 1, &|| false).unwrap(), "batch 1 must classify 1 legacy brief");
    assert!(store.index_brief_policy_in(1, 1, &|| false).unwrap(), "batch 2 must resume and classify remaining brief");
    let _ = store.index_brief_policy_in(1, 1, &|| false).unwrap();

    // AFTER backfill: suspicious brief is excluded from autocomplete & marked suspicious=true;
    // clean Signed brief now has verdict_known=true, authorship=Signed, and avatar_eligible=true!
    assert!(
        store.autocomplete_people(acct, "leg-phish", 10).unwrap().is_empty(),
        "R3-6: classified suspicious legacy sender must stay excluded from autocomplete"
    );
    let clean_hits = store
        .autocomplete_people_with_eligibility(acct, "leg-clean", 10)
        .unwrap();
    assert_eq!(clean_hits.len(), 1, "R3-6: classified clean legacy sender must appear in autocomplete");
    assert!(clean_hits[0].2, "R3-6: classified Signed clean legacy sender must become avatar-eligible");

    let after_entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    let clean_e = after_entries.iter().find(|e| e.id == "m-leg-clean").unwrap();
    let susp_e = after_entries.iter().find(|e| e.id == "m-leg-susp").unwrap();
    assert!(
        clean_e.verdict_known && !clean_e.suspicious && clean_e.authorship == AuthorshipVerdict::Signed,
        "R3-6: clean legacy row must be classified clean + Signed"
    );
    assert!(susp_e.suspicious, "R3-6: suspicious legacy row must be classified suspicious");
}

/// Item 7 (Astra 6, Claude F3): Store::thread() must populate `suspicious` and
/// `verdictKnown` so a clean thread participant with ONLY a remote photo gets fetched.
#[test]
fn r3_07_store_thread_populates_suspicious_and_verdict_known_for_remote_participant() {
    ensure_headless_slint();
    let bob_png = solid_png(64, 64, [30, 175, 220]);
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_h = seen.clone();
    let server = MockServer::start(move |method, path, query| {
        seen_h.lock().unwrap().push(format!("{method} {path}?{query}"));
        match (method, path) {
            ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-bob"}]})),
            ("GET", "/v1.0/users/u-bob/photos/96x96/$value") => BinaryReply::ok("image/png", bob_png.clone()),
            _ => BinaryReply::not_found(),
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-thread";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();

    // Ingest a real 2-message conversation through Store::ingest (same thread tag!).
    store
        .ingest(
            acct,
            "m-t1",
            json!({
                "folder": "inbox",
                "subject": "Project",
                "conversation": "conv-r3",
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                "authHeaders": [{
                    "kind": "auth",
                    "aboveBoundary": true,
                    "value": "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                }],
                "from": {"emailAddress": {"name": "Bob Remote", "address": "bob-remote@example.test"}},
                "receivedDateTime": "2026-06-01T09:00:00Z",
                "body": {"content": "First"},
                "internetMessageId": "<m-t1@example.test>"
            }),
            &[],
        )
        .unwrap();
    store
        .ingest(
            acct,
            "m-t2",
            json!({
                "folder": "inbox",
                "subject": "Re: Project",
                "conversation": "conv-r3",
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                "authHeaders": [{
                    "kind": "auth",
                    "aboveBoundary": true,
                    "value": "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                }],
                "from": {"emailAddress": {"name": "Alice Focus", "address": "alice-focus@example.test"}},
                "receivedDateTime": "2026-06-01T10:00:00Z",
                "body": {"content": "Second"},
                "internetMessageId": "<m-t2@example.test>",
                "inReplyTo": "<m-t1@example.test>"
            }),
            &[],
        )
        .unwrap();

    let conv_entries = store.conversations(acct, "inbox", 0, "", &|| false).unwrap();
    assert_eq!(conv_entries.len(), 1);
    let real_conv_tag = conv_entries[0].conversation.clone();
    let thread_items = store.thread(acct, &real_conv_tag).unwrap();
    assert_eq!(thread_items.len(), 2);
    let bob_item = thread_items
        .iter()
        .find(|m| m["address"] == "bob-remote@example.test")
        .expect("bob in Store::thread()");
    assert_eq!(
        bob_item["verdictKnown"],
        json!(true),
        "R3-7: Store::thread() must populate verdictKnown=true for clean evidence message; got {bob_item}"
    );
    assert_eq!(bob_item["suspicious"], json!(false));

    // Flow through real reader::read(Detail) -> Workspace::show_detail -> AvatarLoader!
    let mut pic_job = None;
    let data = crate::reader::read(
        &store,
        crate::reader::Query::Detail {
            account: acct.into(),
            kind: "Mail".into(),
            id: "m-t2".into(),
            index: 0,
            part: 0,
            consent: None,
            selection: 1,
            thread: real_conv_tag,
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

    let delivered: Arc<Mutex<Vec<(String, AvatarSource)>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, move |_, addr, av, _| {
        del_ref.lock().unwrap().push((addr, av.source));
    }));
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    w.show_detail(0, detail, &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));

    let got = delivered.lock().unwrap().clone();
    assert!(
        got.iter()
            .any(|(addr, src)| addr == "bob-remote@example.test" && *src == AvatarSource::DirectoryPhoto),
        "R3-7: clean remote-only participant from Store::thread() must get DirectoryPhoto; got {got:?}"
    );
}

/// Item 8 (Astra 7, Claude F5): A pictures::layout() failure and plain-text Outlook mail
/// without policyEvidenceVersion must NOT hold the reading-pane avatar forever.
#[test]
fn r3_08_layout_failure_and_plain_text_outlook_do_not_hold_avatar_forever() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [20, 160, 210]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-r38"}]})),
        ("GET", "/v1.0/users/u-r38/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-layout";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();

    // (a) HTML where pictures::layout() returns None (e.g. empty/comment-only HTML with no pictures/blocks).
    let unlayoutable_html = "<!-- no renderable picture layout -->";
    assert!(
        crate::pictures::layout(unlayoutable_html).is_none(),
        "sanity: pictures::layout must return None for comment-only HTML"
    );
    store
        .ingest(
            acct,
            "m-nolayout",
            json!({
                "folder": "inbox",
                "subject": "No Layout",
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
                "authHeaders": [{
                    "kind": "auth",
                    "aboveBoundary": true,
                    "value": "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                }],
                "from": {"emailAddress": {"name": "No Layout", "address": "nolayout@example.test"}},
                "receivedDateTime": "2026-06-01T10:00:00Z",
                "body": {"content": "Text fallback"},
                "html": unlayoutable_html,
                "internetMessageId": "<m-nolayout@example.test>"
            }),
            &[],
        )
        .unwrap();

    // (b) Plain-text Outlook mail without policyEvidenceVersion and without HTML.
    store
        .ingest(
            acct,
            "m-plain",
            json!({
                "folder": "inbox",
                "subject": "Plain Outlook",
                "from": {"emailAddress": {"name": "Plain User", "address": "plainuser@example.test"}},
                "receivedDateTime": "2026-06-01T11:00:00Z",
                "body": {"content": "Just plain text"},
                "internetMessageId": "<m-plain@example.test>"
            }),
            &[],
        )
        .unwrap();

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

    // Test (a): real reader::read -> Workspace::show_detail for layout-failed HTML.
    let mut job_a = None;
    let data_a = crate::reader::read(
        &store,
        crate::reader::Query::Detail {
            account: acct.into(),
            kind: "Mail".into(),
            id: "m-nolayout".into(),
            index: 0,
            part: 0,
            consent: None,
            selection: 1,
            thread: String::new(),
        },
        1,
        &mut job_a,
        || false,
    )
    .unwrap();
    assert!(job_a.is_none(), "sanity: layout failure submits no picture job");
    let detail_a = match data_a {
        crate::reader::Data::Detail(_, v, _) => v,
        _ => panic!("expected Detail"),
    };
    w.present(
        vec![crate::store::Entry {
            id: "m-nolayout".into(),
            title: "No Layout".into(),
            address: "nolayout@example.test".into(),
            sender_name: "No Layout".into(),
            folder: "inbox".into(),
            ..Default::default()
        }],
        accounts.clone(),
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    w.show_detail(0, detail_a, &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        delivered
            .lock()
            .unwrap()
            .iter()
            .any(|(a, s)| a == "nolayout@example.test" && *s == AvatarSource::DirectoryPhoto),
        "R3-8a: layout() failure must NOT hold reading-pane avatar forever"
    );

    // Test (b) (INVERTED per Round-4 #3): plain-text Outlook mail WITHOUT policyEvidenceVersion
    // MUST hold remote avatar lookups instead of releasing them immediately!
    delivered.lock().unwrap().clear();
    let mut job_b = None;
    let data_b = crate::reader::read(
        &store,
        crate::reader::Query::Detail {
            account: acct.into(),
            kind: "Mail".into(),
            id: "m-plain".into(),
            index: 0,
            part: 0,
            consent: None,
            selection: 2,
            thread: String::new(),
        },
        2,
        &mut job_b,
        || false,
    )
    .unwrap();
    let detail_b = match data_b {
        crate::reader::Data::Detail(_, v, _) => v,
        _ => panic!("expected Detail"),
    };
    w.present(
        vec![crate::store::Entry {
            id: "m-plain".into(),
            title: "Plain Outlook".into(),
            address: "plainuser@example.test".into(),
            sender_name: "Plain User".into(),
            folder: "inbox".into(),
            ..Default::default()
        }],
        accounts,
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    w.show_detail(0, detail_b, &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        !delivered
            .lock()
            .unwrap()
            .iter()
            .any(|(a, s)| a == "plainuser@example.test" && *s == AvatarSource::DirectoryPhoto),
        "R4-3 (inverted R3-8b): unclassified plain-text Outlook mail without evidence MUST hold remote avatar lookups"
    );
}

/// Item 9 (Astra 8, Claude F6): Directory reconnect must open a visible form, bind
/// returned homeId to the selected account, and clear directoryConsentMissing ONLY
/// when User.ReadBasic.All was actually granted.
#[test]
fn r3_09_directory_reconnect_visible_form_home_id_binding_and_scope_check() {
    ensure_headless_slint();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r3-reconn";
    let mut cfg = r3_work_outlook_cfg(acct, "http://127.0.0.1:9");
    cfg["directoryConsentMissing"] = json!(true);
    store.save_config(acct, &cfg).unwrap();
    let accounts = store.accounts().unwrap();

    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.section = "Accounts".into();
    w.present(
        vec![crate::store::Entry {
            id: acct.into(),
            title: "me@example.test".into(),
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
    let req = w
        .command("Enable directory photos", &ui)
        .unwrap()
        .expect("must emit account reconnect op");

    // (a) Visible form MUST be open so sign_in_status errors and Cancel are shown to user!
    assert!(
        !ui.get_form().is_empty(),
        "R3-9a: Enable directory photos must open a visible form so sign-in errors are visible"
    );
    assert_eq!(
        req["body"]["expectedHomeId"], "u1.tenant-example-1234",
        "R3-9b: reconnect request must carry expectedHomeId bound to the selected account"
    );

    // (b) Mock token server returning a DIFFERENT account's homeId -> oauth::sign_in MUST reject it!
    let make_b64 = |v: Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string().as_bytes())
    };
    let wrong_client_info = make_b64(json!({"uid": "u-other", "utid": "tenant-other"}));
    let wrong_id_token = format!(
        "{}.{}.sig",
        make_b64(json!({"alg": "none"})),
        make_b64(json!({"preferred_username": "other@example.test", "oid": "u-other", "tid": "tenant-other"}))
    );
    let right_client_info = make_b64(json!({"uid": "u1", "utid": "tenant-example-1234"}));
    let right_id_token = format!(
        "{}.{}.sig",
        make_b64(json!({"alg": "none"})),
        make_b64(json!({"preferred_username": "me@example.test", "oid": "u1", "tid": "tenant-example-1234"}))
    );

    let mode = Arc::new(AtomicUsize::new(0));
    let mode_h = mode.clone();
    let auth_server = MockServer::start(move |method, path, _| match (method, path) {
        ("POST", "/token") => match mode_h.load(Ordering::SeqCst) {
            0 => BinaryReply::json_ok(json!({
                "access_token": "tok-other",
                "refresh_token": "ref-other",
                "expires_in": 3600,
                "scope": crate::provider::oauth::DIRECTORY_SIGN_IN_SCOPES,
                "client_info": wrong_client_info,
                "id_token": wrong_id_token
            })),
            _ => BinaryReply::json_ok(json!({
                "access_token": "tok-no-dir",
                "refresh_token": "ref-same",
                "expires_in": 3600,
                "scope": crate::provider::oauth::SCOPES,
                "client_info": right_client_info,
                "id_token": right_id_token
            })),
        },
        _ => BinaryReply::not_found(),
    });
    let env = crate::provider::Env {
        authority: auth_server.url.clone(),
        graph: format!("{}/v1.0", auth_server.url),
        https_only: false,
        ..Default::default()
    };
    let grant = || -> crate::provider::oauth::Grant {
        serde_json::from_value(json!({
            "code": "fixture-code",
            "redirect": "http://localhost:12345",
            "verifier": "fixture-verifier"
        }))
        .unwrap()
    };

    let mut reconn_cfg = req["body"].clone();
    reconn_cfg["clientId"] = json!("11111111-1111-1111-1111-111111111111");
    reconn_cfg["directoryConsentMissing"] = json!(true);

    // Wrong homeId must fail instead of adding a different account!
    let wrong_res = crate::provider::oauth::sign_in(&reconn_cfg, &env, grant());
    assert!(
        wrong_res.is_err(),
        "R3-9b: signing into a different Microsoft account during directory reconnect must be rejected"
    );

    // (c) Same account, but Microsoft did NOT grant User.ReadBasic.All -> must NOT clear directoryConsentMissing!
    mode.store(1, Ordering::SeqCst);
    let no_scope_res = crate::provider::oauth::sign_in(&reconn_cfg, &env, grant());
    let still_missing = match no_scope_res {
        Err(_) => true,
        Ok(out) => out["directoryConsentMissing"] == true,
    };
    assert!(
        still_missing,
        "R3-9c: directoryConsentMissing must NOT be cleared when User.ReadBasic.All was not actually granted"
    );
}

/// Item 10 (Astra 9): Purge/invalidation vs cache commit race must serialize inside
/// RocksDB transaction so stale positive AND negative cache writes are rejected.
#[test]
fn r3_10_purge_vs_cache_commit_race_rejects_stale_positive_and_negative_writes() {
    let dir_png = solid_png(64, 64, [230, 60, 60]);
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
            BinaryReply::json_ok(json!({"value": []}))
        }
        ("GET", p) if p.ends_with("/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-race";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();

    // Start fetch_avatar_at on a background thread (no AvatarLoader cancel token — pure Store race!).
    let s2 = store.clone();
    let handle = std::thread::spawn(move || {
        let _ = fetch_avatar_at(&s2, acct, "Race Person", "race@example.test", 1_700_000_000);
    });

    // Wait until provider call is in-flight, then save a contact with a local photo in Store!
    {
        let mut e = entered.0.lock().unwrap();
        while !*e {
            e = entered.1.wait(e).unwrap();
        }
    }
    store
        .save_item(
            acct,
            "people",
            json!({
                "id": "c-race",
                "displayName": "Race Person",
                "emailAddresses": [{"address": "race@example.test"}]
            }),
        )
        .unwrap();

    // Release the in-flight negative-result fetch; its commit MUST be rejected by persisted purge rev!
    {
        let mut go = release.0.lock().unwrap();
        *go = true;
        release.1.notify_all();
    }
    let _ = handle.join().unwrap();

    assert!(
        store.cached_avatar(acct, "race@example.test").unwrap().is_none(),
        "R3-10: stale negative cache write racing against contact save must be rejected inside RocksDB transaction"
    );
}

/// Item 11 (Astra 10, Claude F2): Google warm-up and CardDAV discovery must persist
/// across fresh provider processes (verified by persisting timestamps/URLs and clearing statics).
#[test]
fn r3_11_google_warmup_and_carddav_discovery_persist_across_fresh_provider_processes() {
    let g_png = solid_png(64, 64, [150, 60, 210]);
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let q_ref = queries.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let base_srv = base.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let p_stop = stop.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if p_stop.load(Ordering::SeqCst) {
                break;
            }
            let q_ref = q_ref.clone();
            let png = g_png.clone();
            let b = base_srv.clone();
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
                        .unwrap_or_default();
                    q_ref.lock().unwrap().push(qval.clone());
                    let body = if qval.is_empty() {
                        json!({"results": []}).to_string()
                    } else {
                        json!({"results": [{"person": {
                            "emailAddresses": [{"value": qval}],
                            "photos": [{"url": format!("{b}/p/pic.png"), "default": false}]
                        }}]})
                        .to_string()
                    };
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = s.write_all(resp.as_bytes());
                } else if target == "/p/pic.png" {
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len());
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.write_all(&png);
                } else {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r3-goog-persist";
    store
        .save_config(
            acct,
            &json!({
                "id": acct,
                "provider": "imap",
                "google": true,
                "email": "persist-me@example.test",
                "username": "persist-me@example.test",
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
                "testEnv": {"people": base}
            }),
        )
        .unwrap();

    let first = fetch_avatar_at(&store, acct, "One", "one@example.test", 1_700_000_000).unwrap();
    assert_eq!(first.source, AvatarSource::ContactPhoto);
    let saved_cfg = store.config(acct).unwrap();
    assert!(
        saved_cfg["googlePeopleWarmedAt"].is_i64(),
        "R3-11: Google People warm-up timestamp must be persisted in account credentials across provider processes; got {}",
        saved_cfg["googlePeopleWarmedAt"]
    );
    // Clear in-process static to simulate a fresh `--provider` child process!
    crate::provider::google::clear_warmup_cache_for_test();
    crate::provider::clear_carddav_cache_for_test();
    let second = fetch_avatar_at(&store, acct, "Two", "two@example.test", 1_700_000_001).unwrap();
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);
    assert_eq!(second.source, AvatarSource::ContactPhoto);
    let seen_q = queries.lock().unwrap().clone();
    assert_eq!(
        seen_q.iter().filter(|q| q.is_empty()).count(),
        1,
        "R3-11: after clearing in-process statics, Google warm-up must NOT repeat on call 2; got {seen_q:?}"
    );
}

/// Item 12 (Astra 11, 12; Claude F8): CardDAV rediscovery errors must not cache 7-day Absent,
/// REPORT 404 must not rediscover every lookup, changed carddavUrl path must invalidate cache,
/// and DAV XML must enforce namespaces, 200 propstat, and bounded traversal.
#[test]
fn r3_12_carddav_rediscovery_errors_404_410_changed_path_and_strict_dav_xml() {
    let png = solid_png(64, 64, [45, 190, 140]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let propfind_hits = Arc::new(AtomicUsize::new(0));
    let pf_h = propfind_hits.clone();
    let mode = Arc::new(AtomicUsize::new(0)); // 0=401 on rediscovery, 1=bogus 404 propstat XML
    let mode_h = mode.clone();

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
            let pf = pf_h.clone();
            let m = mode_h.clone();
            let b64 = b64.clone();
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
                if content_len > 0 {
                    let mut body = vec![0u8; content_len];
                    let _ = reader.read_exact(&mut body);
                }
                let mut s = stream;
                match (m.load(Ordering::SeqCst), method.as_str(), target.as_str()) {
                    // Mode 0: cached discovered book returns 404, rediscovery returns 401!
                    (0, "REPORT", "/dav/old-book/") => {
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    (0, "GET", "/.well-known/carddav") => {
                        pf.fetch_add(1, Ordering::SeqCst);
                        let _ = s.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    // Mode 1: PROPFIND returns a 404 propstat with fake addressbook AND a 200 propstat with real addressbook.
                    (1, "GET", "/.well-known/carddav") => {
                        let _ = s.write_all(b"HTTP/1.1 301 Moved Permanently\r\nLocation: /dav2/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    (1, "PROPFIND", "/dav2/") => {
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav2/</D:href>
    <D:propstat><D:prop><D:current-user-principal><D:href>/dav2/wrong-404/</D:href></D:current-user-principal></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat>
    <D:propstat><D:prop><D:current-user-principal><D:href>/dav2/real-principal/</D:href></D:current-user-principal></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    (1, "PROPFIND", "/dav2/real-principal/") => {
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:response>
    <D:href>/dav2/real-principal/</D:href>
    <D:propstat><D:prop><C:addressbook-home-set><D:href>/dav2/books/</D:href></C:addressbook-home-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    (1, "PROPFIND", "/dav2/books/") => {
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav" xmlns:X="urn:bogus">
  <D:response>
    <D:href>/dav2/books/wrong-ns/</D:href>
    <D:propstat><D:prop><D:resourcetype><X:addressbook/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav2/books/real/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/><C:addressbook/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
</D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    (1, "REPORT", "/dav2/books/real/") => {
                        let xml = format!(
                            r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:response><D:href>/dav2/books/real/a.vcf</D:href><D:propstat><D:prop><C:address-data>BEGIN:VCARD
VERSION:3.0
FN:Real DAV
EMAIL:realdav@example.test
PHOTO;ENCODING=b;TYPE=PNG:{b64}
END:VCARD</C:address-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>
</D:multistatus>"#
                        );
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    // Mode 2: REPORT 404 on unchanged discovered URL (rediscovery returns same URL).
                    (2, "REPORT", "/dav2/books/real/") => {
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    (2, "GET", "/.well-known/carddav") => {
                        pf.fetch_add(1, Ordering::SeqCst);
                        let _ = s.write_all(b"HTTP/1.1 301 Moved Permanently\r\nLocation: /dav2/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    (2, "PROPFIND", "/dav2/") => {
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav2/</D:href><D:propstat><D:prop><D:current-user-principal><D:href>/dav2/real-principal/</D:href></D:current-user-principal></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    (2, "PROPFIND", "/dav2/real-principal/") => {
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:response><D:href>/dav2/real-principal/</D:href><D:propstat><D:prop><C:addressbook-home-set><D:href>/dav2/books/</D:href></C:addressbook-home-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    (2, "PROPFIND", "/dav2/books/") => {
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:response><D:href>/dav2/books/real/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/><C:addressbook/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    // Mode 3: REPORT 410 Gone after rediscovery -> CollectionMissing (not generic error or 7-day Absent).
                    (3, "REPORT", "/dav2/books/gone/") => {
                        let _ = s.write_all(b"HTTP/1.1 410 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    (3, "GET", "/alt/.well-known/carddav") => {
                        pf.fetch_add(1, Ordering::SeqCst);
                        let _ = s.write_all(b"HTTP/1.1 301 Moved Permanently\r\nLocation: /dav2/books/gone/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    (3, "PROPFIND", "/dav2/books/gone/") => {
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:response><D:href>/dav2/books/gone/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/><C:addressbook/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;
                        let resp = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", xml.len(), xml);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    _ => {
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r3-dav12";
    let wk_url = format!("{base}/.well-known/carddav");
    store
        .save_config(
            acct,
            &json!({
                "id": acct, "provider": "imap", "email": "me@example.test",
                "username": "me@example.test", "password": "pw",
                "imapHost": "127.0.0.1", "imapPort": 993, "smtpHost": "127.0.0.1", "smtpPort": 465,
                "carddavUrl": wk_url,
                "carddavDiscoveredUrl": format!("{base}/dav/old-book/"),
                "carddavDiscoveredFor": format!("{wk_url}|me@example.test")
            }),
        )
        .unwrap();

    // (a) REPORT 404 -> rediscovery 401 MUST NOT write a 7-day Absent cache entry!
    let _ = fetch_avatar_at(&store, acct, "Redisc", "redisc@example.test", 1_700_000_000).unwrap();
    assert!(
        store.cached_avatar(acct, "redisc@example.test").unwrap().is_none(),
        "R3-12a: CardDAV rediscovery 401 after REPORT 404 must NOT cache a 7-day Absent entry"
    );

    // (b) Strict DAV namespace + 200 propstat validation (ignores 404 propstat & bogus namespace!).
    mode.store(1, Ordering::SeqCst);
    crate::provider::clear_carddav_cache_for_test();
    store
        .save_config(
            acct,
            &json!({
                "id": acct, "provider": "imap", "email": "me@example.test",
                "username": "me@example.test", "password": "pw",
                "imapHost": "127.0.0.1", "imapPort": 993, "smtpHost": "127.0.0.1", "smtpPort": 465,
                "carddavUrl": wk_url
            }),
        )
        .unwrap();
    let real = fetch_avatar_at(&store, acct, "Real DAV", "realdav@example.test", 1_700_000_001).unwrap();
    assert_eq!(
        real.source,
        AvatarSource::ContactPhoto,
        "R3-12b: DAV XML parser must ignore 404 propstat and non-CardDAV namespaces to find the real addressbook"
    );
    let persisted = store.config(acct).unwrap();
    assert_eq!(
        persisted["carddavDiscoveredUrl"].as_str(),
        Some(format!("{base}/dav2/books/real/").as_str()),
        "R3-11/12: discovered CardDAV addressbook URL must be persisted across provider processes"
    );

    // (c) Repeated REPORT 404 on unchanged discovered URL must respect cooldown (at most 1 rediscovery).
    mode.store(2, Ordering::SeqCst);
    propfind_hits.store(0, Ordering::SeqCst);
    crate::provider::clear_carddav_cache_for_test();
    let _ = fetch_avatar_at(&store, acct, "Missing1", "miss1@example.test", 1_700_000_002).unwrap();
    let _ = fetch_avatar_at(&store, acct, "Missing2", "miss2@example.test", 1_700_000_003).unwrap();
    assert_eq!(
        propfind_hits.load(Ordering::SeqCst),
        1,
        "R3-12c: repeated REPORT 404 on unchanged URL must NOT rediscover on every lookup"
    );
    assert!(
        store.cached_avatar(acct, "miss1@example.test").unwrap().is_none(),
        "R3-12c: REPORT 404 must NOT cache a 7-day Absent entry"
    );

    // (d) Changing carddavUrl path on same origin invalidates stale carddavDiscoveredUrl;
    //     REPORT 410 after rediscovery is handled cleanly (not generic Err and not 7-day Absent).
    mode.store(3, Ordering::SeqCst);
    propfind_hits.store(0, Ordering::SeqCst);
    crate::provider::clear_carddav_cache_for_test();
    let mut cfg = store.config(acct).unwrap();
    cfg["carddavUrl"] = json!(format!("{base}/alt/.well-known/carddav"));
    store.save_config(acct, &cfg).unwrap();
    let gone_out = resolve_avatar(
        &store,
        acct,
        "Gone",
        "gone@example.test",
        1_700_000_004,
        &AvatarPolicy::trusted_surface(),
        None,
        &|| false,
    )
    .expect("R3-12d: REPORT 410 must not bubble up as a generic error");
    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);
    assert!(
        matches!(gone_out, FetchOutcome::TransientError),
        "R3-12d: REPORT 410 after rediscovery must produce TransientError (CollectionMissing), not Absent"
    );
    assert_eq!(
        propfind_hits.load(Ordering::SeqCst),
        1,
        "R3-12d: changing carddavUrl path on same origin must drop stale carddavDiscoveredUrl and rediscover"
    );
    assert!(
        store.cached_avatar(acct, "gone@example.test").unwrap().is_none(),
        "R3-12d: REPORT 410 must NOT write a 7-day Absent entry"
    );
}

/// LOW (Claude F7): A policy-held Skipped result carrying a BrandLogo must NOT be cached
/// for 7 days in loader memory and block the real DirectoryPhoto lookup once policy allows it.
#[test]
fn r3_13_low_policy_held_skipped_brand_logo_does_not_block_later_real_lookup() {
    let dir_png = solid_png(64, 64, [20, 110, 235]);
    let bimi_img = decode_photo(&solid_png(64, 64, [245, 200, 30])).unwrap();
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-bimi"}]})),
        ("GET", "/v1.0/users/u-bimi/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r3-low-bimi";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();

    let hook: BrandLogoLookup = Arc::new(move |_, addr, _policy| {
        (addr == "sender@example.test").then(|| bimi_img.clone())
    });
    let delivered: Arc<Mutex<Vec<AvatarSource>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::with_brand_logo(store, true, Some(hook), move |_, _, av, _| {
        del_ref.lock().unwrap().push(av.source);
    });

    // 1. First request is policy-held (pictures_allowed=false): must NOT fetch remote or cache BrandLogo!
    loader.set_visible(
        acct,
        &[AvatarRequest {
            account: acct.into(),
            name: "Sender".into(),
            address: "sender@example.test".into(),
            policy: AvatarPolicy {
                folder: "inbox".into(),
                folder_role: "inbox".into(),
                suspicious: false,
                pictures_allowed: false,
                authorship: AuthorshipVerdict::Signed,
            },
        }],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(server.count(), 0, "sanity: held policy makes 0 remote calls");

    // 2. Now verdict settles clean + Signed: MUST run the real DirectoryPhoto lookup!
    loader.set_visible(
        acct,
        &[AvatarRequest {
            account: acct.into(),
            name: "Sender".into(),
            address: "sender@example.test".into(),
            policy: AvatarPolicy {
                folder: "inbox".into(),
                folder_role: "inbox".into(),
                suspicious: false,
                pictures_allowed: true,
                authorship: AuthorshipVerdict::Signed,
            },
        }],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        delivered.lock().unwrap().contains(&AvatarSource::DirectoryPhoto),
        "R3-LOW: policy-held BrandLogo must NOT be cached for 7 days and block the real DirectoryPhoto lookup; got {:?}",
        *delivered.lock().unwrap()
    );
}

// =========================================================================
// Round-4 regression tests (items 1–12, Authorship::signed_domain() gate)
// =========================================================================

fn r4_work_outlook_cfg(id: &str, url: &str) -> Value {
    let own_tid = "11111111-2222-3333-4444-555555555555";
    json!({
        "id": id,
        "provider": "outlook",
        "clientId": "11111111-1111-1111-1111-111111111111",
        "email": "me@example.test",
        "homeId": format!("00000000-0000-0000-0000-000000000001.{own_tid}"),
        "tenant": {
            "id": own_tid,
            "domains": ["example.test"]
        },
        "folders": [
            {"id": "inbox", "name": "Inbox", "role": "inbox"},
            {"id": "sentitems", "name": "Sent Items", "role": "sent"},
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

/// Round-4 #1 (CRITICAL): `Authorship::signed_domain()` is the sole positive gate.
/// Briefs, list rows, `Store::thread()` cards, and the reading pane must persist and
/// enforce `AuthorshipVerdict`, making ZERO directory lookups for `PathOnly` (SoftSeal
/// repro), `ForeignTenant`, `Failed`, or `Unknown`, and allowing ONLY `Signed`.
#[test]
fn r4_01_authorship_signed_domain_gates_list_rows_thread_cards_and_reading_pane() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [24, 128, 224]);
    let seen_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sq = seen_queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            sq.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r4-01"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r4-01/photos/96x96/$value" {
            return BinaryReply::ok("image/png", dir_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r4-01";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // 1. PathOnly (Opus SoftSeal repro: SPF passes via relay, no DKIM).
    let mut m_path = json!({
        "folder": "inbox",
        "conversationId": "conv-path",
        "subject": "SoftSeal PathOnly",
        "from": {"emailAddress": {"name": "Relay Sender", "address": "pathonly@example.test"}},
        "receivedDateTime": "2026-06-01T10:00:00Z",
        "body": {"content": "Hello"},
        "internetMessageId": "<m-path@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_path,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=relay.example.test; dkim=none; dmarc=none",
        )],
    );
    store.ingest(acct, "m-path", m_path, &[]).unwrap();

    // 2. ForeignTenant (SPF-aligned external partner relayed via foreign org, no DKIM).
    let mut m_foreign = json!({
        "folder": "inbox",
        "conversationId": "conv-foreign",
        "subject": "Foreign Tenant",
        "from": {"emailAddress": {"name": "Partner", "address": "foreign@partner-example.test"}},
        "receivedDateTime": "2026-06-01T10:05:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-foreign@partner-example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_foreign,
        [
            (
                "Authentication-Results",
                "spf=pass smtp.mailfrom=partner-example.test; dkim=none; dmarc=pass header.from=partner-example.test",
            ),
            ("X-OriginatorOrg", "other-org.onmicrosoft.com"),
            ("X-MS-Exchange-CrossTenant-Id", "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"),
        ],
    );
    store.ingest(acct, "m-foreign", m_foreign, &[]).unwrap();

    // 3. Failed (DKIM fail).
    let mut m_failed = json!({
        "folder": "inbox",
        "conversationId": "conv-failed",
        "subject": "Auth Fail",
        "from": {"emailAddress": {"name": "Spoofer", "address": "failed@example.test"}},
        "receivedDateTime": "2026-06-01T10:10:00Z",
        "body": {"content": "Urgent"},
        "internetMessageId": "<m-failed@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_failed,
        [(
            "Authentication-Results",
            "spf=fail; dkim=fail header.d=example.test; dmarc=fail header.from=example.test",
        )],
    );
    store.ingest(acct, "m-failed", m_failed, &[]).unwrap();

    // 4. Unknown (no auth headers at all, though policyEvidenceVersion is current).
    let mut m_unknown = json!({
        "folder": "inbox",
        "conversationId": "conv-unknown",
        "subject": "No Headers",
        "from": {"emailAddress": {"name": "Unknown", "address": "unknown@example.test"}},
        "receivedDateTime": "2026-06-01T10:15:00Z",
        "body": {"content": "Plain"},
        "internetMessageId": "<m-unknown@example.test>"
    });
    crate::pictures::apply_policy_headers(&mut m_unknown, std::iter::empty());
    store.ingest(acct, "m-unknown", m_unknown, &[]).unwrap();

    // 5. Signed (DKIM aligned with From domain, DMARC pass) in a 2-message thread with PathOnly.
    let mut m_signed = json!({
        "folder": "inbox",
        "conversationId": "conv-thread",
        "subject": "Signed Message",
        "from": {"emailAddress": {"name": "Signed Colleague", "address": "signed@example.test"}},
        "receivedDateTime": "2026-06-01T10:20:00Z",
        "body": {"content": "Legit"},
        "internetMessageId": "<m-signed@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_signed,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
        )],
    );
    store.ingest(acct, "m-signed", m_signed, &[]).unwrap();

    let mut m_thread_path = json!({
        "folder": "inbox",
        "conversationId": "conv-thread",
        "subject": "Signed Message",
        "from": {"emailAddress": {"name": "Thread Relay", "address": "threadpath@example.test"}},
        "receivedDateTime": "2026-06-01T10:21:00Z",
        "body": {"content": "Reply via relay"},
        "internetMessageId": "<m-thread-path@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_thread_path,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-thread-path", m_thread_path, &[]).unwrap();

    // Verify persisted `Entry.authorship` in Store::mail(), Store::conversations(), and `Store::thread()`.
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    let by_id: HashMap<&str, &crate::store::Entry> =
        entries.iter().map(|e| (e.id.as_str(), e)).collect();
    assert_eq!(by_id["m-path"].authorship, AuthorshipVerdict::PathOnly);
    assert_eq!(by_id["m-foreign"].authorship, AuthorshipVerdict::ForeignTenant);
    assert_eq!(by_id["m-failed"].authorship, AuthorshipVerdict::Failed);
    assert_eq!(by_id["m-unknown"].authorship, AuthorshipVerdict::Unknown);
    assert_eq!(by_id["m-signed"].authorship, AuthorshipVerdict::Signed);

    let conv_entries = store.conversations(acct, "inbox", 0, "", &|| false).unwrap();
    let mixed_conv = conv_entries
        .iter()
        .find(|e| e.members.iter().any(|m| m == "m-signed"))
        .expect("R4-1: conversation containing m-signed");
    assert_eq!(
        mixed_conv.authorship,
        AuthorshipVerdict::PathOnly,
        "R4-1: collapsed conversation mixing Signed + PathOnly must merge conservatively to PathOnly"
    );
    let thread_rows = store.thread(acct, &mixed_conv.conversation).unwrap();
    let t_signed = thread_rows.iter().find(|v| v["id"] == "m-signed").unwrap();
    let t_path = thread_rows.iter().find(|v| v["id"] == "m-thread-path").unwrap();
    assert_eq!(t_signed["authorship"].as_str(), Some("signed"));
    assert_eq!(t_path["authorship"].as_str(), Some("path_only"));

    // Wire real Workspace + AvatarLoader: list rows, reading pane, and thread cards.
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let delivered: Arc<Mutex<Vec<(String, AvatarSource)>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, move |_, addr, av, _| {
        del_ref.lock().unwrap().push((addr, av.source));
    }));
    w.set_avatars(loader.clone(), true, &ui);
    w.present(entries.clone(), accounts, vec![], (0, 0), &ui).unwrap();

    // Open each message in the reading pane as well (attaching real `Store::thread()` rows for m-signed).
    for (idx, e) in entries.iter().enumerate() {
        let mut rec = store.record(acct, "Mail", &e.id).unwrap();
        if e.id == "m-signed" {
            rec["thread"] = Value::Array(thread_rows.clone());
        }
        w.show_detail(idx, rec, &ui).unwrap();
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));

    let queries = seen_queries.lock().unwrap().clone();
    assert!(
        queries.iter().any(|q| q.contains("signed%40example.test") || q.contains("signed@example.test")),
        "R4-1: Signed message must trigger directory lookup; queries={queries:?}"
    );
    for blocked_addr in [
        "pathonly",
        "foreign",
        "failed",
        "unknown",
        "threadpath",
    ] {
        assert!(
            !queries.iter().any(|q| q.contains(blocked_addr)),
            "R4-1: non-Signed sender ({blocked_addr}) must NEVER trigger /v1.0/users; queries={queries:?}"
        );
    }
    let del = delivered.lock().unwrap();
    assert!(
        del.iter().any(|(a, s)| a == "signed@example.test" && *s == AvatarSource::DirectoryPhoto),
        "R4-1: Signed sender must receive DirectoryPhoto; delivered={del:?}"
    );
}

/// Round-4 #2 (CRITICAL): A cached `DirectoryPhoto` in encrypted RocksDB, loader memory,
/// and Workspace `avatar_cache` must NEVER be displayed for either a suspicious spoof
/// (Opus variant) OR an unsigned, non-suspicious `PathOnly` message (Astra variant).
#[test]
fn r4_02_cached_photo_gated_on_signed_verdict_for_suspicious_and_unsigned_messages() {
    use slint::Model;
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [16, 165, 90]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-cached"}]})),
        ("GET", "/v1.0/users/u-cached/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r4-02";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // Ingest 3 messages from the exact same colleague address:
    // 1. Signed legitimate mail
    let mut m_signed = json!({
        "folder": "inbox",
        "subject": "Legit",
        "from": {"emailAddress": {"name": "Colleague", "address": "colleague@example.test"}},
        "receivedDateTime": "2026-06-02T10:00:00Z",
        "body": {"content": "Real"},
        "internetMessageId": "<m-c-signed@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_signed,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
        )],
    );
    store.ingest(acct, "m-c-signed", m_signed, &[]).unwrap();

    // 2. Suspicious spoof (DKIM fail) — Opus variant.
    let mut m_spoof = json!({
        "folder": "inbox",
        "subject": "Wire Transfer",
        "from": {"emailAddress": {"name": "Colleague", "address": "colleague@example.test"}},
        "receivedDateTime": "2026-06-02T10:05:00Z",
        "body": {"content": "Wire now"},
        "internetMessageId": "<m-c-spoof@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_spoof,
        [(
            "Authentication-Results",
            "spf=fail; dkim=fail header.d=example.test; dmarc=fail header.from=example.test",
        )],
    );
    store.ingest(acct, "m-c-spoof", m_spoof, &[]).unwrap();

    // 3. Unsigned, NOT suspicious (SPF pass via relay, no DKIM -> PathOnly) — Astra variant.
    let mut m_unsigned = json!({
        "folder": "inbox",
        "subject": "Forwarded note",
        "from": {"emailAddress": {"name": "Colleague", "address": "colleague@example.test"}},
        "receivedDateTime": "2026-06-02T10:10:00Z",
        "body": {"content": "FYI"},
        "internetMessageId": "<m-c-unsigned@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_unsigned,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-c-unsigned", m_unsigned, &[]).unwrap();

    // Pre-populate encrypted RocksDB cache, loader memory cache, AND Workspace avatar_cache.
    let now = chrono::Utc::now().timestamp();
    let signed_policy = AvatarPolicy {
        folder: "inbox".into(),
        folder_role: "inbox".into(),
        suspicious: false,
        pictures_allowed: true,
        authorship: AuthorshipVerdict::Signed,
    };
    let loaded = resolve_avatar(
        &store,
        acct,
        "Colleague",
        "colleague@example.test",
        now,
        &signed_policy,
        None,
        &|| false,
    )
    .unwrap();
    let loaded_av = match loaded {
        FetchOutcome::Photo { avatar, .. } => avatar,
        other => panic!("expected cached DirectoryPhoto, got {other:?}"),
    };
    assert_eq!(loaded_av.source, AvatarSource::DirectoryPhoto);

    // Verify `resolve_avatar` NEVER returns the encrypted disk cache for PathOnly or suspicious!
    let path_only_policy = AvatarPolicy {
        folder: "inbox".into(),
        folder_role: "inbox".into(),
        suspicious: false,
        pictures_allowed: true,
        authorship: AuthorshipVerdict::PathOnly,
    };
    let spoof_policy = AvatarPolicy {
        folder: "inbox".into(),
        folder_role: "inbox".into(),
        suspicious: true,
        pictures_allowed: false,
        authorship: AuthorshipVerdict::Failed,
    };
    for (label, pol) in [("PathOnly (Astra)", &path_only_policy), ("Failed spoof (Opus)", &spoof_policy)] {
        let out = resolve_avatar(
            &store,
            acct,
            "Colleague",
            "colleague@example.test",
            now,
            pol,
            None,
            &|| false,
        )
        .unwrap();
        assert!(
            matches!(out, FetchOutcome::Skipped { ref avatar, .. } if avatar.photo.is_none()),
            "R4-2 ({label}): encrypted disk cache must NOT bypass authorship gate; got {out:?}"
        );
    }

    // Now test the full UI + Workspace `avatar_cache` + loader memory cache boundary.
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    // Warm loader memory cache for Signed policy.
    loader.set_visible(
        acct,
        &[AvatarRequest {
            account: acct.into(),
            name: "Colleague".into(),
            address: "colleague@example.test".into(),
            policy: signed_policy.clone(),
        }],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        loader.get_cached_for_policy(acct, "Colleague", "colleague@example.test", &signed_policy).is_some(),
        "sanity: Signed policy reads loader mem cache"
    );
    assert!(
        loader.get_cached_for_policy(acct, "Colleague", "colleague@example.test", &path_only_policy).is_none(),
        "R4-2: PathOnly policy must NOT read loader mem cache"
    );
    assert!(
        loader.get_cached_for_policy(acct, "Colleague", "colleague@example.test", &spoof_policy).is_none(),
        "R4-2: Failed/suspicious policy must NOT read loader mem cache"
    );

    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries.clone(), accounts, vec![], (0, 0), &ui).unwrap();
    // Apply loaded photo into Workspace `avatar_cache` and UI models.
    w.apply_avatar(acct, "colleague@example.test", loaded_av, &ui);

    // Check list rows: ONLY `m-c-signed` has a photo; `m-c-spoof` and `m-c-unsigned` show initials!
    let rows = ui.get_rows();
    for (idx, e) in entries.iter().enumerate() {
        let row = rows.row_data(idx).unwrap();
        if e.id == "m-c-signed" {
            assert!(row.has_avatar_photo, "R4-2: Signed row must show cached photo");
        } else {
            assert!(
                !row.has_avatar_photo,
                "R4-2: non-Signed row {} (authorship={:?}) must NOT show cached photo",
                e.id, e.authorship
            );
        }
    }

    // Check reading pane for each of the 3 messages!
    for (idx, e) in entries.iter().enumerate() {
        let rec = store.record(acct, "Mail", &e.id).unwrap();
        w.show_detail(idx, rec, &ui).unwrap();
        if e.id == "m-c-signed" {
            assert!(
                ui.get_reading_has_avatar_photo(),
                "R4-2: Signed reading pane must show cached photo"
            );
        } else {
            assert!(
                !ui.get_reading_has_avatar_photo(),
                "R4-2: reading pane for {} must NOT show cached photo",
                e.id
            );
        }
    }
}

/// Round-4 #3 (HIGH): Unclassified Outlook mail with NO `<img>` (image-free HTML or
/// plain text) and NO current `policyEvidenceVersion` must hold remote avatar lookups,
/// spawn policy-header enrichment directly, and only release once enrichment settles
/// with `Signed` authorship.
#[test]
fn r4_03_unclassified_image_free_outlook_holds_and_spawns_direct_enrichment() {
    use std::sync::Condvar;
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [30, 140, 210]);
    let gate_entered = Arc::new((Mutex::new(false), Condvar::new()));
    let gate_release = Arc::new((Mutex::new(false), Condvar::new()));
    let ge = gate_entered.clone();
    let gr = gate_release.clone();
    let user_lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let ul = user_lookups.clone();
    let header_hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let hh = header_hits.clone();

    let server = MockServer::start(move |method, path, query| {
        if method == "GET" && path == "/v1.0/me/messages/r-noimg-path" {
            hh.lock().unwrap().push(path.to_owned());
            {
                let mut e = ge.0.lock().unwrap();
                *e = true;
                ge.1.notify_all();
            }
            let mut go = gr.0.lock().unwrap();
            while !*go {
                go = gr.1.wait(go).unwrap();
            }
            return BinaryReply::json_ok(json!({
                "id": "r-noimg-path",
                "internetMessageHeaders": [{
                    "name": "Authentication-Results",
                    "value": "spf=pass smtp.mailfrom=relay.example.test; dkim=none"
                }]
            }));
        }
        if method == "GET" && path == "/v1.0/me/messages/r-noimg-signed" {
            hh.lock().unwrap().push(path.to_owned());
            return BinaryReply::json_ok(json!({
                "id": "r-noimg-signed",
                "internetMessageHeaders": [{
                    "name": "Authentication-Results",
                    "value": "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                }]
            }));
        }
        if path == "/v1.0/users" {
            ul.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-enr"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-enr/photos/96x96/$value" {
            return BinaryReply::ok("image/png", dir_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r4-03";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // Unclassified image-free HTML Outlook message (Opus repro: `<p>Please wire</p>`).
    store
        .ingest(
            acct,
            "m-noimg-path",
            json!({
                "folder": "inbox",
                "remote": "r-noimg-path",
                "subject": "Wire request",
                "from": {"emailAddress": {"name": "CFO", "address": "cfo-path@example.test"}},
                "receivedDateTime": "2026-06-03T10:00:00Z",
                "html": "<p>Please wire</p>",
                "body": {"content": "Please wire"},
                "internetMessageId": "<m-noimg-path@example.test>"
            }),
            &[],
        )
        .unwrap();

    // Unclassified plain-text Outlook message whose enrichment returns Signed.
    store
        .ingest(
            acct,
            "m-noimg-signed",
            json!({
                "folder": "inbox",
                "remote": "r-noimg-signed",
                "subject": "Signed Plain",
                "from": {"emailAddress": {"name": "Colleague", "address": "cfo-signed@example.test"}},
                "receivedDateTime": "2026-06-03T10:05:00Z",
                "body": {"content": "Hello"},
                "internetMessageId": "<m-noimg-signed@example.test>"
            }),
            &[],
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let delivered: Arc<Mutex<Vec<(String, AvatarSource)>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, move |_, addr, av, _| {
        del_ref.lock().unwrap().push((addr, av.source));
    }));
    w.set_avatars(loader.clone(), true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries.clone(), accounts, vec![], (0, 0), &ui).unwrap();

    // 1. Open image-free HTML message: MUST spawn direct policy-header enrichment AND make 0 /v1.0/users calls!
    let idx_path = entries.iter().position(|e| e.id == "m-noimg-path").unwrap();
    let rec_path = store.record(acct, "Mail", "m-noimg-path").unwrap();
    w.show_detail(idx_path, rec_path, &ui).unwrap();

    // Wait until background direct enrichment hits mock Graph `/v1.0/me/messages/r-noimg-path`.
    {
        let e = gate_entered.0.lock().unwrap();
        let (e, timed_out) = gate_entered
            .1
            .wait_timeout_while(e, Duration::from_secs(5), |entered| !*entered)
            .unwrap();
        assert!(
            *e && !timed_out.timed_out(),
            "R4-3: show_detail must directly spawn policy-header enrichment for image-free unclassified Outlook mail"
        );
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        user_lookups.lock().unwrap().is_empty(),
        "R4-3: image-free unclassified Outlook mail must make ZERO /v1.0/users lookups while enrichment is pending; got {:?}",
        *user_lookups.lock().unwrap()
    );

    // Release enrichment returning PathOnly; wait for store persistence, then settle Workspace.
    {
        let mut go = gate_release.0.lock().unwrap();
        *go = true;
        gate_release.1.notify_all();
    }
    let mut enriched_path = Value::Null;
    for _ in 0..100 {
        let r = store.record(acct, "Mail", "m-noimg-path").unwrap();
        if r["policyEvidenceVersion"].as_u64() == Some(crate::pictures::POLICY_EVIDENCE_VERSION) {
            enriched_path = r;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        enriched_path["policyEvidenceVersion"].as_u64(),
        Some(crate::pictures::POLICY_EVIDENCE_VERSION),
        "R4-3: direct enrichment must persist policyEvidenceVersion"
    );
    w.selected = enriched_path;
    w.on_policy_enrichment_settled(&ui, true);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        user_lookups.lock().unwrap().is_empty(),
        "R4-3: PathOnly enrichment must keep /v1.0/users at 0; got {:?}",
        *user_lookups.lock().unwrap()
    );

    // 2. Now test failed enrichment (`succeeded=false`) keeps remote lookups held.
    let idx_signed = entries.iter().position(|e| e.id == "m-noimg-signed").unwrap();
    let rec_signed = store.record(acct, "Mail", "m-noimg-signed").unwrap();
    w.show_detail(idx_signed, rec_signed, &ui).unwrap();
    w.on_policy_enrichment_settled(&ui, false);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        user_lookups.lock().unwrap().is_empty(),
        "R4-3: failed enrichment must keep /v1.0/users at 0"
    );

    // Wait for `r-noimg-signed` enrichment to finish caching Signed headers, then settle (`succeeded=true`).
    let mut enriched_signed = Value::Null;
    for _ in 0..100 {
        let r = store.record(acct, "Mail", "m-noimg-signed").unwrap();
        if r["policyEvidenceVersion"].as_u64() == Some(crate::pictures::POLICY_EVIDENCE_VERSION) {
            enriched_signed = r;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        enriched_signed["policyEvidenceVersion"].as_u64(),
        Some(crate::pictures::POLICY_EVIDENCE_VERSION),
        "R4-3: signed plain-text message enrichment must persist policyEvidenceVersion"
    );
    w.selected = enriched_signed;
    w.on_policy_enrichment_settled(&ui, true);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        delivered
            .lock()
            .unwrap()
            .iter()
            .any(|(a, s)| a == "cfo-signed@example.test" && *s == AvatarSource::DirectoryPhoto),
        "R4-3: Signed enrichment settlement must release directory photo lookup; delivered={:?}",
        *delivered.lock().unwrap()
    );
    assert!(
        header_hits.lock().unwrap().iter().any(|p| p == "/v1.0/me/messages/r-noimg-path"),
        "R4-3: direct enrichment hit expected Graph message endpoint"
    );
}

/// Round-4 #4 (HIGH): Late UI callbacks carrying an older `policy_rev` must be dropped
/// when the message policy tightens, and tightening must emit an initials replacement
/// callback and immediately revert the UI to initials.
#[test]
fn r4_04_late_ui_callback_dropped_on_policy_tightening_and_reverts_to_initials() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [60, 120, 240]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-late"}]})),
        ("GET", "/v1.0/users/u-late/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r4-04";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    let mut m_signed = json!({
        "folder": "inbox",
        "subject": "Initially Signed",
        "from": {"emailAddress": {"name": "Tighten User", "address": "tighten@example.test"}},
        "receivedDateTime": "2026-06-04T10:00:00Z",
        "body": {"content": "Hello"},
        "internetMessageId": "<m-tighten@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_signed,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
        )],
    );
    store.ingest(acct, "m-tighten", m_signed, &[]).unwrap();

    let callbacks: Arc<Mutex<Vec<(String, ResolvedAvatar, i64, u64, u64, u64, bool)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let cb = callbacks.clone();
    let loader = Arc::new(AvatarLoader::new_stamped(
        store.clone(),
        true,
        move |_, addr, av, ts, gen, pv, pol_rev, evict| {
            cb.lock().unwrap().push((addr, av, ts, gen, pv, pol_rev, evict));
        },
    ));

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec = store.record(acct, "Mail", "m-tighten").unwrap();
    w.show_detail(0, rec, &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));

    // Capture the stamped photo delivery from before policy tightened.
    let (stale_av, stale_ts, stale_gen, stale_pv, stale_pol_rev, stale_evict) = {
        let cbs = callbacks.lock().unwrap();
        let (_, av, ts, gen, pv, pol_rev, evict) = cbs
            .iter()
            .find(|(a, av, ..)| a == "tighten@example.test" && av.photo.is_some())
            .expect("R4-4: initial Signed fetch must deliver photo")
            .clone();
        (av, ts, gen, pv, pol_rev, evict)
    };
    w.apply_avatar_stamped(
        acct,
        "tighten@example.test",
        stale_av.clone(),
        stale_ts,
        stale_gen,
        stale_pv,
        stale_pol_rev,
        stale_evict,
        &ui,
    );
    assert!(
        ui.get_reading_has_avatar_photo(),
        "sanity: reading pane displays photo while Signed"
    );

    // Now tighten the message's verdict to `Failed` (as when late auth verdict arrives).
    callbacks.lock().unwrap().clear();
    let mut tightened_rec = w.selected.clone();
    crate::pictures::apply_policy_headers(
        &mut tightened_rec,
        [(
            "Authentication-Results",
            "spf=fail; dkim=fail header.d=example.test; dmarc=fail header.from=example.test",
        )],
    );
    w.selected = tightened_rec;
    w.on_picture_verdict(&ui, false, Some(&crate::pictures::Authorship::Failed));

    // 1. UI immediately reverted to initials.
    assert!(
        !ui.get_reading_has_avatar_photo(),
        "R4-4: tightening policy must immediately revert reading pane avatar to initials"
    );
    // 2. Policy revision bumped and loader emitted an initials replacement callback carrying the new rev.
    let new_rev = loader
        .current_policy_rev(acct, "tighten@example.test")
        .expect("policy_rev tracked");
    assert!(
        new_rev > stale_pol_rev,
        "R4-4: tightening must advance policy_rev ({new_rev} > {stale_pol_rev})"
    );
    let replacement = callbacks.lock().unwrap().clone();
    assert!(
        replacement.iter().any(|(a, av, _, _, _, rev, evict)| {
            a == "tighten@example.test" && av.photo.is_none() && *rev == new_rev && !*evict
        }),
        "R4-4: policy tightening must emit a non-evicting initials replacement callback with new policy_rev; got {replacement:?}"
    );
    // 3. Delivering the stale photo callback with old `stale_pol_rev` MUST be rejected!
    assert!(
        !loader.is_stamp_current(acct, "tighten@example.test", stale_gen, stale_pv, stale_pol_rev),
        "R4-4: old policy_rev stamp must be rejected as stale"
    );
    w.apply_avatar_stamped(
        acct,
        "tighten@example.test",
        stale_av,
        stale_ts,
        stale_gen,
        stale_pv,
        stale_pol_rev,
        false,
        &ui,
    );
    assert!(
        !ui.get_reading_has_avatar_photo(),
        "R4-4: late UI callback with stale policy_rev must NEVER re-apply a photo after tightening"
    );
}

/// Round-4 #5 / Round-5 #11: `AvatarLoader::with_brand_logo_stamped` exposes a
/// policy-gated tier-3 `BrandLogoLookup` slot (production wires `bimi_brand_logo_lookup`),
/// requires `Signed` + clean policy, and is
/// NEVER invoked on blocked/unverified/held/disabled/cancelled paths.
#[test]
fn r4_05_brand_logo_production_lookup_requires_signed_and_skips_when_blocked() {
    let brand_png = solid_png(64, 64, [240, 180, 20]);
    let server = MockServer::start(move |_, _, _| BinaryReply::not_found());
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r4-05";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // (a) Gated tier-3 `BrandLogoLookup` via `with_brand_logo_stamped` works ONLY for Signed!
    let brand_img = decode_photo(&brand_png).unwrap();
    let gated_hook: BrandLogoLookup = Arc::new(move |_acct, addr, policy| {
        (policy.allows_photo() && addr.ends_with("@brand.example.test")).then(|| brand_img.clone())
    });
    let delivered: Arc<Mutex<Vec<(String, AvatarSource)>>> = Arc::new(Mutex::new(Vec::new()));
    let del = delivered.clone();
    let loader = AvatarLoader::with_brand_logo_stamped(
        store.clone(),
        true,
        Some(gated_hook),
        move |_, addr, av, _, _, _, _, _| {
            del.lock().unwrap().push((addr, av.source));
        },
    );
    loader.set_visible(
        acct,
        &[
            AvatarRequest {
                account: acct.into(),
                name: "Unsigned Brand".into(),
                address: "news@brand.example.test".into(),
                policy: AvatarPolicy {
                    folder: "inbox".into(),
                    folder_role: "inbox".into(),
                    suspicious: false,
                    pictures_allowed: true,
                    authorship: AuthorshipVerdict::PathOnly,
                },
            },
            AvatarRequest {
                account: acct.into(),
                name: "Signed Brand".into(),
                address: "verified@brand.example.test".into(),
                policy: AvatarPolicy {
                    folder: "inbox".into(),
                    folder_role: "inbox".into(),
                    suspicious: false,
                    pictures_allowed: true,
                    authorship: AuthorshipVerdict::Signed,
                },
            },
        ],
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    let del_snap = delivered.lock().unwrap().clone();
    assert!(
        del_snap
            .iter()
            .any(|(a, s)| a == "verified@brand.example.test" && *s == AvatarSource::BrandLogo),
        "R4-5a: gated BrandLogoLookup must deliver BrandLogo for Signed sender; got {del_snap:?}"
    );
    assert!(
        !del_snap
            .iter()
            .any(|(a, s)| a == "news@brand.example.test" && *s == AvatarSource::BrandLogo),
        "R4-5a: PathOnly sender must NEVER receive BrandLogo; got {del_snap:?}"
    );

    // (b) Counting BrandLogoLookup closure must receive ZERO invocations on every blocked/held/unverified/disabled path!
    let invocations = Arc::new(AtomicUsize::new(0));
    let inv = invocations.clone();
    let img = decode_photo(&brand_png).unwrap();
    let hook: BrandLogoLookup = Arc::new(move |_, _, _| {
        inv.fetch_add(1, Ordering::SeqCst);
        Some(img.clone())
    });
    let now = chrono::Utc::now().timestamp();
    let denied_policies = [
        AvatarPolicy {
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            suspicious: false,
            pictures_allowed: true,
            authorship: AuthorshipVerdict::PathOnly,
        },
        AvatarPolicy {
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            suspicious: false,
            pictures_allowed: true,
            authorship: AuthorshipVerdict::ForeignTenant,
        },
        AvatarPolicy {
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            suspicious: false,
            pictures_allowed: true,
            authorship: AuthorshipVerdict::Failed,
        },
        AvatarPolicy {
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            suspicious: false,
            pictures_allowed: true,
            authorship: AuthorshipVerdict::Unknown,
        },
        AvatarPolicy {
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            suspicious: true,
            pictures_allowed: true,
            authorship: AuthorshipVerdict::Signed,
        },
        AvatarPolicy {
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            suspicious: false,
            pictures_allowed: false,
            authorship: AuthorshipVerdict::Signed,
        },
        AvatarPolicy {
            folder: "junkemail".into(),
            folder_role: "junk".into(),
            suspicious: false,
            pictures_allowed: true,
            authorship: AuthorshipVerdict::Signed,
        },
    ];
    for (i, pol) in denied_policies.iter().enumerate() {
        let out = resolve_avatar(
            &store,
            acct,
            "Brand",
            &format!("denied{i}@brand.example.test"),
            now,
            pol,
            Some(&hook),
            &|| false,
        )
        .unwrap();
        assert!(
            matches!(out, FetchOutcome::Skipped { ref avatar, .. } if avatar.photo.is_none()),
            "R4-5b: denied policy #{i} must skip without brand logo; got {out:?}"
        );
    }
    // Cancelled path must also never invoke the brand logo hook.
    let _ = resolve_avatar(
        &store,
        acct,
        "Brand",
        "cancelled@brand.example.test",
        now,
        &AvatarPolicy::trusted_surface(),
        Some(&hook),
        &|| true,
    )
    .unwrap();
    // Setting-off path must also never invoke the brand logo hook.
    store.set_show_contact_photos(false).unwrap();
    let _ = resolve_avatar(
        &store,
        acct,
        "Brand",
        "disabled@brand.example.test",
        now,
        &AvatarPolicy::trusted_surface(),
        Some(&hook),
        &|| false,
    )
    .unwrap();
    assert_eq!(
        invocations.load(Ordering::SeqCst),
        0,
        "R4-5b: BrandLogoLookup must NEVER be called on blocked, unverified, held, cancelled, or disabled paths"
    );
}

/// Round-4 #6 (MED): `backfill_brief_policy_batch` must lock `Mail` BEFORE `brief`
/// (matching `write_mail` lock order `account → Mail → brief`) so concurrent `ingest`
/// and `index_brief_policy_in` never deadlock.
#[test]
fn r4_06_backfill_brief_policy_batch_respects_mail_before_brief_lock_order() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r4-06";
    store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();

    for i in 0..40 {
        let id = format!("m-lock-{i:02}");
        let mut msg = json!({
            "folder": "inbox",
            "subject": format!("Lock test {i}"),
            "from": {"emailAddress": {"name": format!("User {i}"), "address": format!("u{i}@example.test")}},
            "receivedDateTime": format!("2026-06-05T10:{:02}:00Z", i),
            "body": {"content": "Hi"},
            "internetMessageId": format!("<{id}@example.test>")
        });
        crate::pictures::apply_policy_headers(
            &mut msg,
            [(
                "Authentication-Results",
                "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
            )],
        );
        store.ingest(acct, &id, msg, &[]).unwrap();
        let legacy = json!({
            "id": id,
            "title": format!("Lock test {i}"),
            "sender": format!("User {i}"),
            "address": format!("u{i}@example.test"),
            "date": format!("2026-06-05T10:{:02}:00Z", i),
            "read": true,
            "flagged": false,
            "preview": "Hi",
            "categories": [],
            "tab": "focused",
            "folder": "inbox"
        });
        store.put_raw_brief_for_test(acct, &id, &legacy).unwrap();
    }
    store.reset_brief_policy_index_for_test().unwrap();

    // First verify backfill itself classifies legacy briefs BEFORE the concurrent writer runs.
    assert!(
        store.index_brief_policy_in(8, 1, &|| false).unwrap(),
        "R4-6: initial backfill batch must classify legacy briefs before concurrent writer starts"
    );
    let pre_classified = store.count_classified_briefs_for_test(acct).unwrap();
    assert_eq!(
        pre_classified, 8,
        "R4-6: expected 8 briefs classified by backfill before writer starts, got {pre_classified}"
    );

    let s1 = store.clone();
    let s2 = store.clone();
    let writer = std::thread::spawn(move || {
        for round in 0..3 {
            for i in 0..40 {
                let id = format!("m-lock-{i:02}");
                let mut msg = json!({
                    "folder": "inbox",
                    "subject": format!("Lock test {i} r{round}"),
                    "from": {"emailAddress": {"name": format!("User {i}"), "address": format!("u{i}@example.test")}},
                    "receivedDateTime": format!("2026-06-05T10:{:02}:00Z", i),
                    "body": {"content": "Updated"},
                    "internetMessageId": format!("<{id}@example.test>")
                });
                crate::pictures::apply_policy_headers(
                    &mut msg,
                    [(
                        "Authentication-Results",
                        "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
                    )],
                );
                s1.ingest(acct, &id, msg, &[]).unwrap();
            }
        }
    });
    let backfiller = std::thread::spawn(move || {
        while s2.index_brief_policy_in(4, 5, &|| false).unwrap() {}
    });

    writer.join().expect("R4-6: concurrent ingest thread must complete without deadlock");
    backfiller.join().expect("R4-6: concurrent backfill thread must complete without deadlock");

    assert_eq!(
        store.deadlocks.load(Ordering::Relaxed),
        0,
        "R4-6/R5-13: concurrent backfill and ingest must incur ZERO RocksDB deadlocks"
    );
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    assert_eq!(entries.len(), 40);
    assert!(
        entries
            .iter()
            .all(|e| e.verdict_known && e.authorship == AuthorshipVerdict::Signed),
        "R4-6: all concurrently backfilled briefs must be classified as Signed"
    );
}

/// Round-4 #7 (MED): Directory reconnect dialog title, status, error messages, and
/// Cancel label must be localized in Arabic RTL.
#[test]
fn r4_07_directory_reconnect_dialog_and_errors_are_translated_in_arabic_rtl() {
    ensure_headless_slint();
    let _ar = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r4-07";
    let mut cfg = r4_work_outlook_cfg(acct, "http://127.0.0.1:9");
    cfg["directoryConsentMissing"] = json!(true);
    store.save_config(acct, &cfg).unwrap();
    let accounts = store.accounts().unwrap();

    let ui = crate::Desktop::new().unwrap();
    crate::i18n::apply_ui_lang(&ui);
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.section = "Accounts".into();
    w.present(
        vec![crate::store::Entry {
            id: acct.into(),
            title: "me@example.test".into(),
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

    let detail_body = ui.get_body().to_string();
    assert!(
        detail_body.contains("تتطلب صور دليل المؤسسة"),
        "R4-7: Accounts detail notice for missing directory consent must be Arabic; got {detail_body:?}"
    );

    let _ = w.command("Enable directory photos", &ui).unwrap().unwrap();
    let form_title = ui.get_form_title().to_string();
    let status = ui.get_status().to_string();
    assert!(
        form_title.contains("تفعيل صور الدليل") && !form_title.contains("Enable directory photos"),
        "R4-7: reconnect dialog title must be Arabic; got {form_title:?}"
    );
    assert!(
        status.contains("سجّل الدخول") && !status.contains("Sign in with this Microsoft account"),
        "R4-7: reconnect dialog status must be Arabic; got {status:?}"
    );
    assert_eq!(
        crate::i18n::tr_str("Cancel"),
        "إلغاء",
        "R4-7: Cancel button label must translate to Arabic"
    );
    assert_eq!(
        crate::i18n::tr_str("Enable directory photos"),
        "تفعيل صور الدليل",
        "R4-7: toolbar action must translate to Arabic"
    );

    // Simulate OAuth error surfaced via `finish_sign_in`: must render in Arabic.
    assert!(w.begin_sign_in(&ui));
    let form_ver = w.form_version;
    let err_msg = crate::i18n::tr(
        "Signed in with a different Microsoft account. Sign in with the selected account to enable directory photos.",
    );
    assert!(
        err_msg.contains("حساب Microsoft مختلف"),
        "R4-7: wrong-account OAuth error must translate to Arabic; got {err_msg:?}"
    );
    w.finish_sign_in(form_ver, Err(err_msg.to_string()), &ui);
    let sign_in_status = ui.get_sign_in_status().to_string();
    assert!(
        sign_in_status.contains("حساب Microsoft مختلف"),
        "R4-7: dialog sign_in_status must show Arabic error; got {sign_in_status:?}"
    );
    assert!(
        crate::i18n::tr("Cannot verify account identity for directory photos. Reconnect this account first.")
            .contains("تعذّر التحقق"),
        "R4-7: empty expectedHomeId error must translate to Arabic"
    );
    assert!(
        crate::i18n::tr("Microsoft did not grant organisation directory permission (User.ReadBasic.All).")
            .contains("لم تمنح Microsoft"),
        "R4-7: missing scope error must translate to Arabic"
    );
}

/// Round-4 #8 (LOW): Brief policy backfill must honour `cancelled` (`stop_indexing`)
/// between batches without marking done, preserve its checkpoint, and resume cleanly
/// across a large profile.
#[test]
fn r4_08_backfill_honours_stop_indexing_and_handles_large_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r4-08";
    store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();

    let total = 180usize;
    for i in 0..total {
        let id = format!("m-bulk-{i:04}");
        let mut msg = json!({
            "folder": "inbox",
            "subject": format!("Bulk {i}"),
            "from": {"emailAddress": {"name": format!("Bulk {i}"), "address": format!("bulk{i}@example.test")}},
            "receivedDateTime": format!("2026-06-06T{:02}:{:02}:00Z", (i / 60) % 24, i % 60),
            "body": {"content": "Body"},
            "internetMessageId": format!("<{id}@example.test>")
        });
        crate::pictures::apply_policy_headers(
            &mut msg,
            [(
                "Authentication-Results",
                "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
            )],
        );
        store.ingest(acct, &id, msg, &[]).unwrap();
        let legacy = json!({
            "id": id,
            "title": format!("Bulk {i}"),
            "sender": format!("Bulk {i}"),
            "address": format!("bulk{i}@example.test"),
            "date": format!("2026-06-06T{:02}:{:02}:00Z", (i / 60) % 24, i % 60),
            "read": true,
            "flagged": false,
            "preview": "Body",
            "categories": [],
            "tab": "focused",
            "folder": "inbox"
        });
        store.put_raw_brief_for_test(acct, &id, &legacy).unwrap();
    }
    store.reset_brief_policy_index_for_test().unwrap();

    // Stop after ~1 batch of 20 items via `cancelled` closure.
    let checks = AtomicUsize::new(0);
    let stopped_early = store
        .index_brief_policy_in(20, usize::MAX, &|| checks.fetch_add(1, Ordering::SeqCst) >= 25)
        .unwrap();
    assert!(stopped_early, "R4-8: first batch must commit before cancellation");

    // Verify NOT all messages were classified yet (stopped early) and backfill is NOT marked done.
    let mut classified_mid = 0usize;
    let mut seen_mid = std::collections::HashSet::new();
    for page in 0..6 {
        let rows = store.mail(acct, "inbox", "", page, false, false, &|| false).unwrap();
        if rows.is_empty() {
            break;
        }
        for e in rows {
            if seen_mid.insert(e.id.clone())
                && e.verdict_known
                && e.authorship == AuthorshipVerdict::Signed
            {
                classified_mid += 1;
            }
        }
    }
    assert!(
        classified_mid >= 20 && classified_mid < total,
        "R4-8: backfill must stop promptly when cancelled (classified {classified_mid}/{total})"
    );

    // Resume from checkpoint with `cancelled = false`: must finish ALL remaining items!
    assert!(
        store.index_brief_policy(&|| false).unwrap(),
        "R4-8: resuming after cancellation must continue classifying remaining legacy briefs"
    );
    assert!(
        !store.index_brief_policy(&|| false).unwrap(),
        "R4-8: once completed, subsequent call must be a no-op"
    );

    let mut classified_all = 0usize;
    let mut seen_ids = std::collections::HashSet::new();
    for page in 0..10 {
        let rows = store.mail(acct, "inbox", "", page, false, false, &|| false).unwrap();
        if rows.is_empty() {
            break;
        }
        for e in rows {
            if seen_ids.insert(e.id.clone())
                && e.verdict_known
                && e.authorship == AuthorshipVerdict::Signed
            {
                classified_all += 1;
            }
        }
    }
    assert_eq!(
        classified_all, total,
        "R4-8: resuming from checkpoint must classify all {total} legacy briefs"
    );
}

/// Round-4 #9 (LOW): Compose autocomplete must keep non-junk, non-suspicious unclassified
/// Outlook senders in the candidate list, gating ONLY their remote avatar lookup until
/// classified and `Signed`.
#[test]
fn r4_09_autocomplete_keeps_unclassified_outlook_senders_while_gating_avatars() {
    use slint::Model;
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [25, 135, 195]);
    let seen_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sq = seen_queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            sq.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-ac"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-ac/photos/96x96/$value" {
            return BinaryReply::ok("image/png", dir_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r4-09";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // 1. Unclassified Outlook Inbox sender (no policyEvidenceVersion -> verdictKnown=false, suspicious=false).
    store
        .ingest(
            acct,
            "m-ac-unclass",
            json!({
                "folder": "inbox",
                "subject": "Unclassified",
                "from": {"emailAddress": {"name": "Unclass Alice", "address": "unclass@example.test"}},
                "receivedDateTime": "2026-06-07T10:00:00Z",
                "body": {"content": "Hi"},
                "internetMessageId": "<m-ac-unclass@example.test>"
            }),
            &[],
        )
        .unwrap();

    // 2. Classified Signed Inbox sender.
    let mut m_signed = json!({
        "folder": "inbox",
        "subject": "Signed",
        "from": {"emailAddress": {"name": "Signed Bob", "address": "signedbob@example.test"}},
        "receivedDateTime": "2026-06-07T10:05:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-ac-signed@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_signed,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
        )],
    );
    store.ingest(acct, "m-ac-signed", m_signed, &[]).unwrap();

    // 3. Junk-only sender (must be excluded completely).
    store
        .ingest(
            acct,
            "m-ac-junk",
            json!({
                "folder": "junkemail",
                "subject": "Spam",
                "from": {"emailAddress": {"name": "Junk Eve", "address": "junkeve@example.test"}},
                "receivedDateTime": "2026-06-07T10:10:00Z",
                "body": {"content": "Buy"},
                "internetMessageId": "<m-ac-junk@example.test>"
            }),
            &[],
        )
        .unwrap();

    let hits = store
        .autocomplete_people_with_eligibility(acct, "example.test", 20)
        .unwrap();
    let unclass = hits.iter().find(|(_, a, _)| a == "unclass@example.test");
    let signed = hits.iter().find(|(_, a, _)| a == "signedbob@example.test");
    let junk = hits.iter().find(|(_, a, _)| a == "junkeve@example.test");
    assert!(
        matches!(unclass, Some((_, _, false))),
        "R4-9: unclassified Outlook sender MUST stay in autocomplete with avatar_eligible=false; hits={hits:?}"
    );
    assert!(
        matches!(signed, Some((_, _, true))),
        "R4-9: Signed sender must be in autocomplete with avatar_eligible=true; hits={hits:?}"
    );
    assert!(
        junk.is_none(),
        "R4-9: Junk-only sender must remain excluded from autocomplete; hits={hits:?}"
    );

    // Feed through Workspace `set_autocomplete_with_eligibility` and verify ONLY `signedbob` fetches!
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    let _ = w.command("Compose", &ui).unwrap();
    w.set_autocomplete_with_eligibility(0, hits, &ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));

    assert_eq!(
        ui.get_autocomplete_items().row_count(),
        2,
        "R4-9: both unclassified and Signed senders must appear in autocomplete dropdown"
    );
    let queries = seen_queries.lock().unwrap().clone();
    assert!(
        queries.iter().any(|q| q.contains("signedbob")),
        "R4-9: Signed autocomplete candidate must trigger directory lookup; queries={queries:?}"
    );
    assert!(
        !queries.iter().any(|q| q.contains("unclass") || q.contains("junkeve")),
        "R4-9: unclassified/junk autocomplete candidates must make ZERO /v1.0/users lookups; queries={queries:?}"
    );
}

/// Round-4 #10 (LOW): CardDAV `Absent` discovery must persist a discovery cooldown
/// (`carddavDiscoverFailedAt` + `carddavDiscoveredFor`) so subsequent lookups across
/// provider processes skip repeat discovery until cooldown expires or `carddavUrl` changes.
#[test]
fn r4_10_carddav_absent_discovery_persists_cooldown_and_skips_repeat_discovery() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let server = MockServer::start(move |_, _, _| {
        h.fetch_add(1, Ordering::SeqCst);
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r4-10";
    store
        .save_config(
            acct,
            &json!({
                "id": acct,
                "provider": "imap",
                "email": "me@example.test",
                "username": "me@example.test",
                "password": "pw",
                "imapHost": "127.0.0.1",
                "imapPort": 993,
                "smtpHost": "127.0.0.1",
                "smtpPort": 465,
                "carddavUrl": format!("{}/.well-known/carddav", server.url)
            }),
        )
        .unwrap();

    crate::provider::clear_carddav_cache_for_test();
    let now = chrono::Utc::now().timestamp();
    let out1 = resolve_avatar(
        &store,
        acct,
        "NoDav One",
        "nodav1@example.test",
        now,
        &AvatarPolicy::trusted_surface(),
        None,
        &|| false,
    )
    .unwrap();
    assert!(
        matches!(out1, FetchOutcome::TransientError),
        "R4-10: Absent CardDAV discovery must not become 7-day NoPhoto; got {out1:?}"
    );
    let hits_after_1 = hits.load(Ordering::SeqCst);
    assert!(hits_after_1 >= 1, "sanity: first call ran CardDAV discovery");

    let cfg1 = store.config(acct).unwrap();
    assert!(
        cfg1["carddavDiscoverFailedAt"].as_i64().unwrap_or(0) > 0,
        "R4-10: Absent discovery must persist carddavDiscoverFailedAt; cfg={cfg1}"
    );
    assert!(
        cfg1["carddavDiscoveredFor"].as_str().is_some_and(|s| !s.is_empty()),
        "R4-10: Absent discovery must bind cooldown to carddavDiscoveredFor; cfg={cfg1}"
    );

    // Simulate a fresh provider subprocess (empty in-process cache): call 2 must make 0 HTTP calls!
    crate::provider::clear_carddav_cache_for_test();
    hits.store(0, Ordering::SeqCst);
    let _ = resolve_avatar(
        &store,
        acct,
        "NoDav Two",
        "nodav2@example.test",
        now + 10,
        &AvatarPolicy::trusted_surface(),
        None,
        &|| false,
    )
    .unwrap();
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "R4-10: fresh subprocess within persisted discovery cooldown must make 0 CardDAV HTTP requests"
    );

    // Changing carddavUrl path invalidates the persisted cooldown and allows immediate rediscovery!
    let mut cfg2 = store.config(acct).unwrap();
    cfg2["carddavUrl"] = json!(format!("{}/new-dav/.well-known/carddav", server.url));
    store.save_config(acct, &cfg2).unwrap();
    crate::provider::clear_carddav_cache_for_test();
    let _ = resolve_avatar(
        &store,
        acct,
        "NoDav Three",
        "nodav3@example.test",
        now + 20,
        &AvatarPolicy::trusted_surface(),
        None,
        &|| false,
    )
    .unwrap();
    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "R4-10: changing carddavUrl path must bypass stale cooldown and rediscover"
    );
}

/// Round-4 #11 (LOW): `policy_state` LRU eviction above `MAX_MEMORY_CACHE * 2` must NEVER
/// clear the table or reset global monotonic policy revisions.
#[test]
fn r4_11_policy_state_lru_eviction_never_resets_global_monotonic_revisions() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r4-11";
    store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();
    let loader = AvatarLoader::new(store, true, |_, _, _, _| {});

    let held_policy = AvatarPolicy {
        folder: "inbox".into(),
        folder_role: "inbox".into(),
        suspicious: false,
        pictures_allowed: false,
        authorship: AuthorshipVerdict::Unknown,
    };

    // Insert initial target and capture its policy revision.
    loader.set_visible(
        acct,
        &[AvatarRequest {
            account: acct.into(),
            name: "First".into(),
            address: "first@example.test".into(),
            policy: held_policy.clone(),
        }],
    );
    let rev_first = loader
        .current_policy_rev(acct, "first@example.test")
        .expect("initial policy_rev");

    // Push more than `MAX_MEMORY_CACHE * 2` (= 1024) distinct addresses so `first@example.test`
    // is evicted by LRU.
    let overflow = MAX_MEMORY_CACHE * 2 + 64;
    for chunk_start in (0..overflow).step_by(64) {
        let batch: Vec<AvatarRequest> = (chunk_start..(chunk_start + 64).min(overflow))
            .map(|i| AvatarRequest {
                account: acct.into(),
                name: format!("U{i}"),
                address: format!("evict{i}@example.test"),
                policy: held_policy.clone(),
            })
            .collect();
        loader.set_visible(acct, &batch);
    }
    assert!(
        loader.current_policy_rev(acct, "first@example.test").is_none(),
        "R4-11: oldest entry must be LRU-evicted past cap"
    );
    assert!(
        loader
            .current_policy_rev(acct, &format!("evict{}@example.test", overflow - 1))
            .is_some(),
        "R4-11: most recent entries must survive LRU eviction (not wiped by .clear())"
    );

    // Re-insert `first@example.test`: its revision must be strictly greater than `rev_first`
    // and strictly greater than the overflow count (global monotonic counter never resets!).
    loader.set_visible(
        acct,
        &[AvatarRequest {
            account: acct.into(),
            name: "First".into(),
            address: "first@example.test".into(),
            policy: held_policy,
        }],
    );
    let rev_after = loader
        .current_policy_rev(acct, "first@example.test")
        .expect("re-inserted policy_rev");
    assert!(
        rev_after > rev_first && rev_after > overflow as u64,
        "R4-11: global monotonic policy_rev must never reset after LRU eviction (first={rev_first}, after={rev_after})"
    );
}

/// Round-4 #12 (LOW): Directory reconnect (`directoryConsent: true`) must fail closed
/// when `expectedHomeId` is empty or omitted, rather than skipping homeId verification.
#[test]
fn r4_12_directory_reconnect_fails_closed_when_expected_home_id_is_empty() {
    let make_b64 = |v: Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string().as_bytes())
    };
    let client_info = make_b64(json!({"uid": "u1", "utid": "11111111-2222-3333-4444-555555555555"}));
    let id_token = format!(
        "{}.{}.sig",
        make_b64(json!({"alg": "none"})),
        make_b64(json!({
            "preferred_username": "me@example.test",
            "oid": "u1",
            "tid": "11111111-2222-3333-4444-555555555555"
        }))
    );
    let auth_server = MockServer::start(move |method, path, _| match (method, path) {
        ("POST", "/token") => BinaryReply::json_ok(json!({
            "access_token": "tok-dir",
            "refresh_token": "ref-dir",
            "expires_in": 3600,
            "scope": crate::provider::oauth::DIRECTORY_SIGN_IN_SCOPES,
            "client_info": client_info,
            "id_token": id_token
        })),
        _ => BinaryReply::not_found(),
    });
    let env = crate::provider::Env {
        authority: auth_server.url.clone(),
        graph: format!("{}/v1.0", auth_server.url),
        https_only: false,
        ..Default::default()
    };
    let grant = || -> crate::provider::oauth::Grant {
        serde_json::from_value(json!({
            "code": "fixture-code",
            "redirect": "http://localhost:12345",
            "verifier": "fixture-verifier"
        }))
        .unwrap()
    };

    for (label, cfg) in [
        (
            "empty string",
            json!({
                "provider": "outlook",
                "clientId": "11111111-1111-1111-1111-111111111111",
                "directoryConsent": true,
                "expectedHomeId": ""
            }),
        ),
        (
            "whitespace",
            json!({
                "provider": "outlook",
                "clientId": "11111111-1111-1111-1111-111111111111",
                "directoryConsent": true,
                "expectedHomeId": "   "
            }),
        ),
        (
            "missing field",
            json!({
                "provider": "outlook",
                "clientId": "11111111-1111-1111-1111-111111111111",
                "directoryConsent": true
            }),
        ),
    ] {
        let err = crate::provider::oauth::sign_in(&cfg, &env, grant())
            .expect_err(&format!("R4-12 ({label}): directory reconnect with empty expectedHomeId must fail closed"));
        assert!(
            err.to_string().contains("Cannot verify account identity"),
            "R4-12 ({label}): unexpected error: {err}"
        );
    }
}

// =========================================================================
// Round-5 regression tests (items 1–13)
// =========================================================================

/// Round-5 #1 (P1): Single suspicion helper `pictures::classify_message_policy` uses
/// `first_link_mismatch(html, sender_signed_domain)` so a `Signed` brand linking to its
/// own tracker with visible text naming its own domain is NOT falsely flagged, whereas
/// an unsigned or cross-domain link mismatch IS flagged in both `Store` and `Workspace`.
#[test]
fn r5_01_classify_message_policy_link_mismatch_uses_signed_domain() {
    ensure_headless_slint();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r5-01";
    store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();

    // 1. Legitimate Signed brand message routing its own domain link through a tracker.
    let mut m_legit = json!({
        "folder": "inbox",
        "subject": "Weekly digest",
        "from": {"emailAddress": {"name": "Harbor", "address": "news@harbor-example.test"}},
        "receivedDateTime": "2026-06-10T10:00:00Z",
        "html": r#"<p><a href="https://clicks.tracker-example.test/abc">https://harbor-example.test/news</a></p>"#,
        "body": {"content": "https://harbor-example.test/news"},
        "internetMessageId": "<m-r5-legit@harbor-example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_legit,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=harbor-example.test; dkim=pass header.d=harbor-example.test; dmarc=pass header.from=harbor-example.test",
        )],
    );
    store.ingest(acct, "m-r5-legit", m_legit, &[]).unwrap();

    // 2. Spoofed / deceptive link claiming bank-example.test while opening evil-example.test.
    let mut m_phish = json!({
        "folder": "inbox",
        "subject": "Verify account",
        "from": {"emailAddress": {"name": "Alerts", "address": "alerts@harbor-example.test"}},
        "receivedDateTime": "2026-06-10T10:05:00Z",
        "html": r#"<p><a href="https://evil-example.test/login">https://bank-example.test/login</a></p>"#,
        "body": {"content": "https://bank-example.test/login"},
        "internetMessageId": "<m-r5-phish@harbor-example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_phish,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=harbor-example.test; dkim=pass header.d=harbor-example.test; dmarc=pass header.from=harbor-example.test",
        )],
    );
    store.ingest(acct, "m-r5-phish", m_phish, &[]).unwrap();

    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    let by_id: HashMap<&str, &crate::store::Entry> =
        entries.iter().map(|e| (e.id.as_str(), e)).collect();
    assert!(
        !by_id["m-r5-legit"].suspicious && by_id["m-r5-legit"].authorship == AuthorshipVerdict::Signed,
        "R5-1: Signed brand routing its own link via tracker must NOT be flagged suspicious"
    );
    assert!(
        by_id["m-r5-phish"].suspicious,
        "R5-1: deceptive cross-domain link mismatch must be flagged suspicious"
    );
}

/// Round-5 #2 (P1): A late `Warn` verdict on Outlook mail with NO pictures (plain-text or
/// image-free HTML where `layout()` returns `None`) must still apply the suspicious
/// warning banner and authorship state while preserving existing `body_blocks`.
#[test]
fn r5_02_late_warn_verdict_without_picture_layout_shows_banner_and_keeps_body_blocks() {
    use slint::Model;
    ensure_headless_slint();
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r5-02";
    store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();
    store
        .ingest(
            acct,
            "m-noimg-warn",
            json!({
                "folder": "inbox",
                "remote": "r-noimg-warn",
                "subject": "Urgent payment",
                "from": {"emailAddress": {"name": "Finance", "address": "finance@example.test"}},
                "receivedDateTime": "2026-06-10T11:00:00Z",
                "body": {"content": "Please confirm the invoice."},
                "internetMessageId": "<m-noimg-warn@example.test>"
            }),
            &[],
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec = store.record(acct, "Mail", "m-noimg-warn").unwrap();
    w.show_detail(0, rec, &ui).unwrap();
    // Install text blocks as produced by structured text before late policy-header Warn arrives.
    w.install_interim(
        &ui,
        vec![crate::pictures::Block::plain("Please confirm the invoice.".into())],
    );
    let blocks_before = ui.get_body_blocks().row_count();
    assert!(blocks_before > 0, "sanity: body_blocks populated before late warning");

    let mut reconciled = serde_json::Map::new();
    reconciled.insert(
        "policyEvidenceVersion".into(),
        json!(crate::pictures::POLICY_EVIDENCE_VERSION),
    );
    crate::pictures::apply_late_warning_without_layout(
        &mut w,
        &ui,
        "finance@example.test",
        crate::pictures::BlockReason::AuthFailure,
        crate::pictures::Judgement {
            decision: crate::pictures::Decision::Block(crate::pictures::BlockReason::AuthFailure),
            detail: None,
            authorship: crate::pictures::Authorship::Failed,
            tracking_picture: false,
        },
        reconciled,
    );

    assert!(ui.get_blocked_pictures(), "R5-2: late Warn without picture layout must activate warning banner");
    assert_eq!(ui.get_picture_block_reason(), "suspicious");
    assert_eq!(ui.get_picture_warning().kind, "auth");
    assert_eq!(
        ui.get_body_blocks().row_count(),
        blocks_before,
        "R5-2: applying late Warn without layout must keep existing body_blocks intact"
    );
    assert!(
        !ui.get_reading_has_avatar_photo(),
        "R5-2: reading-pane avatar must remain initials on late AuthFailure"
    );
}

/// Round-5 #3 (P2): Per-slot eligibility — a `Signed` reading pane plus an `Unknown` list
/// row sharing the exact same address must STILL fetch and keep the photo in the `Signed`
/// reading pane while keeping initials on the `Unknown` row, regardless of slot order.
#[test]
fn r5_03_signed_reading_pane_keeps_photo_when_unknown_row_shares_address() {
    use slint::Model;
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [20, 155, 225]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-shared"}]})),
        ("GET", "/v1.0/users/u-shared/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r5-03";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // Message 1: Signed message from shared@example.test
    let mut m_signed = json!({
        "folder": "inbox",
        "subject": "Signed",
        "from": {"emailAddress": {"name": "Shared Colleague", "address": "shared@example.test"}},
        "receivedDateTime": "2026-06-11T10:00:00Z",
        "body": {"content": "Signed body"},
        "internetMessageId": "<m-r5-signed@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_signed,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
        )],
    );
    store.ingest(acct, "m-r5-signed", m_signed, &[]).unwrap();

    // Message 2: Unclassified/Unknown message from the EXACT same address shared@example.test
    store
        .ingest(
            acct,
            "m-r5-unknown",
            json!({
                "folder": "inbox",
                "subject": "Unclassified",
                "from": {"emailAddress": {"name": "Shared Colleague", "address": "shared@example.test"}},
                "receivedDateTime": "2026-06-11T10:05:00Z",
                "body": {"content": "Unclassified body"},
                "internetMessageId": "<m-r5-unknown@example.test>"
            }),
            &[],
        )
        .unwrap();

    let delivered: Arc<Mutex<Vec<(String, ResolvedAvatar, i64, u64, u64, u64, bool)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let del = delivered.clone();
    let loader = Arc::new(AvatarLoader::new_stamped(
        store.clone(),
        true,
        move |_, addr, av, ts, g, pv, pr, evict| {
            del.lock().unwrap().push((addr, av, ts, g, pv, pr, evict));
        },
    ));

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries.clone(), accounts, vec![], (0, 0), &ui).unwrap();

    // Open the Signed message in the reading pane while the Unknown row is ALSO visible in the list!
    let idx_signed = entries.iter().position(|e| e.id == "m-r5-signed").unwrap();
    let idx_unknown = entries.iter().position(|e| e.id == "m-r5-unknown").unwrap();
    let rec_signed = store.record(acct, "Mail", "m-r5-signed").unwrap();
    w.show_detail(idx_signed, rec_signed, &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));

    let items = delivered.lock().unwrap().clone();
    let (_, av, ts, g, pv, pr, evict) = items
        .into_iter()
        .find(|(a, av, ..)| a == "shared@example.test" && av.photo.is_some())
        .expect("R5-3: Signed reading pane + Unknown row sharing address MUST still fetch DirectoryPhoto");
    w.apply_avatar_stamped(acct, "shared@example.test", av, ts, g, pv, pr, evict, &ui);

    assert!(
        ui.get_reading_has_avatar_photo(),
        "R5-3: Signed reading pane must display the fetched photo"
    );
    assert!(
        ui.get_rows().row_data(idx_signed).unwrap().has_avatar_photo,
        "R5-3: Signed list row must display the fetched photo"
    );
    assert!(
        !ui.get_rows().row_data(idx_unknown).unwrap().has_avatar_photo,
        "R5-3: Unknown list row must stay on initials even when photo is cached"
    );

    // Even if a non-evicting policy-denial replacement arrives, `refresh_all_visible_avatars`
    // must keep the Signed reading pane's photo intact while keeping the Unknown row on initials!
    w.apply_avatar_stamped(
        acct,
        "shared@example.test",
        ResolvedAvatar::initials_only("Shared Colleague", "shared@example.test"),
        ts,
        g,
        pv,
        pr,
        false,
        &ui,
    );
    assert!(
        ui.get_reading_has_avatar_photo(),
        "R5-3: denied/initials callback must re-evaluate per slot via refresh_all_visible_avatars so Signed pane keeps photo"
    );
    assert!(
        !ui.get_rows().row_data(idx_unknown).unwrap().has_avatar_photo,
        "R5-3: Unknown list row remains initials"
    );
}

/// Round-5 #4 (P2): Shared row heights in `workspace::list_row_height` match Slint's
/// `Desktop::row-height` verbatim in both LTR (English) and RTL (Arabic), including
/// child rows, category chips, and People rows.
#[test]
fn r5_04_rtl_row_heights_match_slint_in_ltr_and_arabic() {
    ensure_headless_slint();
    for (lang, rtl) in [(crate::i18n::Lang::En, false), (crate::i18n::Lang::Ar, true)] {
        let _guard = crate::i18n::test_support::ScopedLang::new(lang);
        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        for (section, mail) in [("Mail", true), ("People", false)] {
            for child in [false, true] {
                for has_chips in [false, true] {
                    let rust_h = crate::workspace::list_row_height(section, child, has_chips, rtl);
                    let slint_h = ui.invoke_row_height(mail, child, has_chips);
                    assert_eq!(
                        rust_h, slint_h,
                        "R5-4: row height mismatch for lang={lang:?} section={section} child={child} chips={has_chips}"
                    );
                }
            }
        }
        // Explicitly assert Arabic RTL heights exceed English LTR heights.
        if rtl {
            assert_eq!(crate::workspace::list_row_height("Mail", false, false, true), 96.0);
            assert_eq!(crate::workspace::list_row_height("Mail", true, false, true), 70.0);
            assert_eq!(crate::workspace::list_row_height("Mail", false, true, true), 122.0);
            assert_eq!(crate::workspace::list_row_height("People", false, false, true), 68.0);
        } else {
            assert_eq!(crate::workspace::list_row_height("Mail", false, false, false), 76.0);
            assert_eq!(crate::workspace::list_row_height("Mail", true, false, false), 58.0);
            assert_eq!(crate::workspace::list_row_height("Mail", false, true, false), 98.0);
            assert_eq!(crate::workspace::list_row_height("People", false, false, false), 60.0);
        }
    }
}

/// Round-5 #5 (P2): Avatar exposes `AccessibleRole::Image` + localized accessible labels
/// in English and Arabic; domain verification is distinct from personal identity and is
/// announced ONCE (never duplicated between Avatar and AuthorshipNote).
#[test]
fn r5_05_avatar_accessibility_labels_and_single_domain_verification_announcement() {
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};
    use slint::ComponentHandle;
    ensure_headless_slint();

    for (lang, expected_domain_phrase) in [
        (crate::i18n::Lang::En, "sending domain"),
        (crate::i18n::Lang::Ar, "تم التحقق من نطاق الإرسال"),
    ] {
        let _guard = crate::i18n::test_support::ScopedLang::new(lang);
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let acct = "r5-05";
        store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();

        let mut m_signed = json!({
            "folder": "inbox",
            "subject": "Verified Domain",
            "from": {"emailAddress": {"name": "Nadia", "address": "nadia@example.test"}},
            "receivedDateTime": "2026-06-12T10:00:00Z",
            "body": {"content": "Hello"},
            "internetMessageId": "<m-r5-a11y-signed@example.test>"
        });
        crate::pictures::apply_policy_headers(
            &mut m_signed,
            [(
                "Authentication-Results",
                "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
            )],
        );
        store.ingest(acct, "m-r5-a11y-signed", m_signed, &[]).unwrap();

        let mut m_path = json!({
            "folder": "inbox",
            "subject": "Path Only",
            "from": {"emailAddress": {"name": "Relay", "address": "relay@example.test"}},
            "receivedDateTime": "2026-06-12T10:05:00Z",
            "body": {"content": "Via relay"},
            "internetMessageId": "<m-r5-a11y-path@example.test>"
        });
        crate::pictures::apply_policy_headers(
            &mut m_path,
            [(
                "Authentication-Results",
                "spf=pass smtp.mailfrom=relay.example.test; dkim=none",
            )],
        );
        store.ingest(acct, "m-r5-a11y-path", m_path, &[]).unwrap();

        let accounts = store.accounts().unwrap();
        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
        ui.set_profile_loaded(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
        let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
        w.present(entries.clone(), accounts, vec![], (0, 0), &ui).unwrap();

        // 1. Signed message: reading avatar announces sending domain verified ONCE; authorship note is empty.
        let idx_s = entries.iter().position(|e| e.id == "m-r5-a11y-signed").unwrap();
        let rec_s = store.record(acct, "Mail", "m-r5-a11y-signed").unwrap();
        w.show_detail(idx_s, rec_s, &ui).unwrap();
        let label_s = ui.get_reading_avatar_label().to_string();
        assert!(
            label_s.contains(expected_domain_phrase) && label_s.contains("example.test"),
            "R5-5 ({lang:?}): Signed reading avatar must announce sending domain verified; got {label_s:?}"
        );
        assert_eq!(
            ui.get_authorship_message(),
            "",
            "R5-5 ({lang:?}): verification must not be announced twice (authorship note stays empty for Signed)"
        );
        let avatar_el = ElementHandle::find_by_accessible_label(&ui, &label_s)
            .next()
            .expect("R5-5: reading-pane Avatar must be discoverable by accessible label");
        assert_eq!(
            avatar_el.accessible_role(),
            Some(AccessibleRole::Image),
            "R5-5: Avatar must expose AccessibleRole::Image"
        );

        // 2. PathOnly message: avatar does NOT claim domain verified; AuthorshipNote announces delivery note.
        let idx_p = entries.iter().position(|e| e.id == "m-r5-a11y-path").unwrap();
        let rec_p = store.record(acct, "Mail", "m-r5-a11y-path").unwrap();
        w.show_detail(idx_p, rec_p, &ui).unwrap();
        crate::pictures::set_authorship_note(
            &ui,
            &crate::pictures::Authorship::PathOnly {
                relay: "relay.example.test".into(),
            },
            "relay@example.test",
        );
        let label_p = ui.get_reading_avatar_label().to_string();
        assert!(
            !label_p.contains(expected_domain_phrase),
            "R5-5 ({lang:?}): PathOnly avatar must NEVER claim domain verified; got {label_p:?}"
        );
        assert!(
            !ui.get_authorship_message().is_empty(),
            "R5-5 ({lang:?}): PathOnly message announces neutral delivery note via AuthorshipNote"
        );
    }
}

/// Round-5 #6 / Round-6 #11 / Round-7 #4 (P3): Compose recipient chips wrap across
/// multiple lines inside the 580px dialog in BOTH English (LTR) and Arabic (RTL), across
/// ALL THREE recipient fields (To, Cc, Bcc), without overlapping neighbouring labels or
/// LineEdits, and every remove button can be scrolled into the REAL `Desktop::form-scroll`
/// viewport and activated via pointer click.
#[test]
fn r5_06_compose_recipient_chips_wrap_and_elide_inside_dialog() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        platform::{PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition,
    };
    ensure_headless_slint();

    let to_addrs = [
        "very.long.recipient.name.that.would.overflow.the.compose.dialog@long-subdomain.example.test",
        "second.person.with.a.long.email.address@department.example.test",
        "third.colleague@engineering.example.test",
        "fourth.colleague@operations.example.test",
    ];
    let cc_addrs = [
        "cc.first.colleague.with.long.name@department.example.test",
        "cc.second.colleague@engineering.example.test",
        "cc.third.colleague@operations.example.test",
    ];
    let bcc_addrs = [
        "bcc.first.colleague.with.long.name@department.example.test",
        "bcc.second.colleague@engineering.example.test",
        "bcc.third.colleague@operations.example.test",
    ];

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _guard = crate::i18n::test_support::ScopedLang::new(lang);
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let acct = "r5-06";
        store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();
        let accounts = store.accounts().unwrap();

        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1200.0, 760.0));
        let removed: Arc<Mutex<Vec<(i32, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let rem = removed.clone();
        ui.on_remove_recipient(move |fi, addr| {
            rem.lock().unwrap().push((fi, addr.to_string()));
        });
        let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
        let _ = w.command("Compose", &ui).unwrap();

        w.edit_field(0, to_addrs.join(", ").into(), &ui);
        w.edit_field(1, cc_addrs.join(", ").into(), &ui);
        w.edit_field(2, bcc_addrs.join(", ").into(), &ui);
        w.refresh_recipient_chips(&ui);

        // Measure the REAL `Desktop::form-scroll` ScrollView viewport (no approximate bounds).
        let sv = ElementHandle::find_by_element_id(&ui, "Desktop::form-scroll")
            .next()
            .unwrap_or_else(|| panic!("R7-4 ({lang:?}): missing Desktop::form-scroll element"));
        let sv_pos = sv.absolute_position();
        let sv_sz = sv.size();
        assert!(
            sv_sz.width > 300.0 && sv_sz.height > 100.0,
            "R7-4 ({lang:?}): unexpected Desktop::form-scroll size: {sv_sz:?}"
        );
        let scroll_left = sv_pos.x;
        let scroll_right = sv_pos.x + sv_sz.width;
        let scroll_top = sv_pos.y;
        let scroll_bottom = sv_pos.y + sv_sz.height;

        // 1. Check horizontal fit inside real ScrollView, wrapping, and ZERO overlap with
        // field Labels and LineEdits across ALL THREE recipient fields (To, Cc, Bcc).
        let field_specs: [(&str, &[&str]); 3] = [
            ("To", &to_addrs),
            ("Cc", &cc_addrs),
            ("Bcc", &bcc_addrs),
        ];
        for (field_key, addrs) in field_specs {
            let localized = crate::i18n::tr_str(field_key);
            let mut controls: Vec<_> = ElementHandle::find_by_accessible_label(&ui, &localized)
                .map(|e| (e.absolute_position().y, e.size().height))
                .collect();
            controls.sort_by(|a, b| a.0.total_cmp(&b.0));
            assert!(
                controls.len() >= 2,
                "R7-4 ({lang:?}): expected Label + LineEdit for field {field_key} ({localized:?}); got {controls:?}"
            );
            let (label_y, label_h) = controls[0];
            let (input_y, _input_h) = controls[controls.len() - 1];

            let mut ys: Vec<f32> = Vec::new();
            for addr in addrs {
                let rm_label = crate::i18n::tr1("Remove {}", addr);
                let btn = ElementHandle::find_by_accessible_label(&ui, &rm_label)
                    .next()
                    .unwrap_or_else(|| {
                        panic!("R7-4 ({lang:?}): missing remove button {rm_label:?} in {field_key}")
                    });
                let pos = btn.absolute_position();
                let sz = btn.size();
                assert!(
                    pos.x >= scroll_left && pos.x + sz.width <= scroll_right,
                    "R7-4 ({lang:?}): {field_key} remove button for {addr} overflowed form-scroll [{scroll_left}, {scroll_right}]: x={}, w={}",
                    pos.x,
                    sz.width
                );
                // Chip is 26px tall, vertically centered around the remove button.
                let pad = (26.0 - sz.height).max(0.0) / 2.0;
                let chip_top = pos.y - pad;
                let chip_bottom = pos.y + sz.height + pad;
                assert!(
                    chip_top >= label_y + label_h - 0.5,
                    "R7-4 ({lang:?}): {field_key} chip ({chip_top}) overlaps field label above (bottom={})",
                    label_y + label_h
                );
                assert!(
                    chip_bottom <= input_y + 0.5,
                    "R7-4 ({lang:?}): {field_key} chip ({chip_bottom}) overlaps LineEdit below (top={input_y})"
                );
                ys.push(pos.y);
            }
            let min_y = ys.iter().copied().fold(f32::INFINITY, f32::min);
            let max_y = ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            assert!(
                max_y > min_y + 10.0,
                "R7-4 ({lang:?}): {field_key} chips must wrap across multiple rows; ys={ys:?}"
            );
        }

        // 2. Scroll reachability & real pointer activation inside the real `Desktop::form-scroll`
        // viewport for every remove button across To, Cc, and Bcc.
        let scroll_pos = LogicalPosition::new(
            sv_pos.x + sv_sz.width / 2.0,
            sv_pos.y + sv_sz.height / 2.0,
        );
        let scroll_into_view = |rm_label: &str| -> (LogicalPosition, slint::LogicalSize) {
            for _ in 0..30 {
                let btn = ElementHandle::find_by_accessible_label(&ui, rm_label)
                    .next()
                    .unwrap_or_else(|| panic!("R7-4 ({lang:?}): missing remove button {rm_label:?}"));
                let pos = btn.absolute_position();
                let sz = btn.size();
                if pos.y >= scroll_top && pos.y + sz.height <= scroll_bottom {
                    return (pos, sz);
                }
                let delta_y = if pos.y + sz.height > scroll_bottom { -60.0 } else { 60.0 };
                ui.window().dispatch_event(WindowEvent::PointerScrolled {
                    position: scroll_pos,
                    delta_x: 0.0,
                    delta_y,
                });
            }
            panic!(
                "R7-4 ({lang:?}): remove button {rm_label:?} was not reachable inside real Desktop::form-scroll [{scroll_top}, {scroll_bottom}]"
            );
        };

        for addr in to_addrs.iter().chain(cc_addrs.iter()).chain(bcc_addrs.iter()) {
            let rm_label = crate::i18n::tr1("Remove {}", addr);
            let (pos, sz) = scroll_into_view(&rm_label);
            assert!(
                pos.x >= scroll_left && pos.x + sz.width <= scroll_right,
                "R7-4 ({lang:?}): scrolled remove button for {addr} outside horizontal viewport"
            );
        }

        // Verify real pointer-click activation on scrolled Bcc (bottom) and To (top) remove buttons.
        for (expected_fi, addr) in [(2i32, bcc_addrs[2]), (0i32, to_addrs[0])] {
            let rm_label = crate::i18n::tr1("Remove {}", &addr);
            let (pos, sz) = scroll_into_view(&rm_label);
            let click_pt = LogicalPosition::new(pos.x + sz.width / 2.0, pos.y + sz.height / 2.0);
            removed.lock().unwrap().clear();
            ui.window().dispatch_event(WindowEvent::PointerPressed {
                position: click_pt,
                button: PointerEventButton::Left,
            });
            ui.window().dispatch_event(WindowEvent::PointerReleased {
                position: click_pt,
                button: PointerEventButton::Left,
            });
            assert_eq!(
                *removed.lock().unwrap(),
                vec![(expected_fi, addr.to_owned())],
                "R7-4 ({lang:?}): clicking scrolled remove button for field {expected_fi} ({addr}) must activate remove-recipient"
            );
        }
    }
}

/// Round-5 #7 (P3): Reply / Forward prefilled recipient chips inherit the source message's
/// policy until edited, and junk-sourced or blocked addresses NEVER trigger remote lookups.
#[test]
fn r5_07_reply_forward_recipient_chips_inherit_source_policy_and_deny_junk_blocked() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [30, 130, 210]);
    let seen_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sq = seen_queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            sq.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-chip"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-chip/photos/96x96/$value" {
            return BinaryReply::ok("image/png", dir_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r5-07";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();
    store
        .set_junk_senders(
            acct,
            &crate::junk::Senders {
                blocked: vec!["blocked@example.test".into()],
                safe: vec![],
                ..Default::default()
            },
        )
        .unwrap();

    // 1. Unsigned PathOnly Inbox message
    let mut m_path = json!({
        "folder": "inbox",
        "subject": "Unsigned",
        "from": {"emailAddress": {"name": "Unsigned Sender", "address": "unsigned@example.test"}},
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-r5-chip-path@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_path,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r5-chip-path", m_path, &[]).unwrap();

    // 2. Junk message
    store
        .ingest(
            acct,
            "m-r5-chip-junk",
            json!({
                "folder": "junkemail",
                "subject": "Spam",
                "from": {"emailAddress": {"name": "Spammer", "address": "spammer@example.test"}},
                "receivedDateTime": "2026-06-12T10:05:00Z",
                "body": {"content": "Buy now"},
                "internetMessageId": "<m-r5-chip-junk@example.test>"
            }),
            &[],
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);

    // (a) Reply to unsigned PathOnly message -> 0 lookups while prefilled!
    let inbox_entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(inbox_entries, accounts.clone(), vec![], (0, 0), &ui).unwrap();
    let rec_path = store.record(acct, "Mail", "m-r5-chip-path").unwrap();
    w.detail_arrived(u64::MAX, 0, rec_path, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        seen_queries.lock().unwrap().is_empty(),
        "R5-7a: Reply to unsigned PathOnly message must NOT trigger remote lookup for prefilled To chip; got {:?}",
        *seen_queries.lock().unwrap()
    );

    // Round-8 #1 (P1): unsigned source addresses remain denied even if retyped or moved,
    // while a genuinely new non-source recipient typed into To fetches cleanly!
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        seen_queries.lock().unwrap().is_empty(),
        "R5-7a / R8-1: unchanged prefilled address must keep inherited policy on field edit"
    );
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(0, "unsigned@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        seen_queries.lock().unwrap().is_empty(),
        "R5-7a / R8-1: retyping an unsigned source address must STILL make zero remote lookups"
    );
    w.edit_field(0, "unsigned@example.test, colleague@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        seen_queries
            .lock()
            .unwrap()
            .iter()
            .any(|q| q.contains("colleague"))
            && seen_queries
                .lock()
                .unwrap()
                .iter()
                .all(|q| !q.contains("unsigned")),
        "R5-7a / R8-1: newly typed non-source recipient fetches while unsigned source address stays denied"
    );
    w.close_form(&ui);
    seen_queries.lock().unwrap().clear();

    // (b) Reply to Junk message -> 0 lookups both BEFORE and AFTER editing To!
    let junk_entries = store.mail(acct, "junkemail", "", 0, false, false, &|| false).unwrap();
    w.present(junk_entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec_junk = store.record(acct, "Mail", "m-r5-chip-junk").unwrap();
    w.detail_arrived(u64::MAX, 0, rec_junk, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        seen_queries.lock().unwrap().is_empty(),
        "R5-7b: Reply to Junk must make ZERO remote lookups for prefilled To chip"
    );
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        seen_queries.lock().unwrap().is_empty(),
        "R5-7b: junk-sourced recipient must stay denied even after editing To"
    );

    // (c) Explicitly blocked sender typed into To must also make ZERO remote lookups!
    w.edit_field(0, "blocked@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        seen_queries.lock().unwrap().is_empty(),
        "R5-7c: blocked sender in To chip must make ZERO remote lookups"
    );
}

/// Round-5 #8 (P3): `AuthorshipVerdict::from_authorship` has no second trust path;
/// `Authorship::signed_domain()` is strictly the ONLY positive gate.
#[test]
fn r5_08_authorship_verdict_uses_signed_domain_as_sole_positive_path() {
    assert_eq!(
        AuthorshipVerdict::from_authorship(&crate::pictures::Authorship::Signed(String::new())),
        AuthorshipVerdict::Unknown,
        "R5-8: Authorship::Signed with empty domain (signed_domain() == None) must NOT map to Signed"
    );
    assert_eq!(
        AuthorshipVerdict::from_authorship(&crate::pictures::Authorship::Signed(
            "example.test".into()
        )),
        AuthorshipVerdict::Signed
    );
}

/// Round-5 #9 (P3): When CardDAV REPORT returns 404 and rediscovery returns Absent,
/// `carddavDiscoverFailedAt` + `carddavDiscoveredFor` are persisted so subsequent
/// lookups skip repeat discovery within the cooldown window.
#[test]
fn r5_09_carddav_report_404_rediscover_absent_persists_cooldown() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let server = MockServer::start(move |_, _, _| {
        h.fetch_add(1, Ordering::SeqCst);
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r5-09";
    let wk_url = format!("{}/.well-known/carddav", server.url);
    store
        .save_config(
            acct,
            &json!({
                "id": acct,
                "provider": "imap",
                "email": "me@example.test",
                "username": "me@example.test",
                "password": "pw",
                "imapHost": "127.0.0.1",
                "imapPort": 993,
                "smtpHost": "127.0.0.1",
                "smtpPort": 465,
                "carddavUrl": wk_url,
                "carddavDiscoveredUrl": format!("{}/dav/stale-book/", server.url),
                "carddavDiscoveredFor": format!("{wk_url}|me@example.test")
            }),
        )
        .unwrap();

    crate::provider::clear_carddav_cache_for_test();
    let now = chrono::Utc::now().timestamp();
    let out1 = resolve_avatar(
        &store,
        acct,
        "Stale",
        "stale1@example.test",
        now,
        &AvatarPolicy::trusted_surface(),
        None,
        &|| false,
    )
    .unwrap();
    assert!(matches!(out1, FetchOutcome::TransientError));
    assert!(hits.load(Ordering::SeqCst) >= 2, "sanity: REPORT 404 + rediscovery ran");

    let cfg = store.config(acct).unwrap();
    assert!(
        cfg["carddavDiscoverFailedAt"].as_i64().unwrap_or(0) > 0,
        "R5-9: REPORT 404 -> rediscover Absent must persist carddavDiscoverFailedAt; cfg={cfg}"
    );
    assert_eq!(
        cfg["carddavDiscoveredFor"].as_str(),
        Some(format!("{wk_url}|me@example.test").as_str()),
        "R5-9: REPORT 404 -> rediscover Absent must keep carddavDiscoveredFor bound to cooldown"
    );

    // Second lookup in fresh subprocess must make ZERO HTTP requests while within cooldown!
    crate::provider::clear_carddav_cache_for_test();
    hits.store(0, Ordering::SeqCst);
    let _ = resolve_avatar(
        &store,
        acct,
        "Stale 2",
        "stale2@example.test",
        now + 10,
        &AvatarPolicy::trusted_surface(),
        None,
        &|| false,
    )
    .unwrap();
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "R5-9: persisted cooldown after REPORT 404 -> Absent must block repeat discovery"
    );
}

/// Round-5 #10 (P3): When `show_contact_photos` is OFF, opening an unclassified image-free
/// Outlook message must NOT trigger extra Graph `/me/messages/{remote}` policy-header fetches.
#[test]
fn r5_10_extra_policy_header_fetches_skipped_when_contact_photos_off() {
    ensure_headless_slint();
    let header_hits = Arc::new(AtomicUsize::new(0));
    let hh = header_hits.clone();
    let server = MockServer::start(move |_method, path, _| {
        if path.starts_with("/v1.0/me/messages/") {
            hh.fetch_add(1, Ordering::SeqCst);
        }
        BinaryReply::json_ok(json!({
            "id": "r-off",
            "internetMessageHeaders": []
        }))
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r5-10";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();
    store.set_show_contact_photos(false).unwrap();
    store
        .ingest(
            acct,
            "m-r5-off",
            json!({
                "folder": "inbox",
                "remote": "r-off",
                "subject": "Plain text",
                "from": {"emailAddress": {"name": "Sender", "address": "sender@example.test"}},
                "receivedDateTime": "2026-06-12T10:00:00Z",
                "body": {"content": "No images here"},
                "internetMessageId": "<m-r5-off@example.test>"
            }),
            &[],
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), false, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), false, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec = store.record(acct, "Mail", "m-r5-off").unwrap();
    w.show_detail(0, rec, &ui).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(loader.wait_idle(Duration::from_secs(5)));

    assert_eq!(
        header_hits.load(Ordering::SeqCst),
        0,
        "R5-10: turning contact photos off must skip extra policy-header fetches on image-free Outlook mail"
    );
    assert_eq!(server.count(), 0);
}

/// The files of an open message are read for the search only once its headers are here:
/// they are fetched with contact photos off too, and no photo is.
#[test]
fn headers_are_fetched_without_contact_photos_when_files_wait_for_them() {
    ensure_headless_slint();
    let header_hits = Arc::new(AtomicUsize::new(0));
    let hh = header_hits.clone();
    let server = MockServer::start(move |_method, path, _| {
        if path.starts_with("/v1.0/me/messages/") {
            hh.fetch_add(1, Ordering::SeqCst);
        }
        BinaryReply::json_ok(json!({
            "id": "r-off",
            "internetMessageHeaders": []
        }))
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "files-wait";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();
    store.set_show_contact_photos(false).unwrap();
    store
        .ingest(
            acct,
            "m-r5-off",
            json!({
                "folder": "inbox",
                "remote": "r-off",
                "subject": "Plain text",
                "from": {"emailAddress": {"name": "Sender", "address": "sender@example.test"}},
                "receivedDateTime": "2026-06-12T10:00:00Z",
                "body": {"content": "No images here"},
                "attachments": [{"name": "contract.txt", "contentBytes": "emVwcGVsaW4="}],
                "internetMessageId": "<m-r5-off@example.test>"
            }),
            &[],
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), false, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), false, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec = store.record(acct, "Mail", "m-r5-off").unwrap();
    w.show_detail(0, rec, &ui).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while store.record(acct, "Mail", "m-r5-off").unwrap()["policyEvidenceVersion"].as_u64()
        != Some(crate::pictures::POLICY_EVIDENCE_VERSION)
    {
        assert!(std::time::Instant::now() < deadline, "the headers were not fetched");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!((header_hits.load(Ordering::SeqCst), server.count()), (1, 1), "the headers, and no photo");
}

/// Round-5 #12 (P3): Outlook setup/reconnect fetches `/organization` `verifiedDomains`
/// (already covered by `User.Read`) and `is_same_tenant_sender` recognizes sibling
/// verified tenant domains.
#[test]
fn r5_12_outlook_setup_populates_tenant_domains_from_organization_and_resolves_sibling_domain() {
    let make_b64 = |v: Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string().as_bytes())
    };
    let tid = "11111111-2222-3333-4444-555555555555";
    let client_info = make_b64(json!({"uid": "u1", "utid": tid}));
    let id_token = format!(
        "{}.{}.sig",
        make_b64(json!({"alg": "none"})),
        make_b64(json!({"preferred_username": "me@example.test", "oid": "u1", "tid": tid}))
    );
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("POST", "/token") => BinaryReply::json_ok(json!({
            "access_token": "tok-org",
            "refresh_token": "ref-org",
            "expires_in": 3600,
            "scope": crate::provider::oauth::SIGN_IN_SCOPES,
            "client_info": client_info,
            "id_token": id_token
        })),
        ("GET", "/v1.0/organization") => BinaryReply::json_ok(json!({
            "value": [{
                "id": tid,
                "verifiedDomains": [
                    {"name": "example.test"},
                    {"name": "subsidiary.example.test"}
                ]
            }]
        })),
        _ => BinaryReply::not_found(),
    });
    let env = crate::provider::Env {
        authority: server.url.clone(),
        graph: format!("{}/v1.0", server.url),
        https_only: false,
        ..Default::default()
    };
    let grant: crate::provider::oauth::Grant = serde_json::from_value(json!({
        "code": "fixture-code",
        "redirect": "http://localhost:12345",
        "verifier": "fixture-verifier"
    }))
    .unwrap();
    let cfg = json!({
        "provider": "outlook",
        "clientId": "11111111-1111-1111-1111-111111111111"
    });
    let out = crate::provider::oauth::sign_in(&cfg, &env, grant).unwrap();
    assert!(
        is_same_tenant_sender(&out, "colleague@subsidiary.example.test"),
        "R5-12: sibling verified domain from /organization must match is_same_tenant_sender; cfg={out}"
    );
    assert!(
        !is_same_tenant_sender(&out, "outsider@other-org.example.test"),
        "R5-12: unrelated domain must NOT match is_same_tenant_sender"
    );
}

/// Round-5 #13a / Round-6 #9 (P3): Measure bounded brief-policy backfill on a large
/// 50,000-message profile with varied folders (Inbox/Junk/Sent) and headers
/// (Signed/PathOnly/Failed/Unknown), enforcing strict batch bounds, per-brief latency,
/// accurate multi-folder classification, checkpoint resume, and 0 deadlocks.
#[test]
fn r5_13_backfill_large_profile_bounded_batch_and_latency() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r5-13-50k";
    store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();

    // Seed 50,000 varied legacy (Mail, brief) pairs across 5 folder/header archetypes.
    store.seed_varied_legacy_briefs_for_test(acct, 50_000).unwrap();
    store.reset_brief_policy_index_for_test().unwrap();

    // Measure two bounded slices of at most 5 batches × 200 briefs (= 1,000 briefs/slice).
    let t0 = std::time::Instant::now();
    assert!(store.index_brief_policy_in(200, 5, &|| false).unwrap());
    let slice1 = t0.elapsed();
    let (after_slice1, ..) = store.count_classified_briefs_breakdown_for_test(acct).unwrap();
    assert_eq!(
        after_slice1, 1000,
        "R6-9: single 5×200 slice must respect batch bound and classify exactly 1,000 briefs"
    );

    let t1 = std::time::Instant::now();
    assert!(store.index_brief_policy_in(200, 5, &|| false).unwrap());
    let slice2 = t1.elapsed();

    // Whole-slice budget: 2s locally by default, with an optional env override
    // (`BAREED_BACKFILL_SLICE_BUDGET_MS`) and a 5s CI margin against runner jitter.
    let budget_ms: u64 = std::env::var("BAREED_BACKFILL_SLICE_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| {
            if std::env::var_os("CI").is_some() {
                5_000
            } else {
                2_000
            }
        });
    let budget = Duration::from_millis(budget_ms);
    assert!(
        slice1 < budget && slice2 < budget,
        "R7-7 / R8-7: whole 1,000-brief backfill slice on 50k profile exceeded {budget:?} budget (slice1={slice1:?}, slice2={slice2:?})"
    );
    let (total, signed, path_only, failed, junk, sent_unknown) =
        store.count_classified_briefs_breakdown_for_test(acct).unwrap();
    assert_eq!(
        (total, signed, path_only, failed, junk, sent_unknown),
        (2000, 400, 400, 400, 400, 400),
        "R6-9: varied 50k backfill must classify all 5 folder/header archetypes accurately across resumed slices"
    );
    assert_eq!(
        store.deadlocks.load(Ordering::Relaxed),
        0,
        "R6-9: large-profile backfill must incur 0 deadlocks"
    );
}

/// Round-5 #13b / Round-6 #7 / Round-7 #3 (P2): Production-callback geometry & no-flicker
/// verification in BOTH English (LTR) and Arabic (RTL).
/// - Scrolls the real `Desktop::list-scroll` viewport to a verified non-zero offset BEFORE
///   opening the target message so any viewport reset is caught immediately.
/// - Drives the exact production settlement closure emitted by `spawn_policy_headers_fetch`
///   via `install_policy_settlement_sink_for_test` (necessary because unit tests run under
///   Slint's `init_no_event_loop()` backend where `upgrade_in_event_loop` has no event loop)
///   and drains the real stamped `AvatarLoader` callbacks.
/// - Asserts intermediate photo state (`false -> false -> true -> false`), list-row (36x36)
///   AND reading-pane (40x40) avatar geometry, and non-zero list viewport position after EACH
///   delivery.
#[test]
fn r5_13_no_flicker_outlook_and_arabic_reconnect_geometry() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{platform::WindowEvent, ComponentHandle, LogicalPosition, Model};
    ensure_headless_slint();

    let dir_png = solid_png(64, 64, [45, 135, 225]);

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _guard = crate::i18n::test_support::ScopedLang::new(lang);
        let dir_hits = Arc::new(AtomicUsize::new(0));
        let dh = dir_hits.clone();
        let png_clone = dir_png.clone();
        let server = MockServer::start(move |method, path, _| {
            if path == "/v1.0/me/messages/r-r6-geom" {
                return BinaryReply::json_ok(json!({
                    "id": "r-r6-geom",
                    "internetMessageHeaders": [
                        {
                            "name": "Authentication-Results",
                            "value": "outlook.com; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                        }
                    ]
                }));
            }
            if path == "/v1.0/users" {
                dh.fetch_add(1, Ordering::SeqCst);
                return BinaryReply::json_ok(json!({"value": [{"id": "u-geom"}]}));
            }
            if method == "GET" && path == "/v1.0/users/u-geom/photos/96x96/$value" {
                return BinaryReply::ok("image/png", png_clone.clone());
            }
            BinaryReply::not_found()
        });

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let (settle_rx, _sink_guard) =
            crate::pictures::install_policy_settlement_sink_for_test(&store);
        let acct = "r5-13-geom";
        let mut cfg = r4_work_outlook_cfg(acct, &server.url);
        store.save_config(acct, &cfg).unwrap();

        // Seed 4 newer filler messages above our target `m-r6-geom` (row index 4) and 19
        // older filler messages below it so scrolling to a non-zero offset keeps `m-r6-geom`
        // visibly centered inside `Desktop::list-scroll` in both LTR and RTL.
        for idx in 1..=4 {
            store
                .ingest(
                    acct,
                    &format!("m-r6-top-{idx:02}"),
                    json!({
                        "folder": "inbox",
                        "subject": format!("Top {idx}"),
                        "from": {"emailAddress": {"name": format!("Top {idx}"), "address": format!("top{idx}@other.example.test")}},
                        "receivedDateTime": format!("2026-06-12T12:{:02}:00Z", 10 + idx),
                        "body": {"content": "Top filler"},
                        "internetMessageId": format!("<m-r6-top-{idx:02}@other.example.test>")
                    }),
                    &[],
                )
                .unwrap();
        }
        store
            .ingest(
                acct,
                "m-r6-geom",
                json!({
                    "folder": "inbox",
                    "remote": "r-r6-geom",
                    "subject": "Quarterly Review",
                    "from": {"emailAddress": {"name": "Samira", "address": "samira@example.test"}},
                    "receivedDateTime": "2026-06-12T12:00:00Z",
                    "body": {"content": "Agenda attached"},
                    "internetMessageId": "<m-r6-geom@example.test>"
                }),
                &[],
            )
            .unwrap();
        for idx in 1..=19 {
            store
                .ingest(
                    acct,
                    &format!("m-r6-fill-{idx:02}"),
                    json!({
                        "folder": "inbox",
                        "subject": format!("Update {idx}"),
                        "from": {"emailAddress": {"name": format!("Colleague {idx}"), "address": format!("c{idx}@other.example.test")}},
                        "receivedDateTime": format!("2026-06-11T10:{idx:02}:00Z"),
                        "body": {"content": "Filler"},
                        "internetMessageId": format!("<m-r6-fill-{idx:02}@other.example.test>")
                    }),
                    &[],
                )
                .unwrap();
        }

        let accounts = store.accounts().unwrap();
        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1280.0, 820.0));
        ui.set_profile_loaded(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());

        let viewport_log: Arc<Mutex<(f32, f32)>> = Arc::new(Mutex::new((0.0, 0.0)));
        let vl = viewport_log.clone();
        ui.on_list_viewport(move |top, h| {
            *vl.lock().unwrap() = (top, h);
        });

        let delivered: Arc<Mutex<Vec<(String, String, ResolvedAvatar, i64, u64, u64, u64, bool)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let del = delivered.clone();
        let loader = Arc::new(AvatarLoader::new_stamped(
            store.clone(),
            true,
            move |acct, addr, av, ts, g, pv, pr, evict| {
                del.lock()
                    .unwrap()
                    .push((acct, addr, av, ts, g, pv, pr, evict));
            },
        ));
        let mut w =
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone())
                .unwrap();
        w.set_avatars(loader.clone(), true, &ui);
        let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
        w.present(entries.clone(), accounts.clone(), vec![], (0, 0), &ui).unwrap();

        // Scroll `Desktop::list-scroll` FIRST to a verified non-zero offset (> 0.0)!
        let list_sv = ElementHandle::find_by_element_id(&ui, "Desktop::list-scroll")
            .next()
            .unwrap_or_else(|| panic!("R7-3 ({lang:?}): missing Desktop::list-scroll"));
        let list_sv_pos = list_sv.absolute_position();
        let list_sv_sz = list_sv.size();
        let list_center = LogicalPosition::new(
            list_sv_pos.x + list_sv_sz.width / 2.0,
            list_sv_pos.y + list_sv_sz.height / 2.0,
        );
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: list_center,
            delta_x: 0.0,
            delta_y: -150.0,
        });
        let vp_0 = *viewport_log.lock().unwrap();
        assert!(
            vp_0.0 > 0.0 && vp_0.1 > 0.0,
            "R7-3 ({lang:?}): list-viewport must report a strictly non-zero scroll offset before opening detail; got {vp_0:?}"
        );
        w.set_list_viewport(vp_0.0, vp_0.1);

        let idx_target = entries.iter().position(|e| e.id == "m-r6-geom").unwrap();
        let rec = store.record(acct, "Mail", "m-r6-geom").unwrap();
        w.detail_arrived(u64::MAX, idx_target, rec, &ui).unwrap();
        assert!(!w.detail_pending());

        let find_avatar = |label: &str, expected_size: f32| {
            ElementHandle::find_by_accessible_label(&ui, label)
                .find(|e| {
                    (e.size().width - expected_size).abs() < 1.0
                        && (e.size().height - expected_size).abs() < 1.0
                })
                .unwrap_or_else(|| {
                    panic!("R7-3 ({lang:?}): {expected_size}px avatar not found for {label:?}")
                })
        };

        // 1. BEFORE enrichment settles: photo state is FALSE on both row and reading pane;
        // record exact row (36x36), pane (40x40), and non-zero list viewport positions.
        assert!(!ui.get_reading_has_avatar_photo());
        assert!(!ui.get_rows().row_data(idx_target).unwrap().has_avatar_photo);
        let pane_label_0 = ui.get_reading_avatar_label().to_string();
        let row_label_0 = crate::i18n::tr1(
            "Initials for {}",
            &ui.get_rows().row_data(idx_target).unwrap().avatar_name,
        );
        let pane_av_0 = find_avatar(&pane_label_0, 40.0);
        let row_av_0 = find_avatar(&row_label_0, 36.0);
        let pane_pos_0 = pane_av_0.absolute_position();
        let pane_size_0 = pane_av_0.size();
        let row_pos_0 = row_av_0.absolute_position();
        let row_size_0 = row_av_0.size();
        assert!(
            row_pos_0.y >= list_sv_pos.y && row_pos_0.y + row_size_0.height <= list_sv_pos.y + list_sv_sz.height,
            "R7-3 ({lang:?}): target row avatar must sit visibly inside scrolled list-scroll viewport; row_y={}, sv=[{}, {}]",
            row_pos_0.y,
            list_sv_pos.y,
            list_sv_pos.y + list_sv_sz.height
        );
        assert_eq!(dir_hits.load(Ordering::SeqCst), 0, "R7-3 ({lang:?}): held message must not fetch directory photo before enrichment");

        // 2. Drive the EXACT production settlement closure emitted by `spawn_policy_headers_fetch`
        // (captured via `install_policy_settlement_sink_for_test` under `init_no_event_loop()`).
        let settle = settle_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("R7-3 ({lang:?}): production enrichment settlement callback never fired: {e}"));
        settle(&mut w, &ui);
        // Intermediate state right after enrichment settles (before photo delivery): still initials, zero shift!
        assert!(!ui.get_reading_has_avatar_photo());
        assert!(!ui.get_rows().row_data(idx_target).unwrap().has_avatar_photo);
        assert_eq!(*viewport_log.lock().unwrap(), vp_0, "R7-3 ({lang:?}): list viewport shifted on enrichment settlement");

        // 3. Drain real stamped AvatarLoader deliveries one by one and verify geometry & photo state after EACH!
        assert!(loader.wait_idle(Duration::from_secs(5)));
        let batch: Vec<_> = std::mem::take(&mut *delivered.lock().unwrap());
        assert!(
            batch.iter().any(|(_, a, av, ..)| a == "samira@example.test" && av.photo.is_some()),
            "R7-3 ({lang:?}): real stamped AvatarLoader must deliver fetched DirectoryPhoto after Signed enrichment"
        );
        for (a, addr, av, ts, g, pv, pr, evict) in batch {
            w.apply_avatar_stamped(&a, &addr, av, ts, g, pv, pr, evict, &ui);
            assert_eq!(
                *viewport_log.lock().unwrap(),
                vp_0,
                "R7-3 ({lang:?}): list viewport shifted after delivery for {addr}"
            );
        }

        // Photo state transitioned false -> true on BOTH pane AND row; ZERO geometry or non-zero viewport shift!
        assert!(ui.get_reading_has_avatar_photo());
        assert!(ui.get_rows().row_data(idx_target).unwrap().has_avatar_photo);
        let pane_label_1 = ui.get_reading_avatar_label().to_string();
        let row_label_1 = crate::i18n::tr1(
            "Photo of {}",
            &ui.get_rows().row_data(idx_target).unwrap().avatar_name,
        );
        let pane_av_1 = find_avatar(&pane_label_1, 40.0);
        let row_av_1 = find_avatar(&row_label_1, 36.0);
        assert_eq!(pane_av_1.absolute_position(), pane_pos_0, "R7-3 ({lang:?}): pane avatar shifted on photo arrival");
        assert_eq!(pane_av_1.size(), pane_size_0);
        assert_eq!(row_av_1.absolute_position(), row_pos_0, "R7-3 ({lang:?}): row avatar shifted on photo arrival");
        assert_eq!(row_av_1.size(), row_size_0);
        assert_eq!(*viewport_log.lock().unwrap(), vp_0, "R7-3 ({lang:?}): list viewport shifted on photo arrival");

        // 4. Withdrawal via late Warn without picture layout: drains stamped denial callback,
        // reverts photo state true -> false on BOTH pane AND row, with ZERO geometry/viewport shift!
        delivered.lock().unwrap().clear();
        crate::pictures::apply_late_warning_without_layout(
            &mut w,
            &ui,
            "samira@example.test",
            crate::pictures::BlockReason::AuthFailure,
            crate::pictures::Judgement {
                decision: crate::pictures::Decision::Block(crate::pictures::BlockReason::AuthFailure),
                detail: None,
                authorship: crate::pictures::Authorship::Failed,
                tracking_picture: false,
            },
            serde_json::Map::new(),
        );
        assert!(loader.wait_idle(Duration::from_secs(5)));
        for (a, addr, av, ts, g, pv, pr, evict) in std::mem::take(&mut *delivered.lock().unwrap()) {
            w.apply_avatar_stamped(&a, &addr, av, ts, g, pv, pr, evict, &ui);
            assert_eq!(
                *viewport_log.lock().unwrap(),
                vp_0,
                "R7-3 ({lang:?}): list viewport shifted on withdrawal delivery for {addr}"
            );
        }
        assert!(!ui.get_reading_has_avatar_photo());
        assert!(!ui.get_rows().row_data(idx_target).unwrap().has_avatar_photo);
        let pane_label_2 = ui.get_reading_avatar_label().to_string();
        let row_label_2 = crate::i18n::tr1(
            "Initials for {}",
            &ui.get_rows().row_data(idx_target).unwrap().avatar_name,
        );
        let pane_av_2 = find_avatar(&pane_label_2, 40.0);
        let row_av_2 = find_avatar(&row_label_2, 36.0);
        assert_eq!(pane_av_2.absolute_position(), pane_pos_0, "R7-3 ({lang:?}): pane avatar shifted on withdrawal");
        assert_eq!(pane_av_2.size(), pane_size_0);
        assert_eq!(row_av_2.absolute_position(), row_pos_0, "R7-3 ({lang:?}): row avatar shifted on withdrawal");
        assert_eq!(row_av_2.size(), row_size_0);
        assert_eq!(*viewport_log.lock().unwrap(), vp_0, "R7-3 ({lang:?}): list viewport shifted on withdrawal");

        // 5. Directory reconnect dialog & OAuth error in both English and Arabic: Cancel button stays inside dialog!
        cfg["directoryConsentMissing"] = json!(true);
        store.save_config(acct, &cfg).unwrap();
        let accounts_missing = store.accounts().unwrap();
        w.section = "Accounts".into();
        ui.set_mode("Accounts".into());
        w.present(
            vec![crate::store::Entry {
                id: acct.into(),
                title: "me@example.test".into(),
                subtitle: "outlook".into(),
                ..Default::default()
            }],
            accounts_missing,
            vec![],
            (0, 0),
            &ui,
        )
        .unwrap();
        w.show_detail(0, Value::Null, &ui).unwrap();
        let _ = w.command("Enable directory photos", &ui).unwrap().unwrap();
        assert!(w.begin_sign_in(&ui));
        let cancel_label = crate::i18n::tr_str("Cancel");
        let cancel_before = ElementHandle::find_by_accessible_label(&ui, &cancel_label)
            .next()
            .unwrap_or_else(|| panic!("R5-13b ({lang:?}): Cancel button {cancel_label:?} missing before error"));
        let cancel_pos_before = cancel_before.absolute_position();
        assert!(
            cancel_pos_before.x >= 350.0 && cancel_pos_before.x + cancel_before.size().width <= 930.0,
            "R5-13b ({lang:?}): reconnect dialog Cancel button must sit inside centered 580px dialog; x={}",
            cancel_pos_before.x
        );

        let form_ver = w.form_version;
        let err_text = crate::i18n::tr(
            "Signed in with a different Microsoft account. Sign in with the selected account to enable directory photos.",
        );
        w.finish_sign_in(form_ver, Err(err_text.to_owned()), &ui);
        assert_eq!(ui.get_sign_in_status().as_str(), err_text);
        let cancel_after = ElementHandle::find_by_accessible_label(&ui, &cancel_label)
            .next()
            .expect("R5-13b: Cancel button remains reachable after OAuth error");
        assert!(
            cancel_after.absolute_position().x >= 350.0
                && cancel_after.absolute_position().x + cancel_after.size().width <= 930.0
                && cancel_after.absolute_position().y + cancel_after.size().height <= 790.0,
            "R5-13b ({lang:?}): Cancel button must stay inside dialog after OAuth error; pos={:?}",
            cancel_after.absolute_position()
        );
    }
}

/// Round-6 #1 (P1): Opening Reply / Reply all / Forward on a junk or unsigned message
/// MUST NEVER queue a `trusted_surface()` lookup inside `dialog()` before the source
/// record's policy is installed — even when `reading_avatar_policy` is stale/permissive.
/// Verified deterministically via `AvatarLoader::take_observed_submissions()` AND a
/// blocking mock Graph server.
#[test]
fn r6_01_reply_forward_dialog_never_queues_trusted_lookup_before_source_policy() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [20, 140, 220]);
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let g = gate.clone();
    let server = MockServer::start(move |method, path, _| {
        if path == "/v1.0/users" {
            h.fetch_add(1, Ordering::SeqCst);
            let (lk, cv) = &*g;
            let open = lk.lock().unwrap();
            let _ = cv.wait_timeout_while(open, Duration::from_secs(2), |o| !*o);
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r6-01"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r6-01/photos/96x96/$value" {
            return BinaryReply::ok("image/png", dir_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r6-01";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // 1. Unsigned PathOnly Inbox message
    let mut m_unsigned = json!({
        "folder": "inbox",
        "subject": "Unsigned",
        "from": {"emailAddress": {"name": "Unsigned", "address": "unsigned@example.test"}},
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-r6-01-unsigned@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_unsigned,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r6-01-unsigned", m_unsigned, &[]).unwrap();

    // 2. Junk message
    store
        .ingest(
            acct,
            "m-r6-01-junk",
            json!({
                "folder": "junkemail",
                "subject": "Junk",
                "from": {"emailAddress": {"name": "Spam", "address": "spam@example.test"}},
                "receivedDateTime": "2026-06-12T10:05:00Z",
                "body": {"content": "Offer"},
                "internetMessageId": "<m-r6-01-junk@example.test>"
            }),
            &[],
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);

    // (a) Reply to unsigned PathOnly message: check EVERY submission observed by AvatarLoader!
    let inbox_entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(inbox_entries, accounts.clone(), vec![], (0, 0), &ui).unwrap();
    let rec_u = store.record(acct, "Mail", "m-r6-01-unsigned").unwrap();
    w.detail_arrived(u64::MAX, 0, rec_u, &ui).unwrap();
    let _ = loader.take_observed_submissions();

    let _ = w.command("Reply", &ui).unwrap();
    let subs_u = loader.take_observed_submissions();
    assert!(
        subs_u
            .iter()
            .filter(|(_, addr, _)| addr == "unsigned@example.test")
            .all(|(_, _, pol)| !pol.allows_photo()),
        "R6-1 (P1): Reply to PathOnly message MUST NEVER submit an allowing policy inside dialog(); saw {subs_u:?}"
    );
    w.close_form(&ui);

    // (b) Reply & Forward on Junk message (even if reading_avatar_policy were stale/clean):
    let junk_entries = store.mail(acct, "junkemail", "", 0, false, false, &|| false).unwrap();
    w.present(junk_entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec_j = store.record(acct, "Mail", "m-r6-01-junk").unwrap();
    w.detail_arrived(u64::MAX, 0, rec_j, &ui).unwrap();
    let _ = loader.take_observed_submissions();

    let _ = w.command("Reply", &ui).unwrap();
    let subs_j = loader.take_observed_submissions();
    assert!(
        subs_j
            .iter()
            .filter(|(_, addr, _)| addr == "spam@example.test")
            .all(|(_, _, pol)| !pol.allows_photo()),
        "R6-1 (P1): Reply to Junk message MUST NEVER submit an allowing policy inside dialog(); saw {subs_j:?}"
    );
    w.close_form(&ui);

    let _ = w.command("Forward", &ui).unwrap();
    // Typing the forwarded Junk message's sender must stay denied!
    w.edit_field(0, "spam@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    let subs_fwd = loader.take_observed_submissions();
    assert!(
        subs_fwd
            .iter()
            .filter(|(_, addr, _)| addr == "spam@example.test")
            .all(|(_, _, pol)| !pol.allows_photo()),
        "R6-1 (P1): Forward of Junk message must keep junk sender denied; saw {subs_fwd:?}"
    );

    {
        let (lk, cv) = &*gate;
        *lk.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "R6-1 (P1): zero remote /users lookups may ever fire for prefilled junk/unsigned chips"
    );
}

/// Round-6 #3 (P2): Editing one recipient in a Reply-all field preserves the inherited
/// source policy for every unchanged normalized address, releasing ONLY replaced or
/// newly-typed non-junk addresses.
#[test]
fn r6_03_editing_one_recipient_keeps_other_unchanged_prefilled_policies() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [60, 150, 210]);
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let qs = queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            qs.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r6-03"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r6-03/photos/96x96/$value" {
            return BinaryReply::ok("image/png", dir_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r6-03";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // PathOnly message with sender `alice@example.test` and co-recipient `bob@example.test`.
    let mut m = json!({
        "folder": "inbox",
        "subject": "Group note",
        "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
        "toRecipients": [
            {"emailAddress": {"name": "Me", "address": "me@example.test"}},
            {"emailAddress": {"name": "Bob", "address": "bob@example.test"}}
        ],
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Hello team"},
        "internetMessageId": "<m-r6-03@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r6-03", m, &[]).unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec = store.record(acct, "Mail", "m-r6-03").unwrap();
    w.detail_arrived(u64::MAX, 0, rec, &ui).unwrap();

    // Reply all prefills both alice@example.test and bob@example.test in To.
    let _ = w.command("Reply all", &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R6-3: neither prefilled PathOnly recipient may fetch initially"
    );

    // User appends `, carol@example.test` to To: alice and bob are UNCHANGED so ONLY carol fetches!
    let cur_to = w.fields[0].value.to_string();
    w.edit_field(0, format!("{cur_to}, carol@example.test").into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    let seen = queries.lock().unwrap().clone();
    assert!(
        seen.iter().any(|q| q.contains("carol")),
        "R6-3: newly typed recipient carol@example.test must fetch; got {seen:?}"
    );
    assert!(
        seen.iter().all(|q| !q.contains("alice") && !q.contains("bob")),
        "R6-3: unchanged prefilled recipients alice & bob MUST NOT fetch when carol is added; got {seen:?}"
    );

    // Round-8 #1 (P1): removing & re-typing an unsigned source address (`alice`) OR moving
    // it to Cc MUST still keep it denied, while typing a new non-source address (`dave`) fetches!
    queries.lock().unwrap().clear();
    w.remove_recipient(0, "alice@example.test", &ui);
    let after_rm = w.fields[0].value.to_string();
    w.edit_field(0, format!("{after_rm}, alice@example.test, dave@example.test").into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    let seen2 = queries.lock().unwrap().clone();
    assert!(
        seen2.iter().any(|q| q.contains("dave")),
        "R6-3 / R8-1: new non-source recipient dave must fetch; got {seen2:?}"
    );
    assert!(
        seen2.iter().all(|q| !q.contains("alice") && !q.contains("bob")),
        "R6-3 / R8-1: unsigned source addresses alice (retyped) and bob (unchanged) must BOTH remain denied; got {seen2:?}"
    );
}

/// Round-6 #4 (P2): Open Reply/Forward dialogs link each prefilled recipient to its
/// source `(account, message_id)` and reconcile when late verdicts settle:
/// - Late `Signed` allows the prefilled chip to fetch and display its photo;
/// - Late `Warn` (`AuthFailure`) permanently adds the address to `compose_junk_addresses`.
#[test]
fn r6_04_compose_reconciles_late_signed_and_warn_verdicts_on_source_message() {
    use slint::Model;
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [35, 165, 115]);
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let qs = queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            qs.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r6-04"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r6-04/photos/96x96/$value" {
            return BinaryReply::ok("image/png", dir_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r6-04";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // Two un-enriched Outlook messages (both held until enrichment settles).
    store
        .ingest(
            acct,
            "m-r6-04-good",
            json!({
                "folder": "inbox",
                "remote": "r-r6-04-good",
                "subject": "Will verify",
                "from": {"emailAddress": {"name": "Good", "address": "good@example.test"}},
                "receivedDateTime": "2026-06-12T10:00:00Z",
                "body": {"content": "Pending headers"},
                "internetMessageId": "<m-r6-04-good@example.test>"
            }),
            &[],
        )
        .unwrap();
    store
        .ingest(
            acct,
            "m-r6-04-bad",
            json!({
                "folder": "inbox",
                "remote": "r-r6-04-bad",
                "subject": "Will fail",
                "from": {"emailAddress": {"name": "Spoof", "address": "spoof@example.test"}},
                "receivedDateTime": "2026-06-12T10:05:00Z",
                "body": {"content": "Pending headers"},
                "internetMessageId": "<m-r6-04-bad@example.test>"
            }),
            &[],
        )
        .unwrap();

    let delivered: Arc<Mutex<Vec<(String, String, ResolvedAvatar, i64, u64, u64, u64, bool)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let del = delivered.clone();
    let loader = Arc::new(AvatarLoader::new_stamped(
        store.clone(),
        true,
        move |a, addr, av, ts, g, pv, pr, evict| {
            del.lock().unwrap().push((a, addr, av, ts, g, pv, pr, evict));
        },
    ));
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries.clone(), accounts, vec![], (0, 0), &ui).unwrap();

    // (a) Open Reply on held `m-r6-04-good` -> 0 lookups while held -> late Signed settles -> chip gets photo!
    let idx_good = entries.iter().position(|e| e.id == "m-r6-04-good").unwrap();
    let rec_good = store.record(acct, "Mail", "m-r6-04-good").unwrap();
    w.detail_arrived(u64::MAX, idx_good, rec_good, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R6-4a: held source message must make 0 remote lookups on Reply"
    );

    // Late Signed enrichment settles on `m-r6-04-good`:
    crate::pictures::apply_policy_headers(
        &mut w.selected,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
        )],
    );
    w.on_policy_enrichment_settled(&ui, true);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    for (a, addr, av, ts, g, pv, pr, evict) in std::mem::take(&mut *delivered.lock().unwrap()) {
        w.apply_avatar_stamped(&a, &addr, av, ts, g, pv, pr, evict, &ui);
    }
    assert!(
        queries.lock().unwrap().iter().any(|q| q.contains("good")),
        "R6-4a: late Signed verdict on source message must release prefilled Reply chip lookup"
    );
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| c.has_avatar_photo),
        "R6-4a: prefilled To chip must display photo after late Signed verdict settles"
    );
    w.close_form(&ui);
    queries.lock().unwrap().clear();

    // (b) Open Reply on held `m-r6-04-bad` -> late AuthFailure Warn settles -> permanently blocked
    // in `compose_junk_addresses` even after removing & re-typing!
    let idx_bad = entries.iter().position(|e| e.id == "m-r6-04-bad").unwrap();
    let rec_bad = store.record(acct, "Mail", "m-r6-04-bad").unwrap();
    w.detail_arrived(u64::MAX, idx_bad, rec_bad, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(queries.lock().unwrap().is_empty());

    crate::pictures::apply_late_warning_without_layout(
        &mut w,
        &ui,
        "spoof@example.test",
        crate::pictures::BlockReason::AuthFailure,
        crate::pictures::Judgement {
            decision: crate::pictures::Decision::Block(crate::pictures::BlockReason::AuthFailure),
            detail: None,
            authorship: crate::pictures::Authorship::Failed,
            tracking_picture: false,
        },
        serde_json::Map::new(),
    );
    // Remove and re-type spoof@example.test: MUST stay permanently denied!
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(0, "spoof@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R6-4b: late Warn on source message must permanently add prefilled sender to compose_junk_addresses"
    );
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R6-4b: prefilled chip must remain initials after late Warn"
    );
}

/// Round-6 #5 (P2): Turning "Show contact photos" ON while an un-enriched image-free
/// Outlook message is already open must schedule policy-header enrichment for the open
/// detail and refresh its avatar once enrichment settles (never leaving it stuck on hold).
#[test]
fn r6_05_enabling_photos_triggers_enrichment_for_open_unenriched_message() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [90, 120, 230]);
    let header_hits = Arc::new(AtomicUsize::new(0));
    let dir_hits = Arc::new(AtomicUsize::new(0));
    let hh = header_hits.clone();
    let dh = dir_hits.clone();
    let server = MockServer::start(move |method, path, _| {
        if path == "/v1.0/me/messages/r-r6-05" {
            hh.fetch_add(1, Ordering::SeqCst);
            return BinaryReply::json_ok(json!({
                "id": "r-r6-05",
                "internetMessageHeaders": [
                    {
                        "name": "Authentication-Results",
                        "value": "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                    }
                ]
            }));
        }
        if path == "/v1.0/users" {
            dh.fetch_add(1, Ordering::SeqCst);
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r6-05"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r6-05/photos/96x96/$value" {
            return BinaryReply::ok("image/png", dir_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r6-05";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();
    store.set_show_contact_photos(false).unwrap();
    store
        .ingest(
            acct,
            "m-r6-05",
            json!({
                "folder": "inbox",
                "remote": "r-r6-05",
                "subject": "Plain text",
                "from": {"emailAddress": {"name": "Noura", "address": "noura@example.test"}},
                "receivedDateTime": "2026-06-12T10:00:00Z",
                "body": {"content": "No images"},
                "internetMessageId": "<m-r6-05@example.test>"
            }),
            &[],
        )
        .unwrap();

    let delivered: Arc<Mutex<Vec<(String, String, ResolvedAvatar, i64, u64, u64, u64, bool)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let del = delivered.clone();
    let loader = Arc::new(AvatarLoader::new_stamped(
        store.clone(),
        false,
        move |a, addr, av, ts, g, pv, pr, evict| {
            del.lock().unwrap().push((a, addr, av, ts, g, pv, pr, evict));
        },
    ));
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), false, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec = store.record(acct, "Mail", "m-r6-05").unwrap();
    w.show_detail(0, rec, &ui).unwrap();

    // With photos OFF, zero header or directory fetches occur.
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(header_hits.load(Ordering::SeqCst), 0);
    assert_eq!(dir_hits.load(Ordering::SeqCst), 0);

    // Toggle photos ON while the un-enriched message is STILL open!
    store.set_show_contact_photos(true).unwrap();
    w.set_show_contact_photos(true, &ui);

    // Enrichment MUST fire and persist `policyEvidenceVersion` in the store.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let enriched = loop {
        let cur = store.record(acct, "Mail", "m-r6-05").unwrap();
        if cur["policyEvidenceVersion"].as_u64() == Some(crate::pictures::POLICY_EVIDENCE_VERSION) {
            break cur;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "R6-5: enabling contact photos on an open un-enriched Outlook message must trigger policy-header enrichment (header_hits={})",
            header_hits.load(Ordering::SeqCst)
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(header_hits.load(Ordering::SeqCst), 1);

    // Apply settled enrichment and drain real stamped loader callback -> photo renders!
    if let (Some(sel), Some(src)) = (w.selected.as_object_mut(), enriched.as_object()) {
        for k in ["authHeaders", "policyEvidenceVersion"] {
            if let Some(v) = src.get(k) {
                sel.insert(k.to_owned(), v.clone());
            }
        }
    }
    w.on_policy_enrichment_settled(&ui, true);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    for (a, addr, av, ts, g, pv, pr, evict) in std::mem::take(&mut *delivered.lock().unwrap()) {
        w.apply_avatar_stamped(&a, &addr, av, ts, g, pv, pr, evict, &ui);
    }
    assert!(
        dir_hits.load(Ordering::SeqCst) >= 1 && ui.get_reading_has_avatar_photo(),
        "R6-5: after enrichment settles, open reading pane must fetch and show the photo"
    );
}

/// Round-6 #6 (P2): An authoritative allowed `NoPhoto` delivery from `AvatarLoader` sets
/// `evict_cache = true`, evicting any stale cached photo from Workspace's `avatar_cache`
/// and clearing the UI back to initials; a policy denial sets `evict_cache = false` and
/// preserves `avatar_cache` for other allowed slots.
#[test]
fn r6_06_allowed_nophoto_delivery_evicts_stale_cached_photo_while_denial_preserves_it() {
    use slint::Model;
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [200, 90, 40]);
    let has_photo = Arc::new(AtomicBool::new(true));
    let hp = has_photo.clone();
    let server = MockServer::start(move |method, path, _| {
        if path == "/v1.0/users" {
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r6-06"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r6-06/photos/96x96/$value" {
            if hp.load(Ordering::SeqCst) {
                return BinaryReply::ok("image/png", dir_png.clone());
            }
            return BinaryReply::not_found();
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r6-06";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    let mut m = json!({
        "folder": "inbox",
        "subject": "Avatar refresh",
        "from": {"emailAddress": {"name": "Tariq", "address": "tariq@example.test"}},
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-r6-06@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m,
        [(
            "Authentication-Results",
            "spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
        )],
    );
    store.ingest(acct, "m-r6-06", m, &[]).unwrap();

    let delivered: Arc<Mutex<Vec<(String, String, ResolvedAvatar, i64, u64, u64, u64, bool)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let del = delivered.clone();
    let loader = Arc::new(AvatarLoader::new_stamped(
        store.clone(),
        true,
        move |a, addr, av, ts, g, pv, pr, evict| {
            del.lock().unwrap().push((a, addr, av, ts, g, pv, pr, evict));
        },
    ));
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec = store.record(acct, "Mail", "m-r6-06").unwrap();
    w.show_detail(0, rec, &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));

    let first_batch: Vec<_> = std::mem::take(&mut *delivered.lock().unwrap());
    let (_, _, av0, ts0, g0, pv0, pr0, evict0) = first_batch
        .into_iter()
        .find(|(_, a, av, ..)| a == "tariq@example.test" && av.photo.is_some())
        .expect("R6-6: initial fetch must deliver photo");
    assert!(!evict0);
    w.apply_avatar_stamped(acct, "tariq@example.test", av0, ts0, g0, pv0, pr0, evict0, &ui);
    assert!(ui.get_reading_has_avatar_photo());
    assert!(ui.get_rows().row_data(0).unwrap().has_avatar_photo);
    assert_eq!(w.avatar_cache_len(), 1);

    // 1. Non-evicting initials delivery (`evict_cache == false`, policy denial):
    // preserves `avatar_cache` for allowed slots!
    w.apply_avatar_stamped(
        acct,
        "tariq@example.test",
        ResolvedAvatar::initials_only("Tariq", "tariq@example.test"),
        ts0,
        g0,
        pv0,
        pr0,
        false,
        &ui,
    );
    assert_eq!(w.avatar_cache_len(), 1, "R6-6: policy denial must NOT evict workspace avatar_cache");
    assert!(ui.get_reading_has_avatar_photo(), "R6-6: allowed slot keeps cached photo on denial");

    // 2. Contact removes their photo; disk/loader cache expires/purges, leaving stale photo in
    // Workspace's `avatar_cache`. Next allowed fetch returns `NoPhoto` with `evict_cache == true`!
    has_photo.store(false, Ordering::SeqCst);
    store
        .put_cached_avatar(acct, "tariq@example.test", &AvatarCacheEntry::no_photo(0, false))
        .unwrap();
    loader.purge_account(acct);
    w.request_visible_avatars();
    assert!(loader.wait_idle(Duration::from_secs(5)));

    let nophoto_batch: Vec<_> = std::mem::take(&mut *delivered.lock().unwrap());
    let (a1, addr1, av1, ts1, g1, pv1, pr1, evict1) = nophoto_batch
        .into_iter()
        .find(|(_, a, av, ..)| a == "tariq@example.test" && av.photo.is_none())
        .expect("R6-6: allowed NoPhoto fetch must emit initials callback");
    assert!(evict1, "R6-6: allowed FetchOutcome::NoPhoto must set evict_cache = true");
    w.apply_avatar_stamped(&a1, &addr1, av1, ts1, g1, pv1, pr1, evict1, &ui);

    assert_eq!(
        w.avatar_cache_len(),
        0,
        "R6-6: allowed NoPhoto delivery must evict stale photo from Workspace avatar_cache"
    );
    assert!(
        !ui.get_reading_has_avatar_photo() && !ui.get_rows().row_data(0).unwrap().has_avatar_photo,
        "R6-6: UI reading pane and list row must clear stale photo back to initials"
    );
}

/// Round-6 #8 (P3): Verify `classify_message_policy` and `judge_pictures` stay in lockstep
/// across EVERY `BlockReason` path (Junk, AuthFailure, ForeignTenant relayed vs non-relayed,
/// DisplayNameImpersonation, LinkDomainMismatch signed vs deceptive, ProviderSpamFlag,
/// not_junk_override, and clean Signed).
#[test]
fn r6_08_classify_message_policy_matches_decide_pictures_across_every_block_reason() {
    use crate::pictures::{
        classify_message_policy, judge_pictures, AuthHeader, AuthHeaderKind, BlockReason, Decision,
        OwnTenant, PathHints, PolicyInput, ReceivingProvider,
    };

    let base_signed = || PolicyInput {
        account: "acct".into(),
        sender: "alice@example.test".into(),
        from_name: "Alice".into(),
        folder: "inbox".into(),
        folder_role: "inbox".into(),
        provider: ReceivingProvider::Microsoft,
        own_domain: "me-example.test".into(),
        own_tenant: Some(OwnTenant {
            ids: vec!["11111111-2222-3333-4444-555555555555".into()],
            domains: vec!["me-example.test".into()],
            consumer: false,
        }),
        has_policy_evidence: true,
        auth_headers: vec![AuthHeader {
            kind: AuthHeaderKind::Auth,
            value: "outlook.com; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test".into(),
            above_boundary: true,
        }],
        ..Default::default()
    };

    let check = |label: &str, input: &PolicyInput, expected_susp: bool, expected_reason: Option<BlockReason>| {
        let (susp, auth) = classify_message_policy(input);
        let judgement = judge_pictures(input, |_, _| true);
        assert_eq!(
            auth, judgement.authorship,
            "R6-8 ({label}): authorship mismatch between classify_message_policy and judge_pictures"
        );
        assert_eq!(
            susp, expected_susp,
            "R6-8 ({label}): classify_message_policy suspicious={susp}, expected={expected_susp}"
        );
        let expected_dec = match expected_reason {
            Some(r) => Decision::Block(r),
            None => Decision::Allow,
        };
        assert_eq!(
            judgement.decision, expected_dec,
            "R6-8 ({label}): judge_pictures decision={:?}, expected={expected_dec:?}",
            judgement.decision
        );
    };

    // 1. Clean Signed
    check("clean-signed", &base_signed(), false, None);

    // 2. Junk folder
    let mut junk = base_signed();
    junk.folder = "junkemail".into();
    junk.folder_role = "junk".into();
    check("junk-folder", &junk, true, Some(BlockReason::Junk));

    // 3. AuthFailure
    let mut auth_fail = base_signed();
    auth_fail.auth_headers = vec![AuthHeader {
        kind: AuthHeaderKind::Auth,
        value: "outlook.com; spf=fail; dkim=fail header.d=example.test; dmarc=fail header.from=example.test".into(),
        above_boundary: true,
    }];
    check("auth-failure", &auth_fail, true, Some(BlockReason::AuthFailure));

    // 4a. ForeignTenant (relayed = true -> suspicious & blocked)
    let mut foreign_relayed = base_signed();
    foreign_relayed.auth_headers = vec![AuthHeader {
        kind: AuthHeaderKind::Auth,
        value: "outlook.com; spf=pass smtp.mailfrom=example.test; dkim=none".into(),
        above_boundary: true,
    }];
    foreign_relayed.path_hints = PathHints {
        orgs: vec!["other-tenant-example.test".into()],
        hybrid: true,
        sfp_1501: true,
        ..Default::default()
    };
    check(
        "foreign-tenant-relayed",
        &foreign_relayed,
        true,
        Some(BlockReason::ForeignTenant),
    );

    // 4b. ForeignTenant (relayed = false -> neutral note, NOT suspicious/blocked)
    let mut foreign_unrelayed = foreign_relayed.clone();
    foreign_unrelayed.path_hints.hybrid = false;
    foreign_unrelayed.path_hints.sfp_1501 = false;
    check("foreign-tenant-unrelayed", &foreign_unrelayed, false, None);

    // 5. DisplayNameImpersonation
    let mut impersonate = base_signed();
    impersonate.from_name = "ceo@other-bank-example.test".into();
    check(
        "display-name-impersonation",
        &impersonate,
        true,
        Some(BlockReason::DisplayNameImpersonation),
    );

    // 6a. LinkDomainMismatch (deceptive link pointing to unrelated domain)
    let mut bad_link = base_signed();
    bad_link.html =
        r#"<a href="https://evil-phish-example.test/login">https://bank-example.test/login</a>"#
            .into();
    check(
        "link-domain-mismatch",
        &bad_link,
        true,
        Some(BlockReason::LinkDomainMismatch),
    );

    // 6b. Signed brand tracking link matching sender's own signed domain (NOT suspicious)
    let mut own_link = base_signed();
    own_link.html =
        r#"<a href="https://track.partner-example.test/click">https://example.test/docs</a>"#
            .into();
    check("link-signed-own-domain", &own_link, false, None);

    // 7a. ProviderSpamFlag (Exchange SCL >= 5)
    let mut spam = base_signed();
    spam.exchange_scl = Some(6);
    check("provider-spam-flag", &spam, true, Some(BlockReason::ProviderSpamFlag));

    // 7b. ProviderSpamFlag cleared by local Not-junk override outside Junk
    let mut spam_overridden = spam;
    spam_overridden.not_junk_override = true;
    check("provider-spam-not-junk-override", &spam_overridden, false, None);
}

/// Round-6 #10 (P3): Row avatar accessible label uses `entry_avatar_target`'s name
/// (falling back to address), NEVER `r.subtitle` (which can be a multi-sender list
/// like `"Alice; Bob"` on grouped Mail conversations or an email on People rows).
#[test]
fn r6_10_row_avatar_accessible_name_uses_entry_avatar_target_not_subtitle() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{ComponentHandle, Model};
    ensure_headless_slint();
    let _en = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r6-10";
    store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();
    let accounts = store.accounts().unwrap();

    let ui = crate::Desktop::new().unwrap();
    crate::i18n::apply_ui_lang(&ui);
    ui.window().set_size(slint::LogicalSize::new(1280.0, 820.0));
    ui.set_profile_loaded(true);
    ui.set_has_account(true);
    ui.set_mode("Mail".into());
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();

    // 1. Mail: grouped conversation row (`subtitle = "Alice; Bob"`, `sender_name = "Alice"`)
    //    AND address-only row (`sender_name = ""`, `address = "alerts@example.test"`, `subtitle = "alerts@example.test; noreply@example.test"`).
    w.present(
        vec![
            crate::store::Entry {
                id: "m-conv".into(),
                title: "Design sync".into(),
                subtitle: "Alice; Bob".into(),
                sender_name: "Alice".into(),
                address: "alice@example.test".into(),
                count: 2,
                ..Default::default()
            },
            crate::store::Entry {
                id: "m-addr".into(),
                title: "Alert".into(),
                subtitle: "alerts@example.test; noreply@example.test".into(),
                sender_name: String::new(),
                address: "alerts@example.test".into(),
                count: 2,
                ..Default::default()
            },
        ],
        accounts.clone(),
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();

    let r0 = ui.get_rows().row_data(0).unwrap();
    let r1 = ui.get_rows().row_data(1).unwrap();
    assert_eq!(r0.avatar_name.as_str(), crate::bidi::safe_identity("Alice"));
    assert_eq!(
        r1.avatar_name.as_str(),
        crate::bidi::safe_address("alerts@example.test")
    );
    let r0_label = crate::i18n::tr1("Initials for {}", &r0.avatar_name);
    let r1_label = crate::i18n::tr1("Initials for {}", &r1.avatar_name);
    assert!(
        ElementHandle::find_by_accessible_label(&ui, &r0_label).next().is_some(),
        "R6-10: grouped Mail row avatar label must use target sender name, not 'Alice; Bob'"
    );
    assert!(
        ElementHandle::find_by_accessible_label(
            &ui,
            &crate::i18n::tr1("Initials for {}", &crate::bidi::safe_sender_list("Alice; Bob"))
        )
        .next()
        .is_none(),
        "R6-10: row avatar label must NOT use r.subtitle"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&ui, &r1_label).next().is_some(),
        "R6-10: address-only Mail row avatar label must fall back to target address"
    );

    // 2. People: row has displayName in `title` and email in `subtitle`.
    w.section = "People".into();
    ui.set_mode("People".into());
    w.present(
        vec![
            crate::store::Entry {
                id: "c-named".into(),
                title: "Samira Haddad".into(),
                subtitle: "samira@example.test".into(),
                address: "samira@example.test".into(),
                ..Default::default()
            },
            crate::store::Entry {
                id: "c-unnamed".into(),
                title: String::new(),
                subtitle: "unnamed@example.test".into(),
                address: "unnamed@example.test".into(),
                ..Default::default()
            },
        ],
        accounts,
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();

    let p0 = ui.get_rows().row_data(0).unwrap();
    let p1 = ui.get_rows().row_data(1).unwrap();
    assert_eq!(
        p0.avatar_name.as_str(),
        crate::bidi::safe_identity("Samira Haddad")
    );
    assert_eq!(
        p1.avatar_name.as_str(),
        crate::bidi::safe_address("unnamed@example.test")
    );
    let p0_label = crate::i18n::tr1("Initials for {}", &p0.avatar_name);
    let p1_label = crate::i18n::tr1("Initials for {}", &p1.avatar_name);
    assert!(
        ElementHandle::find_by_accessible_label(&ui, &p0_label).next().is_some(),
        "R6-10: People row avatar label must use contact name from entry_avatar_target, not email subtitle"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&ui, &p1_label).next().is_some(),
        "R6-10: unnamed People row avatar label must fall back to address"
    );
}

/// Round-7 #1 (P1): Saving a Reply draft to an unsigned or Junk message persists each
/// recipient's provenance (source policy, junk set, source account and message id) with
/// the draft, restores it BEFORE the first avatar request on `Edit`, and keeps all
/// restrictions active across reopen (zero hits on the gated mock server).
#[test]
fn r7_01_saved_reply_draft_preserves_inherited_restrictions_on_reopen() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [40, 145, 205]);
    let server_png = dir_png.clone();
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let qs = queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            qs.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r7-01"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r7-01/photos/96x96/$value" {
            return BinaryReply::ok("image/png", server_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r7-01";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // 1. Unsigned PathOnly Inbox message
    let mut m_unsigned = json!({
        "folder": "inbox",
        "subject": "Unsigned draft test",
        "from": {"emailAddress": {"name": "Unsigned", "address": "unsigned@example.test"}},
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-r7-01-unsigned@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_unsigned,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r7-01-unsigned", m_unsigned, &[]).unwrap();

    // 2. Junk message
    store
        .ingest(
            acct,
            "m-r7-01-junk",
            json!({
                "folder": "junkemail",
                "subject": "Junk draft test",
                "from": {"emailAddress": {"name": "Spam", "address": "spam@example.test"}},
                "receivedDateTime": "2026-06-12T10:05:00Z",
                "body": {"content": "Spam body"},
                "internetMessageId": "<m-r7-01-junk@example.test>"
            }),
            &[],
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    // Pre-seed cached photos in Workspace's UI cache so every P1 assertion proves BOTH:
    // zero remote lookups AND zero cached photos shown!
    let cached_av = |name: &str, addr: &str| {
        ResolvedAvatar::with_photo(
            AvatarSource::DirectoryPhoto,
            decode_photo(&dir_png).unwrap(),
            name,
            addr,
        )
    };
    w.apply_avatar(acct, "unsigned@example.test", cached_av("Unsigned", "unsigned@example.test"), &ui);
    w.apply_avatar(acct, "spam@example.test", cached_av("Spam", "spam@example.test"), &ui);

    // (a) Reply to unsigned PathOnly message -> test delete+retype AND move-to-Cc BEFORE save,
    // then Save draft -> Close -> Reopen via Drafts Edit -> test delete+retype AND move-to-Cc AFTER reopen!
    use slint::Model;
    let inbox_entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(inbox_entries, accounts.clone(), vec![], (0, 0), &ui).unwrap();
    let rec_u = store.record(acct, "Mail", "m-r7-01-unsigned").unwrap();
    w.detail_arrived(u64::MAX, 0, rec_u, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    // Before save: delete+retype in To AND separately move to Cc -> 0 hits & 0 cached photos!
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(0, "unsigned@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R8-1 (P1): retyping unsigned source address in To must NOT show cached photo"
    );
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(1, "unsigned@example.test".into(), &ui);
    w.note_compose_recipient_edited(1);
    w.refresh_recipient_chips(&ui);
    assert!(
        ui.get_cc_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R8-1 (P1): moving unsigned source address to Cc must NOT show cached photo"
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R8-1 (P1): retyping or moving unsigned source address before save must make ZERO remote lookups; got {:?}",
        *queries.lock().unwrap()
    );
    // Restore To and save draft.
    w.edit_field(1, "".into(), &ui);
    w.note_compose_recipient_edited(1);
    w.edit_field(0, "unsigned@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    let draft_job_u = w.submit("Save draft", &ui).unwrap().expect("draft job");
    let saved_u = crate::jobs::execute(&store, acct, draft_job_u).unwrap();
    let draft_id_u = saved_u["id"].as_str().unwrap().to_owned();
    w.close_form(&ui);

    // Switch to Drafts and reopen saved draft via `command("Edit", &ui)`!
    w.section = "Drafts".into();
    let draft_rec_u = store.record(acct, "drafts", &draft_id_u).unwrap();
    assert!(
        draft_rec_u["avatarProvenance"].is_object(),
        "R7-1: saved reply draft must persist avatarProvenance in encrypted store"
    );
    w.present(
        vec![crate::store::Entry {
            id: draft_id_u.clone(),
            title: "Re: Unsigned draft test".into(),
            subtitle: "unsigned@example.test".into(),
            ..Default::default()
        }],
        accounts.clone(),
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    w.detail_arrived(u64::MAX, 0, draft_rec_u, &ui).unwrap();
    let _ = loader.take_observed_submissions();

    let _ = w.command("Edit", &ui).unwrap();
    let subs_u = loader.take_observed_submissions();
    assert!(
        subs_u
            .iter()
            .filter(|(_, addr, _)| addr == "unsigned@example.test")
            .all(|(_, _, pol)| !pol.allows_photo()),
        "R7-1 (P1): reopening saved reply to unsigned message MUST restore source policy before first avatar request; saw {subs_u:?}"
    );
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R7-1 / R8-1 (P1): reopened unsigned reply chip must NOT show cached photo"
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R7-1 (P1): reopening saved reply to unsigned message must make ZERO remote lookups; got {:?}",
        *queries.lock().unwrap()
    );
    // After reopen: delete+retype in To AND separately move to Cc -> still 0 hits & 0 cached photos!
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(0, "unsigned@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo));
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(1, "unsigned@example.test".into(), &ui);
    w.note_compose_recipient_edited(1);
    w.refresh_recipient_chips(&ui);
    assert!(ui.get_cc_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R8-1 (P1): retyping or moving unsigned address after reopening saved draft must make ZERO remote lookups; got {:?}",
        *queries.lock().unwrap()
    );
    // Appending a genuinely new non-source recipient fetches ONLY the new recipient.
    w.edit_field(0, "colleague@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().iter().all(|q| !q.contains("unsigned")),
        "R7-1 / R8-1: unsigned source recipient in reopened draft must remain denied"
    );
    w.close_form(&ui);
    queries.lock().unwrap().clear();

    // (b) Reply to Junk message -> Save draft -> Close -> Reopen via Drafts Edit -> 0 hits even after delete+retype!
    w.section = "Mail".into();
    let junk_entries = store.mail(acct, "junkemail", "", 0, false, false, &|| false).unwrap();
    w.present(junk_entries, accounts.clone(), vec![], (0, 0), &ui).unwrap();
    let rec_j = store.record(acct, "Mail", "m-r7-01-junk").unwrap();
    w.detail_arrived(u64::MAX, 0, rec_j, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    let draft_job_j = w.submit("Save draft", &ui).unwrap().expect("junk draft job");
    let saved_j = crate::jobs::execute(&store, acct, draft_job_j).unwrap();
    let draft_id_j = saved_j["id"].as_str().unwrap().to_owned();
    w.close_form(&ui);

    w.section = "Drafts".into();
    let draft_rec_j = store.record(acct, "drafts", &draft_id_j).unwrap();
    w.present(
        vec![crate::store::Entry {
            id: draft_id_j,
            title: "Re: Junk draft test".into(),
            subtitle: "spam@example.test".into(),
            ..Default::default()
        }],
        accounts,
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    w.detail_arrived(u64::MAX, 0, draft_rec_j, &ui).unwrap();
    let _ = loader.take_observed_submissions();

    let _ = w.command("Edit", &ui).unwrap();
    let subs_j = loader.take_observed_submissions();
    assert!(
        subs_j
            .iter()
            .filter(|(_, addr, _)| addr == "spam@example.test")
            .all(|(_, _, pol)| !pol.allows_photo()),
        "R7-1 (P1): reopening saved reply to Junk message must restore junk denial before first request; saw {subs_j:?}"
    );
    // Even deleting and retyping spam@example.test in the reopened draft must stay denied (0 hits & 0 cached photos)!
    assert!(ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo));
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(0, "spam@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R7-1 / R8-1 (P1): junk recipient in reopened draft must NOT show cached photo after delete+retype"
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R7-1 (P1): junk provenance in reopened draft must survive delete+retype with ZERO remote hits; got {:?}",
        *queries.lock().unwrap()
    );
}

/// Round-7 #2 (P2): Removing a recipient chip clears open autocomplete suggestions, and
/// `pick_autocomplete` checks the active query token so a stale selection can never pop
/// or overwrite an existing recipient.
#[test]
fn r7_02_remove_recipient_clears_autocomplete_and_stale_pick_preserves_recipients() {
    use slint::Model;
    ensure_headless_slint();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "r7-02";
    store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();
    let accounts = store.accounts().unwrap();

    let ui = crate::Desktop::new().unwrap();
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    let _ = w.command("Compose", &ui).unwrap();

    // 1. Open autocomplete while typing `ca` after two recipients, then remove `bob@example.test`.
    w.edit_field(0, "alice@example.test, bob@example.test, ca".into(), &ui);
    w.refresh_recipient_chips(&ui);
    w.set_autocomplete(0, vec![("Carol".into(), "carol@example.test".into())], &ui);
    assert_eq!(ui.get_autocomplete_field(), 0);
    assert_eq!(ui.get_autocomplete_items().row_count(), 1);

    w.remove_recipient(0, "bob@example.test", &ui);
    assert_eq!(
        ui.get_autocomplete_field(),
        -1,
        "R7-2: removing a recipient chip must clear open autocomplete suggestions"
    );
    assert_eq!(ui.get_autocomplete_items().row_count(), 0);
    assert_eq!(w.fields[0].value.as_str(), "alice@example.test, ca");

    // A stale `pick_autocomplete` arriving after chip removal must be a no-op (never pops Alice!).
    w.pick_autocomplete(0, "carol@example.test", &ui);
    assert_eq!(
        w.fields[0].value.as_str(),
        "alice@example.test, ca",
        "R7-2: stale pick_autocomplete after chip removal must not mutate recipients"
    );

    // 2. If the field text changes out from under open suggestions (e.g. trailing token is now
    // a completed recipient `bob@example.test` instead of query `ca`), `pick_autocomplete` must
    // close stale suggestions without popping `bob@example.test`!
    w.edit_field(0, "alice@example.test, ca".into(), &ui);
    w.set_autocomplete(0, vec![("Carol".into(), "carol@example.test".into())], &ui);
    w.edit_field(0, "alice@example.test, bob@example.test".into(), &ui);
    w.pick_autocomplete(0, "carol@example.test", &ui);
    assert_eq!(
        w.fields[0].value.as_str(),
        "alice@example.test, bob@example.test",
        "R7-2: pick_autocomplete with mismatched active query must NOT pop an existing recipient"
    );
    assert_eq!(ui.get_autocomplete_field(), -1);

    // 3. Normal pick with matching active query `ca` replaces ONLY `ca` with `carol@example.test`.
    w.edit_field(0, "alice@example.test, ca".into(), &ui);
    w.set_autocomplete(0, vec![("Carol".into(), "carol@example.test".into())], &ui);
    w.pick_autocomplete(0, "carol@example.test", &ui);
    assert_eq!(
        w.fields[0].value.as_str(),
        "alice@example.test, carol@example.test",
        "R7-2: matching active query must replace only the query token"
    );
}

/// Round-7 #5 (P3): While a Reply/Forward source message's verdict is still pending/unknown,
/// the pending source policy acts as the floor for its addresses in ANY compose field —
/// even if removed, retyped, or moved to Cc/Bcc — until a verdict settles.
#[test]
fn r7_05_pending_source_address_stays_held_when_retyped_or_moved_until_verdict() {
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [15, 160, 140]);
    let server_png = dir_png.clone();
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let qs = queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            qs.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r7-05"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r7-05/photos/96x96/$value" {
            return BinaryReply::ok("image/png", server_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r7-05";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // Three un-enriched Outlook messages (held/pending verdict until enrichment settles):
    // 1. settles Warn, 2. settles PathOnly (must STAY held!), 3. settles Signed (releases hold!).
    store
        .ingest(
            acct,
            "m-r7-pend-warn",
            json!({
                "folder": "inbox",
                "remote": "r-r7-pend-warn",
                "subject": "Pending warn",
                "from": {"emailAddress": {"name": "Pending Warn", "address": "pending-warn@example.test"}},
                "receivedDateTime": "2026-06-12T10:00:00Z",
                "body": {"content": "Pending"},
                "internetMessageId": "<m-r7-pend-warn@example.test>"
            }),
            &[],
        )
        .unwrap();
    store
        .ingest(
            acct,
            "m-r7-pend-path",
            json!({
                "folder": "inbox",
                "remote": "r-r7-pend-path",
                "subject": "Pending pathonly",
                "from": {"emailAddress": {"name": "Pending Path", "address": "pending-path@example.test"}},
                "receivedDateTime": "2026-06-12T10:03:00Z",
                "body": {"content": "Pending"},
                "internetMessageId": "<m-r7-pend-path@example.test>"
            }),
            &[],
        )
        .unwrap();
    store
        .ingest(
            acct,
            "m-r7-pend-ok",
            json!({
                "folder": "inbox",
                "remote": "r-r7-pend-ok",
                "subject": "Pending ok",
                "from": {"emailAddress": {"name": "Pending Ok", "address": "pending-ok@example.test"}},
                "receivedDateTime": "2026-06-12T10:05:00Z",
                "body": {"content": "Pending"},
                "internetMessageId": "<m-r7-pend-ok@example.test>"
            }),
            &[],
        )
        .unwrap();

    use slint::Model;
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    // Pre-cache photos in Workspace UI cache so we assert BOTH 0 remote lookups AND 0 cached photos shown.
    let cached_av = |name: &str, addr: &str| {
        ResolvedAvatar::with_photo(
            AvatarSource::DirectoryPhoto,
            decode_photo(&dir_png).unwrap(),
            name,
            addr,
        )
    };
    w.apply_avatar(acct, "pending-warn@example.test", cached_av("Pending Warn", "pending-warn@example.test"), &ui);
    w.apply_avatar(acct, "pending-path@example.test", cached_av("Pending Path", "pending-path@example.test"), &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries.clone(), accounts, vec![], (0, 0), &ui).unwrap();

    // (a) Reply to pending `m-r7-pend-warn`, delete+retype in To, AND move to Cc/Bcc -> ZERO /users hits!
    let idx_w = entries.iter().position(|e| e.id == "m-r7-pend-warn").unwrap();
    let rec_w = store.record(acct, "Mail", "m-r7-pend-warn").unwrap();
    w.detail_arrived(u64::MAX, idx_w, rec_w, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    let _ = loader.take_observed_submissions();

    // Retype in To (field 0)
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(0, "pending-warn@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    // Move to Cc (field 1) and Bcc (field 2)
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(1, "pending-warn@example.test".into(), &ui);
    w.note_compose_recipient_edited(1);
    w.edit_field(2, "pending-warn@example.test".into(), &ui);
    w.note_compose_recipient_edited(2);
    w.refresh_recipient_chips(&ui);

    let subs = loader.take_observed_submissions();
    assert!(
        subs.iter()
            .filter(|(_, a, _)| a == "pending-warn@example.test")
            .all(|(_, _, p)| !p.allows_photo()),
        "R7-5: retyping or moving a pending-source address must keep it held in every field; saw {subs:?}"
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R7-5: mock server must see ZERO /users hits while source is pending; got {:?}",
        *queries.lock().unwrap()
    );

    // Late Warn arrives -> address in Cc/Bcc stays permanently denied even after further edits!
    crate::pictures::apply_late_warning_without_layout(
        &mut w,
        &ui,
        "pending-warn@example.test",
        crate::pictures::BlockReason::AuthFailure,
        crate::pictures::Judgement {
            decision: crate::pictures::Decision::Block(crate::pictures::BlockReason::AuthFailure),
            detail: None,
            authorship: crate::pictures::Authorship::Failed,
            tracking_picture: false,
        },
        serde_json::Map::new(),
    );
    w.edit_field(1, "pending-warn@example.test".into(), &ui);
    w.note_compose_recipient_edited(1);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R7-5: after late Warn, moved pending-source address must stay permanently denied"
    );
    assert!(
        ui.get_cc_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R8-1 (P1): moved pending-warn address must NOT show cached photo"
    );
    w.close_form(&ui);

    // (b) Round-8 #1 (P1): Reply to pending `m-r7-pend-path`, move to Cc while pending,
    // then late PathOnly verdict arrives -> MUST STAY HELD (0 remote hits & 0 cached photos)!
    let idx_p = entries.iter().position(|e| e.id == "m-r7-pend-path").unwrap();
    let rec_p = store.record(acct, "Mail", "m-r7-pend-path").unwrap();
    w.detail_arrived(u64::MAX, idx_p, rec_p, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(1, "pending-path@example.test".into(), &ui);
    w.note_compose_recipient_edited(1);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(queries.lock().unwrap().is_empty());
    assert!(ui.get_cc_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo));

    crate::pictures::apply_policy_headers(
        &mut w.selected,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    w.on_policy_enrichment_settled(&ui, true);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R8-1 (P1): late PathOnly verdict after moving address to Cc MUST NOT release hold; got {:?}",
        *queries.lock().unwrap()
    );
    assert!(
        ui.get_cc_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R8-1 (P1): late PathOnly verdict after moving address to Cc must NOT show cached photo"
    );
    w.close_form(&ui);

    // (c) Reply to pending `m-r7-pend-ok`, move to Cc -> 0 hits while pending -> late Signed releases it!
    let idx_ok = entries.iter().position(|e| e.id == "m-r7-pend-ok").unwrap();
    let rec_ok = store.record(acct, "Mail", "m-r7-pend-ok").unwrap();
    w.detail_arrived(u64::MAX, idx_ok, rec_ok, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(1, "pending-ok@example.test".into(), &ui);
    w.note_compose_recipient_edited(1);
    w.refresh_recipient_chips(&ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(queries.lock().unwrap().is_empty());

    crate::pictures::apply_policy_headers(
        &mut w.selected,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
        )],
    );
    w.on_policy_enrichment_settled(&ui, true);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().iter().any(|q| q.contains("pending-ok")),
        "R7-5: once source settles as Signed, moved address in Cc is released to fetch; got {:?}",
        *queries.lock().unwrap()
    );
}

/// Round-7 #6 (P3): Toggling "Show contact photos" off and on repeatedly while an
/// enrichment fetch is already in flight for the open message must NOT spawn a second
/// duplicate enrichment request.
#[test]
fn r7_06_toggling_photos_off_and_on_does_not_spawn_duplicate_enrichment() {
    ensure_headless_slint();
    let header_hits = Arc::new(AtomicUsize::new(0));
    let hh = header_hits.clone();
    let arrived = Arc::new((Mutex::new(false), Condvar::new()));
    let arr = arrived.clone();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let rel = release.clone();
    let server = MockServer::start(move |_method, path, _| {
        if path == "/v1.0/me/messages/r-r7-06" {
            hh.fetch_add(1, Ordering::SeqCst);
            {
                let (lk, cv) = &*arr;
                *lk.lock().unwrap() = true;
                cv.notify_all();
            }
            {
                let (lk, cv) = &*rel;
                let guard = lk.lock().unwrap();
                let _ = cv.wait_timeout_while(guard, Duration::from_secs(5), |go| !*go);
            }
            return BinaryReply::json_ok(json!({
                "id": "r-r7-06",
                "internetMessageHeaders": [
                    {
                        "name": "Authentication-Results",
                        "value": "outlook.com; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                    }
                ]
            }));
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r7-06";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();
    store
        .ingest(
            acct,
            "m-r7-06",
            json!({
                "folder": "inbox",
                "remote": "r-r7-06",
                "subject": "Inflight dedup",
                "from": {"emailAddress": {"name": "Nadia", "address": "nadia@example.test"}},
                "receivedDateTime": "2026-06-12T10:00:00Z",
                "body": {"content": "No images"},
                "internetMessageId": "<m-r7-06@example.test>"
            }),
            &[],
        )
        .unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader, true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec = store.record(acct, "Mail", "m-r7-06").unwrap();
    w.show_detail(0, rec, &ui).unwrap();

    // Wait until the first enrichment request reaches the mock Graph server.
    {
        let (lk, cv) = &*arrived;
        let guard = lk.lock().unwrap();
        let (guard, _) = cv
            .wait_timeout_while(guard, Duration::from_secs(5), |seen| !*seen)
            .unwrap();
        assert!(*guard, "R7-6: first enrichment request did not start");
    }

    // Toggle contact photos OFF -> ON -> OFF -> ON while enrichment #1 is still in flight!
    w.set_show_contact_photos(false, &ui);
    w.set_show_contact_photos(true, &ui);
    w.set_show_contact_photos(false, &ui);
    w.set_show_contact_photos(true, &ui);
    std::thread::sleep(Duration::from_millis(120));

    // Release the mock server and wait for evidence to persist.
    {
        let (lk, cv) = &*release;
        *lk.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while store.record(acct, "Mail", "m-r7-06").unwrap()["policyEvidenceVersion"].as_u64()
        != Some(crate::pictures::POLICY_EVIDENCE_VERSION)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "R7-6: first enrichment did not finish"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(
        header_hits.load(Ordering::SeqCst),
        1,
        "R7-6: toggling photos off/on while enrichment is in flight must NOT start a second fetch"
    );
}

/// Round-8 #2 (P1): Compose autocomplete enforces `compose_junk_addresses` and unsigned
/// `compose_source` restrictions EVEN when the address is also a saved contact with a
/// local/cached photo (asserts BOTH zero remote lookups AND zero cached/contact photos shown).
#[test]
fn r8_02_autocomplete_enforces_source_and_junk_restrictions_even_for_saved_contacts() {
    use slint::Model;
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [210, 80, 50]);
    let server_png = dir_png.clone();
    let local_b64 = base64::engine::general_purpose::STANDARD.encode(&dir_png);
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let server = MockServer::start(move |method, path, _| {
        if path == "/v1.0/users" || path.contains("/photo") {
            h.fetch_add(1, Ordering::SeqCst);
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r8-02"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r8-02/photos/96x96/$value" {
            return BinaryReply::ok("image/png", server_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r8-02";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // Save two Contacts WITH local photos so autocomplete marks them `avatar_eligible = true`!
    store
        .save_item(
            acct,
            "people",
            json!({
                "id": "c-junk-contact",
                "displayName": "Junk Contact",
                "emailAddresses": [{"address": "junkcontact@example.test"}],
                "photoPng": local_b64
            }),
        )
        .unwrap();
    store
        .save_item(
            acct,
            "people",
            json!({
                "id": "c-unsigned-contact",
                "displayName": "Unsigned Contact",
                "emailAddresses": [{"address": "unsignedcontact@example.test"}],
                "photoPng": local_b64
            }),
        )
        .unwrap();

    // 1. Junk message from `junkcontact@example.test`
    store
        .ingest(
            acct,
            "m-r8-02-junk",
            json!({
                "folder": "junkemail",
                "subject": "Junk from contact",
                "from": {"emailAddress": {"name": "Junk Contact", "address": "junkcontact@example.test"}},
                "receivedDateTime": "2026-06-12T10:00:00Z",
                "body": {"content": "Spam"},
                "internetMessageId": "<m-r8-02-junk@example.test>"
            }),
            &[],
        )
        .unwrap();

    // 2. Unsigned PathOnly Inbox message from `unsignedcontact@example.test`
    let mut m_unsigned = json!({
        "folder": "inbox",
        "subject": "Unsigned from contact",
        "from": {"emailAddress": {"name": "Unsigned Contact", "address": "unsignedcontact@example.test"}},
        "receivedDateTime": "2026-06-12T10:05:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-r8-02-unsigned@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_unsigned,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r8-02-unsigned", m_unsigned, &[]).unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    // Also pre-populate Workspace's in-memory UI cache with photos for both contacts!
    let cached_av = |name: &str, addr: &str| {
        ResolvedAvatar::with_photo(
            AvatarSource::ContactPhoto,
            decode_photo(&dir_png).unwrap(),
            name,
            addr,
        )
    };
    w.apply_avatar(acct, "junkcontact@example.test", cached_av("Junk Contact", "junkcontact@example.test"), &ui);
    w.apply_avatar(acct, "unsignedcontact@example.test", cached_av("Unsigned Contact", "unsignedcontact@example.test"), &ui);

    // (a) Reply to Junk -> type prefix in Cc -> autocomplete MUST show NO photo & make ZERO remote requests!
    let junk_entries = store.mail(acct, "junkemail", "", 0, false, false, &|| false).unwrap();
    w.present(junk_entries, accounts.clone(), vec![], (0, 0), &ui).unwrap();
    let rec_j = store.record(acct, "Mail", "m-r8-02-junk").unwrap();
    w.detail_arrived(u64::MAX, 0, rec_j, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    let _ = loader.take_observed_submissions();

    w.edit_field(1, "junkcon".into(), &ui);
    let items_j = store
        .autocomplete_people_with_eligibility(acct, "junkcon", 6)
        .unwrap();
    assert_eq!(items_j.len(), 1);
    assert!(items_j[0].2, "sanity: saved contact is normally avatar_eligible=true");
    w.set_autocomplete_with_eligibility(1, items_j, &ui);
    assert!(
        ui.get_autocomplete_items()
            .row_data(0)
            .is_some_and(|s| !s.has_avatar_photo),
        "R8-2 (P1): Cc autocomplete suggestion for junk-source saved contact must NOT show cached/contact photo"
    );
    let subs_j = loader.take_observed_submissions();
    assert!(
        subs_j
            .iter()
            .filter(|(_, a, _)| a == "junkcontact@example.test")
            .all(|(_, _, p)| !p.allows_photo()),
        "R8-2 (P1): Cc autocomplete must submit denied policy for junk-source contact; saw {subs_j:?}"
    );
    w.close_form(&ui);

    // (b) Reply to unsigned PathOnly -> type prefix in Cc -> autocomplete MUST show NO photo & make ZERO remote requests!
    let inbox_entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(inbox_entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec_u = store.record(acct, "Mail", "m-r8-02-unsigned").unwrap();
    w.detail_arrived(u64::MAX, 0, rec_u, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    let _ = loader.take_observed_submissions();

    w.edit_field(1, "unsignedcon".into(), &ui);
    let items_u = store
        .autocomplete_people_with_eligibility(acct, "unsignedcon", 6)
        .unwrap();
    assert_eq!(items_u.len(), 1);
    assert!(items_u[0].2);
    w.set_autocomplete_with_eligibility(1, items_u, &ui);
    assert!(
        ui.get_autocomplete_items()
            .row_data(0)
            .is_some_and(|s| !s.has_avatar_photo),
        "R8-2 (P1): Cc autocomplete suggestion for unsigned-source saved contact must NOT show cached/contact photo"
    );
    let subs_u = loader.take_observed_submissions();
    assert!(
        subs_u
            .iter()
            .filter(|(_, a, _)| a == "unsignedcontact@example.test")
            .all(|(_, _, p)| !p.allows_photo()),
        "R8-2 (P1): Cc autocomplete must submit denied policy for unsigned-source contact; saw {subs_u:?}"
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "R8-2 (P1): gated mock server must see ZERO remote lookups"
    );
}

/// Round-8 #3 (P1): Picking an avatar-ineligible autocomplete suggestion (`avatar_eligible=false`,
/// e.g. unsigned recent sender) preserves its restriction across chip rendering, field moves,
/// and saving/reopening the draft (`avatarProvenance["ineligible"]`). Asserts BOTH zero remote
/// lookups AND zero cached photos shown.
#[test]
fn r8_03_picking_ineligible_autocomplete_suggestion_preserves_restriction_across_draft_reopen() {
    use slint::Model;
    ensure_headless_slint();
    let dir_png = solid_png(64, 64, [180, 90, 220]);
    let server_png = dir_png.clone();
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let server = MockServer::start(move |method, path, _| {
        if path == "/v1.0/users" || path.contains("/photo") {
            h.fetch_add(1, Ordering::SeqCst);
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r8-03"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r8-03/photos/96x96/$value" {
            return BinaryReply::ok("image/png", server_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r8-03";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // Recent unsigned PathOnly sender (NOT in Contacts -> `avatar_eligible = false`).
    let mut m_recent = json!({
        "folder": "inbox",
        "subject": "Recent unsigned",
        "from": {"emailAddress": {"name": "Recent Unsigned", "address": "recent-unsigned@example.test"}},
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-r8-03@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_recent,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r8-03", m_recent, &[]).unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    // Pre-cache a photo in Workspace UI cache to verify zero cached photos leak!
    w.apply_avatar(
        acct,
        "recent-unsigned@example.test",
        ResolvedAvatar::with_photo(
            AvatarSource::DirectoryPhoto,
            decode_photo(&dir_png).unwrap(),
            "Recent Unsigned",
            "recent-unsigned@example.test",
        ),
        &ui,
    );

    let _ = w.command("Compose", &ui).unwrap();
    w.edit_field(0, "recent-un".into(), &ui);
    let items = store
        .autocomplete_people_with_eligibility(acct, "recent-un", 6)
        .unwrap();
    assert_eq!(items.len(), 1);
    assert!(!items[0].2, "sanity: unsigned recent sender must be avatar_eligible=false");
    w.set_autocomplete_with_eligibility(0, items, &ui);
    assert!(
        ui.get_autocomplete_items()
            .row_data(0)
            .is_some_and(|s| !s.has_avatar_photo),
        "R8-3 (P1): ineligible suggestion must not show cached photo"
    );
    let _ = loader.take_observed_submissions();

    // Pick the ineligible suggestion -> chip MUST stay denied (0 hits & 0 cached photos)!
    w.pick_autocomplete(0, "recent-unsigned@example.test", &ui);
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R8-3 (P1): picked ineligible suggestion must NOT become a trusted chip showing cached photo"
    );
    let subs_pick = loader.take_observed_submissions();
    assert!(
        subs_pick
            .iter()
            .filter(|(_, a, _)| a == "recent-unsigned@example.test")
            .all(|(_, _, p)| !p.allows_photo()),
        "R8-3 (P1): picking ineligible suggestion must NOT submit allowing policy; saw {subs_pick:?}"
    );

    // Save draft -> close -> reopen via Drafts Edit -> restriction MUST survive!
    let draft_job = w.submit("Save draft", &ui).unwrap().expect("draft job");
    let saved = crate::jobs::execute(&store, acct, draft_job).unwrap();
    let draft_id = saved["id"].as_str().unwrap().to_owned();
    w.close_form(&ui);

    w.section = "Drafts".into();
    let draft_rec = store.record(acct, "drafts", &draft_id).unwrap();
    assert!(
        draft_rec["avatarProvenance"]["ineligible"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v == "recent-unsigned@example.test")),
        "R8-3 (P1): saved draft must persist ineligible autocomplete address in avatarProvenance"
    );
    w.present(
        vec![crate::store::Entry {
            id: draft_id,
            title: "".into(),
            subtitle: "recent-unsigned@example.test".into(),
            ..Default::default()
        }],
        accounts,
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    w.detail_arrived(u64::MAX, 0, draft_rec, &ui).unwrap();
    let _ = loader.take_observed_submissions();

    let _ = w.command("Edit", &ui).unwrap();
    let subs_reopen = loader.take_observed_submissions();
    assert!(
        subs_reopen
            .iter()
            .filter(|(_, a, _)| a == "recent-unsigned@example.test")
            .all(|(_, _, p)| !p.allows_photo()),
        "R8-3 (P1): reopened draft must restore ineligible restriction before first avatar request; saw {subs_reopen:?}"
    );
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R8-3 (P1): reopened draft chip must NOT show cached photo"
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "R8-3 (P1): gated mock server must see ZERO remote lookups across pick, save, and reopen"
    );
}

/// Round-8 #4 (P2): `POLICY_INFLIGHT` includes `generation`, so opening M (slow Graph),
/// switching to N, and reopening M starts a fresh enrichment for M's new generation and
/// settles M cleanly instead of getting stuck forever.
#[test]
fn r8_04_reopening_message_while_prior_enrichment_slow_still_settles() {
    ensure_headless_slint();
    let _pool_lock = crate::pictures::lock_policy_fetch_pool_for_test();
    struct GateGuard(Arc<(Mutex<bool>, Condvar)>);
    impl Drop for GateGuard {
        fn drop(&mut self) {
            let (lk, cv) = &*self.0;
            *lk.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }
    }
    let dir_png = solid_png(64, 64, [30, 175, 95]);
    let m_hits = Arc::new(AtomicUsize::new(0));
    let mh = m_hits.clone();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let _gate_guard = GateGuard(gate.clone());
    let g = gate.clone();
    let arrived = Arc::new((Mutex::new(0usize), Condvar::new()));
    let arr = arrived.clone();
    let png_clone = dir_png.clone();
    let server = MockServer::start(move |method, path, _| {
        if path == "/v1.0/me/messages/r-r8-m" {
            let n = mh.fetch_add(1, Ordering::SeqCst) + 1;
            {
                let (lk, cv) = &*arr;
                *lk.lock().unwrap() = n;
                cv.notify_all();
            }
            {
                let (lk, cv) = &*g;
                let guard = lk.lock().unwrap();
                let _ = cv.wait_timeout_while(guard, Duration::from_secs(5), |open| !*open);
            }
            return BinaryReply::json_ok(json!({
                "id": "r-r8-m",
                "internetMessageHeaders": [
                    {
                        "name": "Authentication-Results",
                        "value": "outlook.com; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                    }
                ]
            }));
        }
        if path == "/v1.0/users" {
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r8-m"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r8-m/photos/96x96/$value" {
            return BinaryReply::ok("image/png", png_clone.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let (settle_rx, _sink_guard) =
        crate::pictures::install_policy_settlement_sink_for_test(&store);
    let acct = "r8-04";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // Message M (un-enriched -> triggers slow Graph header fetch) and message N (already enriched).
    store
        .ingest(
            acct,
            "m-r8-m",
            json!({
                "folder": "inbox",
                "remote": "r-r8-m",
                "subject": "Message M",
                "from": {"emailAddress": {"name": "Mona", "address": "mona@example.test"}},
                "receivedDateTime": "2026-06-12T10:05:00Z",
                "body": {"content": "Slow headers"},
                "internetMessageId": "<m-r8-m@example.test>"
            }),
            &[],
        )
        .unwrap();
    let mut m_n = json!({
        "folder": "inbox",
        "remote": "r-r8-n",
        "subject": "Message N",
        "from": {"emailAddress": {"name": "Omar", "address": "omar@example.test"}},
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Already enriched"},
        "internetMessageId": "<m-r8-n@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_n,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
        )],
    );
    store.ingest(acct, "m-r8-n", m_n, &[]).unwrap();

    let delivered: Arc<Mutex<Vec<(String, String, ResolvedAvatar, i64, u64, u64, u64, bool)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let del = delivered.clone();
    let loader = Arc::new(AvatarLoader::new_stamped(
        store.clone(),
        true,
        move |a, addr, av, ts, g, pv, pr, evict| {
            del.lock().unwrap().push((a, addr, av, ts, g, pv, pr, evict));
        },
    ));
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries.clone(), accounts, vec![], (0, 0), &ui).unwrap();

    let idx_m = entries.iter().position(|e| e.id == "m-r8-m").unwrap();
    let idx_n = entries.iter().position(|e| e.id == "m-r8-n").unwrap();
    let rec_m = store.record(acct, "Mail", "m-r8-m").unwrap();
    let rec_n = store.record(acct, "Mail", "m-r8-n").unwrap();

    // 1. Open M (generation G1) -> first enrichment hits mock barrier.
    w.pick(idx_m, &ui).unwrap();
    let gen1 = w.reader.detail_generation();
    w.detail_arrived(u64::MAX, idx_m, rec_m.clone(), &ui).unwrap();
    {
        let (lk, cv) = &*arrived;
        let guard = lk.lock().unwrap();
        let (guard, _) = cv
            .wait_timeout_while(guard, Duration::from_secs(5), |n| *n < 1)
            .unwrap();
        assert!(*guard >= 1, "R8-4: first enrichment for M did not reach mock");
    }

    // 2. Switch to N (generation G2), then immediately reopen M (generation G3) while G1 is STILL slow!
    w.pick(idx_n, &ui).unwrap();
    w.detail_arrived(u64::MAX, idx_n, rec_n, &ui).unwrap();
    w.pick(idx_m, &ui).unwrap();
    let gen3 = w.reader.detail_generation();
    assert!(gen3 > gen1);
    w.detail_arrived(u64::MAX, idx_m, rec_m, &ui).unwrap();

    // Reopened M MUST spawn a second enrichment for G3 (NOT refused by G1 in POLICY_INFLIGHT)!
    {
        let (lk, cv) = &*arrived;
        let guard = lk.lock().unwrap();
        let (guard, _) = cv
            .wait_timeout_while(guard, Duration::from_secs(5), |n| *n < 2)
            .unwrap();
        assert!(
            *guard >= 2,
            "R8-4: reopening M at new generation G3 must spawn a fresh enrichment while G1 is in flight"
        );
    }

    // 3. Release the mock barrier: stale G1 exits early on epoch mismatch, and G3 delivers
    // its settlement closure which settles M cleanly and fetches Mona's photo!
    {
        let (lk, cv) = &*gate;
        *lk.lock().unwrap() = true;
        cv.notify_all();
    }
    let settle = settle_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R8-4: expected settlement closure for reopened M (G3)");
    settle(&mut w, &ui);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    for (a, addr, av, ts, g, pv, pr, evict) in std::mem::take(&mut *delivered.lock().unwrap()) {
        w.apply_avatar_stamped(&a, &addr, av, ts, g, pv, pr, evict, &ui);
    }
    assert!(
        ui.get_reading_has_avatar_photo(),
        "R8-4: reopened M must settle and display Mona's DirectoryPhoto once mock releases"
    );
}

/// Round-8 #5 / Round-9 #7 (P2/P3): Compose autocomplete keyboard navigation in BOTH LTR (En)
/// and RTL (Ar) using production-equivalent callbacks (`handle_compose_field_change`,
/// `pick_autocomplete`, `dismiss-autocomplete` + `AutocompleteWorker`):
/// - Down/Up move highlight with accessible selection state while keeping focus in `To`;
/// - Typing right after arrowing lands in `To` and immediately resets selection/hides old rows
///   until delayed results arrive;
/// - Enter accepts the highlighted suggestion via real `Workspace::pick_autocomplete`;
/// - Reopening suggestions and pressing Escape dismisses them WITHOUT closing Compose.
#[test]
fn r8_05_compose_autocomplete_keyboard_navigation_ltr_and_rtl() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, Model,
    };
    use std::cell::RefCell;
    use std::rc::Rc;
    ensure_headless_slint();

    let sugs = vec![
        ("Alice One".to_owned(), "alice@example.test".to_owned()),
        ("Bob Two".to_owned(), "bob@example.test".to_owned()),
        ("Carol Three".to_owned(), "carol@example.test".to_owned()),
    ];

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _guard = crate::i18n::test_support::ScopedLang::new(lang);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "r8-05";
        store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();
        let accounts = store.accounts().unwrap();

        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1200.0, 900.0));

        let ws = Rc::new(RefCell::new(
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap(),
        ));
        let submitted_queries: Arc<Mutex<Vec<(i32, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let cleared_count = Arc::new(AtomicUsize::new(0));
        let ac_worker = Arc::new(AutocompleteWorker::new(
            store.clone(),
            Duration::from_secs(60),
            |_, _, _, _, _| {},
        ));

        // Production-equivalent callbacks: change-field, pick-autocomplete, dismiss-autocomplete.
        ui.on_change_field({
            let ws = ws.clone();
            let weak = ui.as_weak();
            let sq = submitted_queries.clone();
            let cc = cleared_count.clone();
            let worker = ac_worker.clone();
            move |i, v| {
                let Some(ui) = weak.upgrade() else { return };
                let idx = i.max(0) as usize;
                let query_job = ws.borrow_mut().handle_compose_field_change(idx, v, &ui);
                if let Some((a, q)) = query_job {
                    sq.lock().unwrap().push((i, q.clone()));
                    worker.submit(a, i, q);
                } else {
                    cc.fetch_add(1, Ordering::SeqCst);
                    worker.clear();
                }
            }
        });
        ui.on_pick_autocomplete({
            let ws = ws.clone();
            let weak = ui.as_weak();
            move |fi, addr| {
                if let Some(ui) = weak.upgrade() {
                    ws.borrow_mut().pick_autocomplete(fi.max(0) as usize, &addr, &ui);
                }
            }
        });
        ui.on_dismiss_autocomplete({
            let ws = ws.clone();
            let weak = ui.as_weak();
            let cc = cleared_count.clone();
            let worker = ac_worker.clone();
            move || {
                cc.fetch_add(1, Ordering::SeqCst);
                worker.clear();
                if let Some(ui) = weak.upgrade() {
                    ws.borrow_mut().set_autocomplete(-1, vec![], &ui);
                }
            }
        });

        let _ = ws.borrow_mut().command("Compose", &ui).unwrap();

        let click_control = |label: &str| {
            let mut controls: Vec<_> = ElementHandle::find_by_accessible_label(&ui, label)
                .map(|e| (e.absolute_position(), e.size()))
                .collect();
            controls.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
            let (pos, sz) = controls.last().copied().unwrap_or_else(|| {
                panic!("R8-5 ({lang:?}): missing control {label:?}");
            });
            let pt = LogicalPosition::new(pos.x + sz.width / 2.0, pos.y + sz.height / 2.0);
            ui.window().dispatch_event(WindowEvent::PointerPressed {
                position: pt,
                button: PointerEventButton::Left,
            });
            ui.window().dispatch_event(WindowEvent::PointerReleased {
                position: pt,
                button: PointerEventButton::Left,
            });
        };
        let send_key = |k: Key| {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: k.into() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: k.into() });
        };
        let type_str = |s: &str| {
            for ch in s.chars() {
                let t: slint::SharedString = ch.to_string().into();
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
                ui.window().dispatch_event(WindowEvent::KeyReleased { text: t });
            }
        };

        // 1. Focus To LineEdit and type "co" via real key events.
        let to_label = crate::i18n::tr_str("To");
        click_control(&to_label);
        assert!(ui.get_recipient_focused(), "R8-5 ({lang:?}): To must set recipient-focused");
        assert_eq!(ui.get_focused_recipient_field(), 0);
        type_str("co");
        assert_eq!(
            submitted_queries.lock().unwrap().last().cloned(),
            Some((0, "co".to_owned()))
        );
        ws.borrow_mut().set_autocomplete(0, sugs.clone(), &ui);

        let assert_selected = |expected: usize, items: &[(String, String)]| {
            assert_eq!(ui.get_autocomplete_index(), expected as i32);
            for (idx, (name, addr)) in items.iter().enumerate() {
                let lbl = format!("{name} {addr}");
                let row = ElementHandle::find_by_accessible_label(&ui, &lbl)
                    .next()
                    .unwrap_or_else(|| panic!("R8-5 ({lang:?}): missing suggestion row {lbl:?}"));
                assert_eq!(row.accessible_item_selectable(), Some(true));
                assert_eq!(row.accessible_item_index(), Some(idx));
                assert_eq!(row.accessible_item_count(), Some(items.len()));
                assert_eq!(
                    row.accessible_item_selected(),
                    Some(idx == expected),
                    "R8-5 ({lang:?}): expected row {expected} selected, checking row {idx}"
                );
            }
        };

        // 2. Arrow to row 2 (Carol), then type 'l' to prove focus stayed in To AND
        //    selection/old rows reset immediately while delayed results are in flight.
        assert_selected(0, &sugs);
        send_key(Key::DownArrow);
        assert_selected(1, &sugs);
        send_key(Key::DownArrow);
        assert_selected(2, &sugs);

        type_str("l");
        assert_eq!(
            submitted_queries.lock().unwrap().last().cloned(),
            Some((0, "col".to_owned())),
            "R8-5/R9-7 ({lang:?}): typing after arrowing must stay in To LineEdit"
        );
        assert_eq!(
            ui.get_autocomplete_index(),
            -1,
            "R9-7/R10-2 ({lang:?}): query change must clear highlight immediately while results are delayed"
        );
        assert!(
            ui.get_autocomplete_stale(),
            "R10-2 ({lang:?}): query change must mark existing rows stale instead of collapsing layout"
        );
        assert_eq!(ui.get_autocomplete_field(), 0);
        assert_eq!(ui.get_autocomplete_items().row_count(), 3);
        send_key(Key::Return);
        assert_eq!(
            ui.get_to_chips().row_count(),
            0,
            "R10-2 ({lang:?}): pressing Return while rows are stale must NOT pick an old suggestion"
        );

        // Deliver delayed results for "col": stale clears and selection resets cleanly to row 0.
        ws.borrow_mut().set_autocomplete(0, sugs.clone(), &ui);
        assert!(!ui.get_autocomplete_stale());
        assert_selected(0, &sugs);

        // 3. Down -> 1 -> 2, Up -> 1, Enter accepts Bob via real `Workspace::pick_autocomplete`.
        send_key(Key::DownArrow);
        send_key(Key::DownArrow);
        send_key(Key::UpArrow);
        assert_selected(1, &sugs);
        send_key(Key::Return);
        assert_eq!(
            ui.get_fields().row_data(0).unwrap().value.as_str(),
            "bob@example.test",
            "R8-5/R9-7 ({lang:?}): Enter must accept highlighted suggestion into To via production callback"
        );
        assert_eq!(ui.get_to_chips().row_count(), 1);
        assert_eq!(ui.get_to_chips().row_data(0).unwrap().address.as_str(), "bob@example.test");
        assert_eq!(ui.get_autocomplete_field(), -1);

        // 4. Reopen suggestions before testing Escape: Escape dismisses suggestions
        //    WITHOUT closing the Compose dialog and invalidates pending worker queries.
        send_key(Key::End);
        type_str(", al");
        assert_eq!(
            submitted_queries.lock().unwrap().last().cloned(),
            Some((0, "al".to_owned()))
        );
        let reopened = vec![("Alice One".to_owned(), "alice@example.test".to_owned())];
        ws.borrow_mut().set_autocomplete(0, reopened.clone(), &ui);
        assert_selected(0, &reopened);
        let gen_before_esc = ac_worker.current_gen();
        let cleared_before = cleared_count.load(Ordering::SeqCst);

        send_key(Key::Escape);
        assert!(
            cleared_count.load(Ordering::SeqCst) > cleared_before
                && ac_worker.current_gen() > gen_before_esc,
            "R8-5/R9-7 ({lang:?}): Escape must invoke dismiss-autocomplete and invalidate pending worker"
        );
        assert_eq!(ui.get_autocomplete_field(), -1);
        assert_eq!(ui.get_autocomplete_index(), -1);
        assert_eq!(ui.get_autocomplete_items().row_count(), 0);
        assert_eq!(
            ui.get_form().as_str(),
            "New message",
            "R8-5 ({lang:?}): Escape while autocomplete is open must NOT close Compose dialog"
        );
    }
}

/// Round-9 #1 (P1): Reopening a saved reply draft reconciles its saved `avatarProvenance`
/// against the current source record and verdict in BOTH directions. When a source saved as
/// `Signed` is later downgraded to `PathOnly`, `ForeignTenant`, `Unknown`, or picture-blocked,
/// reopening the draft — BOTH on a live workspace AND on a fresh workspace simulating a restart
/// (empty `message_verdicts`) — must deny photos (zero lookups and zero cached photos).
#[test]
fn r9_01_draft_restore_reconciles_obsolete_photo_permission_live_and_restart() {
    use slint::Model;
    ensure_headless_slint();

    let dir_png = solid_png(64, 64, [25, 120, 210]);
    let server_png = dir_png.clone();
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let qs = queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            qs.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r9-01"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r9-01/photos/96x96/$value" {
            return BinaryReply::ok("image/png", server_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r9-01";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    let signed_msg = |id: &str, addr: &str| {
        let mut m = json!({
            "folder": "inbox",
            "subject": format!("Signed {id}"),
            "from": {"emailAddress": {"name": "Alice", "address": addr}},
            "receivedDateTime": "2026-06-12T10:00:00Z",
            "body": {"content": "Hello"},
            "internetMessageId": format!("<{id}@example.test>")
        });
        crate::pictures::apply_policy_headers(
            &mut m,
            [(
                "Authentication-Results",
                "outlook.com; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test",
            )],
        );
        m
    };

    // Ingest 4 initially clean Signed source messages (one per downgrade mode).
    let cases = [
        ("m-r9-01-path", "alice-path@example.test"),
        ("m-r9-01-ft", "alice-ft@example.test"),
        ("m-r9-01-unk", "alice-unk@example.test"),
        ("m-r9-01-picblk", "alice-picblk@example.test"),
    ];
    for (mid, addr) in cases {
        store.ingest(acct, mid, signed_msg(mid, addr), &[]).unwrap();
    }

    let cached_av = |addr: &str| {
        ResolvedAvatar::with_photo(
            AvatarSource::DirectoryPhoto,
            decode_photo(&dir_png).unwrap(),
            "Alice",
            addr,
        )
    };

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);

    // Save reply drafts while every source is clean Signed (so saved avatarProvenance says allowed).
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries.clone(), accounts.clone(), vec![], (0, 0), &ui).unwrap();
    let mut draft_ids = Vec::new();
    for (mid, addr) in cases {
        let idx = entries.iter().position(|e| e.id == mid).unwrap();
        let rec = store.record(acct, "Mail", mid).unwrap();
        w.detail_arrived(u64::MAX, idx, rec, &ui).unwrap();
        let _ = w.command("Reply", &ui).unwrap();
        let draft_job = w.submit("Save draft", &ui).unwrap().expect("draft job");
        let saved = crate::jobs::execute(&store, acct, draft_job).unwrap();
        let did = saved["id"].as_str().unwrap().to_owned();
        let drec = store.record(acct, "drafts", &did).unwrap();
        assert_eq!(
            drec["avatarProvenance"]["source"]["policy"]["authorship"].as_str(),
            Some("signed"),
            "R9-1: precondition failed — draft for {mid} must save Signed provenance"
        );
        w.close_form(&ui);
        draft_ids.push((mid, addr, did));
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));
    queries.lock().unwrap().clear();

    // Now downgrade all 4 source messages in Store (replacing existing Mail records):
    // 1) PathOnly (dkim=none, spf=pass on relay)
    let mut m_path = json!({
        "folder": "inbox",
        "subject": "Signed m-r9-01-path",
        "from": {"emailAddress": {"name": "Alice", "address": "alice-path@example.test"}},
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Hello"},
        "internetMessageId": "<m-r9-01-path@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_path,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.delete_mail_record_for_test(acct, "m-r9-01-path").unwrap();
    store.ingest(acct, "m-r9-01-path", m_path, &[]).unwrap();

    // 2) ForeignTenant (cross-tenant relay)
    let mut m_ft = json!({
        "folder": "inbox",
        "subject": "Signed m-r9-01-ft",
        "from": {"emailAddress": {"name": "Alice", "address": "alice-ft@example.test"}},
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Hello"},
        "internetMessageId": "<m-r9-01-ft@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_ft,
        [
            (
                "Authentication-Results",
                "outlook.com; spf=pass smtp.mailfrom=other.test; dkim=none",
            ),
            ("X-OriginatorOrg", "other-tenant.onmicrosoft.com"),
        ],
    );
    store.delete_mail_record_for_test(acct, "m-r9-01-ft").unwrap();
    store.ingest(acct, "m-r9-01-ft", m_ft, &[]).unwrap();

    // 3) Unknown (no policyEvidenceVersion / un-enriched)
    store.delete_mail_record_for_test(acct, "m-r9-01-unk").unwrap();
    store
        .ingest(
            acct,
            "m-r9-01-unk",
            json!({
                "folder": "inbox",
                "subject": "Signed m-r9-01-unk",
                "from": {"emailAddress": {"name": "Alice", "address": "alice-unk@example.test"}},
                "receivedDateTime": "2026-06-12T10:00:00Z",
                "body": {"content": "Hello"},
                "internetMessageId": "<m-r9-01-unk@example.test>"
            }),
            &[],
        )
        .unwrap();

    // 4) Picture-blocked (explicit "Block pictures" persisted in Store)
    store
        .picture_permission(acct, "alice-picblk@example.test", Some(false))
        .unwrap();

    // Pre-seed Workspace UI cache on LIVE workspace to prove cached photos are also blocked.
    for &(_, addr, _) in &draft_ids {
        w.apply_avatar(acct, addr, cached_av(addr), &ui);
    }

    // (A) LIVE workspace reopen: all 4 downgraded sources MUST deny (0 lookups, 0 cached photos).
    w.section = "Drafts".into();
    for &(mid, addr, ref did) in &draft_ids {
        let drec = store.record(acct, "drafts", did).unwrap();
        w.present(
            vec![crate::store::Entry {
                id: did.clone(),
                title: format!("Re: Signed {mid}"),
                subtitle: addr.into(),
                ..Default::default()
            }],
            accounts.clone(),
            vec![],
            (0, 0),
            &ui,
        )
        .unwrap();
        w.detail_arrived(u64::MAX, 0, drec, &ui).unwrap();
        let _ = w.command("Edit", &ui).unwrap();
        assert!(
            ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
            "R9-1 (live): downgraded source {mid} ({addr}) must NOT display cached photo on draft reopen"
        );
        assert!(loader.wait_idle(Duration::from_secs(5)));
        w.close_form(&ui);
    }
    assert!(
        queries.lock().unwrap().is_empty(),
        "R9-1 (live): reopening drafts after source downgrade must make ZERO lookups; got {:?}",
        *queries.lock().unwrap()
    );

    // (B) FRESH workspace simulating restart (empty `message_verdicts`!):
    //     all 4 downgraded sources MUST still deny (0 lookups, 0 cached photos).
    let ui_fresh = crate::Desktop::new().unwrap();
    let mut w_fresh =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader_fresh = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w_fresh.set_avatars(loader_fresh.clone(), true, &ui_fresh);
    for &(_, addr, _) in &draft_ids {
        w_fresh.apply_avatar(acct, addr, cached_av(addr), &ui_fresh);
    }
    w_fresh.section = "Drafts".into();
    for &(mid, addr, ref did) in &draft_ids {
        let drec = store.record(acct, "drafts", did).unwrap();
        w_fresh
            .present(
                vec![crate::store::Entry {
                    id: did.clone(),
                    title: format!("Re: Signed {mid}"),
                    subtitle: addr.into(),
                    ..Default::default()
                }],
                accounts.clone(),
                vec![],
                (0, 0),
                &ui_fresh,
            )
            .unwrap();
        w_fresh.detail_arrived(u64::MAX, 0, drec, &ui_fresh).unwrap();
        let _ = w_fresh.command("Edit", &ui_fresh).unwrap();
        assert!(
            ui_fresh.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
            "R9-1 (restart): downgraded source {mid} ({addr}) must NOT display cached photo after restart"
        );
        assert!(loader_fresh.wait_idle(Duration::from_secs(5)));
        w_fresh.close_form(&ui_fresh);
    }
    assert!(
        queries.lock().unwrap().is_empty(),
        "R9-1 (restart): reopening drafts after restart must make ZERO lookups; got {:?}",
        *queries.lock().unwrap()
    );
}

/// Round-9 #2 (P2): Autocomplete keys (Up, Down, Enter, Escape) are ONLY captured when a
/// recipient field (`To`/`Cc`/`Bcc`) has focus (`recipient-focused == true`). Leaving To
/// for the Message body or Subject dismisses suggestions, invalidates pending queries,
/// lets Enter insert a newline in the body without picking a recipient, and lets Up/Down
/// pass through to Subject.
#[test]
fn r9_02_autocomplete_keys_not_captured_outside_recipient_fields() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, Model,
    };
    use std::cell::RefCell;
    use std::rc::Rc;
    ensure_headless_slint();
    let _en = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r9-02";
    store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();
    let accounts = store.accounts().unwrap();

    let ui = crate::Desktop::new().unwrap();
    crate::i18n::apply_ui_lang(&ui);
    ui.window().set_size(slint::LogicalSize::new(1200.0, 900.0));

    let ws = Rc::new(RefCell::new(
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap(),
    ));
    let ac_worker = Arc::new(AutocompleteWorker::new(
        store.clone(),
        Duration::from_secs(60),
        |_, _, _, _, _| {},
    ));
    let pick_count = Arc::new(AtomicUsize::new(0));
    ui.on_change_field({
        let ws = ws.clone();
        let weak = ui.as_weak();
        let worker = ac_worker.clone();
        move |i, v| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some((a, q)) = ws.borrow_mut().handle_compose_field_change(i.max(0) as usize, v, &ui) {
                worker.submit(a, i, q);
            } else {
                worker.clear();
            }
        }
    });
    ui.on_pick_autocomplete({
        let ws = ws.clone();
        let weak = ui.as_weak();
        let pc = pick_count.clone();
        move |fi, addr| {
            pc.fetch_add(1, Ordering::SeqCst);
            if let Some(ui) = weak.upgrade() {
                ws.borrow_mut().pick_autocomplete(fi.max(0) as usize, &addr, &ui);
            }
        }
    });
    ui.on_dismiss_autocomplete({
        let ws = ws.clone();
        let weak = ui.as_weak();
        let worker = ac_worker.clone();
        move || {
            worker.clear();
            if let Some(ui) = weak.upgrade() {
                ws.borrow_mut().set_autocomplete(-1, vec![], &ui);
            }
        }
    });

    let _ = ws.borrow_mut().command("Compose", &ui).unwrap();
    ui.set_form_height(820.0);

    let sugs = vec![
        ("Alice One".to_owned(), "alice@example.test".to_owned()),
        ("Bob Two".to_owned(), "bob@example.test".to_owned()),
        ("Carol Three".to_owned(), "carol@example.test".to_owned()),
    ];
    let click_label = |label: &str, near_top: bool| {
        let mut controls: Vec<_> = ElementHandle::find_by_accessible_label(&ui, label)
            .map(|e| (e.absolute_position(), e.size()))
            .collect();
        controls.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
        let (pos, sz) = controls.last().copied().unwrap_or_else(|| panic!("missing {label:?}"));
        let y = if near_top { pos.y + 12.0 } else { pos.y + sz.height / 2.0 };
        let pt = LogicalPosition::new(pos.x + sz.width / 2.0, y);
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: pt,
            button: PointerEventButton::Left,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: pt,
            button: PointerEventButton::Left,
        });
    };
    let send_key = |k: Key| {
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: k.into() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: k.into() });
    };
    let type_str = |s: &str| {
        for ch in s.chars() {
            let t: slint::SharedString = ch.to_string().into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: t });
        }
    };

    // 1. Focus To, type "col", open suggestions, then focus Message body and press Return.
    click_label("To", false);
    assert!(ui.get_recipient_focused());
    type_str("col");
    let gen_before_blur = ac_worker.current_gen();
    ws.borrow_mut().set_autocomplete(0, sugs.clone(), &ui);
    assert_eq!(ui.get_autocomplete_field(), 0);

    click_label("Message body", true);
    assert!(
        !ui.get_recipient_focused(),
        "R9-2: focusing Message body must clear recipient-focused"
    );
    assert_eq!(
        ui.get_autocomplete_field(),
        -1,
        "R9-2: focusing Message body must dismiss open suggestions"
    );
    assert!(
        ac_worker.current_gen() > gen_before_blur,
        "R9-2: leaving To must invalidate pending autocomplete queries"
    );

    // Even if suggestions were open while body is focused, Return must NOT pick and MUST insert '\n'.
    ws.borrow_mut().set_autocomplete(0, sugs.clone(), &ui);
    type_str("Hello");
    send_key(Key::Return);
    type_str("World");
    assert_eq!(
        pick_count.load(Ordering::SeqCst),
        0,
        "R9-2: pressing Return in Message body must NOT pick a recipient"
    );
    assert_eq!(
        ui.get_editor_body().as_str(),
        "Hello\nWorld",
        "R9-2: Message body must receive the newline from Return"
    );
    assert_eq!(
        ui.get_fields().row_data(0).unwrap().value.as_str(),
        "",
        "R9-2: To field model must remain unpicked (no half-typed recipient replaced)"
    );

    // 2. Repeat for Subject: focus To, open suggestions, focus Subject -> Up/Down/Return not captured,
    //    and typing into Subject (idx == 3) dismisses suggestions and invalidates pending worker.
    click_label("To", false);
    assert!(ui.get_recipient_focused());
    ws.borrow_mut().set_autocomplete(0, sugs.clone(), &ui);
    let gen_before_subj = ac_worker.current_gen();

    click_label("Subject", false);
    assert!(!ui.get_recipient_focused());
    assert_eq!(ui.get_autocomplete_field(), -1);
    assert!(ac_worker.current_gen() > gen_before_subj);

    // Force suggestions open while Subject has focus: assert after EACH key (Down, Up, Return)
    // that Subject never moves autocomplete_index and never picks a recipient, and that editing
    // Subject (on_change_field idx == 3) dismisses suggestions and bumps worker gen.
    ws.borrow_mut().set_autocomplete(0, sugs.clone(), &ui);
    assert_eq!(ui.get_autocomplete_index(), 0);
    send_key(Key::DownArrow);
    assert_eq!(
        ui.get_autocomplete_index(),
        0,
        "R9-2/R10-5: DownArrow in Subject must NOT move the autocomplete highlight"
    );
    send_key(Key::UpArrow);
    assert_eq!(
        ui.get_autocomplete_index(),
        0,
        "R9-2/R10-5: UpArrow in Subject must NOT move the autocomplete highlight"
    );
    send_key(Key::Return);
    assert_eq!(
        pick_count.load(Ordering::SeqCst),
        0,
        "R10-5: Return in Subject must NOT pick a recipient"
    );
    let gen_before_subj_edit = ac_worker.current_gen();
    type_str("Hi");
    assert_eq!(
        ui.get_autocomplete_field(),
        -1,
        "R9-2: editing Subject (idx >= 3) must dismiss suggestions"
    );
    assert!(
        ac_worker.current_gen() > gen_before_subj_edit,
        "R9-2: editing Subject (idx >= 3) must invalidate pending autocomplete queries"
    );
    assert_eq!(pick_count.load(Ordering::SeqCst), 0);

    // 3. Real pointer-click selection test: focus To, open suggestions, and click Carol's row.
    click_label("To", false);
    assert!(ui.get_recipient_focused());
    ws.borrow_mut().set_autocomplete(0, sugs, &ui);
    let carol_row = ElementHandle::find_by_accessible_label(&ui, "Carol Three carol@example.test")
        .next()
        .expect("R10-5: missing Carol suggestion row");
    let cpos = carol_row.absolute_position();
    let csz = carol_row.size();
    let cpt = LogicalPosition::new(cpos.x + csz.width / 2.0, cpos.y + csz.height / 2.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: cpt,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: cpt,
        button: PointerEventButton::Left,
    });
    assert_eq!(
        pick_count.load(Ordering::SeqCst),
        1,
        "R10-5: real pointer click on Carol's suggestion row must invoke pick-autocomplete"
    );
    assert_eq!(
        ui.get_fields().row_data(0).unwrap().value.as_str(),
        "carol@example.test",
        "R10-5: pointer click on Carol must populate To field"
    );
    assert_eq!(ui.get_to_chips().row_count(), 1);
    assert_eq!(ui.get_autocomplete_field(), -1);
}

/// Round-9 #3 (P2) + Round-11 (Astra P2-2 / Opus P3-4 / Astra P3): Changing the recipient query
/// clears the autocomplete highlight and marks stale rows disabled (`accessible-enabled: false`,
/// `accessible-description: tr("Updating suggestions")`) in BOTH English (LTR) and Arabic (RTL)
/// without collapsing the list or jumping layout, until delayed results arrive.
#[test]
fn r9_03_query_change_clears_highlight_and_hides_stale_rows_until_delayed_results() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, Model,
    };
    use std::cell::RefCell;
    use std::rc::Rc;
    ensure_headless_slint();

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "r9-03";
        store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();
        let accounts = store.accounts().unwrap();

        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1200.0, 900.0));

        let ws = Rc::new(RefCell::new(
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap(),
        ));
        let pending_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        ui.on_change_field({
            let ws = ws.clone();
            let weak = ui.as_weak();
            let pq = pending_queries.clone();
            move |i, v| {
                let Some(ui) = weak.upgrade() else { return };
                if let Some((_, q)) = ws.borrow_mut().handle_compose_field_change(i.max(0) as usize, v, &ui) {
                    pq.lock().unwrap().push(q);
                }
            }
        });
        ui.on_pick_autocomplete({
            let ws = ws.clone();
            let weak = ui.as_weak();
            move |fi, addr| {
                if let Some(ui) = weak.upgrade() {
                    ws.borrow_mut().pick_autocomplete(fi.max(0) as usize, &addr, &ui);
                }
            }
        });
        ui.on_dismiss_autocomplete({
            let ws = ws.clone();
            let weak = ui.as_weak();
            move || {
                if let Some(ui) = weak.upgrade() {
                    ws.borrow_mut().set_autocomplete(-1, vec![], &ui);
                }
            }
        });

        let _ = ws.borrow_mut().command("Compose", &ui).unwrap();

        let to_label = crate::i18n::tr_str("To");
        let mut to_controls: Vec<_> = ElementHandle::find_by_accessible_label(&ui, &to_label)
            .map(|e| (e.absolute_position(), e.size()))
            .collect();
        to_controls.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
        let (pos, sz) = to_controls.last().copied().expect("To LineEdit");
        let pt = LogicalPosition::new(pos.x + sz.width / 2.0, pos.y + sz.height / 2.0);
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: pt,
            button: PointerEventButton::Left,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: pt,
            button: PointerEventButton::Left,
        });

        let send_key = |k: Key| {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: k.into() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: k.into() });
        };
        let type_str = |s: &str| {
            for ch in s.chars() {
                let t: slint::SharedString = ch.to_string().into();
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
                ui.window().dispatch_event(WindowEvent::KeyReleased { text: t });
            }
        };

        type_str("col");
        ws.borrow_mut().set_autocomplete(
            0,
            vec![
                ("Alice One".into(), "alice@example.test".into()),
                ("Bob Two".into(), "bob@example.test".into()),
                ("Carol Three".into(), "carol@example.test".into()),
            ],
            &ui,
        );
        // Arrow to the 3rd suggestion (index 2 = Carol).
        send_key(Key::DownArrow);
        send_key(Key::DownArrow);
        assert_eq!(ui.get_autocomplete_index(), 2);

        let subj_label = crate::i18n::tr_str("Subject");
        let subject_y = || {
            let mut ctrls: Vec<_> = ElementHandle::find_by_accessible_label(&ui, &subj_label)
                .map(|e| e.absolute_position().y)
                .collect();
            ctrls.sort_by(|a, b| a.total_cmp(b));
            ctrls.last().copied().expect("Subject LineEdit")
        };
        let subj_y_before = subject_y();

        // Fresh Carol row is enabled and has no stale description.
        let carol_fresh =
            ElementHandle::find_by_accessible_label(&ui, "Carol Three carol@example.test")
                .next()
                .expect("fresh Carol row");
        assert_eq!(
            carol_fresh.accessible_enabled(),
            Some(true),
            "R11 ({lang:?}): fresh autocomplete row must be accessible-enabled"
        );
        assert_eq!(
            carol_fresh.accessible_description().as_deref().unwrap_or(""),
            "",
            "R11 ({lang:?}): fresh autocomplete row must have empty accessible-description"
        );

        // Type 'e' -> query changes to "cole" while new results are delayed.
        // Highlight clears & rows are marked stale WITHOUT collapsing the inline list (0px jump!).
        type_str("e");
        assert_eq!(pending_queries.lock().unwrap().last().map(String::as_str), Some("cole"));
        assert_eq!(
            ui.get_autocomplete_index(),
            -1,
            "R9-3/R10-2 ({lang:?}): highlight must clear immediately on query change"
        );
        assert!(
            ui.get_autocomplete_stale(),
            "R10-2 ({lang:?}): rows must be marked autocomplete-stale while delayed results are in flight"
        );
        assert_eq!(ui.get_autocomplete_field(), 0);
        assert_eq!(ui.get_autocomplete_items().row_count(), 3);
        let subj_y_stale = subject_y();
        assert!(
            (subj_y_stale - subj_y_before).abs() < 0.5,
            "R10-2 ({lang:?}): Subject field must NOT jump vertically across delayed autocomplete refresh (before={subj_y_before}, stale={subj_y_stale})"
        );

        // Arrow/Return/pointer click/a11y action during the delay MUST NOT highlight or pick stale Carol!
        send_key(Key::DownArrow);
        assert_eq!(
            ui.get_autocomplete_index(),
            -1,
            "R10-2 ({lang:?}): DownArrow must NOT re-highlight stale rows"
        );
        send_key(Key::Return);
        assert_eq!(
            ui.get_to_chips().row_count(),
            0,
            "R9-3/R10-2 ({lang:?}): pressing Return before delayed results arrive must NOT pick stale Carol"
        );
        let carol_stale = ElementHandle::find_by_accessible_label(&ui, "Carol Three carol@example.test")
            .next()
            .expect("R10-2: stale Carol row should stay rendered to preserve layout");
        assert_eq!(
            carol_stale.accessible_enabled(),
            Some(false),
            "R11 ({lang:?}): stale autocomplete row must set accessible-enabled=false for assistive tech"
        );
        assert_eq!(
            carol_stale.accessible_item_selectable(),
            Some(false),
            "R11 ({lang:?}): stale autocomplete row must not be selectable"
        );
        assert_eq!(
            carol_stale.accessible_description().as_deref().unwrap_or(""),
            "",
            "R12 P2-4 ({lang:?}): stale suggestion rows must NOT repeat 'Updating suggestions' per row"
        );
        let updating_lbl = crate::i18n::tr("Updating suggestions");
        let live_nodes: Vec<_> =
            ElementHandle::find_by_accessible_label(&ui, updating_lbl).collect();
        assert_eq!(
            live_nodes.len(),
            1,
            "R12 P2-4 ({lang:?}): stale autocomplete must expose ONE single live status element"
        );
        assert_eq!(
            live_nodes[0].accessible_live_region(),
            Some(i_slint_backend_testing::AccessibleLiveness::Polite),
            "R12 P2-4 ({lang:?}): Updating suggestions live status must be polite"
        );
        // Typing another character while already stale keeps the SAME single live status (no per-keystroke duplication).
        type_str("x");
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, updating_lbl).count(),
            1,
            "R12 P2-4 ({lang:?}): subsequent keystrokes while stale must keep a single live status"
        );
        carol_stale.invoke_accessible_default_action();
        assert_eq!(
            ui.get_to_chips().row_count(),
            0,
            "R11 ({lang:?}): a11y default action on stale row must NOT pick Carol"
        );
        let spos = carol_stale.absolute_position();
        let ssz = carol_stale.size();
        let spt = LogicalPosition::new(spos.x + ssz.width / 2.0, spos.y + ssz.height / 2.0);
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: spt,
            button: PointerEventButton::Left,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: spt,
            button: PointerEventButton::Left,
        });
        assert_eq!(
            ui.get_to_chips().row_count(),
            0,
            "R10-2 ({lang:?}): clicking a stale row before delayed results arrive must NOT pick Carol"
        );

        // Deliver delayed results for "colex": stale clears, live status clears, a11y re-enables, highlight resets to 0.
        ws.borrow_mut()
            .set_autocomplete(0, vec![("Cole Four".into(), "cole@example.test".into())], &ui);
        assert!(!ui.get_autocomplete_stale());
        assert_eq!(ui.get_autocomplete_index(), 0);
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, updating_lbl).count(),
            0,
            "R12 P2-4 ({lang:?}): fresh autocomplete results must clear the live status announcement"
        );
        let cole_fresh = ElementHandle::find_by_accessible_label(&ui, "Cole Four cole@example.test")
            .next()
            .expect("fresh Cole row");
        assert_eq!(
            cole_fresh.accessible_enabled(),
            Some(true),
            "R11 ({lang:?}): fresh autocomplete row must re-enable accessible-enabled=true"
        );
        send_key(Key::Return);
        assert_eq!(
            ui.get_fields().row_data(0).unwrap().value.as_str(),
            "cole@example.test",
            "R9-3 ({lang:?}): Return after delayed results arrive must pick Cole (new index 0)"
        );
    }
}

/// Round-9 #4 (P2): When all 4 global enrichment worker slots are saturated by slow requests,
/// opening a 5th message queues its latest valid generation and launches it automatically
/// as soon as a slot frees up so the current message still settles and loads its photo.
#[test]
fn r9_04_enrichment_saturation_retries_current_generation_when_slot_frees() {
    ensure_headless_slint();
    let _pool_lock = crate::pictures::lock_policy_fetch_pool_for_test();
    struct GateGuard(Arc<(Mutex<bool>, Condvar)>);
    impl Drop for GateGuard {
        fn drop(&mut self) {
            let (lk, cv) = &*self.0;
            *lk.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }
    }
    let dir_png = solid_png(64, 64, [45, 165, 115]);
    let png_clone = dir_png.clone();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let _gate_guard = GateGuard(gate.clone());
    let g = gate.clone();
    let slow_arrived = Arc::new((Mutex::new(0usize), Condvar::new()));
    let arr = slow_arrived.clone();
    let m5_hits = Arc::new(AtomicUsize::new(0));
    let m5h = m5_hits.clone();

    let server = MockServer::start(move |method, path, _| {
        if path.starts_with("/v1.0/me/messages/r-r9-sat-") {
            if path == "/v1.0/me/messages/r-r9-sat-5" {
                m5h.fetch_add(1, Ordering::SeqCst);
            } else {
                {
                    let (lk, cv) = &*arr;
                    *lk.lock().unwrap() += 1;
                    cv.notify_all();
                }
                let (lk, cv) = &*g;
                let guard = lk.lock().unwrap();
                let _ = cv.wait_timeout_while(guard, Duration::from_secs(10), |open| !*open);
            }
            return BinaryReply::json_ok(json!({
                "id": path.rsplit('/').next().unwrap_or("r-r9-sat-5"),
                "internetMessageHeaders": [
                    {
                        "name": "Authentication-Results",
                        "value": "outlook.com; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"
                    }
                ]
            }));
        }
        if path == "/v1.0/users" {
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r9-sat-5"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r9-sat-5/photos/96x96/$value" {
            return BinaryReply::ok("image/png", png_clone.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let (settle_rx, _sink_guard) =
        crate::pictures::install_policy_settlement_sink_for_test(&store);
    let acct = "r9-04";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    for i in 1..=5 {
        store
            .ingest(
                acct,
                &format!("m-r9-sat-{i}"),
                json!({
                    "folder": "inbox",
                    "remote": format!("r-r9-sat-{i}"),
                    "subject": format!("Sat {i}"),
                    "from": {"emailAddress": {"name": format!("User {i}"), "address": format!("user{i}@example.test")}},
                    "receivedDateTime": format!("2026-06-12T10:0{i}:00Z"),
                    "body": {"content": "Slow headers"},
                    "internetMessageId": format!("<m-r9-sat-{i}@example.test>")
                }),
                &[],
            )
            .unwrap();
    }

    let delivered: Arc<Mutex<Vec<(String, String, ResolvedAvatar, i64, u64, u64, u64, bool)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let del = delivered.clone();
    let loader = Arc::new(AvatarLoader::new_stamped(
        store.clone(),
        true,
        move |a, addr, av, ts, g, pv, pr, evict| {
            del.lock().unwrap().push((a, addr, av, ts, g, pv, pr, evict));
        },
    ));
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries.clone(), accounts.clone(), vec![], (0, 0), &ui).unwrap();

    // 1. Saturate all 4 global slots with slow messages 1..=4, waiting for each worker to
    //    enter the HTTP mock. Each message is open in a window of its own: opening the next one
    //    in the same window would cancel the worker of the one before, and free its slot.
    let mut holders = Vec::with_capacity(4);
    for i in 1..=4 {
        let mid = format!("m-r9-sat-{i}");
        let idx = entries.iter().position(|e| e.id == mid).unwrap();
        let rec = store.record(acct, "Mail", &mid).unwrap();
        let holder_ui = crate::Desktop::new().unwrap();
        let mut holder =
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone())
                .unwrap();
        // The headers are only fetched for contact photos. The loader of `w` keeps to its list.
        let photos = AvatarLoader::new_stamped(store.clone(), true, |_, _, _, _, _, _, _, _| {});
        holder.set_avatars(Arc::new(photos), true, &holder_ui);
        holder
            .present(
                entries.clone(),
                accounts.clone(),
                vec![],
                (0, 0),
                &holder_ui,
            )
            .unwrap();
        holder.pick(idx, &holder_ui).unwrap();
        holder
            .detail_arrived(u64::MAX, idx, rec, &holder_ui)
            .unwrap();
        holders.push((holder, holder_ui));
        let (lk, cv) = &*slow_arrived;
        let guard = lk.lock().unwrap();
        let (guard, _) = cv
            .wait_timeout_while(guard, Duration::from_secs(5), |n| *n < i)
            .unwrap();
        assert_eq!(
            *guard, i,
            "R9-4: expected slow worker {i} to reach mock barrier and hold a global slot"
        );
    }

    // 2. Open message 5 while all 4 slots are saturated: it must queue (not bypass the 4-slot cap).
    let idx5 = entries.iter().position(|e| e.id == "m-r9-sat-5").unwrap();
    let rec5 = store.record(acct, "Mail", "m-r9-sat-5").unwrap();
    w.pick(idx5, &ui).unwrap();
    w.detail_arrived(u64::MAX, idx5, rec5, &ui).unwrap();
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(
        m5_hits.load(Ordering::SeqCst),
        0,
        "R9-4: message 5 must stay queued while all 4 slots are held"
    );

    // 3. Release the 4 slow slots: queued message 5 MUST launch automatically, settle, and show photo!
    //    The 4 windows close first, so that their workers settle nothing when they go on.
    drop(holders);
    {
        let (lk, cv) = &*gate;
        *lk.lock().unwrap() = true;
        cv.notify_all();
    }
    let settle = settle_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R9-4: queued message 5 must run and deliver settlement once a slot frees up");
    settle(&mut w, &ui);
    assert_eq!(m5_hits.load(Ordering::SeqCst), 1);
    assert!(loader.wait_idle(Duration::from_secs(5)));
    for (a, addr, av, ts, g, pv, pr, evict) in std::mem::take(&mut *delivered.lock().unwrap()) {
        w.apply_avatar_stamped(&a, &addr, av, ts, g, pv, pr, evict, &ui);
    }
    assert!(
        ui.get_reading_has_avatar_photo(),
        "R9-4: current message 5 must settle and display its DirectoryPhoto after saturation clears"
    );
}

/// Round-9 #5 (P3): Replying from your own Sent or Drafts folder (where own mail has no auth
/// headers and therefore `AuthorshipVerdict::Unknown`) skips the source floor in BOTH chip and
/// autocomplete policies so colleagues' photos are still shown, while blocked senders stay denied.
#[test]
fn r9_05_replying_from_own_sent_or_drafts_shows_colleague_photos() {
    use slint::Model;
    ensure_headless_slint();

    let dir_png = solid_png(64, 64, [20, 140, 195]);
    let server_png = dir_png.clone();
    let server = MockServer::start(move |method, path, _| {
        if path == "/v1.0/users" {
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r9-05"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r9-05/photos/96x96/$value" {
            return BinaryReply::ok("image/png", server_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r9-05";
    let mut cfg = r4_work_outlook_cfg(acct, &server.url);
    cfg["folders"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "drafts", "name": "Drafts", "role": "drafts"}));
    store.save_config(acct, &cfg).unwrap();

    // Own Sent & Drafts messages with NO auth headers (so record_authorship == Unknown).
    store
        .ingest(
            acct,
            "m-r9-05-sent",
            json!({
                "folder": "sentitems",
                "subject": "Weekly sync",
                "from": {"emailAddress": {"name": "Me", "address": "me@example.test"}},
                "toRecipients": [
                    {"emailAddress": {"name": "Alice", "address": "alice@example.test"}}
                ],
                "receivedDateTime": "2026-06-12T10:00:00Z",
                "body": {"content": "See you at 2"},
                "internetMessageId": "<m-r9-05-sent@example.test>"
            }),
            &[],
        )
        .unwrap();
    store
        .ingest(
            acct,
            "m-r9-05-draft",
            json!({
                "folder": "drafts",
                "subject": "Draft note",
                "from": {"emailAddress": {"name": "Me", "address": "me@example.test"}},
                "toRecipients": [
                    {"emailAddress": {"name": "Alice", "address": "alice@example.test"}}
                ],
                "receivedDateTime": "2026-06-12T10:05:00Z",
                "body": {"content": "Draft body"},
                "internetMessageId": "<m-r9-05-draft@example.test>"
            }),
            &[],
        )
        .unwrap();

    let delivered: Arc<Mutex<Vec<(String, String, ResolvedAvatar, i64, u64, u64, u64, bool)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let del = delivered.clone();
    let loader = Arc::new(AvatarLoader::new_stamped(
        store.clone(),
        true,
        move |a, addr, av, ts, g, pv, pr, evict| {
            del.lock().unwrap().push((a, addr, av, ts, g, pv, pr, evict));
        },
    ));
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    let sent_entries = store
        .mail(acct, "sentitems", "", 0, false, false, &|| false)
        .unwrap();
    w.present(sent_entries, accounts.clone(), vec![], (0, 0), &ui).unwrap();
    let rec = store.record(acct, "Mail", "m-r9-05-sent").unwrap();
    w.detail_arrived(u64::MAX, 0, rec, &ui).unwrap();

    // Reply all from Sent -> Alice is prefilled in To; her photo MUST load (chip AND autocomplete).
    let _ = w.command("Reply all", &ui).unwrap();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    for (a, addr, av, ts, g, pv, pr, evict) in std::mem::take(&mut *delivered.lock().unwrap()) {
        w.apply_avatar_stamped(&a, &addr, av, ts, g, pv, pr, evict, &ui);
    }
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| c.has_avatar_photo),
        "R9-5: replying from own Sent folder must NOT hide colleague Alice's chip photo"
    );

    w.set_autocomplete(
        0,
        vec![("Alice".into(), "alice@example.test".into())],
        &ui,
    );
    assert!(
        ui.get_autocomplete_items()
            .row_data(0)
            .is_some_and(|s| s.has_avatar_photo),
        "R9-5: autocomplete while replying from own Sent folder must NOT hide colleague Alice's photo"
    );
    w.close_form(&ui);

    // Repeat for Drafts folder -> colleague Alice's photo MUST also remain allowed.
    let draft_entries = store
        .mail(acct, "drafts", "", 0, false, false, &|| false)
        .unwrap();
    w.present(draft_entries, accounts, vec![], (0, 0), &ui).unwrap();
    let rec_draft = store.record(acct, "Mail", "m-r9-05-draft").unwrap();
    w.detail_arrived(u64::MAX, 0, rec_draft, &ui).unwrap();
    let _ = w.command("Reply all", &ui).unwrap();
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| c.has_avatar_photo),
        "R9-5: replying from own Drafts folder must NOT hide colleague Alice's chip photo"
    );
}

/// Round-9 #6 (P3): `normalize_email` strips bidi controls and invisible format characters
/// and performs full Unicode lowercasing. Retyping a non-ASCII-case unsigned address and
/// retyping a bidi-wrapped Forward sender both stay denied (0 lookups and 0 cached photos).
#[test]
fn r9_06_normalize_email_non_ascii_case_and_bidi_forward_sender_stay_denied() {
    use slint::Model;
    ensure_headless_slint();

    // Unit assertions for `normalize_email`.
    assert_eq!(
        normalize_email("\u{202E}Alice@Example.Test\u{202C}"),
        "alice@example.test"
    );
    assert_eq!(
        normalize_email("\u{2066}<\u{200F}ÄLICE\u{200B}@EXAMPLE.TEST\u{200E}>\u{2069}"),
        "älice@example.test"
    );
    assert_eq!(normalize_email("ΜÜLLER@EXAMPLE.TEST"), "μüller@example.test");

    let dir_png = solid_png(64, 64, [185, 70, 50]);
    let server_png = dir_png.clone();
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let qs = queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            qs.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r9-06"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r9-06/photos/96x96/$value" {
            return BinaryReply::ok("image/png", server_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r9-06";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // 1. Unsigned message with non-ASCII uppercase address ("ÄLICE@example.test").
    let mut m_case = json!({
        "folder": "inbox",
        "subject": "Unicode case test",
        "from": {"emailAddress": {"name": "Älice", "address": "ÄLICE@example.test"}},
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-r9-06-case@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_case,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r9-06-case", m_case, &[]).unwrap();

    // 2. Unsigned message with bidi-wrapped sender for Forward ("\u{202E}bob@example.test\u{202C}").
    let mut m_bidi = json!({
        "folder": "inbox",
        "subject": "Bidi forward test",
        "from": {"emailAddress": {"name": "Bob", "address": "\u{202E}bob@example.test\u{202C}"}},
        "receivedDateTime": "2026-06-12T10:05:00Z",
        "body": {"content": "Hi"},
        "internetMessageId": "<m-r9-06-bidi@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_bidi,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r9-06-bidi", m_bidi, &[]).unwrap();

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    let cached_av = |name: &str, addr: &str| {
        ResolvedAvatar::with_photo(
            AvatarSource::DirectoryPhoto,
            decode_photo(&dir_png).unwrap(),
            name,
            addr,
        )
    };
    w.apply_avatar(acct, "älice@example.test", cached_av("Älice", "älice@example.test"), &ui);
    w.apply_avatar(acct, "bob@example.test", cached_av("Bob", "bob@example.test"), &ui);

    let entries = store.mail(acct, "inbox", "", 0, false, false, &|| false).unwrap();
    w.present(entries.clone(), accounts, vec![], (0, 0), &ui).unwrap();

    // (a) Reply to "ÄLICE@example.test", delete chip, and retype lowercase "älice@example.test".
    let idx_case = entries.iter().position(|e| e.id == "m-r9-06-case").unwrap();
    let rec_case = store.record(acct, "Mail", "m-r9-06-case").unwrap();
    w.detail_arrived(u64::MAX, idx_case, rec_case, &ui).unwrap();
    let _ = w.command("Reply", &ui).unwrap();
    w.edit_field(0, "".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.edit_field(0, "älice@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R9-6: retyped non-ASCII-case unsigned address 'älice@example.test' must stay denied"
    );
    w.close_form(&ui);

    // (b) Forward bidi-wrapped "\u{202E}bob@example.test\u{202C}", then type clean "bob@example.test".
    let idx_bidi = entries.iter().position(|e| e.id == "m-r9-06-bidi").unwrap();
    let rec_bidi = store.record(acct, "Mail", "m-r9-06-bidi").unwrap();
    w.detail_arrived(u64::MAX, idx_bidi, rec_bidi, &ui).unwrap();
    let _ = w.command("Forward", &ui).unwrap();
    w.edit_field(0, "bob@example.test".into(), &ui);
    w.note_compose_recipient_edited(0);
    w.refresh_recipient_chips(&ui);
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
        "R9-6: bidi-wrapped forward sender retyped as clean 'bob@example.test' must stay denied"
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R9-6: non-ASCII-case and bidi-wrapped denied senders must make ZERO lookups; got {:?}",
        *queries.lock().unwrap()
    );
}

/// Round-10 #1 (P1): Own-mail exemption MUST NOT apply to foreign messages dragged/filed into
/// `sentitems`, `drafts`, or a user-created folder named `"Sent"` (no server role), NOR to a
/// different sender on `own_domain`. Covers Reply, Reply all, and draft save -> restore (both
/// live workspace and fresh restart workspace): 0 lookups and 0 cached photos.
#[test]
fn r10_01_foreign_mail_in_sent_or_drafts_or_user_named_sent_stays_denied() {
    use slint::Model;
    ensure_headless_slint();

    let dir_png = solid_png(64, 64, [195, 50, 60]);
    let server_png = dir_png.clone();
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let qs = queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            qs.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r10-01"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r10-01/photos/96x96/$value" {
            return BinaryReply::ok("image/png", server_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r10-01";
    let mut cfg = r4_work_outlook_cfg(acct, &server.url);
    cfg["folders"].as_array_mut().unwrap().extend([
        json!({"id": "drafts", "name": "Drafts", "role": "drafts"}),
        // User-created top-level folder named "Sent" with NO server-assigned special-use role.
        json!({"id": "Sent", "name": "Sent", "role": ""}),
    ]);
    store.save_config(acct, &cfg).unwrap();

    // 1. Foreign PathOnly phish dragged into `sentitems`
    let mut m_sent_foreign = json!({
        "folder": "sentitems",
        "subject": "Phish in Sent",
        "from": {"emailAddress": {"name": "Attacker", "address": "x@attacker.test"}},
        "toRecipients": [{"emailAddress": {"name": "Me", "address": "me@example.test"}}],
        "receivedDateTime": "2026-06-12T10:00:00Z",
        "body": {"content": "Drag me to Sent"},
        "internetMessageId": "<m-r10-01-sent@attacker.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_sent_foreign,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.attacker.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r10-01-sent", m_sent_foreign, &[]).unwrap();

    // 2. Foreign unsigned message inside `drafts`
    store
        .ingest(
            acct,
            "m-r10-01-draft",
            json!({
                "folder": "drafts",
                "subject": "Phish in Drafts",
                "from": {"emailAddress": {"name": "Attacker Y", "address": "y@attacker.test"}},
                "toRecipients": [{"emailAddress": {"name": "Me", "address": "me@example.test"}}],
                "receivedDateTime": "2026-06-12T10:01:00Z",
                "body": {"content": "Unsigned draft phish"},
                "internetMessageId": "<m-r10-01-draft@attacker.test>"
            }),
            &[],
        )
        .unwrap();

    // 3. Foreign PathOnly phish filed by a Sieve/IMAP rule into a user-made folder named "Sent" (role == "")
    let mut m_usersent = json!({
        "folder": "Sent",
        "subject": "Filed by Sieve into custom Sent",
        "from": {"emailAddress": {"name": "Attacker Z", "address": "z@attacker.test"}},
        "toRecipients": [{"emailAddress": {"name": "Me", "address": "me@example.test"}}],
        "receivedDateTime": "2026-06-12T10:02:00Z",
        "body": {"content": "Custom Sent folder phish"},
        "internetMessageId": "<m-r10-01-usersent@attacker.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_usersent,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.attacker.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r10-01-usersent", m_usersent, &[]).unwrap();

    // 3b. Even own-From unsigned mail in a user-made "Sent" folder (role == "") must NOT get the role exemption
    store
        .ingest(
            acct,
            "m-r10-01-usersent-own",
            json!({
                "folder": "Sent",
                "subject": "Own From in custom Sent",
                "from": {"emailAddress": {"name": "Me", "address": "me@example.test"}},
                "toRecipients": [{"emailAddress": {"name": "Target W", "address": "w@attacker.test"}}],
                "receivedDateTime": "2026-06-12T10:02:30Z",
                "body": {"content": "No server role"},
                "internetMessageId": "<m-r10-01-usersent-own@example.test>"
            }),
            &[],
        )
        .unwrap();

    // 4. Different user on `own_domain` ("other@example.test", NOT an account alias) in `sentitems`
    let mut m_owndom = json!({
        "folder": "sentitems",
        "subject": "Same domain not me",
        "from": {"emailAddress": {"name": "Other Colleague", "address": "other@example.test"}},
        "toRecipients": [{"emailAddress": {"name": "Me", "address": "me@example.test"}}],
        "receivedDateTime": "2026-06-12T10:03:00Z",
        "body": {"content": "Not own address"},
        "internetMessageId": "<m-r10-01-owndom@example.test>"
    });
    crate::pictures::apply_policy_headers(
        &mut m_owndom,
        [(
            "Authentication-Results",
            "outlook.com; spf=pass smtp.mailfrom=relay.example.test; dkim=none",
        )],
    );
    store.ingest(acct, "m-r10-01-owndom", m_owndom, &[]).unwrap();

    let cached_av = |name: &str, addr: &str| {
        ResolvedAvatar::with_photo(
            AvatarSource::DirectoryPhoto,
            decode_photo(&dir_png).unwrap(),
            name,
            addr,
        )
    };

    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    for (name, addr) in [
        ("Attacker", "x@attacker.test"),
        ("Attacker Y", "y@attacker.test"),
        ("Attacker Z", "z@attacker.test"),
        ("Target W", "w@attacker.test"),
        ("Other Colleague", "other@example.test"),
    ] {
        w.apply_avatar(acct, addr, cached_av(name, addr), &ui);
    }

    let scenarios = [
        ("sentitems", "m-r10-01-sent", "x@attacker.test"),
        ("drafts", "m-r10-01-draft", "y@attacker.test"),
        ("Sent", "m-r10-01-usersent", "z@attacker.test"),
        ("sentitems", "m-r10-01-owndom", "other@example.test"),
    ];

    let mut saved_drafts: Vec<(&str, &str, String)> = Vec::new();
    for (folder, mid, target_addr) in scenarios {
        let entries = store.mail(acct, folder, "", 0, false, false, &|| false).unwrap();
        w.section = "Mail".into();
        w.present(entries.clone(), accounts.clone(), vec![], (0, 0), &ui).unwrap();
        let idx = entries.iter().position(|e| e.id == mid).unwrap();
        let rec = store.record(acct, "Mail", mid).unwrap();
        w.detail_arrived(u64::MAX, idx, rec, &ui).unwrap();

        for action in ["Reply", "Reply all"] {
            let _ = w.command(action, &ui).unwrap();
            assert!(
                ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
                "R10-1 ({action} on {mid} in {folder}): foreign/unverified message must NOT show cached photo"
            );
            w.set_autocomplete(0, vec![("Target".into(), target_addr.into())], &ui);
            assert!(
                ui.get_autocomplete_items()
                    .row_data(0)
                    .is_some_and(|s| !s.has_avatar_photo),
                "R10-1 ({action} autocomplete on {mid}): must NOT show cached photo"
            );
            if action == "Reply all" {
                let job = w.submit("Save draft", &ui).unwrap().expect("draft job");
                let saved = crate::jobs::execute(&store, acct, job).unwrap();
                let did = saved["id"].as_str().unwrap().to_owned();
                saved_drafts.push((mid, target_addr, did));
            }
            w.close_form(&ui);
        }
    }

    // Also verify Reply all on own-From unsigned message in custom "Sent" (role == "") stays denied.
    {
        let entries = store.mail(acct, "Sent", "", 0, false, false, &|| false).unwrap();
        w.section = "Mail".into();
        w.present(entries.clone(), accounts.clone(), vec![], (0, 0), &ui).unwrap();
        let idx = entries.iter().position(|e| e.id == "m-r10-01-usersent-own").unwrap();
        let rec = store.record(acct, "Mail", "m-r10-01-usersent-own").unwrap();
        w.detail_arrived(u64::MAX, idx, rec, &ui).unwrap();
        let _ = w.command("Reply all", &ui).unwrap();
        assert!(
            ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
            "R10-1: Reply all on user-named 'Sent' (empty server role) must NOT grant own-mail exemption"
        );
        w.set_autocomplete(0, vec![("Target W".into(), "w@attacker.test".into())], &ui);
        assert!(
            ui.get_autocomplete_items()
                .row_data(0)
                .is_some_and(|s| !s.has_avatar_photo),
            "R10-1: autocomplete on user-named 'Sent' (empty server role) must NOT show cached photo"
        );
        w.close_form(&ui);
    }

    // Reopen saved drafts on LIVE workspace AND on FRESH restart workspace -> 0 lookups & 0 cached photos!
    w.section = "Drafts".into();
    for &(mid, target_addr, ref did) in &saved_drafts {
        let drec = store.record(acct, "drafts", did).unwrap();
        w.present(
            vec![crate::store::Entry {
                id: did.clone(),
                title: format!("Re: {mid}"),
                subtitle: target_addr.into(),
                ..Default::default()
            }],
            accounts.clone(),
            vec![],
            (0, 0),
            &ui,
        )
        .unwrap();
        w.detail_arrived(u64::MAX, 0, drec, &ui).unwrap();
        let _ = w.command("Edit", &ui).unwrap();
        assert!(
            ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
            "R10-1 (live draft restore {mid}): must NOT loosen provenance or show cached photo"
        );
        w.close_form(&ui);
    }

    let ui_fresh = crate::Desktop::new().unwrap();
    let mut w_fresh =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap();
    let loader_fresh = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w_fresh.set_avatars(loader_fresh.clone(), true, &ui_fresh);
    for (name, addr) in [
        ("Attacker", "x@attacker.test"),
        ("Attacker Y", "y@attacker.test"),
        ("Target Z", "z@attacker.test"),
        ("Other Colleague", "other@example.test"),
    ] {
        w_fresh.apply_avatar(acct, addr, cached_av(name, addr), &ui_fresh);
    }
    w_fresh.section = "Drafts".into();
    for &(mid, target_addr, ref did) in &saved_drafts {
        let drec = store.record(acct, "drafts", did).unwrap();
        w_fresh
            .present(
                vec![crate::store::Entry {
                    id: did.clone(),
                    title: format!("Re: {mid}"),
                    subtitle: target_addr.into(),
                    ..Default::default()
                }],
                accounts.clone(),
                vec![],
                (0, 0),
                &ui_fresh,
            )
            .unwrap();
        w_fresh.detail_arrived(u64::MAX, 0, drec, &ui_fresh).unwrap();
        let _ = w_fresh.command("Edit", &ui_fresh).unwrap();
        assert!(
            ui_fresh.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
            "R10-1 (restart draft restore {mid}): must NOT loosen provenance or show cached photo"
        );
        w_fresh.close_form(&ui_fresh);
    }

    // Round-11 (Opus P2-1): Restored drafts MUST fail closed on persisted `ownFrom: true` when:
    // (a) the own alias was removed AND the source record was deleted (both live & restart), AND
    // (b) `avatarProvenance.source.account != acct` (account mismatch).
    {
        store
            .set_aliases(acct, &["alias-r10@example.test".to_owned()])
            .unwrap();
        let accts_with_alias = store.accounts().unwrap();
        store
            .ingest(
                acct,
                "m-r10-01-alias-own",
                json!({
                    "folder": "sentitems",
                    "subject": "Sent from own alias",
                    "from": {"emailAddress": {"name": "Me Alias", "address": "alias-r10@example.test"}},
                    "toRecipients": [{"emailAddress": {"name": "Alias Target", "address": "alias-target@attacker.test"}}],
                    "receivedDateTime": "2026-06-12T10:05:00Z",
                    "body": {"content": "Reply to this later"},
                    "internetMessageId": "<m-r10-01-alias-own@example.test>"
                }),
                &[],
            )
            .unwrap();
        let entries = store.mail(acct, "sentitems", "", 0, false, false, &|| false).unwrap();
        w.section = "Mail".into();
        w.present(entries.clone(), accts_with_alias.clone(), vec![], (0, 0), &ui).unwrap();
        let idx = entries.iter().position(|e| e.id == "m-r10-01-alias-own").unwrap();
        let rec = store.record(acct, "Mail", "m-r10-01-alias-own").unwrap();
        w.detail_arrived(u64::MAX, idx, rec, &ui).unwrap();
        let _ = w.command("Reply all", &ui).unwrap();
        let job = w.submit("Save draft", &ui).unwrap().expect("alias draft job");
        let saved = crate::jobs::execute(&store, acct, job).unwrap();
        let did_alias = saved["id"].as_str().unwrap().to_owned();
        w.close_form(&ui);
        // Clear any lookups made while the alias WAS legitimately own-From before testing revoked restore.
        assert!(loader.wait_idle(Duration::from_secs(5)));
        queries.lock().unwrap().clear();

        // Remove the alias AND delete the source record on disk.
        store.set_aliases(acct, &[]).unwrap();
        store.remove(acct, "Mail", "m-r10-01-alias-own").unwrap();
        let accts_no_alias = store.accounts().unwrap();

        let drec_deleted = store.record(acct, "drafts", &did_alias).unwrap();
        assert_eq!(
            drec_deleted["avatarProvenance"]["source"]["ownFrom"], true,
            "R11 P2-1 setup: saved draft must carry persisted ownFrom: true before restore"
        );
        // Also prepare an account-mismatch copy where source.account != acct and ownFrom == true.
        let mut drec_mismatch = drec_deleted.clone();
        drec_mismatch["avatarProvenance"]["source"]["account"] = json!("other-account");
        if let Some(arr) = drec_mismatch["avatarProvenance"]["prefilled"].as_array_mut() {
            for item in arr {
                item["sourceAccount"] = json!("other-account");
                item["ownFrom"] = json!(true);
            }
        }

        // Pre-seed cached photo on BOTH live and fresh workspaces to prove cached photos stay hidden.
        w.apply_avatar(
            acct,
            "alias-target@attacker.test",
            cached_av("Alias Target", "alias-target@attacker.test"),
            &ui,
        );
        w_fresh.apply_avatar(
            acct,
            "alias-target@attacker.test",
            cached_av("Alias Target", "alias-target@attacker.test"),
            &ui_fresh,
        );

        for (case_name, drec) in [
            ("alias-removed+source-deleted", drec_deleted),
            ("account-mismatch", drec_mismatch),
        ] {
            for (label, ws_ref, ui_ref) in [
                ("live", &mut w, &ui),
                ("restart", &mut w_fresh, &ui_fresh),
            ] {
                ws_ref.section = "Drafts".into();
                ws_ref
                    .present(
                        vec![crate::store::Entry {
                            id: did_alias.clone(),
                            title: "Re: Sent from own alias".into(),
                            subtitle: "alias-target@attacker.test".into(),
                            ..Default::default()
                        }],
                        accts_no_alias.clone(),
                        vec![],
                        (0, 0),
                        ui_ref,
                    )
                    .unwrap();
                ws_ref.detail_arrived(u64::MAX, 0, drec.clone(), ui_ref).unwrap();
                let _ = ws_ref.command("Edit", ui_ref).unwrap();
                assert!(
                    ui_ref.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
                    "R11 P2-1 ({case_name}, {label}): restored draft must fail closed (no cached photo)"
                );
                ws_ref.set_autocomplete(
                    0,
                    vec![("Alias Target".into(), "alias-target@attacker.test".into())],
                    ui_ref,
                );
                assert!(
                    ui_ref
                        .get_autocomplete_items()
                        .row_data(0)
                        .is_some_and(|s| !s.has_avatar_photo),
                    "R11 P2-1 ({case_name}, {label}): restored draft autocomplete must fail closed"
                );
                ws_ref.close_form(ui_ref);
            }
        }
    }

    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(loader_fresh.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R10-1/R11 P2-1: foreign/unverified/revoked drafts must trigger ZERO remote lookups; got {:?}",
        *queries.lock().unwrap()
    );
}

/// Round-10 #3 (P3): Format characters (`\u{200B}`, `\u{00AD}`) and ASCII-folding/compatibility
/// Unicode letters (`\u{212A}` Kelvin, `\u{212B}` Angstrom, `\u{2126}` Ohm) keep their stripped/
/// lowercased form for DENIAL matching, but fail `address_photo_eligible` so they can never
/// borrow another address's photo or trigger a lookup. Also verifies `Store::is_contact` uses
/// `normalize_email` and migrates legacy v1 contact-index rows cleanly to v2.
#[test]
fn r10_03_format_chars_and_ascii_folding_unicode_denied_and_contact_index_migrates() {
    use slint::Model;
    ensure_headless_slint();

    assert!(address_photo_eligible("alice@corp.test"));
    assert!(address_photo_eligible(" <Alice@Corp.Test> "));
    assert!(address_photo_eligible("ÄLICE@corp.test"));
    assert!(!address_photo_eligible("a\u{200B}lice@corp.test"));
    assert!(!address_photo_eligible("ali\u{00AD}ce@corp.test"));
    assert!(!address_photo_eligible("\u{202E}alice@corp.test\u{202C}"));
    assert!(!address_photo_eligible("\u{212A}ate@corp.test"));
    assert!(!address_photo_eligible("\u{212B}sa@corp.test"));
    assert!(!address_photo_eligible("\u{2126}mega@corp.test"));
    // Denial-matching canonical form still collides cleanly:
    assert_eq!(normalize_email("a\u{200B}lice@corp.test"), "alice@corp.test");
    assert_eq!(normalize_email("ali\u{00AD}ce@corp.test"), "alice@corp.test");
    assert_eq!(normalize_email("\u{212A}ate@corp.test"), "kate@corp.test");

    let dir_png = solid_png(64, 64, [35, 130, 190]);
    let server_png = dir_png.clone();
    let queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let qs = queries.clone();
    let server = MockServer::start(move |method, path, query| {
        if path == "/v1.0/users" {
            qs.lock().unwrap().push(query.to_owned());
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r10-03"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r10-03/photos/96x96/$value" {
            return BinaryReply::ok("image/png", server_png.clone());
        }
        BinaryReply::not_found()
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r10-03";
    store.save_config(acct, &r4_work_outlook_cfg(acct, &server.url)).unwrap();

    // 1. Contact-index v1 -> v2 migration & `Store::is_contact` normalization:
    store
        .save_item(
            acct,
            "people",
            json!({
                "id": "c-r10-mig",
                "displayName": "Älice Mig",
                "emailAddresses": [{"address": "<ÄLICE@corp.test>"}]
            }),
        )
        .unwrap();
    store.downgrade_contact_index_to_v1_for_test().unwrap();
    assert!(
        store.is_contact(acct, "älice@corp.test").unwrap(),
        "R10-3: Store::is_contact must migrate v1 contact index to v2 and match normalized address"
    );
    assert!(
        store.is_contact(acct, "<ÄLICE@corp.test>").unwrap(),
        "R10-3: Store::is_contact must match angle-bracketed/uppercase Unicode address via normalize_email"
    );

    // 2. Even when clean `alice@corp.test` and `kate@corp.test` have cached photos in Workspace,
    //    confusable format-char / ASCII-folding addresses must NEVER display those photos or fetch.
    let accounts = store.accounts().unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w =
        crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    w.set_avatars(loader.clone(), true, &ui);
    let cached_av = |name: &str, addr: &str| {
        ResolvedAvatar::with_photo(
            AvatarSource::DirectoryPhoto,
            decode_photo(&dir_png).unwrap(),
            name,
            addr,
        )
    };
    w.apply_avatar(acct, "alice@corp.test", cached_av("Alice", "alice@corp.test"), &ui);
    w.apply_avatar(acct, "kate@corp.test", cached_av("Kate", "kate@corp.test"), &ui);

    let _ = w.command("Compose", &ui).unwrap();
    for bad in [
        "a\u{200B}lice@corp.test",
        "ali\u{00AD}ce@corp.test",
        "\u{212A}ate@corp.test",
        "\u{212B}sa@corp.test",
        "\u{2126}mega@corp.test",
    ] {
        w.edit_field(0, bad.into(), &ui);
        w.refresh_recipient_chips(&ui);
        assert!(
            ui.get_to_chips().row_data(0).is_some_and(|c| !c.has_avatar_photo),
            "R10-3: confusable address {bad:?} must NOT borrow cached photo"
        );
    }
    // Clean `alice@corp.test` still displays her cached photo!
    w.edit_field(0, "alice@corp.test".into(), &ui);
    w.refresh_recipient_chips(&ui);
    assert!(
        ui.get_to_chips().row_data(0).is_some_and(|c| c.has_avatar_photo),
        "R10-3: clean alice@corp.test must still display her photo"
    );
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        queries.lock().unwrap().is_empty(),
        "R10-3: confusable addresses must trigger ZERO remote lookups; got {:?}",
        *queries.lock().unwrap()
    );
}

/// Round-10 #4 (P3) + Round-11 (Opus P3-5 / Astra P3): Recipient chip remove buttons are
/// keyboard-accessible in BOTH LTR (En) and RTL (Ar) across 4 wrapped chips (removing last,
/// middle, first, and only chip), expose `AccessibleRole::Button` + `"Remove {addr}"` directly
/// on the focused `FocusScope` with a `>= 24×24px` hit target, and return focus cleanly to `LineEdit`.
#[test]
fn r10_04_chip_removal_via_keyboard_tab_space_return_ltr_and_rtl() {
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};
    use slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, Model,
    };
    use std::cell::RefCell;
    use std::rc::Rc;
    ensure_headless_slint();

    let addrs = [
        "alice-very-long-recipient-name@example.test",
        "bob-very-long-recipient-name@example.test",
        "carol-very-long-recipient-name@example.test",
        "dave@example.test",
    ];

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _guard = crate::i18n::test_support::ScopedLang::new(lang);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "r10-04";
        store.save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9")).unwrap();
        let accounts = store.accounts().unwrap();

        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1200.0, 900.0));

        let ws = Rc::new(RefCell::new(
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap(),
        ));
        ui.on_remove_recipient({
            let ws = ws.clone();
            let weak = ui.as_weak();
            move |fi, addr| {
                if let Some(ui) = weak.upgrade() {
                    ws.borrow_mut().remove_recipient(fi.max(0) as usize, &addr, &ui);
                }
            }
        });
        ui.on_change_field({
            let ws = ws.clone();
            let weak = ui.as_weak();
            move |i, v| {
                if let Some(ui) = weak.upgrade() {
                    let _ = ws.borrow_mut().handle_compose_field_change(i.max(0) as usize, v, &ui);
                }
            }
        });

        let _ = ws.borrow_mut().command("Compose", &ui).unwrap();
        ws.borrow_mut().edit_field(0, addrs.join(", ").into(), &ui);
        ui.get_fields()
            .set_row_data(0, ws.borrow().fields[0].clone());
        ws.borrow().refresh_recipient_chips(&ui);
        assert_eq!(ui.get_to_chips().row_count(), 4);

        // Verify all 4 remove buttons expose Button role + localized "Remove {addr}" label + >= 24x24px hit target,
        // and that the 4 long chips actually wrap across at least 2 distinct rows!
        let mut distinct_rows: Vec<f32> = Vec::new();
        for addr in addrs {
            let rm_label = crate::i18n::tr1("Remove {}", &addr);
            let btn = ElementHandle::find_by_accessible_label(&ui, &rm_label)
                .next()
                .unwrap_or_else(|| panic!("R11 ({lang:?}): missing ChipRemoveButton {rm_label:?}"));
            assert_eq!(
                btn.accessible_role(),
                Some(AccessibleRole::Button),
                "R11 P3-5 ({lang:?}): focused ChipRemoveButton must expose Button role"
            );
            let bsz = btn.size();
            assert!(
                bsz.width >= 24.0 && bsz.height >= 24.0,
                "R11 P3-5 ({lang:?}): ChipRemoveButton hit target must be >= 24x24px (got {}x{})",
                bsz.width,
                bsz.height
            );
            let y = btn.absolute_position().y;
            if !distinct_rows.iter().any(|ry| (ry - y).abs() < 4.0) {
                distinct_rows.push(y);
            }
        }
        assert!(
            distinct_rows.len() >= 2,
            "R11 ({lang:?}): 4 long chips must wrap across >= 2 rows (got rows {distinct_rows:?})"
        );

        // Click To LineEdit to start with focus inside field 0.
        let to_label = crate::i18n::tr_str("To");
        let mut to_controls: Vec<_> = ElementHandle::find_by_accessible_label(&ui, &to_label)
            .map(|e| (e.absolute_position(), e.size()))
            .collect();
        to_controls.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
        let (pos, sz) = to_controls.last().copied().expect("To LineEdit");
        let pt = LogicalPosition::new(pos.x + sz.width / 2.0, pos.y + sz.height / 2.0);
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: pt,
            button: PointerEventButton::Left,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: pt,
            button: PointerEventButton::Left,
        });
        assert!(ui.get_recipient_focused());
        assert_eq!(ui.get_focused_recipient_field(), 0);

        let send_key = |k: Key| {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: k.into() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: k.into() });
        };
        let send_text = |s: &str| {
            let t: slint::SharedString = s.into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: t });
        };
        let chip_addrs = |ui: &crate::Desktop| -> Vec<String> {
            (0..ui.get_to_chips().row_count())
                .map(|i| ui.get_to_chips().row_data(i).unwrap().address.to_string())
                .collect()
        };

        // 1. Remove LAST chip (wrapped row 2: dave) via 1x Backtab + Space.
        send_key(Key::Backtab);
        assert!(!ui.get_recipient_focused(), "R10-4 ({lang:?}): Backtab must leave LineEdit for last chip");
        send_text(" ");
        assert_eq!(
            chip_addrs(&ui),
            vec![addrs[0], addrs[1], addrs[2]],
            "R11 ({lang:?}): Space must remove last wrapped chip (dave)"
        );
        assert!(
            ui.get_recipient_focused() && ui.get_focused_recipient_field() == 0,
            "R11 ({lang:?}): focus must return to To LineEdit after removing last chip"
        );

        // 2. Remove MIDDLE chip (bob, index 1 of 3) via 2x Backtab + Return.
        send_key(Key::Backtab);
        send_key(Key::Backtab);
        assert!(!ui.get_recipient_focused());
        send_key(Key::Return);
        assert_eq!(
            chip_addrs(&ui),
            vec![addrs[0], addrs[2]],
            "R11 ({lang:?}): Return must remove middle chip (bob)"
        );
        assert!(
            ui.get_recipient_focused() && ui.get_focused_recipient_field() == 0,
            "R11 ({lang:?}): focus must return to To LineEdit after removing middle chip"
        );

        // 3. Remove FIRST chip (alice, index 0 of 2) via 2x Backtab + Space.
        send_key(Key::Backtab);
        send_key(Key::Backtab);
        assert!(!ui.get_recipient_focused());
        send_text(" ");
        assert_eq!(
            chip_addrs(&ui),
            vec![addrs[2]],
            "R11 ({lang:?}): Space must remove first chip (alice)"
        );
        assert!(
            ui.get_recipient_focused() && ui.get_focused_recipient_field() == 0,
            "R11 ({lang:?}): focus must return to To LineEdit after removing first chip"
        );

        // 4. Remove ONLY remaining chip (carol) via 1x Backtab + Return.
        send_key(Key::Backtab);
        assert!(!ui.get_recipient_focused());
        send_key(Key::Return);
        assert_eq!(
            ui.get_to_chips().row_count(),
            0,
            "R11 ({lang:?}): Return must remove the only remaining chip (carol)"
        );
        assert!(
            ui.get_recipient_focused() && ui.get_focused_recipient_field() == 0,
            "R11 ({lang:?}): focus must return to To LineEdit after removing last remaining chip"
        );

        // Typing 'z' proves focus genuinely sits inside To LineEdit after chip removal.
        send_text("z");
        assert_eq!(
            ws.borrow().fields[0].value.as_str(),
            "z",
            "R10-4 ({lang:?}): typing after keyboard chip removal must land in To LineEdit"
        );
    }
}

/// Round-11 P1 (Astra) + P2-2 (Opus): Real IMAP folder discovery records role provenance
/// (`server` vs `name` vs `provider`). A user-created folder named `"Sent"` never gets the
/// `"sent"` role when another folder carries `\Sent`; servers without `SPECIAL-USE` mark
/// name-inferred `"Sent"` as `roleSource: "name"` and fail CLOSED on the own-mail exemption;
/// Graph and Proton well-known Sent (`roleSource: "provider"`) remain allowed for own From.
#[test]
fn r11_01_imap_folder_discovery_provenance_and_own_mail_exemption() {
    use crate::pictures::{is_own_mail_role, RoleSource};
    use slint::Model;
    ensure_headless_slint();

    let cert = crate::provider::fixtures::cert();

    // Case A: IMAP server WITH `\Sent` on "Sent Items" AND a user-created folder "Sent" (no flag).
    let state_with_su = Arc::new(Mutex::new(crate::provider::fixtures::ImapState {
        list_only: Some(vec![
            r#"(\HasNoChildren) "/" "INBOX""#.into(),
            r#"(\HasNoChildren \Sent) "/" "Sent Items""#.into(),
            r#"(\HasNoChildren) "/" "Sent""#.into(),
        ]),
        ..Default::default()
    }));
    let port_with_su = crate::provider::fixtures::imap(cert.server.clone(), state_with_su);
    let mut cfg_with_su = json!({
        "provider": "imap",
        "email": "me@example.test",
        "username": "me@example.test",
        "password": "fixture",
        "imapHost": "127.0.0.1",
        "imapPort": port_with_su,
        "imapTls": "STARTTLS",
        "smtpHost": "127.0.0.1",
        "smtpPort": "1",
        "smtpTls": "STARTTLS",
        "certificate": cert.pem,
        "testPinnedTls": true,
    });
    let mut conn_a = crate::provider::imap::open(&cfg_with_su).unwrap();
    let folders_a = crate::provider::imap::folders(&cfg_with_su, &mut conn_a).unwrap();
    let sent_items = folders_a.iter().find(|f| f["id"] == "Sent Items").unwrap();
    let user_sent = folders_a.iter().find(|f| f["id"] == "Sent").unwrap();
    assert_eq!(sent_items["role"], "sent");
    assert_eq!(sent_items["roleSource"], "server");
    assert_eq!(
        user_sent["role"], "",
        "R11 P1: user-created 'Sent' must NOT receive name-fallback role when 'Sent Items' carries \\Sent"
    );
    cfg_with_su["folders"] = json!(folders_a);

    // Case B: IMAP server WITHOUT SPECIAL-USE returning "INBOX" and "Sent" (no \Sent flag).
    let state_no_su = Arc::new(Mutex::new(crate::provider::fixtures::ImapState {
        list_only: Some(vec![
            r#"(\HasNoChildren) "/" "INBOX""#.into(),
            r#"(\HasNoChildren) "/" "Sent""#.into(),
        ]),
        ..Default::default()
    }));
    let port_no_su = crate::provider::fixtures::imap(cert.server.clone(), state_no_su);
    let mut cfg_no_su = json!({
        "provider": "imap",
        "email": "me@example.test",
        "username": "me@example.test",
        "password": "fixture",
        "imapHost": "127.0.0.1",
        "imapPort": port_no_su,
        "imapTls": "STARTTLS",
        "smtpHost": "127.0.0.1",
        "smtpPort": "1",
        "smtpTls": "STARTTLS",
        "certificate": cert.pem,
        "testPinnedTls": true,
    });
    let mut conn_b = crate::provider::imap::open(&cfg_no_su).unwrap();
    let folders_b = crate::provider::imap::folders(&cfg_no_su, &mut conn_b).unwrap();
    let inferred_sent = folders_b.iter().find(|f| f["id"] == "Sent").unwrap();
    assert_eq!(inferred_sent["role"], "sent");
    assert_eq!(
        inferred_sent["roleSource"], "name",
        "R11 P1: name-fallback Sent on server without SPECIAL-USE must record roleSource='name'"
    );
    cfg_no_su["folders"] = json!(folders_b);

    // Verify Store & Workspace fail closed on user folder "Sent" (Case A) and name-inferred "Sent" (Case B),
    // while allowing server-assigned "\Sent" ("Sent Items") and Graph/Proton provider well-known Sent.
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct_a = "r11-imap-su";
    let acct_b = "r11-imap-nosu";
    let acct_graph = "r11-graph";
    let acct_proton = "r11-proton";
    cfg_with_su["id"] = json!(acct_a);
    cfg_no_su["id"] = json!(acct_b);
    store.save_config(acct_a, &cfg_with_su).unwrap();
    store.save_config(acct_b, &cfg_no_su).unwrap();
    store
        .save_config(acct_graph, &r4_work_outlook_cfg(acct_graph, "http://127.0.0.1:9"))
        .unwrap();
    store
        .save_config(
            acct_proton,
            &json!({
                "id": acct_proton,
                "provider": "proton-native",
                "email": "me@proton.test",
                "folders": [
                    {"id": "0", "name": "Inbox", "role": "inbox", "roleSource": "provider"},
                    {"id": "7", "name": "Sent", "role": "sent", "roleSource": "provider"}
                ]
            }),
        )
        .unwrap();

    assert_eq!(store.folder_role_source(acct_a, "Sent Items").unwrap(), RoleSource::Server);
    assert_eq!(store.folder_role_source(acct_a, "Sent").unwrap(), RoleSource::NameInferred);
    assert_eq!(store.folder_role_source(acct_b, "Sent").unwrap(), RoleSource::NameInferred);
    assert_eq!(store.folder_role_source(acct_graph, "sentitems").unwrap(), RoleSource::Provider);
    assert_eq!(store.folder_role_source(acct_proton, "7").unwrap(), RoleSource::Provider);

    assert!(is_own_mail_role("sent", RoleSource::Server));
    assert!(is_own_mail_role("sent", RoleSource::Provider));
    assert!(!is_own_mail_role("sent", RoleSource::NameInferred));

    // End-to-end Workspace check: cached photo for recipient must be DENIED on Case A's user "Sent"
    // and Case B's name-inferred "Sent" (fail-closed), and ALLOWED on Case A's "\Sent" ("Sent Items")
    // and Graph/Proton well-known Sent.
    let dir_png = solid_png(64, 64, [20, 140, 210]);
    let cached_av = |name: &str, addr: &str| {
        ResolvedAvatar::with_photo(
            AvatarSource::DirectoryPhoto,
            decode_photo(&dir_png).unwrap(),
            name,
            addr,
        )
    };
    let check_reply_all = |acct: &str, folder: &str, from_addr: &str, expect_allowed: bool, tag: &str| {
        let mid = format!("m-{acct}-{folder}");
        store
            .ingest(
                acct,
                &mid,
                json!({
                    "folder": folder,
                    "subject": "Own mail provenance check",
                    "from": {"emailAddress": {"name": "Me", "address": from_addr}},
                    "toRecipients": [{"emailAddress": {"name": "Peer", "address": "peer@corp.test"}}],
                    "receivedDateTime": "2026-06-12T10:00:00Z",
                    "body": {"content": "Check"},
                    "internetMessageId": format!("<{mid}@example.test>")
                }),
                &[],
            )
            .unwrap();
        let all_accts = store.accounts().unwrap();
        let only: Vec<_> = all_accts.into_iter().filter(|a| a.id == acct).collect();
        let ui = crate::Desktop::new().unwrap();
        let mut w =
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), only.clone()).unwrap();
        let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
        w.set_avatars(loader.clone(), true, &ui);
        w.apply_avatar(acct, "peer@corp.test", cached_av("Peer", "peer@corp.test"), &ui);
        let entries = store.mail(acct, folder, "", 0, false, false, &|| false).unwrap();
        w.section = "Mail".into();
        w.present(entries.clone(), only, vec![], (0, 0), &ui).unwrap();
        let idx = entries.iter().position(|e| e.id == mid).unwrap();
        let rec = store.record(acct, "Mail", &mid).unwrap();
        w.detail_arrived(u64::MAX, idx, rec, &ui).unwrap();
        let _ = w.command("Reply all", &ui).unwrap();
        let shown = ui.get_to_chips().row_data(0).is_some_and(|c| c.has_avatar_photo);
        assert_eq!(
            shown, expect_allowed,
            "R11 P1 ({tag}): expected has_avatar_photo={expect_allowed}, got {shown}"
        );
        w.close_form(&ui);
    };

    check_reply_all(acct_a, "Sent", "me@example.test", false, "IMAP user folder Sent beside \\Sent");
    check_reply_all(acct_a, "Sent Items", "me@example.test", true, "IMAP server \\Sent folder");
    check_reply_all(acct_b, "Sent", "me@example.test", false, "IMAP no-SPECIAL-USE name-inferred Sent (fail closed)");
    check_reply_all(acct_graph, "sentitems", "me@example.test", true, "Graph provider well-known Sent");
    check_reply_all(acct_proton, "7", "me@proton.test", true, "Proton provider well-known Sent");
}

/// Round-11 Astra P2-3 + Opus P3-3: An ineligible stored contact address (`a\u{200B}lice@corp.test`)
/// can NEVER supply clean `alice@corp.test`'s photo (neither freshly saved nor after v2 -> v3
/// contact-index migration), and v3 migration prunes orphan `contact/*` index keys whose record
/// no longer exists while preserving live clean contacts.
#[test]
fn r11_03_ineligible_stored_contact_never_matches_clean_address_and_v3_migration_prunes_orphans() {
    use base64::Engine;
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r11-03";
    store
        .save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9"))
        .unwrap();

    let evil_png = solid_png(48, 48, [220, 40, 40]);
    let bob_png = solid_png(48, 48, [40, 180, 90]);
    let evil_b64 = base64::engine::general_purpose::STANDARD.encode(&evil_png);
    let bob_b64 = base64::engine::general_purpose::STANDARD.encode(&bob_png);

    // Save a contact whose stored address contains a zero-width space, plus a clean contact Bob.
    store
        .save_item(
            acct,
            "people",
            json!({
                "id": "c-zwsp-alice",
                "displayName": "Spoofed Alice",
                "emailAddresses": [{"address": "a\u{200B}lice@corp.test"}],
                "photoPng": evil_b64
            }),
        )
        .unwrap();
    store
        .save_item(
            acct,
            "people",
            json!({
                "id": "c-clean-bob",
                "displayName": "Clean Bob",
                "emailAddresses": [{"address": "bob@corp.test"}],
                "photoPng": bob_b64
            }),
        )
        .unwrap();

    // 1. Fresh save path: clean `alice@corp.test` must NOT match the ineligible stored contact.
    assert!(
        store.contact_for_email(acct, "alice@corp.test").unwrap().is_none(),
        "R11 P2-3: ineligible stored contact a\\u{{200B}}lice@corp.test must NOT match clean alice@corp.test"
    );
    assert!(
        !store.is_contact(acct, "alice@corp.test").unwrap(),
        "R11 P2-3: is_contact must return false for clean alice@corp.test when only ineligible address is stored"
    );
    assert!(
        !store.is_contact(acct, "a\u{200B}lice@corp.test").unwrap(),
        "R11 P2-3: is_contact must reject ineligible input address"
    );
    let out_fresh = resolve_avatar(
        &store,
        acct,
        "Alice",
        "alice@corp.test",
        1_700_000_000,
        &AvatarPolicy::trusted_surface(),
        None,
        &|| false,
    )
    .unwrap()
    .into_resolved("Alice", "alice@corp.test");
    assert_eq!(
        out_fresh.source,
        AvatarSource::Initials,
        "R11 P2-3: clean alice@corp.test must NOT receive photo from ineligible stored contact"
    );

    // 2. Migration path (v2 -> v3): plant a pre-v3 poisoned index entry for `c-zwsp-alice`
    //    under normalized `"alice@corp.test"` AND an orphan `contact/*` entry for a deleted
    //    contact `"ghost@corp.test"`. Re-running `ensure_contact_index` (v3) must strip BOTH
    //    while keeping live clean `"bob@corp.test"`.
    store
        .plant_stale_contact_index_v2_for_test(&[
            (acct, "alice@corp.test", "c-zwsp-alice"),
            (acct, "ghost@corp.test", "c-deleted-ghost"),
        ])
        .unwrap();
    assert!(
        !store.is_contact(acct, "alice@corp.test").unwrap(),
        "R11 P2-3/P3-3: v3 migration must strip pre-v3 poisoned key for ineligible stored address"
    );
    assert!(
        store.contact_for_email(acct, "alice@corp.test").unwrap().is_none(),
        "R11 P2-3/P3-3: contact_for_email after v3 migration must not match ineligible stored contact"
    );
    assert!(
        !store.is_contact(acct, "ghost@corp.test").unwrap(),
        "R11 P3-3: v3 migration must prune orphan contact/* key whose record no longer exists"
    );
    assert!(
        store.is_contact(acct, "bob@corp.test").unwrap(),
        "R11 P3-3: v3 migration must preserve live clean contact bob@corp.test"
    );
    let out_bob = resolve_avatar(
        &store,
        acct,
        "Bob",
        "bob@corp.test",
        1_700_000_000,
        &AvatarPolicy::trusted_surface(),
        None,
        &|| false,
    )
    .unwrap()
    .into_resolved("Bob", "bob@corp.test");
    assert_eq!(
        out_bob.source,
        AvatarSource::ContactPhoto,
        "R11 P3-3: live clean contact bob@corp.test must still resolve ContactPhoto after v3 migration"
    );
}

/// Round-11 Opus P3-1 + Round-12 P2-1/P2-2/P2-3 + Astra P3:
/// - `Toolbar.lookup("Aliases")` renders a proper icon + translated hint/accessible name
/// - Settings → Accounts rows expose the Aliases entry button
/// - Provider aliases appear read-only ("From Outlook") and cannot be deleted by the user
/// - Validation messages are localized in both EN and AR
/// - Keyboard navigation (`Backtab` + `Space`/`Return`) removes manual alias chips (including the
///   only chip) and restores focus cleanly to the alias input in both EN and AR.
#[test]
fn r11_04_aliases_editor_and_provider_alias_population() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, Model,
    };
    use std::cell::RefCell;
    use std::rc::Rc;
    ensure_headless_slint();

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "r11-04";
        store
            .save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9"))
            .unwrap();
        store
            .set_provider_aliases(
                acct,
                &[
                    "me@example.test".to_owned(),
                    "outlook-alias@example.test".to_owned(),
                    "bad\u{200B}@example.test".to_owned(),
                ],
                Some(1_700_000_000),
            )
            .unwrap();

        let accounts = store.accounts().unwrap();
        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1200.0, 900.0));

        // 1. Toolbar.lookup("Aliases") exposes a proper icon (not fallback more.svg) and localized hint.
        let toolbar = ui.global::<crate::Toolbar>();
        let alias_tool = toolbar.invoke_lookup("Aliases".into());
        let fallback_tool = toolbar.invoke_lookup("__nonexistent__".into());
        assert!(
            alias_tool.icon.size().width > 0 && alias_tool.icon != fallback_tool.icon,
            "R12 P2-2 ({lang:?}): Toolbar.lookup('Aliases') must return a dedicated icon"
        );
        assert_eq!(
            alias_tool.hint.as_str(),
            crate::i18n::tr("Aliases"),
            "R12 P2-2 ({lang:?}): Toolbar.lookup('Aliases') must return localized hint"
        );

        let ws = Rc::new(RefCell::new(
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts.clone()).unwrap(),
        ));
        let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
        ws.borrow_mut().set_avatars(loader, true, &ui);
        ui.on_add_alias({
            let ws = ws.clone();
            let weak = ui.as_weak();
            move |addr| {
                if let Some(ui) = weak.upgrade() {
                    let _ = ws.borrow_mut().add_alias(&addr, &ui);
                }
            }
        });
        ui.on_remove_alias({
            let ws = ws.clone();
            let weak = ui.as_weak();
            move |addr| {
                if let Some(ui) = weak.upgrade() {
                    ws.borrow_mut().remove_alias(&addr, &ui);
                }
            }
        });

        // 2. Settings → Accounts rows expose the Aliases entry button.
        ws.borrow_mut().section = "Settings".into();
        ws.borrow_mut().refresh(&ui).unwrap();
        let settings_alias_hint =
            crate::i18n::tr1("Aliases for {}", &crate::bidi::safe_address("me@example.test"));
        assert!(
            ElementHandle::find_by_accessible_label(&ui, &settings_alias_hint)
                .next()
                .is_some(),
            "R12 P2-2 ({lang:?}): Settings → Accounts row must expose '{settings_alias_hint}'"
        );

        // 3. Accounts toolbar renders the Aliases button with localized accessible label.
        let acct_entries = vec![crate::store::Entry {
            id: acct.into(),
            title: "me@example.test".into(),
            subtitle: "outlook".into(),
            ..Default::default()
        }];
        ws.borrow_mut().section = "Accounts".into();
        ws.borrow_mut()
            .present(acct_entries.clone(), accounts, vec![], (0, 0), &ui)
            .unwrap();
        ws.borrow_mut().show_detail(0, Value::Null, &ui).unwrap();
        let tools: Vec<String> = (0..ui.get_tools().row_count())
            .map(|i| ui.get_tools().row_data(i).unwrap().to_string())
            .collect();
        assert!(tools.iter().any(|t| t == "Aliases"));
        assert!(
            ElementHandle::find_by_accessible_label(&ui, crate::i18n::tr("Aliases"))
                .next()
                .is_some(),
            "R12 P2-2 ({lang:?}): Accounts toolbar must render Aliases button with accessible label"
        );

        // 4. Open Aliases dialog: input MUST receive keyboard focus immediately without clicking (R13 P2-1),
        //    and provider alias is shown read-only with localized heading and no remove button.
        let _ = ws.borrow_mut().command("Aliases", &ui).unwrap();
        assert_eq!(ui.get_form().as_str(), "Aliases");
        assert_eq!(ui.get_alias_chips().row_count(), 0);
        // Type immediately after opening — WITHOUT clicking the LineEdit — in both EN and AR!
        for ch in "onopen@example.test".chars() {
            let t: slint::SharedString = ch.to_string().into();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: t });
        }
        assert_eq!(
            ui.get_alias_input().as_str(),
            "onopen@example.test",
            "R13 P2-1 ({lang:?}): opening Aliases dialog must focus alias input immediately without clicking"
        );
        ui.set_alias_input("".into());
        assert_eq!(ui.get_provider_alias_chips().row_count(), 1);
        assert_eq!(
            ui.get_provider_alias_chips().row_data(0).unwrap().as_str(),
            "outlook-alias@example.test"
        );
        assert_eq!(
            ui.get_provider_alias_heading().as_str(),
            crate::i18n::tr("From Outlook"),
            "R12 P2-1 ({lang:?}): provider alias heading must be localized 'From Outlook'"
        );
        let prov_rm_label = crate::i18n::tr1("Remove {}", &"outlook-alias@example.test");
        assert!(
            ElementHandle::find_by_accessible_label(&ui, &prov_rm_label)
                .next()
                .is_none(),
            "R12 P2-1 ({lang:?}): provider alias chip must be read-only (no Remove button)"
        );
        // Direct removal attempt against a provider alias leaves it intact.
        ws.borrow_mut()
            .remove_alias("outlook-alias@example.test", &ui);
        assert_eq!(ui.get_provider_alias_chips().row_count(), 1);
        assert!(store.is_own_address(acct, "outlook-alias@example.test").unwrap());

        // 5. Localized validation messages in BOTH EN and AR (invalid, ineligible, primary, duplicate).
        assert!(!ws.borrow_mut().add_alias("not-an-email", &ui));
        assert_eq!(
            ui.get_status().as_str(),
            crate::i18n::tr("Enter a valid email address."),
            "R12 ({lang:?}): invalid email validation message must be localized"
        );
        assert!(!ws.borrow_mut().add_alias("a\u{200B}lias@example.test", &ui));
        assert_eq!(
            ui.get_status().as_str(),
            crate::i18n::tr("Enter a valid email address.")
        );
        assert!(!ws.borrow_mut().add_alias("me@example.test", &ui));
        assert_eq!(
            ui.get_status().as_str(),
            crate::i18n::tr("That is already the primary address for this account."),
            "R12 ({lang:?}): primary email validation message must be localized"
        );
        assert!(!ws.borrow_mut().add_alias("outlook-alias@example.test", &ui));
        assert_eq!(
            ui.get_status().as_str(),
            crate::i18n::tr("That alias is already listed."),
            "R12 ({lang:?}): duplicate of provider alias must be rejected with localized status"
        );

        // 6. Add two manual aliases, reject duplicate, then exercise keyboard navigation + focus return!
        assert!(ws.borrow_mut().add_alias("Sales@Example.Test", &ui));
        assert!(!ws.borrow_mut().add_alias("sales@example.test", &ui));
        assert_eq!(
            ui.get_status().as_str(),
            crate::i18n::tr("That alias is already listed.")
        );
        assert!(ws.borrow_mut().add_alias("temp@example.test", &ui));
        assert_eq!(ui.get_alias_chips().row_count(), 2);

        // Focus the alias input LineEdit via click, Backtab onto `temp@example.test`, Space removes it
        // and puts focus right back into the alias input!
        let click_alias_input = || {
            let input_lbl = crate::i18n::tr("Alias email address");
            let el = ElementHandle::find_by_accessible_label(&ui, input_lbl)
                .next()
                .expect("Alias email address LineEdit");
            let p = el.absolute_position();
            let s = el.size();
            let pt = LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0);
            ui.window().dispatch_event(WindowEvent::PointerPressed {
                position: pt,
                button: PointerEventButton::Left,
            });
            ui.window().dispatch_event(WindowEvent::PointerReleased {
                position: pt,
                button: PointerEventButton::Left,
            });
        };
        let send_key = |k: Key| {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: k.into() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: k.into() });
        };
        let send_text = |s: &str| {
            for ch in s.chars() {
                let t: slint::SharedString = ch.to_string().into();
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
                ui.window().dispatch_event(WindowEvent::KeyReleased { text: t });
            }
        };

        click_alias_input();
        send_key(Key::Backtab);
        send_text(" ");
        assert_eq!(
            ui.get_alias_chips().row_count(),
            1,
            "R12 P2-3 ({lang:?}): Backtab + Space must remove temp@example.test chip"
        );
        assert_eq!(
            ui.get_alias_chips().row_data(0).unwrap().as_str(),
            "sales@example.test"
        );
        send_text("q");
        assert_eq!(
            ui.get_alias_input().as_str(),
            "q",
            "R12 P2-3 ({lang:?}): typing immediately after removing an alias must land in alias input"
        );

        // Now remove the ONLY remaining manual alias via Backtab + Return, and verify focus returns!
        ui.set_alias_input("".into());
        click_alias_input();
        send_key(Key::Backtab);
        send_key(Key::Return);
        assert_eq!(
            ui.get_alias_chips().row_count(),
            0,
            "R12 P2-3 ({lang:?}): Backtab + Return must remove the only manual alias chip"
        );
        send_text("keep@example.test");
        assert_eq!(
            ui.get_alias_input().as_str(),
            "keep@example.test",
            "R12 P2-3 ({lang:?}): typing immediately after removing the ONLY alias must land in alias input"
        );

        // R13 P2-3: While Save is in flight (`busy == true`), alias input, Add, and chip remove
        // buttons must be disabled and their callbacks guarded so queued edits cannot be lost.
        assert!(ws.borrow_mut().add_alias("keep@example.test", &ui));
        assert_eq!(ui.get_alias_chips().row_count(), 1);
        ui.set_busy(true);
        let input_el = ElementHandle::find_by_accessible_label(
            &ui,
            crate::i18n::tr("Alias email address"),
        )
        .next()
        .expect("Alias input");
        assert_eq!(
            input_el.accessible_enabled(),
            Some(false),
            "R13 P2-3 ({lang:?}): alias LineEdit must be disabled while Save is busy"
        );
        let add_el = ElementHandle::find_by_accessible_label(&ui, crate::i18n::tr("Add"))
            .next()
            .expect("Add button");
        assert_eq!(
            add_el.accessible_enabled(),
            Some(false),
            "R13 P2-3 ({lang:?}): Add button must be disabled while Save is busy"
        );
        let rm_keep_lbl = crate::i18n::tr1("Remove {}", &"keep@example.test");
        let rm_el = ElementHandle::find_by_accessible_label(&ui, &rm_keep_lbl)
            .next()
            .expect("Remove keep button");
        assert_eq!(
            rm_el.accessible_enabled(),
            Some(false),
            "R13 P2-3 ({lang:?}): alias ChipRemoveButton must be disabled while Save is busy"
        );
        // Guarded callbacks and UI actions must ignore edits while busy.
        assert!(!ws.borrow_mut().add_alias("lost-during-save@example.test", &ui));
        ws.borrow_mut().remove_alias("keep@example.test", &ui);
        rm_el.invoke_accessible_default_action();
        add_el.invoke_accessible_default_action();
        assert_eq!(
            ui.get_alias_chips().row_count(),
            1,
            "R13 P2-3 ({lang:?}): edits while busy must not mutate alias chips"
        );
        assert_eq!(
            ui.get_alias_chips().row_data(0).unwrap().as_str(),
            "keep@example.test"
        );
        ui.set_busy(false);

        // Save commits the alias cleanly into manual `aliases` without touching `providerAliases`.
        let job = ws.borrow_mut().submit("Save", &ui).unwrap().expect("aliases save job");
        assert_eq!(job["op"], "aliases");
        let res = crate::jobs::execute(&store, acct, job).unwrap();
        ws.borrow_mut().account_setting_saved(acct, "aliases", &res, &ui);
        ws.borrow_mut().close_form(&ui);

        let cfg = store.config(acct).unwrap();
        assert_eq!(cfg["aliases"], json!(["keep@example.test"]));
        assert_eq!(cfg["providerAliases"], json!(["outlook-alias@example.test"]));
        assert!(store.is_own_address(acct, "keep@example.test").unwrap());
        assert!(store.is_own_address(acct, "outlook-alias@example.test").unwrap());
        assert!(!store.is_own_address(acct, "temp@example.test").unwrap());
    }
}

/// Round-11 Opus P3-2: Under `ask_before_downloading = true`, foreign senders in a user-named
/// `"Sent Mail"` folder (or dragged into real Sent) AND own-From messages in name-inferred IMAP
/// `"Sent"` are BLOCKED by `pictures::decide_pictures` and `resolve_avatar`; only own-From in
/// trusted server/provider Sent/Drafts is exempted.
#[test]
fn r11_05_ask_before_pictures_blocks_foreign_in_sent_mail_folder() {
    use crate::pictures::{decide_pictures, BlockReason, Decision, PolicyInput, RoleSource};

    // 1. Foreign sender in user-named "Sent Mail" folder (no trusted role): BLOCKED!
    let foreign_sent_mail = PolicyInput {
        account: "acct".into(),
        sender: "attacker@evil.test".into(),
        folder: "Sent Mail".into(),
        folder_role: "".into(),
        folder_role_source: RoleSource::NameInferred,
        own_sender: false,
        ask_before_downloading: true,
        ..Default::default()
    };
    assert_eq!(
        decide_pictures(&foreign_sent_mail, |_, _| false),
        Decision::Block(BlockReason::AskBeforeDownloading),
        "R11 P3-2: foreign sender in user-named 'Sent Mail' must be blocked under ask-before-pictures"
    );

    // 2. Foreign sender dragged into real provider Sent (`sentitems`): BLOCKED!
    let foreign_real_sent = PolicyInput {
        account: "acct".into(),
        sender: "attacker@evil.test".into(),
        folder: "sentitems".into(),
        folder_role: "sent".into(),
        folder_role_source: RoleSource::Provider,
        own_sender: false,
        ask_before_downloading: true,
        ..Default::default()
    };
    assert_eq!(
        decide_pictures(&foreign_real_sent, |_, _| false),
        Decision::Block(BlockReason::AskBeforeDownloading),
        "R11 P3-2: foreign sender in real Sent must be blocked under ask-before-pictures"
    );

    // 3. Own sender in name-inferred IMAP "Sent" (no SPECIAL-USE): BLOCKED (fail closed)!
    let own_name_inferred = PolicyInput {
        account: "acct".into(),
        sender: "me@example.test".into(),
        folder: "Sent".into(),
        folder_role: "sent".into(),
        folder_role_source: RoleSource::NameInferred,
        own_sender: true,
        ask_before_downloading: true,
        ..Default::default()
    };
    assert_eq!(
        decide_pictures(&own_name_inferred, |_, _| false),
        Decision::Block(BlockReason::AskBeforeDownloading),
        "R11 P3-2: own sender in name-inferred Sent must fail closed under ask-before-pictures"
    );

    // 4. Own sender in trusted server/provider Sent: ALLOWED!
    let own_trusted = PolicyInput {
        account: "acct".into(),
        sender: "me@example.test".into(),
        folder: "sentitems".into(),
        folder_role: "sent".into(),
        folder_role_source: RoleSource::Provider,
        own_sender: true,
        ask_before_downloading: true,
        ..Default::default()
    };
    assert_eq!(
        decide_pictures(&own_trusted, |_, _| false),
        Decision::Allow,
        "R11 P3-2: own sender in trusted provider Sent remains allowed"
    );

    // 5. End-to-end `resolve_avatar` check under ask_before_pictures = true:
    //    foreign sender in user-named "Sent Mail" triggers 0 lookups and shows Initials!
    let dir_png = solid_png(64, 64, [70, 90, 200]);
    let srv_png = dir_png.clone();
    let server = MockServer::start(move |method, path, _| {
        if path == "/v1.0/users" {
            return BinaryReply::json_ok(json!({"value": [{"id": "u-r11-05"}]}));
        }
        if method == "GET" && path == "/v1.0/users/u-r11-05/photos/96x96/$value" {
            return BinaryReply::ok("image/png", srv_png.clone());
        }
        BinaryReply::not_found()
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "r11-05";
    let mut cfg = r4_work_outlook_cfg(acct, &server.url);
    cfg["folders"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "Sent Mail", "name": "Sent Mail", "role": ""}));
    store.save_config(acct, &cfg).unwrap();
    store.set_ask_before_pictures(true).unwrap();

    let pol_foreign = AvatarPolicy {
        folder: "Sent Mail".into(),
        folder_role: "".into(),
        suspicious: false,
        pictures_allowed: true,
        authorship: AuthorshipVerdict::Signed,
    };
    let out = resolve_avatar(
        &store,
        acct,
        "Attacker",
        "attacker@evil.test",
        1_700_000_000,
        &pol_foreign,
        None,
        &|| false,
    )
    .unwrap()
    .into_resolved("Attacker", "attacker@evil.test");
    assert_eq!(
        out.source,
        AvatarSource::Initials,
        "R11 P3-2: resolve_avatar must block foreign sender in 'Sent Mail' under ask-before-pictures"
    );
    assert_eq!(
        server.count(),
        0,
        "R11 P3-2: foreign sender in 'Sent Mail' must make 0 remote directory lookups"
    );
}

/// Round-12 P2-1 + Opus P3 (`otherMails`/`sip:`, Proton sync throttle & disabled address removal):
/// - Graph alias extraction collects only `mail`, `userPrincipalName`, and `smtp:` proxyAddresses
///   (dropping `otherMails` and `sip:`/`x500:`).
/// - Microsoft reconnect preserves manual `aliases` while replacing `providerAliases`.
/// - Proton incremental sync skips `/core/v4/addresses` while fresh (<24h), refreshes on
///   `Addresses` event, removes a disabled address from `providerAliases`, and keeps manual `aliases`.
#[test]
fn r12_01_provider_aliases_separate_reconnect_and_proton_sync_removal() {
    // 1. Graph `/me` extraction drops `otherMails` and non-SMTP proxies (`sip:`, `x500:`, `spo:`).
    let me_payload = json!({
        "mail": "me@corp.test",
        "userPrincipalName": "upn-alias@corp.test",
        "otherMails": ["personal@gmail.test", "backup@yahoo.test"],
        "proxyAddresses": [
            "SMTP:me@corp.test",
            "smtp:sales@corp.test",
            "SMTP:Support@Corp.Test",
            "sip:sip-user@corp.test",
            "SIP:sip-upper@corp.test",
            "x500:/o=Exchange/ou=First",
            "spo:spo@corp.test",
            "bare-no-prefix@corp.test"
        ]
    });
    let extracted = crate::provider::oauth::extract_graph_mailbox_aliases(&me_payload, "me@corp.test");
    assert_eq!(
        extracted,
        vec![
            "upn-alias@corp.test".to_owned(),
            "sales@corp.test".to_owned(),
            "support@corp.test".to_owned(),
        ],
        "R12 Opus P3: Graph alias extraction must include mail/upn/smtp: proxies and drop otherMails/sip:"
    );
    // R14 P3-e: primary address normalized via `junk::normalize_address` (angle brackets, mailto:, Unicode)
    // must never reappear as its own alias.
    let extracted_angle = crate::provider::oauth::extract_graph_mailbox_aliases(
        &json!({
            "mail": "me@corp.test",
            "proxyAddresses": ["SMTP:me@corp.test", "smtp:team@corp.test"]
        }),
        "<Me@Corp.Test>",
    );
    assert_eq!(
        extracted_angle,
        vec!["team@corp.test".to_owned()],
        "R14 P3-e: angle-bracketed primary must normalize identically and not appear as an alias"
    );
    let extracted_unicode = crate::provider::oauth::extract_graph_mailbox_aliases(
        &json!({
            "mail": "üser@corp.test",
            "proxyAddresses": ["SMTP:Üser@Corp.Test", "smtp:alias@corp.test"]
        }),
        "Üser@Corp.Test",
    );
    assert_eq!(
        extracted_unicode,
        vec!["alias@corp.test".to_owned()],
        "R14 P3-e: Unicode primary must normalize via junk::normalize_address and not appear as an alias"
    );

    // 2. Microsoft reconnect replaces `providerAliases` while preserving manual `aliases`.
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ms_id = store
        .connect_account(json!({
            "provider": "outlook",
            "homeId": "uid-r12.tid-r12",
            "email": "me@corp.test",
            "providerAliases": ["old-outlook@corp.test"],
            "folders": [
                {"id": "inbox", "name": "Inbox", "role": "inbox", "roleSource": "provider"},
                {"id": "sentitems", "name": "Sent Items", "role": "sent", "roleSource": "provider"}
            ]
        }))
        .unwrap();
    store
        .set_aliases(&ms_id, &["manual-keep@corp.test".to_owned()])
        .unwrap();
    assert!(store.is_own_address(&ms_id, "manual-keep@corp.test").unwrap());
    assert!(store.is_own_address(&ms_id, "old-outlook@corp.test").unwrap());

    // Reconnect with updated providerAliases and NO `aliases` field in the reconnect payload.
    let ms_id_2 = store
        .connect_account(json!({
            "provider": "outlook",
            "homeId": "uid-r12.tid-r12",
            "email": "me@corp.test",
            "providerAliases": ["new-outlook@corp.test"],
            "folders": [
                {"id": "inbox", "name": "Inbox", "role": "inbox", "roleSource": "provider"},
                {"id": "sentitems", "name": "Sent Items", "role": "sent", "roleSource": "provider"}
            ]
        }))
        .unwrap();
    assert_eq!(ms_id, ms_id_2);
    let accs = store.accounts().unwrap();
    let ms_acc = accs.iter().find(|a| a.id == ms_id).unwrap();
    assert_eq!(
        ms_acc.aliases,
        vec!["manual-keep@corp.test".to_owned()],
        "R12 P2-1: Microsoft reconnect must preserve manual aliases"
    );
    assert_eq!(
        ms_acc.provider_aliases,
        vec!["new-outlook@corp.test".to_owned()],
        "R12 P2-1: Microsoft reconnect must replace providerAliases"
    );
    assert!(store.is_own_address(&ms_id, "manual-keep@corp.test").unwrap());
    assert!(store.is_own_address(&ms_id, "new-outlook@corp.test").unwrap());
    assert!(
        !store.is_own_address(&ms_id, "old-outlook@corp.test").unwrap(),
        "R12 P2-1: removed Outlook alias must no longer be trusted after reconnect"
    );

    // 3. Proton sync: throttles `/core/v4/addresses` on normal incremental sync, refreshes on
    //    `Addresses` event, removes disabled address from `providerAliases`, and preserves manual `aliases`.
    let stage = Arc::new(AtomicUsize::new(0));
    let st = stage.clone();
    let addr_hits = Arc::new(AtomicUsize::new(0));
    let ah = addr_hits.clone();
    let (proton_base, _) = crate::provider::fixtures::http(move |r| {
        let mut body = match r.path.as_str() {
            "/core/v4/users" => json!({"User": {"ID": "u-p12"}}),
            "/core/v4/labels?Type=3" => json!({"Labels": []}),
            "/core/v4/labels?Type=1" => json!({"Labels": []}),
            "/core/v4/events/latest" => json!({"EventID": "ev-1"}),
            "/mail/v4/messages" => json!({"Messages": []}),
            "/core/v4/events/ev-1" => json!({"EventID": "ev-2", "More": 0}),
            "/core/v4/events/ev-2" => json!({"EventID": "ev-3", "More": 0}),
            "/core/v4/events/ev-3" => json!({
                "EventID": "ev-4",
                "More": 0,
                "Addresses": [{"ID": "addr-2", "Action": 2}]
            }),
            "/core/v4/addresses" => {
                ah.fetch_add(1, Ordering::SeqCst);
                if st.load(Ordering::SeqCst) == 0 {
                    json!({"Addresses": [
                        {"Email": "me@proton.test", "Status": 1, "Order": 1},
                        {"Email": "active@proton.test", "Status": 1, "Order": 2},
                        {"Email": "disabled-later@proton.test", "Status": 1, "Order": 3},
                        {"Email": "corp.test", "Status": 1, "Order": 4}
                    ]})
                } else {
                    json!({"Addresses": [
                        {"Email": "me@proton.test", "Status": 1, "Order": 1},
                        {"Email": "active@proton.test", "Status": 1, "Order": 2},
                        {"Email": "disabled-later@proton.test", "Status": 0, "Order": 3},
                        {"Email": "corp.test", "Status": 1, "Order": 4}
                    ]})
                }
            }
            _ => json!({}),
        };
        body["Code"] = json!(1000);
        (200, body.to_string())
    });
    let p_id = store
        .connect_account(json!({
            "provider": "proton-native",
            "homeId": "u-p12",
            "email": "me@proton.test",
            "testEnv": {"proton": proton_base},
            "oauth": {"uid": "uid", "accessToken": "tok", "refreshToken": "ref", "keyPass": "kp"}
        }))
        .unwrap();
    store
        .set_aliases(&p_id, &["manual-proton@corp.test".to_owned()])
        .unwrap();

    // Sync 1 (initial): fetches `/core/v4/addresses` once and populates both active aliases.
    crate::jobs::execute(&store, &p_id, json!({"op": "sync"})).unwrap();
    assert_eq!(addr_hits.load(Ordering::SeqCst), 1);
    assert!(store.is_own_address(&p_id, "active@proton.test").unwrap());
    assert!(store.is_own_address(&p_id, "disabled-later@proton.test").unwrap());
    assert!(store.is_own_address(&p_id, "manual-proton@corp.test").unwrap());

    // Sync 2 (normal incremental sync <24h, no Addresses event): ZERO extra `/core/v4/addresses` hits!
    crate::jobs::execute(&store, &p_id, json!({"op": "sync"})).unwrap();
    assert_eq!(
        addr_hits.load(Ordering::SeqCst),
        1,
        "R12 Opus P3: incremental Proton sync without Addresses event must not refetch /core/v4/addresses"
    );

    // Sync 3 (Proton disables `disabled-later@proton.test` and emits `Addresses` event):
    // refreshes `/core/v4/addresses` once, removes disabled address from providerAliases, keeps manual aliases!
    stage.store(1, Ordering::SeqCst);
    crate::jobs::execute(&store, &p_id, json!({"op": "sync"})).unwrap();
    assert_eq!(addr_hits.load(Ordering::SeqCst), 2);
    let p_acc = store.accounts().unwrap().into_iter().find(|a| a.id == p_id).unwrap();
    assert_eq!(p_acc.provider_aliases, vec!["active@proton.test".to_owned()]);
    assert_eq!(p_acc.aliases, vec!["manual-proton@corp.test".to_owned()]);
    assert!(store.is_own_address(&p_id, "active@proton.test").unwrap());
    assert!(store.is_own_address(&p_id, "manual-proton@corp.test").unwrap());
    assert!(
        !store.is_own_address(&p_id, "disabled-later@proton.test").unwrap(),
        "R12 P2-1: Proton sync must remove disabled address from providerAliases"
    );
    // R13 P3-1: Non-address entry `{"Email": "corp.test"}` must be rejected by both Proton collector
    // and `Store::set_provider_aliases` (via `junk::normalize_address`).
    assert!(
        !store.is_own_address(&p_id, "corp.test").unwrap(),
        "R13 P3-1: Proton non-address 'corp.test' must be rejected"
    );
    let sanitized = store
        .set_provider_aliases(
            &ms_id,
            &["corp.test".to_owned(), "valid-ms@corp.test".to_owned()],
            None,
        )
        .unwrap();
    assert_eq!(
        sanitized,
        vec!["valid-ms@corp.test".to_owned()],
        "R13 P3-1: set_provider_aliases must normalize via junk::normalize_address and reject 'corp.test'"
    );
    // R14 P3-e: Store::accounts / set_aliases / set_provider_aliases must normalize primary via
    // junk::normalize_address so an angle-bracketed or Unicode primary never reappears as an alias.
    let uni_id = store
        .connect_account(json!({
            "provider": "imap",
            "homeId": "u-r14-p3e",
            "email": "<Üser@Corp.Test>",
            "providerAliases": ["üser@corp.test", "real-alias@corp.test"]
        }))
        .unwrap();
    let stored_pa = store
        .set_provider_aliases(
            &uni_id,
            &["üser@corp.test".to_owned(), "real-alias@corp.test".to_owned()],
            None,
        )
        .unwrap();
    assert_eq!(
        stored_pa,
        vec!["real-alias@corp.test".to_owned()],
        "R14 P3-e: set_provider_aliases must drop primary matching via junk::normalize_address"
    );
    let stored_manual = store
        .set_aliases(
            &uni_id,
            &["üser@corp.test".to_owned(), "manual-ok@corp.test".to_owned()],
        )
        .unwrap();
    assert_eq!(
        stored_manual,
        vec!["manual-ok@corp.test".to_owned()],
        "R14 P3-e: set_aliases must drop primary matching via junk::normalize_address"
    );
    let uni_acc = store.accounts().unwrap().into_iter().find(|a| a.id == uni_id).unwrap();
    assert_eq!(uni_acc.provider_aliases, vec!["real-alias@corp.test".to_owned()]);
    assert_eq!(uni_acc.aliases, vec!["manual-ok@corp.test".to_owned()]);

    // R13 P3-2(a): Sign-in populates `providerAliasesFetchedAt = now`; first sync (empty cursor)
    // must NOT refetch `/core/v4/addresses` immediately!
    let fresh_hits = Arc::new(AtomicUsize::new(0));
    let fh = fresh_hits.clone();
    let (fresh_base, _) = crate::provider::fixtures::http(move |r| {
        let mut body = match r.path.as_str() {
            "/core/v4/users" => json!({"User": {"ID": "u-p13-fresh"}}),
            "/core/v4/labels?Type=3" => json!({"Labels": []}),
            "/core/v4/labels?Type=1" => json!({"Labels": []}),
            "/core/v4/events/latest" => json!({"EventID": "f-ev-1"}),
            "/mail/v4/messages" => json!({"Messages": []}),
            "/core/v4/events/f-ev-1" => json!({"EventID": "f-ev-2", "More": 0}),
            "/core/v4/events/f-ev-2" => json!({"EventID": "f-ev-3", "More": 0}),
            "/core/v4/addresses" => {
                fh.fetch_add(1, Ordering::SeqCst);
                json!({"Addresses": []})
            }
            _ => json!({}),
        };
        body["Code"] = json!(1000);
        (200, body.to_string())
    });
    let p_fresh = store
        .connect_account(json!({
            "provider": "proton-native",
            "homeId": "u-p13-fresh",
            "email": "fresh@proton.test",
            "providerAliases": ["from-signin@proton.test"],
            "providerAliasesFetchedAt": chrono::Utc::now().timestamp(),
            "testEnv": {"proton": fresh_base},
            "oauth": {"uid": "uid", "accessToken": "tok", "refreshToken": "ref", "keyPass": "kp"}
        }))
        .unwrap();
    crate::jobs::execute(&store, &p_fresh, json!({"op": "sync"})).unwrap();
    assert_eq!(
        fresh_hits.load(Ordering::SeqCst),
        0,
        "R13 P3-2: first sync after sign-in with recent providerAliasesFetchedAt must skip /core/v4/addresses"
    );
    assert!(store.is_own_address(&p_fresh, "from-signin@proton.test").unwrap());

    // R14 P3-d: A future `providerAliasesFetchedAt` (clock skew) must be treated as stale
    // and trigger a Proton `/core/v4/addresses` refresh instead of blocking forever.
    let mut p_fresh_cfg = store.config(&p_fresh).unwrap();
    p_fresh_cfg["providerAliasesFetchedAt"] = json!(chrono::Utc::now().timestamp() + 86_400);
    store.save_config(&p_fresh, &p_fresh_cfg).unwrap();
    crate::jobs::execute(&store, &p_fresh, json!({"op": "sync"})).unwrap();
    assert_eq!(
        fresh_hits.load(Ordering::SeqCst),
        1,
        "R14 P3-d: future providerAliasesFetchedAt must be treated as stale and refresh Proton aliases"
    );

    // R13 P3-2(b): When `/core/v4/addresses` fails (HTTP 500), Proton records the attempt timestamp
    // (preserving existing `providerAliases`) and backs off on the next sync instead of retrying every sync.
    let fail_hits = Arc::new(AtomicUsize::new(0));
    let flh = fail_hits.clone();
    let (fail_base, _) = crate::provider::fixtures::http(move |r| {
        if r.path == "/core/v4/addresses" {
            flh.fetch_add(1, Ordering::SeqCst);
            return (500, json!({"Code": 500, "Error": "temporary"}).to_string());
        }
        let mut body = match r.path.as_str() {
            "/core/v4/users" => json!({"User": {"ID": "u-p13-fail"}}),
            "/core/v4/labels?Type=3" => json!({"Labels": []}),
            "/core/v4/labels?Type=1" => json!({"Labels": []}),
            "/core/v4/events/latest" => json!({"EventID": "e-1"}),
            "/mail/v4/messages" => json!({"Messages": []}),
            "/core/v4/events/e-1" => json!({"EventID": "e-2", "More": 0}),
            "/core/v4/events/e-2" => json!({"EventID": "e-3", "More": 0}),
            _ => json!({}),
        };
        body["Code"] = json!(1000);
        (200, body.to_string())
    });
    let p_fail = store
        .connect_account(json!({
            "provider": "proton-native",
            "homeId": "u-p13-fail",
            "email": "fail@proton.test",
            "providerAliases": ["kept-on-error@proton.test"],
            "testEnv": {"proton": fail_base},
            "oauth": {"uid": "uid", "accessToken": "tok", "refreshToken": "ref", "keyPass": "kp"}
        }))
        .unwrap();
    crate::jobs::execute(&store, &p_fail, json!({"op": "sync"})).unwrap();
    assert_eq!(fail_hits.load(Ordering::SeqCst), 1);
    assert!(
        store.is_own_address(&p_fail, "kept-on-error@proton.test").unwrap(),
        "R13 P3-2: failed /core/v4/addresses fetch must preserve existing providerAliases"
    );
    // Second sync immediately after must back off (0 additional /core/v4/addresses requests).
    crate::jobs::execute(&store, &p_fail, json!({"op": "sync"})).unwrap();
    assert_eq!(
        fail_hits.load(Ordering::SeqCst),
        1,
        "R13 P3-2: failed /core/v4/addresses fetch must record attempt timestamp and back off on next sync"
    );
}

/// Round-12 P2-5: When an IMAP account's Sent/Drafts role is name-inferred (server without
/// SPECIAL-USE), show the localized fail-closed hint with side icon in both Settings → Accounts
/// rows and the Aliases dialog (EN and AR); hide it on servers with verified Sent roles.
#[test]
fn r12_02_fail_closed_imap_hint_in_aliases_dialog_and_account_settings() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{ComponentHandle, Model};
    ensure_headless_slint();

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);

        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let imap_acct = "r12-imap-nosu";
        let imap_mixed = "r13-imap-mixed";
        let outlook_acct = "r12-outlook-ok";
        store
            .save_config(
                imap_acct,
                &json!({
                    "id": imap_acct,
                    "provider": "imap",
                    "email": "imap-user@legacy.test",
                    "folders": [
                        {"id": "INBOX", "name": "INBOX", "role": "inbox", "roleSource": "server"},
                        {"id": "Sent", "name": "Sent", "role": "sent", "roleSource": "name"}
                    ]
                }),
            )
            .unwrap();
        // R13 P2-2: Mixed provenance — Sent IS server-verified (\Sent), only Drafts is name-inferred.
        // Must NOT trigger the Sent warning!
        store
            .save_config(
                imap_mixed,
                &json!({
                    "id": imap_mixed,
                    "provider": "imap",
                    "email": "mixed-user@imap.test",
                    "folders": [
                        {"id": "INBOX", "name": "INBOX", "role": "inbox", "roleSource": "server"},
                        {"id": "Sent Items", "name": "Sent Items", "role": "sent", "roleSource": "server"},
                        {"id": "Drafts", "name": "Drafts", "role": "drafts", "roleSource": "name"}
                    ]
                }),
            )
            .unwrap();
        store
            .save_config(
                outlook_acct,
                &r4_work_outlook_cfg(outlook_acct, "http://127.0.0.1:9"),
            )
            .unwrap();

        let accounts = store.accounts().unwrap();
        let imap_idx = accounts.iter().position(|a| a.id == imap_acct).unwrap();
        let mixed_idx = accounts.iter().position(|a| a.id == imap_mixed).unwrap();
        let outlook_idx = accounts.iter().position(|a| a.id == outlook_acct).unwrap();
        assert!(accounts[imap_idx].has_unverified_sent_role());
        assert!(
            !accounts[mixed_idx].has_unverified_sent_role(),
            "R13 P2-2 ({lang:?}): server-verified Sent + name-inferred Drafts must NOT trigger Sent warning"
        );
        assert!(!accounts[outlook_idx].has_unverified_sent_role());

        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1200.0, 900.0));
        let mut w =
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();

        let hint = crate::i18n::tr(
            "Your mail server doesn't mark its Sent folder, so replies from it show initials instead of photos.",
        );

        // 1. Settings → Accounts shows the InfoBar hint ONLY for the name-inferred Sent IMAP account.
        w.section = "Settings".into();
        w.refresh(&ui).unwrap();
        assert_eq!(
            ui.get_account_sent_unverified().row_data(imap_idx),
            Some(true),
            "R12 P2-5 ({lang:?}): Settings must flag IMAP name-inferred Sent account"
        );
        assert_eq!(
            ui.get_account_sent_unverified().row_data(mixed_idx),
            Some(false),
            "R13 P2-2 ({lang:?}): Settings must NOT flag mixed-provenance IMAP (server Sent + inferred Drafts)"
        );
        assert_eq!(
            ui.get_account_sent_unverified().row_data(outlook_idx),
            Some(false),
            "R12 P2-5 ({lang:?}): Settings must not flag Outlook verified Sent account"
        );
        let settings_hint_nodes = ElementHandle::find_by_accessible_label(&ui, hint).count();
        assert!(
            settings_hint_nodes > 0,
            "R12 P2-5 ({lang:?}): Settings → Accounts must render the localized fail-closed InfoBar hint"
        );

        // 2. Aliases dialog for IMAP name-inferred Sent shows a second InfoBar hint; mixed & Outlook hide it.
        let _ = w.account_setting("Aliases", imap_idx, &ui).unwrap();
        assert!(ui.get_alias_sent_unverified());
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, hint).count(),
            settings_hint_nodes * 2,
            "R12 P2-5 ({lang:?}): Aliases dialog for name-inferred IMAP must render localized InfoBar hint"
        );
        w.close_form(&ui);

        let _ = w.account_setting("Aliases", mixed_idx, &ui).unwrap();
        assert!(
            !ui.get_alias_sent_unverified(),
            "R13 P2-2 ({lang:?}): Aliases dialog for server-verified Sent + inferred Drafts must NOT show Sent warning"
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, hint).count(),
            settings_hint_nodes
        );
        w.close_form(&ui);

        let _ = w.account_setting("Aliases", outlook_idx, &ui).unwrap();
        assert!(!ui.get_alias_sent_unverified());
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, hint).count(),
            settings_hint_nodes,
            "R12 P2-5 ({lang:?}): Aliases dialog for verified Outlook must NOT render fail-closed hint"
        );
        w.close_form(&ui);
    }
}

slint::slint! {
    #[edition = "1.19"]
    export component ChipLabelProbe inherits Window {
        in property <bool> rtl;
        default-font-family: "Alexandria";
        in property <string> sample;
        out property <length> intrinsic-width: lbl.preferred-width;
        lbl := Text {
            text: root.sample;
            font-size: 11.5px;
        }
    }
}

/// Round-12/13/14 Opus+Astra P3-a: RecipientChipBar keeps the exact `+ 60px` outer width allowance.
/// Independently measures each label's OS-font intrinsic width via a standalone `ChipLabelProbe`,
/// directly asserts `chip_outer_width == label_intrinsic_width + 60px` (failing immediately if `+60`
/// changes to `+62`), and constructs 3 uncapped chips solely from independent probe measurements
/// leaving `< 5.5px` slack at `+60px` so `+62px` (+6px total) would overflow and wrap, while keeping
/// 24x24px remove targets, 26px chip height, and zero horizontal overflow in both EN and AR.
#[test]
fn r12_03_recipient_chip_outer_width_boundary_wrapping() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{ComponentHandle, Model};
    ensure_headless_slint();

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let probe = ChipLabelProbe::new().unwrap();
        probe.set_rtl(lang == crate::i18n::Lang::Ar);
        probe.window().set_size(slint::LogicalSize::new(600.0, 60.0));
        probe.show().unwrap();
        let intrinsic_w = |text: &str| -> f32 {
            probe.set_sample(text.into());
            probe.get_intrinsic_width()
        };

        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "r12-03";
        store
            .save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9"))
            .unwrap();
        let accounts = store.accounts().unwrap();

        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1200.0, 900.0));
        let mut w =
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
        let _ = w.command("Compose", &ui).unwrap();

        let sv = ElementHandle::find_by_element_id(&ui, "Desktop::form-scroll")
            .next()
            .unwrap();
        let sv_left = sv.absolute_position().x;
        let sv_w = sv.size().width;
        let sv_right = sv_left + sv_w;

        // Mount RecipientChipBar once with a single dummy chip to read the exact bar container width.
        w.edit_field(0, "seed@x.test".into(), &ui);
        ui.get_fields().set_row_data(0, w.fields[0].clone());
        w.refresh_recipient_chips(&ui);
        let bar_w = ElementHandle::find_by_element_id(&ui, "RecipientChipBar::root")
            .next()
            .expect("RecipientChipBar::root")
            .size()
            .width;

        // Construct 3 uncapped addresses purely from the independent `ChipLabelProbe` (NEVER
        // querying Desktop's chip layout while tuning) so the predicted row width at `+60px`
        // (sum(intrinsic_w + 60) + 2*5px gaps) leaves 0.5..5.5px slack — meaning a `+62px`
        // allowance (+6px across 3 chips) MUST overflow `bar_w` and wrap onto row 2!
        let mut addrs = [
            "a0@x.test".to_owned(),
            "b1@x.test".to_owned(),
            "c2@x.test".to_owned(),
        ];
        let predicted_row_60 = |a: &[String; 3]| -> (f32, [f32; 3]) {
            let ws = [intrinsic_w(&a[0]), intrinsic_w(&a[1]), intrinsic_w(&a[2])];
            let total = (ws[0] + 60.0) + (ws[1] + 60.0) + (ws[2] + 60.0) + 10.0;
            (total, ws)
        };
        for ch in ['m', 'a', 'i'] {
            let mut turn = 0usize;
            let mut stalled = 0usize;
            while stalled < 3 {
                let mut next = addrs.clone();
                next[turn].insert(1, ch);
                let (total, ws) = predicted_row_60(&next);
                if total <= bar_w - 0.5 && ws.iter().all(|&lw| lw + 60.0 < 220.0) {
                    addrs = next;
                    stalled = 0;
                } else {
                    stalled += 1;
                }
                turn = (turn + 1) % 3;
            }
        }
        let (total_60, label_ws) = predicted_row_60(&addrs);
        let slack_at_60 = bar_w - total_60;
        assert!(
            (0.5..5.5).contains(&slack_at_60),
            "R14 P3-a ({lang:?}): independent probe slack at +60px must be in [0.5, 5.5)px so +62px (+6px) wraps (got slack={slack_at_60:.2}px, bar_w={bar_w:.2}, total_60={total_60:.2})"
        );
        assert!(
            total_60 + 6.0 > bar_w + 0.5,
            "R14 P3-a ({lang:?}): +62px allowance (+6px across 3 chips) must exceed bar_w={bar_w:.2}"
        );

        // Render those 3 independently-sized addresses in Desktop's RecipientChipBar.
        w.edit_field(0, addrs.join(", ").into(), &ui);
        ui.get_fields().set_row_data(0, w.fields[0].clone());
        w.refresh_recipient_chips(&ui);
        assert_eq!(ui.get_to_chips().row_count(), 3);

        let chips: Vec<_> = ElementHandle::find_by_element_id(&ui, "RecipientChipBar::rc-chip").collect();
        assert_eq!(chips.len(), 3, "R14 P3-a ({lang:?}): expected 3 rendered rc-chip rectangles");
        let ys: Vec<f32> = chips.iter().map(|c| c.absolute_position().y).collect();
        assert!(
            (ys[0] - ys[1]).abs() < 1.0 && (ys[0] - ys[2]).abs() < 1.0,
            "R14 P3-a ({lang:?}): 3 boundary chips tuned for +60px must fit on 1 row (if +60px regressed to +62px, chip 2 wraps); ys={ys:?}"
        );

        for (idx, (chip, addr)) in chips.iter().zip(addrs.iter()).enumerate() {
            let cw = chip.size().width;
            let ch = chip.size().height;
            assert!(
                (ch - 26.0).abs() < 0.5,
                "R14 P3-a ({lang:?}): chip {idx} height must stay 26px (got {ch:.2})"
            );
            assert!(
                cw < 225.0,
                "R14 P3-a ({lang:?}): chip {idx} must be strictly UNCAPPED (<225px, below 240px cap), got {cw:.2}"
            );
            let allowance = cw - label_ws[idx];
            assert!(
                (allowance - 60.0).abs() < 1.0,
                "R14 P3-a ({lang:?}): chip {idx} outer width allowance must be exactly +60px (got +{allowance:.2}px; chip_w={cw:.2}, probe_label_w={:.2})",
                label_ws[idx]
            );
            assert!(
                chip.absolute_position().x >= sv_left - 0.5
                    && chip.absolute_position().x + cw <= sv_right + 0.5,
                "R14 P3-a ({lang:?}): chip {idx} ({addr}) overflowed form-scroll"
            );
            let btn = ElementHandle::find_by_accessible_label(
                &ui,
                &crate::i18n::tr1("Remove {}", addr),
            )
            .next()
            .unwrap();
            assert!(btn.size().width >= 24.0 && btn.size().height >= 24.0);
            assert!(
                btn.absolute_position().x >= sv_left - 0.5
                    && btn.absolute_position().x + btn.size().width <= sv_right + 0.5,
                "R14 P3-a ({lang:?}): chip remove button for {addr} overflowed form-scroll"
            );
        }

        // Adding ~6px of label width (mirroring +2px per chip across 3 chips) crosses `bar_w`
        // and MUST wrap chip 2 onto row 2 while staying uncapped.
        let mut wrapped = addrs.clone();
        while predicted_row_60(&wrapped).0 <= bar_w + 1.0 {
            wrapped[2].insert(1, 'i');
        }
        let (wrapped_total, _) = predicted_row_60(&wrapped);
        assert!(
            wrapped_total - total_60 < 10.0,
            "R14 P3-a ({lang:?}): small push past boundary must be <10px (got {:.2}px)",
            wrapped_total - total_60
        );
        w.edit_field(0, wrapped.join(", ").into(), &ui);
        ui.get_fields().set_row_data(0, w.fields[0].clone());
        w.refresh_recipient_chips(&ui);
        let wrapped_chips: Vec<_> =
            ElementHandle::find_by_element_id(&ui, "RecipientChipBar::rc-chip").collect();
        assert_eq!(wrapped_chips.len(), 3);
        assert!(
            wrapped_chips[2].size().width < 230.0,
            "R14 P3-a ({lang:?}): wrapped chip 2 must remain uncapped (<230px)"
        );
        assert!(
            (wrapped_chips[2].absolute_position().y - wrapped_chips[0].absolute_position().y).abs()
                > 10.0,
            "R14 P3-a ({lang:?}): pushing past bar_w must wrap chip 2 onto row 2"
        );
        probe.hide().unwrap();
    }
}

/// Round-13 P3-3 + P3-5:
/// - Google IMAP accounts (`provider: "imap", google: true`) display localized `"From Google"`
///   as the read-only provider aliases heading in both EN and AR.
/// - Outlook sync refreshes `/me` mailbox aliases at most once per 24h using existing `User.Read`
///   (no new OAuth scopes) and backs off for 24h on error without wiping existing `providerAliases`.
#[test]
fn r13_01_google_alias_heading_and_outlook_24h_alias_refresh() {
    use slint::Model;
    ensure_headless_slint();

    // 1. P3-3: `provider: "imap", google: true` produces localized "From Google" in EN and AR.
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let g_acct = "r13-google-imap";
        store
            .save_config(
                g_acct,
                &json!({
                    "id": g_acct,
                    "provider": "imap",
                    "google": true,
                    "email": "me@gmail.test",
                    "providerAliases": ["me+work@gmail.test"],
                    "folders": [
                        {"id": "INBOX", "name": "INBOX", "role": "inbox", "roleSource": "server"},
                        {"id": "[Gmail]/Sent Mail", "name": "Sent Mail", "role": "sent", "roleSource": "server"}
                    ]
                }),
            )
            .unwrap();
        let accounts = store.accounts().unwrap();
        assert!(accounts[0].google);

        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        let mut w =
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
        let _ = w.account_setting("Aliases", 0, &ui).unwrap();
        assert_eq!(
            ui.get_provider_alias_heading().as_str(),
            crate::i18n::tr("From Google"),
            "R13 P3-3 ({lang:?}): Google IMAP account must display localized 'From Google' heading"
        );
        assert_eq!(ui.get_provider_alias_chips().row_count(), 1);
        w.close_form(&ui);
    }

    // 2. P3-5: Outlook sync refreshes `/me` mailbox aliases at most once per 24h (using User.Read),
    //    preserves manual aliases, and backs off on error without wiping existing `providerAliases`.
    let me_mode = Arc::new(AtomicUsize::new(0));
    let mm = me_mode.clone();
    let me_hits = Arc::new(AtomicUsize::new(0));
    let mh = me_hits.clone();
    let base_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let bh = base_holder.clone();
    let (graph_base, _) = crate::provider::fixtures::http(move |r| {
        let path = r.path.split('?').next().unwrap_or(&r.path);
        if path == "/v1.0/me" {
            mh.fetch_add(1, Ordering::SeqCst);
            return match mm.load(Ordering::SeqCst) {
                0 => (
                    200,
                    json!({
                        "mail": "me@corp.test",
                        "proxyAddresses": ["SMTP:me@corp.test", "smtp:fresh-ms@corp.test", "sip:no@corp.test"]
                    })
                    .to_string(),
                ),
                // Mode 1 (R15 Item 1): HTTP 500 on `proxyAddresses` MUST NOT fall back even if
                // the reduced `$select=mail,userPrincipalName` endpoint would return 200!
                1 => {
                    if r.path.contains("proxyAddresses") {
                        (500, json!({"error": {"code": "InternalServerError"}}).to_string())
                    } else {
                        (
                            200,
                            json!({
                                "mail": "me@corp.test",
                                "userPrincipalName": "should-not-hit@corp.test"
                            })
                            .to_string(),
                        )
                    }
                }
                // Mode 2 (R14 P3-c / R15 Item 1): HTTP 400 on `proxyAddresses` falls back to
                // `$select=mail,userPrincipalName` and MERGES into existing `providerAliases`.
                2 => {
                    if r.path.contains("proxyAddresses") {
                        (400, json!({"error": {"code": "BadRequest"}}).to_string())
                    } else {
                        (
                            200,
                            json!({
                                "mail": "me@corp.test",
                                "userPrincipalName": "fallback-upn@corp.test"
                            })
                            .to_string(),
                        )
                    }
                }
                // Mode 3 (R15 Item 1): Complete 200 on `proxyAddresses` replaces full list.
                _ => (
                    200,
                    json!({
                        "mail": "me@corp.test",
                        "proxyAddresses": ["SMTP:me@corp.test", "smtp:replaced-ms@corp.test"]
                    })
                    .to_string(),
                ),
            };
        }
        if path.starts_with("/v1.0/me/mailFolders/inbox") {
            if path.ends_with("/messages/delta") {
                let b = bh.lock().unwrap().clone();
                return (
                    200,
                    json!({"value": [], "@odata.deltaLink": format!("{b}/v1.0/me/mailFolders/inbox/messages/delta?tok=1")})
                        .to_string(),
                );
            }
            return (200, json!({"id": "inbox", "displayName": "Inbox"}).to_string());
        }
        if path == "/v1.0/me/mailFolders" {
            return (
                200,
                json!({"value": [{"id": "inbox", "displayName": "Inbox"}]}).to_string(),
            );
        }
        (404, "{}".into())
    });
    *base_holder.lock().unwrap() = graph_base.clone();

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ms_id = store
        .connect_account(json!({
            "provider": "outlook",
            "clientId": "5182090e-0573-4349-9975-bb5106527f51",
            "homeId": "u-r13.9188040d-6c67-4c5b-b112-36a304b66dad",
            "email": "me@corp.test",
            "categoryConsentMissing": true,
            "oauth": {"accessToken": "tok", "refreshToken": "ref", "expiresAt": chrono::Utc::now().timestamp() + 3600},
            "testEnv": {"graph": format!("{graph_base}/v1.0"), "authority": graph_base},
            "folders": [{"id": "inbox", "name": "Inbox", "role": "inbox", "roleSource": "provider"}]
        }))
        .unwrap();
    store
        .set_aliases(&ms_id, &["manual-ms@corp.test".to_owned()])
        .unwrap();

    // Sync 1 (no providerAliasesFetchedAt): calls `/me` once, populates `fresh-ms@corp.test`, keeps manual.
    crate::jobs::execute(&store, &ms_id, json!({"op": "sync"})).unwrap();
    assert_eq!(me_hits.load(Ordering::SeqCst), 1);
    assert!(store.is_own_address(&ms_id, "fresh-ms@corp.test").unwrap());
    assert!(store.is_own_address(&ms_id, "manual-ms@corp.test").unwrap());
    assert!(!store.is_own_address(&ms_id, "no@corp.test").unwrap());

    // Sync 2 (within 24h): 0 additional `/me` calls.
    crate::jobs::execute(&store, &ms_id, json!({"op": "sync"})).unwrap();
    assert_eq!(
        me_hits.load(Ordering::SeqCst),
        1,
        "R13 P3-5: Outlook sync within 24h must not refetch /me aliases"
    );

    // Backdate `providerAliasesFetchedAt` by 25h and make `/me` return HTTP 500 on `proxyAddresses`
    // (even though the reduced endpoint would return 200!):
    // R15 Item 1: 500 MUST NOT fall back (only 1 hit -> total 2), preserves `fresh-ms@corp.test`,
    // records attempt time, and Sync 4 backs off (0 additional hits)!
    let mut cfg = store.config(&ms_id).unwrap();
    cfg["providerAliasesFetchedAt"] = json!(chrono::Utc::now().timestamp() - 90_000);
    store.save_config(&ms_id, &cfg).unwrap();
    me_mode.store(1, Ordering::SeqCst);

    crate::jobs::execute(&store, &ms_id, json!({"op": "sync"})).unwrap();
    assert_eq!(
        me_hits.load(Ordering::SeqCst),
        2,
        "R15 Item 1: HTTP 500 on /me must NOT fall back to reduced query (expected 2 total hits)"
    );
    assert!(
        store.is_own_address(&ms_id, "fresh-ms@corp.test").unwrap(),
        "R15 Item 1: HTTP 500 on /me must keep existing proxy aliases"
    );
    assert!(
        !store.is_own_address(&ms_id, "should-not-hit@corp.test").unwrap(),
        "R15 Item 1: reduced fallback must never run on HTTP 500"
    );
    crate::jobs::execute(&store, &ms_id, json!({"op": "sync"})).unwrap();
    assert_eq!(
        me_hits.load(Ordering::SeqCst),
        2,
        "R13 P3-5: failed Outlook /me refresh must record attempt time and back off on next sync"
    );

    // R14 P3-c/d + R15 Item 1: Set a FUTURE `providerAliasesFetchedAt` (clock skew) AND return HTTP 400
    // on `proxyAddresses` while succeeding on `$select=mail,userPrincipalName` fallback.
    // Future timestamp must be treated as stale, fallback runs ONLY on 400 (+2 hits -> total 4),
    // and MERGES `fallback-upn@corp.test` into existing `fresh-ms@corp.test` without wiping proxies!
    let mut cfg_future = store.config(&ms_id).unwrap();
    cfg_future["providerAliasesFetchedAt"] = json!(chrono::Utc::now().timestamp() + 86_400);
    store.save_config(&ms_id, &cfg_future).unwrap();
    me_mode.store(2, Ordering::SeqCst);

    crate::jobs::execute(&store, &ms_id, json!({"op": "sync"})).unwrap();
    assert_eq!(
        me_hits.load(Ordering::SeqCst),
        4,
        "R15 Item 1: future timestamp triggers refresh and HTTP 400 falls back once (+2 hits -> 4)"
    );
    assert!(
        store.is_own_address(&ms_id, "fresh-ms@corp.test").unwrap(),
        "R15 Item 1: HTTP 400 fallback during sync must MERGE and preserve existing proxy aliases"
    );
    assert!(
        store.is_own_address(&ms_id, "fallback-upn@corp.test").unwrap(),
        "R15 Item 1: HTTP 400 fallback during sync must add reduced UPN alias"
    );
    assert!(store.is_own_address(&ms_id, "manual-ms@corp.test").unwrap());
    let updated_ts = store.config(&ms_id).unwrap()["providerAliasesFetchedAt"]
        .as_i64()
        .unwrap_or(0);
    assert!(
        updated_ts <= chrono::Utc::now().timestamp() + 5,
        "R14 P3-d: refreshed providerAliasesFetchedAt must be reset to current time"
    );

    // R15 Item 1 (complete sync replacement): A subsequent complete 200 `/me` response replaces
    // the full `providerAliases` list while still preserving manual aliases.
    let mut cfg_stale = store.config(&ms_id).unwrap();
    cfg_stale["providerAliasesFetchedAt"] = json!(chrono::Utc::now().timestamp() - 90_000);
    store.save_config(&ms_id, &cfg_stale).unwrap();
    me_mode.store(3, Ordering::SeqCst);
    crate::jobs::execute(&store, &ms_id, json!({"op": "sync"})).unwrap();
    assert_eq!(me_hits.load(Ordering::SeqCst), 5);
    assert!(store.is_own_address(&ms_id, "replaced-ms@corp.test").unwrap());
    assert!(!store.is_own_address(&ms_id, "fresh-ms@corp.test").unwrap());
    assert!(!store.is_own_address(&ms_id, "fallback-upn@corp.test").unwrap());
    assert!(store.is_own_address(&ms_id, "manual-ms@corp.test").unwrap());

    // 3. R15 Item 1 (Reconnect path via `oauth::sign_in` + `Store::connect_account`):
    //    - HTTP 500 on `/me?...,proxyAddresses` does NOT fall back and preserves existing proxies.
    //    - HTTP 400 on `/me?...,proxyAddresses` falls back and MERGES into existing proxies.
    //    - Complete HTTP 200 on `/me?...,proxyAddresses` replaces `providerAliases`.
    let make_b64 = |v: Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string().as_bytes())
    };
    let tid = "22222222-3333-4444-5555-666666666666";
    let client_info = make_b64(json!({"uid": "u-reconn", "utid": tid}));
    let id_token = format!(
        "{}.{}.sig",
        make_b64(json!({"alg": "none"})),
        make_b64(json!({"preferred_username": "reconn@corp.test", "oid": "u-reconn", "tid": tid}))
    );
    let reconn_mode = Arc::new(AtomicUsize::new(0));
    let rm = reconn_mode.clone();
    let reconn_hits = Arc::new(AtomicUsize::new(0));
    let rh = reconn_hits.clone();
    let (reconn_base, _) = crate::provider::fixtures::http(move |r| {
        let path = r.path.split('?').next().unwrap_or(&r.path);
        if path == "/token" {
            return (
                200,
                json!({
                    "access_token": "tok-reconn",
                    "refresh_token": "ref-reconn",
                    "expires_in": 3600,
                    "scope": crate::provider::oauth::SIGN_IN_SCOPES,
                    "client_info": client_info,
                    "id_token": id_token
                })
                .to_string(),
            );
        }
        if path == "/v1.0/me" {
            rh.fetch_add(1, Ordering::SeqCst);
            return match rm.load(Ordering::SeqCst) {
                // Mode 0: 500 on complete query, 200 on reduced -> must NOT fall back!
                0 => {
                    if r.path.contains("proxyAddresses") {
                        (500, json!({"error": {"code": "InternalServerError"}}).to_string())
                    } else {
                        (
                            200,
                            json!({
                                "mail": "reconn@corp.test",
                                "userPrincipalName": "bad-fallback@corp.test"
                            })
                            .to_string(),
                        )
                    }
                }
                // Mode 1: 400 on complete query, 200 on reduced -> falls back and merges!
                1 => {
                    if r.path.contains("proxyAddresses") {
                        (400, json!({"error": {"code": "BadRequest"}}).to_string())
                    } else {
                        (
                            200,
                            json!({
                                "mail": "reconn@corp.test",
                                "userPrincipalName": "upn-reconn@corp.test"
                            })
                            .to_string(),
                        )
                    }
                }
                // Mode 2: Complete 200 -> replaces full `providerAliases`.
                _ => (
                    200,
                    json!({
                        "mail": "reconn@corp.test",
                        "proxyAddresses": ["SMTP:reconn@corp.test", "smtp:complete-reconn@corp.test"]
                    })
                    .to_string(),
                ),
            };
        }
        (404, "{}".into())
    });
    let reconn_env = crate::provider::Env {
        authority: reconn_base.clone(),
        graph: format!("{reconn_base}/v1.0"),
        https_only: false,
        ..Default::default()
    };
    let mk_grant = || -> crate::provider::oauth::Grant {
        serde_json::from_value(json!({
            "code": "c",
            "redirect": "http://localhost:12345",
            "verifier": "v"
        }))
        .unwrap()
    };
    let reconn_id = store
        .connect_account(json!({
            "provider": "outlook",
            "clientId": "11111111-1111-1111-1111-111111111111",
            "homeId": format!("u-reconn.{tid}"),
            "email": "reconn@corp.test",
            "providerAliases": ["existing-proxy@corp.test"],
            "folders": [{"id": "inbox", "name": "Inbox", "role": "inbox", "roleSource": "provider"}]
        }))
        .unwrap();
    store
        .set_aliases(&reconn_id, &["manual-reconn@corp.test".to_owned()])
        .unwrap();

    let sign_in_cfg = json!({
        "provider": "outlook",
        "clientId": "11111111-1111-1111-1111-111111111111"
    });

    // Reconnect A (500 on /me): 1 hit only, preserves existing-proxy@corp.test and manual alias.
    reconn_mode.store(0, Ordering::SeqCst);
    let out_500 = crate::provider::oauth::sign_in(&sign_in_cfg, &reconn_env, mk_grant()).unwrap();
    assert_eq!(
        reconn_hits.load(Ordering::SeqCst),
        1,
        "R15 Item 1: reconnect HTTP 500 must NOT call reduced /me fallback"
    );
    assert!(out_500.get("providerAliases").is_none());
    let id_a = store.connect_account(out_500).unwrap();
    assert_eq!(id_a, reconn_id);
    assert!(
        store.is_own_address(&reconn_id, "existing-proxy@corp.test").unwrap(),
        "R15 Item 1: reconnect after HTTP 500 must preserve existing proxy aliases"
    );
    assert!(!store.is_own_address(&reconn_id, "bad-fallback@corp.test").unwrap());
    assert!(store.is_own_address(&reconn_id, "manual-reconn@corp.test").unwrap());

    // Reconnect B (400 then fallback 200): 2 hits (+2 -> 3), MERGES existing-proxy + upn-reconn.
    reconn_mode.store(1, Ordering::SeqCst);
    let out_400 = crate::provider::oauth::sign_in(&sign_in_cfg, &reconn_env, mk_grant()).unwrap();
    assert_eq!(reconn_hits.load(Ordering::SeqCst), 3);
    assert_eq!(out_400["providerAliasesPartial"], json!(true));
    let id_b = store.connect_account(out_400).unwrap();
    assert_eq!(id_b, reconn_id);
    assert!(
        store.is_own_address(&reconn_id, "existing-proxy@corp.test").unwrap(),
        "R15 Item 1: reconnect HTTP 400 fallback must MERGE and preserve existing proxy aliases"
    );
    assert!(
        store.is_own_address(&reconn_id, "upn-reconn@corp.test").unwrap(),
        "R15 Item 1: reconnect HTTP 400 fallback must merge reduced UPN alias"
    );
    assert!(
        store.config(&reconn_id).unwrap().get("providerAliasesPartial").is_none(),
        "R15 Item 1: transient providerAliasesPartial flag must not persist in store"
    );
    assert!(store.is_own_address(&reconn_id, "manual-reconn@corp.test").unwrap());

    // Reconnect C (complete 200): 1 hit (+1 -> 4), replaces full providerAliases while keeping manual.
    reconn_mode.store(2, Ordering::SeqCst);
    let out_200 = crate::provider::oauth::sign_in(&sign_in_cfg, &reconn_env, mk_grant()).unwrap();
    assert_eq!(reconn_hits.load(Ordering::SeqCst), 4);
    assert!(out_200.get("providerAliasesPartial").is_none());
    store.connect_account(out_200).unwrap();
    assert!(store.is_own_address(&reconn_id, "complete-reconn@corp.test").unwrap());
    assert!(!store.is_own_address(&reconn_id, "existing-proxy@corp.test").unwrap());
    assert!(!store.is_own_address(&reconn_id, "upn-reconn@corp.test").unwrap());
    assert!(store.is_own_address(&reconn_id, "manual-reconn@corp.test").unwrap());
}

/// Round-14/15 P2 + P3-b + Items 2, 3, 4, 5:
/// - Drives production `crate::dispatch` (begin + duplicate-save guard) and `crate::alias_save_outcome`
///   pure outcome parser instead of bypassing production dispatch.
/// - Reopening Aliases while a save is pending shows the pending list and disables Save/edits;
///   failure on a reopened dialog restores the pending list so edits aren't lost on retry.
/// - Late background reader account snapshots (captured before Save A) cannot roll back a
///   completed alias save on the stale-form path (`aliases_version` / `preserve_newer_aliases`).
/// - Disabled `ChipRemoveButton` uses `Colors.chip-disabled` (>= 4.5:1 WCAG contrast in light & dark)
///   and BOTH disabled `ChipRemoveButton` and disabled `Action` render zero hover/pressed visual change.
#[test]
fn r14_01_inflight_alias_save_and_disabled_chip_contrast() {
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        platform::{PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, Model,
    };
    ensure_headless_slint();

    // 0. R15 Item 3: Unit-test pure `crate::alias_save_outcome` across all reply shapes.
    assert_eq!(
        crate::alias_save_outcome(&Ok(json!({"ok": true, "aliases": ["a@corp.test"], "version": 3}))),
        (Some((vec!["a@corp.test".to_owned()], 3)), None)
    );
    assert_eq!(
        crate::alias_save_outcome(&Ok(json!({"error": "Disk full"}))),
        (None, Some("Disk full"))
    );
    assert_eq!(
        crate::alias_save_outcome(&Err("Worker crashed".into())),
        (None, Some("Worker crashed"))
    );
    assert_eq!(
        crate::alias_save_outcome(&Ok(json!({"ok": true}))),
        (None, None)
    );

    let wcag_contrast = |a: slint::Color, b: slint::Color| -> f64 {
        let lin = |c: u8| -> f64 {
            let s = c as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        let lum = |col: slint::Color| -> f64 {
            0.2126 * lin(col.red()) + 0.7152 * lin(col.green()) + 0.0722 * lin(col.blue())
        };
        let (l1, l2) = (lum(a), lum(b));
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    };

    // 1. P3-b: Live Slint `Colors.chip-disabled` achieves >= 4.5:1 (>= 3:1) WCAG contrast
    //    against `Colors.chip` in both light and dark themes and stays distinct from active `chip-ink`.
    {
        let ui = crate::Desktop::new().unwrap();
        let colors = ui.global::<crate::Colors>();
        for dark in [false, true] {
            ui.set_dark(dark);
            let chip_bg = colors.get_chip();
            let chip_dis = colors.get_chip_disabled();
            let chip_ink = colors.get_chip_ink();
            assert_ne!(
                chip_dis, chip_ink,
                "R14 P3-b (dark={dark}): disabled chip remove color must be visually distinct from active chip-ink"
            );
            let ratio = wcag_contrast(chip_dis, chip_bg);
            assert!(
                ratio >= 4.5,
                "R14 P3-b (dark={dark}): Colors.chip-disabled vs Colors.chip contrast must be >= 4.5:1 (got {ratio:.2}:1)"
            );
        }
    }

    // 2. P2 + R15 Items 2, 3, 4, 5 in both EN and AR.
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let acct = "r14-01";
        store
            .save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9"))
            .unwrap();
        let accounts = store.accounts().unwrap();

        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::PhysicalSize::new(1200, 900));
        ui.show().unwrap();
        let mut w =
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let queues = crate::WorkQueues {
            inspect: tx.clone(),
            sign_in: tx.clone(),
            local: tx.clone(),
            provider: tx.clone(),
            background: tx.clone(),
            toggles: tx,
        };

        let save_lbl = crate::i18n::tr("Save");
        let cancel_lbl = crate::i18n::tr("Cancel");
        let wait_msg = crate::i18n::tr("Wait for the previous aliases save to finish.");

        // Open Aliases, add A, submit Save through production `crate::dispatch`!
        let _ = w.account_setting("Aliases", 0, &ui).unwrap();
        assert!(w.add_alias("a@corp.test", &ui));
        let form_a = w.form_version;
        let req_a = w.submit("Save", &ui);
        crate::dispatch(&queues, &mut w, &ui, req_a);
        let work_a = rx.try_recv().expect("dispatch must queue aliases save A");
        assert_eq!(work_a.request["op"], "aliases");
        assert_eq!(work_a.request["body"]["aliases"], json!(["a@corp.test"]));
        assert_eq!(w.alias_saving.get(acct), Some(&vec!["a@corp.test".to_owned()]));
        assert!(ui.get_busy());

        // R15 Item 3: Duplicate-save guard through production `crate::dispatch` must refuse
        // an overlapping aliases save and queue ZERO second jobs!
        crate::dispatch(
            &queues,
            &mut w,
            &ui,
            Ok(Some(json!({
                "op": "aliases",
                "account": acct,
                "body": {"aliases": ["overlap@corp.test"]}
            }))),
        );
        assert!(
            rx.try_recv().is_err(),
            "R15 Item 3 ({lang:?}): crate::dispatch duplicate-save guard must not queue overlapping alias save"
        );
        assert_eq!(ui.get_status().as_str(), wait_msg);

        // Dialog Save action must be visually & accessibly disabled while busy; Cancel stays enabled.
        let save_btn = ElementHandle::find_by_accessible_label(&ui, save_lbl)
            .next()
            .expect("Save button");
        let cancel_btn = ElementHandle::find_by_accessible_label(&ui, cancel_lbl)
            .next()
            .expect("Cancel button");
        assert_eq!(
            save_btn.accessible_enabled(),
            Some(false),
            "R14 P2 ({lang:?}): Save button must be disabled while alias save is busy"
        );
        assert_eq!(
            cancel_btn.accessible_enabled(),
            Some(true),
            "R14 P2 ({lang:?}): Cancel button must remain enabled while alias save is busy"
        );

        // P3-b + R15 Item 5 pixel check: hovering & pressing BOTH disabled ChipRemoveButton AND
        // disabled Save `Action` produces ZERO pixel change in both light and dark themes.
        slint::platform::update_timers_and_animations();
        let rm_a_lbl = crate::i18n::tr1("Remove {}", &"a@corp.test");
        let rm_a = ElementHandle::find_by_accessible_label(&ui, &rm_a_lbl)
            .next()
            .expect("Remove a@corp.test");
        assert_eq!(rm_a.accessible_enabled(), Some(false));
        let assert_no_hover_change = |el: &ElementHandle, desc: &str| {
            for dark in [false, true] {
                ui.set_dark(dark);
                slint::platform::update_timers_and_animations();
                let pos = el.absolute_position();
                let sz = el.size();
                let cx = pos.x + sz.width / 2.0;
                let cy = pos.y + sz.height / 2.0;
                let x0 = (pos.x.floor() as usize).min(1199);
                let y0 = (pos.y.floor() as usize).min(899);
                let x1 = ((pos.x + sz.width).ceil() as usize).min(1200);
                let y1 = ((pos.y + sz.height).ceil() as usize).min(900);
                ui.window().dispatch_event(WindowEvent::PointerMoved {
                    position: LogicalPosition::new(1.0, 1.0),
                });
                slint::platform::update_timers_and_animations();
                let before = ui.window().take_snapshot().unwrap();
                ui.window().dispatch_event(WindowEvent::PointerMoved {
                    position: LogicalPosition::new(cx, cy),
                });
                ui.window().dispatch_event(WindowEvent::PointerPressed {
                    position: LogicalPosition::new(cx, cy),
                    button: PointerEventButton::Left,
                });
                slint::platform::update_timers_and_animations();
                let pressed = ui.window().take_snapshot().unwrap();
                ui.window().dispatch_event(WindowEvent::PointerReleased {
                    position: LogicalPosition::new(cx, cy),
                    button: PointerEventButton::Left,
                });
                slint::platform::update_timers_and_animations();
                let after = ui.window().take_snapshot().unwrap();
                let stride = before.width() as usize;
                let mut diff_px = 0usize;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let px = before.as_slice()[y * stride + x];
                        if px != pressed.as_slice()[y * stride + x]
                            || px != after.as_slice()[y * stride + x]
                        {
                            diff_px += 1;
                        }
                    }
                }
                assert_eq!(
                    diff_px, 0,
                    "R14/15 ({lang:?}, dark={dark}): disabled {desc} must show no hover/pressed styling"
                );
            }
            ui.set_dark(false);
        };
        assert_no_hover_change(&rm_a, "ChipRemoveButton");
        assert_no_hover_change(&save_btn, "Action (Save)");

        // User clicks Cancel while worker A is STILL pending, then immediately reopens Aliases!
        w.close_form(&ui);
        assert!(w.alias_saving.contains_key(acct));
        let _ = w.account_setting("Aliases", 0, &ui).unwrap();

        // Reopened dialog must show the pending list `["a@corp.test"]`, set busy=true, show the
        // localized wait message, disable Save & edit controls, and refuse overlapping Save!
        assert_eq!(ui.get_alias_chips().row_count(), 1);
        assert_eq!(
            ui.get_alias_chips().row_data(0).unwrap().as_str(),
            "a@corp.test",
            "R14 P2 ({lang:?}): reopening Aliases while save is in flight must show pending list"
        );
        assert!(ui.get_busy());
        assert_eq!(ui.get_status().as_str(), wait_msg);
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, save_lbl)
                .next()
                .unwrap()
                .accessible_enabled(),
            Some(false)
        );
        assert!(!w.add_alias("b@corp.test", &ui));
        let dup_err = w.submit("Save", &ui).unwrap_err().to_string();
        assert_eq!(dup_err, wait_msg);

        // R15 Item 4 (Failure path while reopened): worker A fails -> clears ownership, unlocks
        // dialog, surfaces error, AND RESTORES the pending list `["a@corp.test"]` so user can retry!
        let stale_fail = w.form_version != form_a;
        assert!(stale_fail);
        let fail_reply: std::result::Result<Value, String> = Err("Save failed.".into());
        let (fail_saved, fail_err) = crate::alias_save_outcome(&fail_reply);
        w.finish_alias_save(
            acct,
            fail_saved.as_ref().map(|(a, v)| (a.as_slice(), *v)),
            stale_fail,
            fail_err,
            &ui,
        );
        assert!(
            !w.alias_saving.contains_key(acct),
            "R14 P2 ({lang:?}): failed alias save must clear in-flight tracking"
        );
        assert!(!ui.get_busy());
        assert_eq!(
            ui.get_alias_chips().row_count(),
            1,
            "R15 Item 4 ({lang:?}): failed save on reopened dialog must restore pending list instead of discarding edits"
        );
        assert_eq!(
            ui.get_alias_chips().row_data(0).unwrap().as_str(),
            "a@corp.test",
            "R15 Item 4 ({lang:?}): restored pending chip must match the failed save's list"
        );
        assert!(store.accounts().unwrap()[0].aliases.is_empty());
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, save_lbl)
                .next()
                .unwrap()
                .accessible_enabled(),
            Some(true)
        );

        // R15 Item 2 (Exact 5-step late-reader snapshot scenario):
        // 1. A background reader captures the OLD accounts snapshot (`aliases: []`, version 0)
        //    BEFORE Save A completes.
        let list_query = crate::reader::Query::List {
            account: acct.into(),
            kind: "none".into(),
            folder: String::new(),
            query: String::new(),
            page: 0,
            window: Default::default(),
            label: false,
            conversations: false,
            expanded: String::new(),
            tab: None,
            inbox_folder: None,
            reach: Default::default(),
            after: None,
            sort: crate::list_sort::MailSort::default(),
            picked: vec![],
        };
        let crate::reader::Data::List(
            stale_rows,
            stale_accounts,
            stale_local,
            stale_unread,
            ..,
        ) = crate::reader::read(&store, list_query, 0, &mut None, || false).unwrap()
        else {
            panic!("expected Data::List");
        };
        assert!(stale_accounts[0].aliases.is_empty());
        assert_eq!(stale_accounts[0].aliases_version, 0);

        // 2. User retries Save A (with the restored pending `["a@corp.test"]`) through `crate::dispatch`,
        //    then clicks Cancel (`close_form`) while worker A is in flight!
        let form_a2 = w.form_version;
        let req_a2 = w.submit("Save", &ui);
        crate::dispatch(&queues, &mut w, &ui, req_a2);
        let work_a2 = rx.try_recv().expect("dispatch must queue retry save A");
        w.close_form(&ui);

        // 3. Worker A commits on disk and completes on the stale-form path (no refresh scheduled!).
        let res_a = crate::jobs::execute(&store, acct, work_a2.request).unwrap();
        assert_eq!(res_a["version"], json!(1));
        let ok_reply: std::result::Result<Value, String> = Ok(res_a);
        let (saved_a, err_a) = crate::alias_save_outcome(&ok_reply);
        let stale_ok = w.form_version != form_a2;
        assert!(stale_ok);
        w.finish_alias_save(
            acct,
            saved_a.as_ref().map(|(a, v)| (a.as_slice(), *v)),
            stale_ok,
            err_a,
            &ui,
        );
        assert!(!w.alias_saving.contains_key(acct));

        // 4. The late reader now installs its OLDER pre-Save-A snapshot via `Workspace::present`!
        w.present(stale_rows, stale_accounts, stale_local, stale_unread, &ui)
            .unwrap();

        // 5. Reopening Aliases must STILL show `["a@corp.test"]` (late snapshot did NOT roll it back!),
        //    and adding B + saving produces `["a@corp.test", "b@corp.test"]` at version 2!
        let _ = w.account_setting("Aliases", 0, &ui).unwrap();
        assert!(!ui.get_busy());
        assert_eq!(
            ui.get_alias_chips().row_count(),
            1,
            "R15 Item 2 ({lang:?}): late reader snapshot must NOT undo completed alias save A"
        );
        assert_eq!(
            ui.get_alias_chips().row_data(0).unwrap().as_str(),
            "a@corp.test"
        );
        assert!(w.add_alias("b@corp.test", &ui));
        let req_ab = w.submit("Save", &ui);
        crate::dispatch(&queues, &mut w, &ui, req_ab);
        let work_ab = rx.try_recv().expect("dispatch must queue save AB");
        assert_eq!(work_ab.request["body"]["aliases"], json!(["a@corp.test", "b@corp.test"]));
        let res_ab = crate::jobs::execute(&store, acct, work_ab.request).unwrap();
        assert_eq!(res_ab["version"], json!(2));
        let ok_ab: std::result::Result<Value, String> = Ok(res_ab.clone());
        let (saved_ab, err_ab) = crate::alias_save_outcome(&ok_ab);
        w.finish_alias_save(
            acct,
            saved_ab.as_ref().map(|(a, v)| (a.as_slice(), *v)),
            false,
            err_ab,
            &ui,
        );
        w.account_setting_saved(acct, "aliases", &res_ab, &ui);
        w.close_form(&ui);

        let final_acc = store.accounts().unwrap().into_iter().find(|a| a.id == acct).unwrap();
        assert_eq!(
            final_acc.aliases,
            vec!["a@corp.test".to_owned(), "b@corp.test".to_owned()],
            "R15 Item 2 ({lang:?}): subsequent alias edit B after late snapshot must preserve alias A"
        );
        assert_eq!(final_acc.aliases_version, 2);
        ui.hide().unwrap();
    }
}

/// Round-16 Items 1 & 5 (Astra P2 + Opus P3-1 + Opus P3-3):
/// - Item 1: Graph `/me` HTTP 200 is classified as complete ONLY when `proxyAddresses` is an
///   array (explicit `[]` still replaces stored proxies). Omitted or `null` `proxyAddresses` is
///   treated as partial and merges into existing `providerAliases` on both sync and reconnect.
/// - Item 5: When the ID token has no `@` email, a non-401 error on the full `/me` query retries
///   `$select=mail,userPrincipalName` solely to recover the sign-in address while marking it
///   partial (never wiping stored proxies); HTTP 401 fails immediately without retrying.
#[test]
fn r16_01_graph_incomplete_200_merges_and_no_at_id_token_fallback() {
    // Part A: Sync path (`jobs::execute` "sync")
    let sync_mode = Arc::new(AtomicUsize::new(0));
    let sm = sync_mode.clone();
    let base_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let bh = base_holder.clone();
    let (graph_base, _) = crate::provider::fixtures::http(move |r| {
        let path = r.path.split('?').next().unwrap_or(&r.path);
        if path == "/v1.0/me" {
            return match sm.load(Ordering::SeqCst) {
                // 0: 200 omitting `proxyAddresses` -> partial (merge!)
                0 => (
                    200,
                    json!({
                        "mail": "me@corp.test",
                        "userPrincipalName": "upn-omitted@corp.test"
                    })
                    .to_string(),
                ),
                // 1: 200 with `proxyAddresses: null` -> partial (merge!)
                1 => (
                    200,
                    json!({
                        "mail": "me@corp.test",
                        "userPrincipalName": "upn-null@corp.test",
                        "proxyAddresses": Value::Null
                    })
                    .to_string(),
                ),
                // 2: 200 with explicit empty `proxyAddresses: []` -> complete (replace!)
                _ => (
                    200,
                    json!({
                        "mail": "me@corp.test",
                        "proxyAddresses": []
                    })
                    .to_string(),
                ),
            };
        }
        if path.starts_with("/v1.0/me/mailFolders/inbox") {
            if path.ends_with("/messages/delta") {
                let b = bh.lock().unwrap().clone();
                return (
                    200,
                    json!({"value": [], "@odata.deltaLink": format!("{b}/v1.0/me/mailFolders/inbox/messages/delta?tok=1")})
                        .to_string(),
                );
            }
            return (200, json!({"id": "inbox", "displayName": "Inbox"}).to_string());
        }
        if path == "/v1.0/me/mailFolders" {
            return (
                200,
                json!({"value": [{"id": "inbox", "displayName": "Inbox"}]}).to_string(),
            );
        }
        (404, "{}".into())
    });
    *base_holder.lock().unwrap() = graph_base.clone();

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let sync_id = store
        .connect_account(json!({
            "provider": "outlook",
            "clientId": "5182090e-0573-4349-9975-bb5106527f51",
            "homeId": "u-r16.9188040d-6c67-4c5b-b112-36a304b66dad",
            "email": "me@corp.test",
            "providerAliases": ["existing-proxy@corp.test"],
            "categoryConsentMissing": true,
            "oauth": {"accessToken": "tok", "refreshToken": "ref", "expiresAt": chrono::Utc::now().timestamp() + 3600},
            "testEnv": {"graph": format!("{graph_base}/v1.0"), "authority": graph_base},
            "folders": [{"id": "inbox", "name": "Inbox", "role": "inbox", "roleSource": "provider"}]
        }))
        .unwrap();
    store
        .set_aliases(&sync_id, &["manual@corp.test".to_owned()])
        .unwrap();

    // Sync with omitted `proxyAddresses` -> merges into existing proxies!
    sync_mode.store(0, Ordering::SeqCst);
    crate::jobs::execute(&store, &sync_id, json!({"op": "sync"})).unwrap();
    assert!(
        store.is_own_address(&sync_id, "existing-proxy@corp.test").unwrap(),
        "R16 Item 1: sync 200 omitting proxyAddresses must NOT wipe existing proxies"
    );
    assert!(store.is_own_address(&sync_id, "upn-omitted@corp.test").unwrap());
    assert!(store.is_own_address(&sync_id, "manual@corp.test").unwrap());

    // Sync with `proxyAddresses: null` -> merges into existing proxies!
    let mut cfg = store.config(&sync_id).unwrap();
    cfg["providerAliasesFetchedAt"] = json!(chrono::Utc::now().timestamp() - 90_000);
    store.save_config(&sync_id, &cfg).unwrap();
    sync_mode.store(1, Ordering::SeqCst);
    crate::jobs::execute(&store, &sync_id, json!({"op": "sync"})).unwrap();
    assert!(
        store.is_own_address(&sync_id, "existing-proxy@corp.test").unwrap(),
        "R16 Item 1: sync 200 with proxyAddresses: null must NOT wipe existing proxies"
    );
    assert!(store.is_own_address(&sync_id, "upn-omitted@corp.test").unwrap());
    assert!(store.is_own_address(&sync_id, "upn-null@corp.test").unwrap());

    // Sync with explicit `proxyAddresses: []` -> complete response replaces stored proxies!
    let mut cfg = store.config(&sync_id).unwrap();
    cfg["providerAliasesFetchedAt"] = json!(chrono::Utc::now().timestamp() - 90_000);
    store.save_config(&sync_id, &cfg).unwrap();
    sync_mode.store(2, Ordering::SeqCst);
    crate::jobs::execute(&store, &sync_id, json!({"op": "sync"})).unwrap();
    assert!(
        !store.is_own_address(&sync_id, "existing-proxy@corp.test").unwrap(),
        "R16 Item 1: sync 200 with explicit proxyAddresses: [] must replace stored proxies"
    );
    assert!(!store.is_own_address(&sync_id, "upn-omitted@corp.test").unwrap());
    assert!(!store.is_own_address(&sync_id, "upn-null@corp.test").unwrap());
    assert!(store.is_own_address(&sync_id, "manual@corp.test").unwrap());

    // Part B + Part C: Reconnect path (`oauth::sign_in` + `Store::connect_account`)
    let make_b64 = |v: Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string().as_bytes())
    };
    let tid = "33333333-4444-5555-6666-777777777777";
    let client_info = make_b64(json!({"uid": "u-r16-re", "utid": tid}));
    let id_token_with_at = format!(
        "{}.{}.sig",
        make_b64(json!({"alg": "none"})),
        make_b64(json!({"preferred_username": "re16@corp.test", "oid": "u-r16-re", "tid": tid}))
    );
    let id_token_no_at = format!(
        "{}.{}.sig",
        make_b64(json!({"alg": "none"})),
        make_b64(json!({"preferred_username": "handle-without-at", "oid": "u-r16-re", "tid": tid}))
    );
    let use_no_at = Arc::new(AtomicBool::new(false));
    let una = use_no_at.clone();
    let re_mode = Arc::new(AtomicUsize::new(0));
    let rm = re_mode.clone();
    let me_hits = Arc::new(AtomicUsize::new(0));
    let mh = me_hits.clone();
    let (re_base, _) = crate::provider::fixtures::http(move |r| {
        let path = r.path.split('?').next().unwrap_or(&r.path);
        if path == "/token" {
            let tok = if una.load(Ordering::SeqCst) {
                id_token_no_at.clone()
            } else {
                id_token_with_at.clone()
            };
            return (
                200,
                json!({
                    "access_token": "tok-r16",
                    "refresh_token": "ref-r16",
                    "expires_in": 3600,
                    "scope": crate::provider::oauth::SIGN_IN_SCOPES,
                    "client_info": client_info,
                    "id_token": tok
                })
                .to_string(),
            );
        }
        if path == "/v1.0/me" {
            mh.fetch_add(1, Ordering::SeqCst);
            return match rm.load(Ordering::SeqCst) {
                // 0: 200 omitting `proxyAddresses` -> partial
                0 => (
                    200,
                    json!({
                        "mail": "re16@corp.test",
                        "userPrincipalName": "re16-omitted@corp.test"
                    })
                    .to_string(),
                ),
                // 1: 200 with `proxyAddresses: null` -> partial
                1 => (
                    200,
                    json!({
                        "mail": "re16@corp.test",
                        "userPrincipalName": "re16-null@corp.test",
                        "proxyAddresses": Value::Null
                    })
                    .to_string(),
                ),
                // 2: 200 with explicit `proxyAddresses: []` -> complete
                2 => (
                    200,
                    json!({
                        "mail": "re16@corp.test",
                        "proxyAddresses": []
                    })
                    .to_string(),
                ),
                // 3 (Item 5): full query returns 403/500, reduced returns 200 to recover email
                3 => {
                    if r.path.contains("proxyAddresses") {
                        (403, json!({"error": {"code": "Forbidden"}}).to_string())
                    } else {
                        (
                            200,
                            json!({
                                "mail": "re16@corp.test",
                                "userPrincipalName": "re16-recovered@corp.test"
                            })
                            .to_string(),
                        )
                    }
                }
                // 4 (Item 5): full query returns 401 -> must fail immediately without retry
                _ => (401, json!({"error": {"code": "InvalidAuthenticationToken"}}).to_string()),
            };
        }
        (404, "{}".into())
    });
    let re_env = crate::provider::Env {
        authority: re_base.clone(),
        graph: format!("{re_base}/v1.0"),
        https_only: false,
        ..Default::default()
    };
    let mk_grant = || -> crate::provider::oauth::Grant {
        serde_json::from_value(json!({
            "code": "c",
            "redirect": "http://localhost:12345",
            "verifier": "v"
        }))
        .unwrap()
    };
    let sign_in_cfg = json!({
        "provider": "outlook",
        "clientId": "11111111-1111-1111-1111-111111111111"
    });

    let re_id = store
        .connect_account(json!({
            "provider": "outlook",
            "clientId": "11111111-1111-1111-1111-111111111111",
            "homeId": format!("u-r16-re.{tid}"),
            "email": "re16@corp.test",
            "providerAliases": ["keep-proxy@corp.test"],
            "folders": [{"id": "inbox", "name": "Inbox", "role": "inbox", "roleSource": "provider"}]
        }))
        .unwrap();
    store
        .set_aliases(&re_id, &["keep-manual@corp.test".to_owned()])
        .unwrap();

    // Reconnect with omitted `proxyAddresses` -> partial, merges into `keep-proxy@corp.test`.
    re_mode.store(0, Ordering::SeqCst);
    let out0 = crate::provider::oauth::sign_in(&sign_in_cfg, &re_env, mk_grant()).unwrap();
    assert_eq!(out0["providerAliasesPartial"], json!(true));
    store.connect_account(out0).unwrap();
    assert!(
        store.is_own_address(&re_id, "keep-proxy@corp.test").unwrap(),
        "R16 Item 1: reconnect 200 omitting proxyAddresses must NOT wipe existing proxies"
    );
    assert!(store.is_own_address(&re_id, "re16-omitted@corp.test").unwrap());

    // Reconnect with `proxyAddresses: null` -> partial, merges into existing proxies.
    re_mode.store(1, Ordering::SeqCst);
    let out1 = crate::provider::oauth::sign_in(&sign_in_cfg, &re_env, mk_grant()).unwrap();
    assert_eq!(out1["providerAliasesPartial"], json!(true));
    store.connect_account(out1).unwrap();
    assert!(
        store.is_own_address(&re_id, "keep-proxy@corp.test").unwrap(),
        "R16 Item 1: reconnect 200 with proxyAddresses: null must NOT wipe existing proxies"
    );
    assert!(store.is_own_address(&re_id, "re16-null@corp.test").unwrap());

    // Part C (Item 5): ID-token without `@`, full `/me` returns 403 -> retries reduced `/me`,
    // recovers sign-in email, marks partial, and merges without wiping stored proxies!
    use_no_at.store(true, Ordering::SeqCst);
    re_mode.store(3, Ordering::SeqCst);
    let hits_before = me_hits.load(Ordering::SeqCst);
    let out_rec = crate::provider::oauth::sign_in(&sign_in_cfg, &re_env, mk_grant()).unwrap();
    assert_eq!(me_hits.load(Ordering::SeqCst) - hits_before, 2);
    assert_eq!(out_rec["email"], json!("re16@corp.test"));
    assert_eq!(out_rec["providerAliasesPartial"], json!(true));
    store.connect_account(out_rec).unwrap();
    assert!(
        store.is_own_address(&re_id, "keep-proxy@corp.test").unwrap(),
        "R16 Item 5: no-@ ID-token fallback must mark partial and preserve stored proxies"
    );
    assert!(store.is_own_address(&re_id, "re16-recovered@corp.test").unwrap());

    // Part C (Item 5): ID-token without `@`, full `/me` returns 401 -> fails immediately (1 hit).
    re_mode.store(4, Ordering::SeqCst);
    let hits_401 = me_hits.load(Ordering::SeqCst);
    assert!(crate::provider::oauth::sign_in(&sign_in_cfg, &re_env, mk_grant()).is_err());
    assert_eq!(
        me_hits.load(Ordering::SeqCst) - hits_401,
        1,
        "R16 Item 5: 401 on full /me must fail immediately without calling reduced fallback"
    );

    // Reconnect with explicit `proxyAddresses: []` -> complete, replaces stored proxies.
    use_no_at.store(false, Ordering::SeqCst);
    re_mode.store(2, Ordering::SeqCst);
    let out2 = crate::provider::oauth::sign_in(&sign_in_cfg, &re_env, mk_grant()).unwrap();
    assert!(out2.get("providerAliasesPartial").is_none());
    store.connect_account(out2).unwrap();
    assert!(
        !store.is_own_address(&re_id, "keep-proxy@corp.test").unwrap(),
        "R16 Item 1: reconnect 200 with explicit proxyAddresses: [] must replace stored proxies"
    );
    assert!(store.is_own_address(&re_id, "keep-manual@corp.test").unwrap());
}

slint::slint! {
    #[edition = "1.19"]
    // The copy of Maktab-Kit that build.rs keeps for this macro.
    #[library_path(maktab_kit) = "target/maktab-kit-ui"]
    import { Action } from "src/ui/widgets.slint";
    export component DisabledActionProbe inherits Window {
        in-out property <bool> btn-enabled: true;
        in-out property <bool> sim-native-hover: false;
        in-out property <bool> sim-native-press: false;
        out property <bool> btn-hovered: btn.hovered;
        out property <bool> btn-down: btn.down;
        out property <int> trigger-count: 0;
        public function focus-btn() { btn.focus(); }
        btn := Action {
            x: 0px;
            y: 0px;
            text: "Save";
            enabled: root.btn-enabled;
            native-hovered: root.sim-native-hover;
            native-pressed: root.sim-native-press;
            trigger => { root.trigger-count += 1; }
        }
    }
}

/// Round-16 Items 2, 3, and 4 (Astra P2 + Astra P3 + Opus P3-4):
/// - Item 2: Late contact-photo picker decode completion (success or error) from contact A after
///   Cancel -> open contact B is dropped cleanly without modifying B; same-contact removal or
///   replacement also invalidates earlier in-flight picks.
/// - Item 3: Settings -> Contact photos preference `Action` buttons expose `accessible-checkable`
///   and `accessible-checked` in both EN and AR.
/// - Item 4: A focused `Action` that becomes disabled ignores keyboard Enter and Space as well as
///   pointer clicks.
#[test]
fn r16_02_late_contact_photo_pick_a11y_checks_and_disabled_action_keys() {
    use base64::Engine;
    use i_slint_backend_testing::ElementHandle;
    use slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, Model,
    };
    ensure_headless_slint();

    // 1. Item 4: Focused `Action` ignores Enter, Space, and clicks once disabled.
    {
        let probe = DisabledActionProbe::new().unwrap();
        probe.window().set_size(slint::LogicalSize::new(200.0, 60.0));
        probe.show().unwrap();
        probe.invoke_focus_btn();
        let send_key = |k: Key| {
            probe.window().dispatch_event(WindowEvent::KeyPressed { text: k.into() });
            probe.window().dispatch_event(WindowEvent::KeyReleased { text: k.into() });
        };
        let send_space = || {
            probe.window().dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
            probe.window().dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
        };
        send_key(Key::Return);
        send_space();
        assert_eq!(
            probe.get_trigger_count(),
            2,
            "R16 Item 4: enabled focused Action must fire on Enter and Space"
        );
        // Disable while focus is held -> Enter, Space, click, and native hover/press must all be ignored!
        probe.set_sim_native_hover(true);
        probe.set_sim_native_press(true);
        assert!(probe.get_btn_hovered() && probe.get_btn_down());
        probe.set_btn_enabled(false);
        assert!(
            !probe.get_btn_hovered() && !probe.get_btn_down(),
            "R17: disabled Action must suppress hovered/down even with native-hovered/native-pressed"
        );
        send_key(Key::Return);
        send_space();
        let pos = LogicalPosition::new(20.0, 16.0);
        probe.window().dispatch_event(WindowEvent::PointerPressed {
            position: pos,
            button: PointerEventButton::Left,
        });
        probe.window().dispatch_event(WindowEvent::PointerReleased {
            position: pos,
            button: PointerEventButton::Left,
        });
        assert_eq!(
            probe.get_trigger_count(),
            2,
            "R16 Item 4: disabled focused Action must ignore Enter, Space, and clicks"
        );
        probe.hide().unwrap();
    }

    // 2. Item 2 (late contact-photo pick) + Item 3 (Contact photos preference a11y state) in EN & AR.
    let a_png_b64 = base64::engine::general_purpose::STANDARD.encode(solid_png(64, 64, [200, 40, 40]));
    let b_png_b64 = base64::engine::general_purpose::STANDARD.encode(solid_png(64, 64, [40, 180, 70]));

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let acct = "r16-02";
        store
            .save_config(acct, &r4_work_outlook_cfg(acct, "http://127.0.0.1:9"))
            .unwrap();
        store
            .save_item(
                acct,
                "people",
                json!({
                    "id": "c-a",
                    "displayName": "Alice A",
                    "emailAddresses": [{"address": "alice@corp.test"}]
                }),
            )
            .unwrap();
        store
            .save_item(
                acct,
                "people",
                json!({
                    "id": "c-b",
                    "displayName": "Bob B",
                    "emailAddresses": [{"address": "bob@corp.test"}]
                }),
            )
            .unwrap();
        let accounts = store.accounts().unwrap();

        let ui = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        ui.window().set_size(slint::LogicalSize::new(1200.0, 900.0));
        let mut w =
            crate::workspace::Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();

        // Item 3: Settings -> Contact photos buttons expose `accessible-checkable` + `accessible-checked`.
        w.section = "Settings".into();
        w.refresh(&ui).unwrap();
        let show_lbl = crate::i18n::tr("Show contact photos");
        let init_lbl = crate::i18n::tr("Initials only");
        ui.set_show_contact_photos(true);
        let show_btn = ElementHandle::find_by_accessible_label(&ui, show_lbl)
            .next()
            .expect("Show contact photos button");
        let init_btn = ElementHandle::find_by_accessible_label(&ui, init_lbl)
            .next()
            .expect("Initials only button");
        assert_eq!(show_btn.accessible_checkable(), Some(true));
        assert_eq!(show_btn.accessible_checked(), Some(true));
        assert_eq!(init_btn.accessible_checkable(), Some(true));
        assert_eq!(init_btn.accessible_checked(), Some(false));
        ui.set_show_contact_photos(false);
        assert_eq!(show_btn.accessible_checked(), Some(false));
        assert_eq!(init_btn.accessible_checked(), Some(true));
        ui.set_show_contact_photos(true);

        // Item 2: Open Contact A -> start async photo pick -> Cancel -> open Contact B ->
        // late A success AND late A error must both be dropped without modifying B!
        let drain_people = |w: &mut crate::workspace::Workspace, ui: &crate::Desktop| {
            for lane in [crate::reader::Lane::List, crate::reader::Lane::Detail] {
                if let Some((gen, q)) = w.reader.take(lane) {
                    let mut pics = None;
                    let res = crate::reader::read(&store, q, gen, &mut pics, || false)
                        .map_err(|e| e.to_string());
                    crate::reader::answer(w, ui, lane, gen, res);
                }
            }
        };
        w.command("People", &ui).unwrap();
        drain_people(&mut w, &ui);
        // Edit Contact A (index 0: Alice A)
        w.command("Edit", &ui).unwrap();
        assert_eq!(ui.get_form().as_str(), "Contact");
        assert!(ui.get_form_contact_photo());
        assert_eq!(ui.get_fields().row_data(0).unwrap().value.as_str(), "Alice A");
        let (form_a, gen_a) = w.begin_contact_photo_pick(&ui).expect("begin pick on Contact A");
        assert!(ui.get_form_contact_photo_busy());

        // R17 Item 2(b): While photo decode is in flight, Save is disabled in the UI (Cancel stays
        // enabled) and Rust `submit("Save")` rejects with localized wait error.
        let save_lbl = crate::i18n::tr("Save");
        let cancel_lbl = crate::i18n::tr("Cancel");
        let choose_lbl = crate::i18n::tr("Choose photo");
        let remove_lbl = crate::i18n::tr("Remove photo");
        let photo_wait = crate::i18n::tr("Wait for the photo to finish loading.");
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, save_lbl)
                .next()
                .unwrap()
                .accessible_enabled(),
            Some(false),
            "R17 Item 2 ({lang:?}): Save must be disabled while contact photo decode is in flight"
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, cancel_lbl)
                .next()
                .unwrap()
                .accessible_enabled(),
            Some(true),
            "R17 Item 2 ({lang:?}): Cancel must remain enabled while contact photo decode is in flight"
        );
        assert_eq!(
            w.submit("Save", &ui).unwrap_err().to_string(),
            photo_wait,
            "R17 Item 2 ({lang:?}): Rust submit must reject Save while contact photo decode is in flight"
        );

        // Cancel Contact A while photo decode is in flight, then open Contact B (index 1: Bob B)!
        w.close_form(&ui);
        assert!(!ui.get_form_contact_photo_busy());
        w.pick(1, &ui).unwrap();
        drain_people(&mut w, &ui);
        w.command("Edit", &ui).unwrap();
        assert_eq!(ui.get_form().as_str(), "Contact");
        assert!(ui.get_form_contact_photo());
        assert_eq!(ui.get_fields().row_data(0).unwrap().value.as_str(), "Bob B");
        assert!(!ui.get_contact_has_photo());
        ui.set_status("".into());

        // Late success completion from A must be dropped and leave B untouched.
        assert!(
            !w.finish_contact_photo_pick(form_a, gen_a, Some(a_png_b64.clone()), &ui),
            "R16 Item 2 ({lang:?}): late photo decode from cancelled Contact A must be dropped"
        );
        assert!(!ui.get_contact_has_photo());
        let save_b = w.submit("Save", &ui).unwrap().expect("save Contact B job");
        assert_eq!(save_b["body"]["name"], json!("Bob B"));
        assert!(
            save_b["body"].get("photoPng").is_none(),
            "R16 Item 2 ({lang:?}): stale photo from Contact A must not stage into Contact B save"
        );

        // Late error completion from A must also be dropped without writing an error into B.
        assert!(
            !w.finish_contact_photo_pick(form_a, gen_a, None, &ui),
            "R16 Item 2 ({lang:?}): late photo decode error from Contact A must be dropped"
        );
        assert_eq!(
            ui.get_status().as_str(),
            "",
            "R16 Item 2 ({lang:?}): stale decode error from Contact A must not overwrite Contact B status"
        );

        // R17 Item 2(b): Cancelling the OS file picker clears `form_contact_photo_busy` and unblocks Save!
        let (form_bc, gen_bc) = w.begin_contact_photo_pick(&ui).expect("begin pick to cancel");
        assert!(ui.get_form_contact_photo_busy());
        assert!(w.submit("Save", &ui).is_err());
        w.cancel_contact_photo_pick(form_bc, gen_bc, &ui);
        assert!(
            !ui.get_form_contact_photo_busy(),
            "R17 Item 2 ({lang:?}): cancelling file picker must clear form_contact_photo_busy"
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, save_lbl)
                .next()
                .unwrap()
                .accessible_enabled(),
            Some(true),
            "R17 Item 2 ({lang:?}): cancelling file picker must re-enable Save"
        );
        assert!(w.submit("Save", &ui).unwrap().is_some());

        // Same-contact removal invalidates an earlier in-flight pick on Contact B AND unblocks Save.
        let (form_b1, gen_b1) = w.begin_contact_photo_pick(&ui).expect("begin pick b1");
        assert!(ui.get_form_contact_photo_busy());
        w.set_contact_photo(None, &ui);
        assert!(!ui.get_form_contact_photo_busy());
        assert!(
            !w.finish_contact_photo_pick(form_b1, gen_b1, Some(a_png_b64.clone()), &ui),
            "R16 Item 2 ({lang:?}): removing photo must invalidate earlier in-flight pick"
        );
        assert!(!ui.get_contact_has_photo());

        // Same-contact replacement invalidates the earlier pick while allowing the newer pick,
        // and finishing decode re-enables Save.
        let (form_b2, gen_b2) = w.begin_contact_photo_pick(&ui).expect("begin pick b2");
        let (form_b3, gen_b3) = w.begin_contact_photo_pick(&ui).expect("begin pick b3");
        assert!(!w.finish_contact_photo_pick(form_b2, gen_b2, Some(a_png_b64.clone()), &ui));
        assert!(ui.get_form_contact_photo_busy());
        assert!(w.finish_contact_photo_pick(form_b3, gen_b3, Some(b_png_b64.clone()), &ui));
        assert!(!ui.get_form_contact_photo_busy());
        assert!(ui.get_contact_has_photo());
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, save_lbl)
                .next()
                .unwrap()
                .accessible_enabled(),
            Some(true)
        );

        // R17 Item 2(a): While Save is busy (`ui.set_busy(true)`), Choose photo and Remove photo
        // buttons are disabled, and Rust `begin_contact_photo_pick` / `set_contact_photo` ignore mutations.
        ui.set_busy(true);
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, choose_lbl)
                .next()
                .expect("Choose photo button")
                .accessible_enabled(),
            Some(false),
            "R17 Item 2 ({lang:?}): Choose photo must be disabled while Save is busy"
        );
        assert_eq!(
            ElementHandle::find_by_accessible_label(&ui, remove_lbl)
                .next()
                .expect("Remove photo button")
                .accessible_enabled(),
            Some(false),
            "R17 Item 2 ({lang:?}): Remove photo must be disabled while Save is busy"
        );
        assert!(
            w.begin_contact_photo_pick(&ui).is_none(),
            "R17 Item 2 ({lang:?}): begin_contact_photo_pick must refuse starting a pick while Save is busy"
        );
        w.set_contact_photo(None, &ui);
        w.set_contact_photo(Some(a_png_b64.clone()), &ui);
        assert!(
            ui.get_contact_has_photo(),
            "R17 Item 2 ({lang:?}): set_contact_photo must be ignored while Save is busy"
        );
        ui.set_busy(false);

        let save_b_with_photo = w.submit("Save", &ui).unwrap().expect("save Contact B with photo");
        assert_eq!(save_b_with_photo["body"]["photoPng"], json!(b_png_b64));
        w.close_form(&ui);
    }
}

// =========================================================================
// Verified BIMI logos as contact avatars
// =========================================================================

/// Priority: the user's own contact photo, then the verified BIMI logo, then initials.
#[test]
fn verified_bimi_avatar_priority_contact_photo_then_logo_then_initials() {
    let logo = decode_photo(&solid_png(64, 64, [240, 200, 20])).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config("plain", &json!({"id":"plain","provider":"imap","email":"me@x.test"}))
        .unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(solid_png(64, 64, [220, 30, 30]));
    store
        .save_item(
            "plain",
            "people",
            json!({
                "id": "c-nadia",
                "displayName": "Nadia",
                "emailAddresses": [{"address": "nadia@acme.test"}],
                "photoPng": b64
            }),
        )
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let hook: BrandLogoLookup = Arc::new(move |_, addr, _| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        addr.ends_with("@acme.test").then(|| logo.clone())
    });
    let now = 1_700_000_000;

    let contact = fetch_avatar_with_brand(&store, "plain", "Nadia", "nadia@acme.test", now, Some(&hook)).unwrap();
    assert_eq!(
        contact.source,
        AvatarSource::ContactPhoto,
        "the user's own contact photo beats the brand logo"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "a contact photo must not even ask for the brand logo");

    let brand = fetch_avatar_with_brand(&store, "plain", "Acme News", "news@acme.test", now, Some(&hook)).unwrap();
    assert_eq!(brand.source, AvatarSource::BrandLogo, "with no contact photo the verified logo wins");
    assert!(brand.photo.is_some());

    let plain = fetch_avatar_with_brand(&store, "plain", "Sam Other", "sam@other.test", now, Some(&hook)).unwrap();
    assert_eq!(plain.source, AvatarSource::Initials, "with no photo and no logo, initials remain");
    assert!(plain.photo.is_none());
    assert_eq!(plain.initials, "SO");
}

/// The avatar slot keeps what it shows until the logo is ready, then swaps exactly once;
/// brand logos and the "no photo" answers they could replace are re-checked within the hour.
#[test]
fn verified_bimi_avatar_no_swap_until_ready_then_swaps_once() {
    let logo = decode_photo(&solid_png(64, 64, [240, 200, 20])).unwrap();
    let ready = Arc::new(AtomicBool::new(false));
    let ready_ref = ready.clone();
    let hook: BrandLogoLookup = Arc::new(move |_, _, _| ready_ref.load(Ordering::SeqCst).then(|| logo.clone()));
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    store
        .save_config("plain-ready", &json!({"id":"plain-ready","provider":"imap","email":"me@x.test"}))
        .unwrap();
    let delivered: Arc<Mutex<Vec<AvatarSource>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::with_brand_logo(store, true, Some(hook), move |_, _, av, _| {
        del_ref.lock().unwrap().push(av.source);
    });
    let req = AvatarRequest {
        account: "plain-ready".into(),
        name: "Acme".into(),
        address: "news@acme.test".into(),
        policy: AvatarPolicy::trusted_surface(),
    };

    loader.set_visible("plain-ready", std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        delivered.lock().unwrap().is_empty(),
        "no logo yet: nothing is delivered, so the slot keeps its current avatar; got {:?}",
        *delivered.lock().unwrap()
    );

    ready.store(true, Ordering::SeqCst);
    loader.set_visible("plain-ready", std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    loader.set_visible("plain-ready", std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        delivered.lock().unwrap().as_slice(),
        &[AvatarSource::BrandLogo],
        "once ready the logo is delivered exactly once, already decoded"
    );

    let now = chrono::Utc::now().timestamp();
    assert_eq!(
        loader.get_cached_at("plain-ready", "Acme", "news@acme.test", now).map(|a| a.source),
        Some(AvatarSource::BrandLogo)
    );
    assert_eq!(
        loader
            .get_cached_at("plain-ready", "Acme", "news@acme.test", now + BRAND_LOGO_TTL_SECS + 5)
            .map(|a| a.source),
        Some(AvatarSource::BrandLogo),
        "past its re-check time a brand logo is still shown (stale) while it is re-checked"
    );
    loader.drop_brand_logos();
    assert!(
        loader.get_cached_at("plain-ready", "Acme", "news@acme.test", now).is_none(),
        "turning sender logos off forgets brand logos"
    );

    // Expiry rules behind that.
    let t = 1_700_000_000;
    assert_eq!(mem_expiry(AvatarSource::ContactPhoto, t, t, true), t + CACHE_TTL_SECS);
    assert_eq!(mem_expiry(AvatarSource::BrandLogo, t, t, true), t + BRAND_LOGO_TTL_SECS);
    assert_eq!(mem_expiry(AvatarSource::Initials, t, t, true), t + BRAND_LOGO_TTL_SECS);
    assert_eq!(mem_expiry(AvatarSource::Initials, t, t, false), t + CACHE_TTL_SECS);

    let mut cache = WorkspaceAvatarCache::default();
    let logo2 = decode_photo(&solid_png(64, 64, [10, 10, 200])).unwrap();
    let photo = decode_photo(&solid_png(64, 64, [200, 10, 10])).unwrap();
    cache.insert(
        "a",
        "news@acme.test",
        t,
        ResolvedAvatar::with_photo(AvatarSource::BrandLogo, logo2, "Acme", "news@acme.test"),
    );
    cache.insert(
        "a",
        "nadia@acme.test",
        t,
        ResolvedAvatar::with_photo(AvatarSource::ContactPhoto, photo, "Nadia", "nadia@acme.test"),
    );
    assert_eq!(
        cache.get("a", "news@acme.test", t + BRAND_LOGO_TTL_SECS + 1).map(|a| a.source),
        Some(AvatarSource::BrandLogo),
        "the workspace cache serves a stale brand logo too"
    );
    assert!(cache.is_stale_brand_logo("a", "news@acme.test", t + BRAND_LOGO_TTL_SECS + 1));
    assert!(!cache.is_stale_brand_logo("a", "news@acme.test", t + 5));
    assert!(!cache.is_stale_brand_logo("a", "nadia@acme.test", t + BRAND_LOGO_TTL_SECS + 1));
    assert!(cache.get("a", "nadia@acme.test", t + BRAND_LOGO_TTL_SECS + 1).is_some());
    cache.drop_brand_logos();
    assert!(cache.get("a", "news@acme.test", t).is_none());
    assert_eq!(cache.len(), 1);
}

/// Mail rows and the Mail reading header take their verified logo from the per-message BIMI
/// pipeline: a domain brand logo leaves those slots alone (no second swap), while a contact
/// photo still takes the slot ahead of the per-message logo.
#[test]
fn verified_bimi_mail_row_keeps_per_message_logo_and_contact_photo_wins() {
    use slint::Model;
    struct Headless;
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(slint::platform::software_renderer::MinimalSoftwareWindow::new(
                slint::platform::software_renderer::RepaintBufferType::ReusedBuffer,
            ))
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless));

    let logo = decode_photo(&solid_png(64, 64, [240, 200, 20])).unwrap();
    let photo = decode_photo(&solid_png(64, 64, [220, 30, 30])).unwrap();
    let brand = ResolvedAvatar::with_photo(AvatarSource::BrandLogo, logo.clone(), "Acme", "news@acme.test");
    let dropped = brand.clone().without_brand_logo();
    assert_eq!(dropped.source, AvatarSource::Initials);
    assert!(dropped.photo.is_none());
    assert_eq!(dropped.initials, brand.initials);
    let contact = ResolvedAvatar::with_photo(AvatarSource::ContactPhoto, photo, "Acme", "news@acme.test");
    assert_eq!(contact.clone().without_brand_logo().source, AvatarSource::ContactPhoto);

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let ui = crate::Desktop::new().unwrap();
    ui.set_show_sender_logos(true);
    let acct = crate::store::Account {
        id: "a1".into(),
        email: "me@gmail.com".into(),
        provider: "imap".into(),
        folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
        ..Default::default()
    };
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![acct]).unwrap();
    w.set_avatars(Arc::new(AvatarLoader::new(store, true, |_, _, _, _| {})), true, &ui);
    let rm = std::rc::Rc::new(slint::VecModel::from(vec![crate::Row {
        title: "Invoice".into(),
        subtitle: "Acme".into(),
        logo: logo.to_slint_image(),
        has_logo: true,
        verified: true,
        verified_org: "Acme Corp".into(),
        show_avatar: true,
        ..Default::default()
    }]));
    w.seed_test_bimi_rows(
        vec![crate::store::Entry {
            id: "row-1".into(),
            title: "Invoice".into(),
            subtitle: "Acme".into(),
            sender_name: "Acme".into(),
            address: "news@acme.test".into(),
            folder: "INBOX".into(),
            verdict_known: true,
            authorship: AuthorshipVerdict::Signed,
            ..Default::default()
        }],
        rm.clone(),
        &ui,
    );

    w.apply_avatar("a1", "news@acme.test", brand, &ui);
    let row = rm.row_data(0).unwrap();
    assert!(row.has_logo, "the per-message verified logo stays");
    assert!(
        !row.has_avatar_photo,
        "a domain brand logo must not take a Mail row slot that shows the per-message logo"
    );

    w.apply_avatar("a1", "news@acme.test", contact, &ui);
    let row = rm.row_data(0).unwrap();
    assert!(
        row.has_avatar_photo,
        "the contact photo takes the slot (the list draws it ahead of the per-message logo)"
    );
}

/// Serve-stale-while-revalidate: past its re-check time a brand logo stays on screen, the
/// re-check is queued, an unchanged answer is not delivered again (no logo -> logo churn),
/// and only a definitive "no logo any more" replaces it, once.
#[test]
fn verified_bimi_avatar_stale_logo_is_served_while_rechecked() {
    let logo = decode_photo(&solid_png(64, 64, [240, 200, 20])).unwrap();
    let present = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let (present_ref, calls_ref) = (present.clone(), calls.clone());
    let hook: BrandLogoLookup = Arc::new(move |_, _, _| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        present_ref.load(Ordering::SeqCst).then(|| logo.clone())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    store
        .save_config("plain-stale", &json!({"id":"plain-stale","provider":"imap","email":"me@x.test"}))
        .unwrap();
    let delivered: Arc<Mutex<Vec<AvatarSource>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::with_brand_logo(store, true, Some(hook), move |_, _, av, _| {
        del_ref.lock().unwrap().push(av.source);
    });
    let req = AvatarRequest {
        account: "plain-stale".into(),
        name: "Acme".into(),
        address: "news@acme.test".into(),
        policy: AvatarPolicy::trusted_surface(),
    };
    loader.set_visible("plain-stale", std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(delivered.lock().unwrap().as_slice(), &[AvatarSource::BrandLogo]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // An hour and a bit later: still shown, and the next visible request re-checks it.
    loader.age_mem_for_test(BRAND_LOGO_TTL_SECS + 5);
    assert_eq!(
        loader.get_cached("plain-stale", "Acme", "news@acme.test").map(|a| a.source),
        Some(AvatarSource::BrandLogo),
        "a stale brand logo must stay on screen, never flash to initials"
    );
    loader.set_visible("plain-stale", std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the stale logo must be re-checked");
    assert_eq!(
        delivered.lock().unwrap().as_slice(),
        &[AvatarSource::BrandLogo],
        "an unchanged re-check must not be delivered again"
    );
    assert_eq!(
        loader.get_cached("plain-stale", "Acme", "news@acme.test").map(|a| a.source),
        Some(AvatarSource::BrandLogo)
    );

    // The mark expired or was revoked: the next re-check replaces the logo once.
    present.store(false, Ordering::SeqCst);
    loader.age_mem_for_test(BRAND_LOGO_TTL_SECS + 5);
    loader.set_visible("plain-stale", std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        delivered.lock().unwrap().as_slice(),
        &[AvatarSource::BrandLogo, AvatarSource::Initials],
        "a logo that is gone is replaced by initials exactly once"
    );
    assert!(
        !matches!(
            loader.get_cached("plain-stale", "Acme", "news@acme.test"),
            Some(a) if a.source == AvatarSource::BrandLogo
        ),
        "the gone logo must not be served any more"
    );
}

/// A lookup already running when "Show sender logos" is turned off never caches or shows
/// the brand logo it finds.
#[test]
fn verified_bimi_avatar_lookup_in_flight_when_logos_turned_off_is_dropped() {
    let logo = decode_photo(&solid_png(64, 64, [240, 200, 20])).unwrap();
    let entered = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let (entered_ref, release_ref) = (entered.clone(), release.clone());
    let hook: BrandLogoLookup = Arc::new(move |_, _, _| {
        {
            let (m, cv) = &*entered_ref;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
        let (m, cv) = &*release_ref;
        let mut go = m.lock().unwrap();
        while !*go {
            go = cv.wait(go).unwrap();
        }
        Some(logo.clone())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    store
        .save_config("plain-race", &json!({"id":"plain-race","provider":"imap","email":"me@x.test"}))
        .unwrap();
    let delivered: Arc<Mutex<Vec<AvatarSource>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::with_brand_logo(store, true, Some(hook), move |_, _, av, _| {
        del_ref.lock().unwrap().push(av.source);
    });
    loader.set_visible(
        "plain-race",
        &[AvatarRequest {
            account: "plain-race".into(),
            name: "Acme".into(),
            address: "news@acme.test".into(),
            policy: AvatarPolicy::trusted_surface(),
        }],
    );
    {
        let (m, cv) = &*entered;
        let mut inside = m.lock().unwrap();
        while !*inside {
            inside = cv.wait_timeout(inside, Duration::from_secs(5)).unwrap().0;
        }
    }
    // "Show sender logos" turned off while the lookup is inside the hook.
    loader.drop_brand_logos();
    {
        let (m, cv) = &*release;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert!(
        !delivered.lock().unwrap().contains(&AvatarSource::BrandLogo),
        "a brand logo found under the old setting must not be shown; got {:?}",
        *delivered.lock().unwrap()
    );
    assert!(
        loader.get_cached("plain-race", "Acme", "news@acme.test").is_none(),
        "nor cached"
    );
}

/// A directory photo outranks the verified logo, which is not even looked up.
#[test]
fn verified_bimi_avatar_directory_photo_beats_logo() {
    let dir_png = solid_png(64, 64, [20, 110, 235]);
    let server = MockServer::start(move |method, path, _| match (method, path) {
        ("GET", "/v1.0/users") => BinaryReply::json_ok(json!({"value": [{"id": "u-dir"}]})),
        ("GET", "/v1.0/users/u-dir/photos/96x96/$value") => BinaryReply::ok("image/png", dir_png.clone()),
        _ => BinaryReply::not_found(),
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let acct = "dir-vs-logo";
    store.save_config(acct, &r3_work_outlook_cfg(acct, &server.url)).unwrap();
    let logo = decode_photo(&solid_png(64, 64, [245, 200, 30])).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let hook: BrandLogoLookup = Arc::new(move |_, _, _| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        Some(logo.clone())
    });
    let policy = AvatarPolicy {
        folder: "inbox".into(),
        folder_role: "inbox".into(),
        suspicious: false,
        pictures_allowed: true,
        authorship: AuthorshipVerdict::Signed,
    };
    let now = chrono::Utc::now().timestamp();
    let out = resolve_avatar(&store, acct, "Colleague", "sender@example.test", now, &policy, Some(&hook), &|| false)
        .unwrap()
        .into_resolved("Colleague", "sender@example.test");
    assert_eq!(out.source, AvatarSource::DirectoryPhoto, "the directory photo outranks the logo");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the logo is not looked up when a photo exists");
}

/// People-section Workspace: past the re-check time the slot still resolves to the brand
/// logo and a re-check is queued; the same address on an unsigned or failed-auth thread
/// card never gets the logo cached for the contact.
#[test]
fn verified_bimi_people_slot_serves_stale_logo_and_never_leaks_to_unsigned_mail() {
    struct Headless;
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(slint::platform::software_renderer::MinimalSoftwareWindow::new(
                slint::platform::software_renderer::RepaintBufferType::ReusedBuffer,
            ))
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless));

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    store
        .save_config("a1", &json!({"id":"a1","provider":"imap","email":"me@gmail.com"}))
        .unwrap();
    let logo = decode_photo(&solid_png(64, 64, [240, 200, 20])).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let hook_logo = logo.clone();
    let hook: BrandLogoLookup = Arc::new(move |_, _, policy| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        policy.allows_photo().then(|| hook_logo.clone())
    });
    let loader = Arc::new(AvatarLoader::with_brand_logo(store, true, Some(hook), |_, _, _, _| {}));

    let ui = crate::Desktop::new().unwrap();
    let acct = crate::store::Account {
        id: "a1".into(),
        email: "me@gmail.com".into(),
        provider: "imap".into(),
        folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
        ..Default::default()
    };
    let mut w = crate::workspace::Workspace::new(crate::reader::Reader::manual(), vec![acct]).unwrap();
    w.set_avatars(loader.clone(), true, &ui);
    w.set_test_people(vec![crate::store::Entry {
        id: "p1".into(),
        title: "Acme News".into(),
        subtitle: "news@acme.test".into(),
        address: "news@acme.test".into(),
        ..Default::default()
    }]);

    // A logo shown an hour and more ago, now due for its re-check.
    let now = chrono::Utc::now().timestamp();
    let shown = ResolvedAvatar::with_photo(AvatarSource::BrandLogo, logo, "Acme News", "news@acme.test");
    w.apply_avatar_with_ts("a1", "news@acme.test", shown, now - BRAND_LOGO_TTL_SECS - 60, false, &ui);
    let trusted = AvatarPolicy::trusted_surface();
    assert_eq!(
        w.test_resolve_ui_avatar("Acme News", "news@acme.test", &trusted).source,
        AvatarSource::BrandLogo,
        "past its re-check time the People slot still shows the logo"
    );
    w.request_visible_avatars();
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "a re-check of the stale logo is queued and runs");
    assert_eq!(
        w.test_resolve_ui_avatar("Acme News", "news@acme.test", &trusted).source,
        AvatarSource::BrandLogo
    );

    // The same address on an unsigned or failed-auth thread card never gets that logo.
    for authorship in [
        AuthorshipVerdict::Failed,
        AuthorshipVerdict::PathOnly,
        AuthorshipVerdict::Unknown,
        AuthorshipVerdict::ForeignTenant,
    ] {
        let card = AvatarPolicy {
            folder: "INBOX".into(),
            folder_role: "inbox".into(),
            suspicious: false,
            pictures_allowed: true,
            authorship,
        };
        let av = w.test_resolve_ui_avatar("Acme News", "news@acme.test", &card);
        assert_eq!(av.source, AvatarSource::Initials, "{authorship:?} card must not show the logo");
        assert!(av.photo.is_none());
        assert!(loader.get_cached_for_policy("a1", "Acme News", "news@acme.test", &card).is_none());
    }
}

/// Turning sender logos ON while a lookup (started while they were off) is still running:
/// the fresh request is not deduplicated behind it, the logo appears without waiting for
/// any cache to age, and the old "no logo" answer neither caches nor replaces it.
#[test]
fn verified_bimi_avatar_turning_logos_on_with_lookup_in_flight_shows_logo() {
    let logo = decode_photo(&solid_png(64, 64, [240, 200, 20])).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let entered = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let (calls_ref, release_ref, entered_ref) = (calls.clone(), release.clone(), entered.clone());
    let hook: BrandLogoLookup = Arc::new(move |_, _, _| {
        if calls_ref.fetch_add(1, Ordering::SeqCst) == 0 {
            // First lookup: logos are off; it answers "no logo" only after the toggle.
            {
                let (m, cv) = &*entered_ref;
                *m.lock().unwrap() = true;
                cv.notify_all();
            }
            let (m, cv) = &*release_ref;
            let mut go = m.lock().unwrap();
            while !*go {
                go = cv.wait(go).unwrap();
            }
            return None;
        }
        Some(logo.clone())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    store
        .save_config("plain-on", &json!({"id":"plain-on","provider":"imap","email":"me@x.test"}))
        .unwrap();
    let delivered: Arc<Mutex<Vec<AvatarSource>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::with_brand_logo(store, true, Some(hook), move |_, _, av, _| {
        del_ref.lock().unwrap().push(av.source);
    });
    let req = AvatarRequest {
        account: "plain-on".into(),
        name: "Acme".into(),
        address: "news@acme.test".into(),
        policy: AvatarPolicy::trusted_surface(),
    };
    loader.set_visible("plain-on", std::slice::from_ref(&req));
    {
        let (m, cv) = &*entered;
        let mut inside = m.lock().unwrap();
        while !*inside {
            inside = cv.wait_timeout(inside, Duration::from_secs(5)).unwrap().0;
        }
    }
    // "Show sender logos" turned on: caches dropped, visible slots requested again.
    loader.drop_brand_logos();
    loader.set_visible("plain-on", std::slice::from_ref(&req));
    let dl = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < dl && !delivered.lock().unwrap().contains(&AvatarSource::BrandLogo) {
        std::thread::sleep(Duration::from_millis(10));
    }
    {
        let (m, cv) = &*release;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        delivered.lock().unwrap().as_slice(),
        &[AvatarSource::BrandLogo],
        "the fresh request must run beside the old one and show the logo, and the old answer must not replace it"
    );
    assert_eq!(
        loader.get_cached("plain-on", "Acme", "news@acme.test").map(|a| a.source),
        Some(AvatarSource::BrandLogo),
        "no aging needed: the logo is cached right away"
    );
}

/// A same-tenant Outlook sender still awaiting directory consent gets a non-cacheable skip;
/// the brand logo is still kept in memory for its re-check time, so a revoked logo is
/// replaced once instead of lingering.
#[test]
fn verified_bimi_avatar_consent_held_sender_logo_is_replaced_once_when_gone() {
    let server = MockServer::start(move |_, _, _| BinaryReply::not_found());
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "consent-held";
    let mut cfg = r3_work_outlook_cfg(acct, &server.url);
    cfg["directoryConsentMissing"] = json!(true);
    store.save_config(acct, &cfg).unwrap();
    let logo = decode_photo(&solid_png(64, 64, [245, 200, 30])).unwrap();
    let present = Arc::new(AtomicBool::new(true));
    let present_ref = present.clone();
    let hook: BrandLogoLookup = Arc::new(move |_, _, _| present_ref.load(Ordering::SeqCst).then(|| logo.clone()));
    let delivered: Arc<Mutex<Vec<AvatarSource>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::with_brand_logo(store, true, Some(hook), move |_, _, av, _| {
        del_ref.lock().unwrap().push(av.source);
    });
    let req = AvatarRequest {
        account: acct.into(),
        name: "Colleague".into(),
        address: "sender@example.test".into(),
        policy: AvatarPolicy {
            folder: "inbox".into(),
            folder_role: "inbox".into(),
            suspicious: false,
            pictures_allowed: true,
            authorship: AuthorshipVerdict::Signed,
        },
    };
    loader.set_visible(acct, std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(delivered.lock().unwrap().as_slice(), &[AvatarSource::BrandLogo]);
    assert_eq!(
        loader.get_cached(acct, "Colleague", "sender@example.test").map(|a| a.source),
        Some(AvatarSource::BrandLogo),
        "a brand logo from a non-cacheable skip is still kept for its re-check time"
    );
    assert_eq!(server.count(), 0, "consent-held lookups make no remote call");

    present.store(false, Ordering::SeqCst);
    loader.age_mem_for_test(BRAND_LOGO_TTL_SECS + 5);
    loader.set_visible(acct, std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(
        delivered.lock().unwrap().as_slice(),
        &[AvatarSource::BrandLogo, AvatarSource::Initials],
        "the gone logo is replaced once"
    );
}

/// A network failure during a re-check keeps the logo on screen and delivers nothing new.
#[test]
fn verified_bimi_avatar_network_failure_keeps_logo() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = "carddav-dead";
    // A CardDAV server that refuses connections.
    let dead = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_url = format!("http://{}/dav/", dead.local_addr().unwrap());
    drop(dead);
    store
        .save_config(
            acct,
            &json!({"id": acct, "provider": "imap", "email": "me@x.test", "carddavUrl": dead_url}),
        )
        .unwrap();
    let addr = "news@acme.test";
    let now = chrono::Utc::now().timestamp();
    // A fresh "no contact photo" answer on disk: the first lookup needs no network.
    let rev = store.avatar_purge_rev(acct).unwrap();
    assert!(store
        .put_cached_avatar_if_rev(acct, addr, &AvatarCacheEntry::no_photo(now, false), rev)
        .unwrap());
    let logo = decode_photo(&solid_png(64, 64, [240, 200, 20])).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let hook: BrandLogoLookup = Arc::new(move |_, _, _| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        Some(logo.clone())
    });
    let delivered: Arc<Mutex<Vec<AvatarSource>>> = Arc::new(Mutex::new(Vec::new()));
    let del_ref = delivered.clone();
    let loader = AvatarLoader::with_brand_logo(store.clone(), true, Some(hook), move |_, _, av, _| {
        del_ref.lock().unwrap().push(av.source);
    });
    let req = AvatarRequest {
        account: acct.into(),
        name: "Acme".into(),
        address: addr.into(),
        policy: AvatarPolicy::trusted_surface(),
    };
    loader.set_visible(acct, std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(5)));
    assert_eq!(delivered.lock().unwrap().as_slice(), &[AvatarSource::BrandLogo]);

    // The "no contact photo" answer has expired, so the re-check asks the dead server.
    let rev = store.avatar_purge_rev(acct).unwrap();
    assert!(store
        .put_cached_avatar_if_rev(
            acct,
            addr,
            &AvatarCacheEntry::no_photo(now - CACHE_TTL_SECS - 60, false),
            rev
        )
        .unwrap());
    loader.age_mem_for_test(BRAND_LOGO_TTL_SECS + 5);
    loader.set_visible(acct, std::slice::from_ref(&req));
    assert!(loader.wait_idle(Duration::from_secs(10)));
    assert_eq!(
        delivered.lock().unwrap().as_slice(),
        &[AvatarSource::BrandLogo],
        "a failed re-check delivers nothing new"
    );
    assert_eq!(
        loader.get_cached(acct, "Acme", addr).map(|a| a.source),
        Some(AvatarSource::BrandLogo),
        "the logo stays on screen through a network failure"
    );
}
