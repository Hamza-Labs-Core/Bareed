use super::*;
use std::{
    sync::{Arc, Barrier},
    time::Instant,
};
use store::{val, Store};
fn mail(subject: &str) -> Value {
    json!({"folder":"Inbox","subject":subject,"isRead":false,"categories":[],"from":{"emailAddress":{"address":"service@example.test"}},
    "body":{"content":"Fixture mail"},"receivedDateTime":"2026-12-10T09:00:00Z"})
}
#[test]
fn readers_and_unrelated_writers_progress_while_another_writer_is_held() {
    let tmp = tempfile::tempdir().unwrap();
    Store::open(tmp.path()).unwrap().test_held_write();
}
#[test]
fn contended_actions_are_atomic_and_do_not_cross_accounts() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    for a in ["first", "second"] {
        s.ingest(a, "same-id", mail("same subject"), &[]).unwrap();
    }
    let gate = Barrier::new(12);
    std::thread::scope(|scope| {
        for i in 0..12 {
            let s = &s;
            let gate = &gate;
            scope.spawn(move || {
                gate.wait();
                s.mail_action(
                    "first",
                    "same-id",
                    json!({"type":"categorize","value":format!("tag-{i}")}),
                )
                .unwrap();
            });
        }
    });
    assert_eq!(
        s.record("first", "Mail", "same-id").unwrap()["categories"]
            .as_array()
            .unwrap()
            .len(),
        12
    );
    let pending = s.pending("first").unwrap();
    assert_eq!(pending.len(), 12);
    for (i, (_, job)) in pending.iter().enumerate() {
        assert_eq!(job["sequence"], (i + 1) as u64);
    }
    assert!(s.pending("second").unwrap().is_empty());
    assert_eq!(
        s.record("second", "Mail", "same-id").unwrap()["categories"],
        json!([])
    );
    drop(s);
    assert_eq!(
        Store::open(tmp.path())
            .unwrap()
            .pending("first")
            .unwrap()
            .len(),
        12
    );
}
#[test]
fn duplicate_receive_and_send_claim_are_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let rule = json!({"enabled":true,"mode":"all","conditions":[{"field":"subject","op":"wildcard","value":"*STRASSE??"}],"actions":[{"type":"flag"}]});
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                s.merge_remote(
                    "A",
                    "remote",
                    &mail("die Straße42"),
                    std::slice::from_ref(&rule),
                )
                .unwrap()
            });
        }
    });
    assert_eq!(s.pending("A").unwrap().len(), 1);
    let id = s
        .save_item("A", "drafts", json!({"to":"me@example.test"}))
        .unwrap();
    let wins = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                if s.store_item("A", "drafts", json!({"id":id}), true).is_ok() {
                    wins.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            });
        }
    });
    assert_eq!(wins.load(std::sync::atomic::Ordering::SeqCst), 1);
}
#[test]
fn native_sample_workflows_and_theme_survive_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    s.set_theme("Dark").unwrap();
    jobs::execute(&s,"sample",json!({"op":"send","body":{"to":"me@example.test","subject":"native compose","body":"sample"}})).unwrap();
    assert_eq!(
        s.mail("sample", "Sent", "native", 0, false, false, &|| false)
            .unwrap()
            .len(),
        1
    );
    jobs::execute(
        &s,
        "sample",
        json!({"op":"item","kind":"tasks","body":{"title":"Task fixture","due":"2026-12-12"}}),
    )
    .unwrap();
    assert_eq!(
        s.items("sample", "tasks", "fixture", 0, &|| false)
            .unwrap()
            .len(),
        1
    );
    drop(s);
    assert_eq!(Store::open(tmp.path()).unwrap().theme().unwrap(), "Dark");
}
#[test]
#[ignore = "Local performance fixture, run explicitly with --ignored --nocapture"]
fn concurrent_multi_account_load() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let start = Instant::now();
    std::thread::scope(|scope| {
        for tenant in ["outlook-test", "proton-test", "imap-test"] {
            let s = &s;
            scope.spawn(move || {
                s.save_config(
                    tenant,
                    &json!({"id":tenant,"email":tenant,"provider":"fixture","folders":[]}),
                )
                .unwrap();
                for i in 0..4000 {
                    s.ingest(
                        tenant,
                        &format!("{i:06}"),
                        mail(&format!("Invoice {i:06}")),
                        &[],
                    )
                    .unwrap();
                }
            });
        }
    });
    let ingest = start.elapsed();
    let (mut pages, mut searches) = (vec![], vec![]);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..300 {
                s.mail_action(
                    "outlook-test",
                    &format!("{i:06}"),
                    json!({"type":"mark read"}),
                )
                .unwrap();
            }
        });
        for i in 0..120 {
            let t = Instant::now();
            assert_eq!(
                s.mail("proton-test", "Inbox", "", i % 60, false, false, &|| false)
                    .unwrap()
                    .len(),
                51
            );
            pages.push(t.elapsed());
            let t = Instant::now();
            assert_eq!(
                s.mail(
                    "imap-test",
                    "Inbox",
                    &format!("Invoice {:06}", i * 29),
                    0,
                    false,
                    false,
                    &|| false
                )
                .unwrap()
                .len(),
                1
            );
            searches.push(t.elapsed());
        }
    });
    pages.sort();
    searches.sort();
    println!("12,000 encrypted emails / three concurrent account writers: ingest {:.2}s. 120 page reads and 120 searches alongside 300 writes: page p50 {:?}, p95 {:?}; search p50 {:?}, p95 {:?}.",ingest.as_secs_f64(),pages[60],pages[113],searches[60],searches[113]);
    assert!(s.pending("imap-test").unwrap().is_empty());
}
#[test]
#[cfg(windows)]
#[ignore = "Starts the native window and a loopback TLS fixture. Build the release executable first."]
fn native_window_responds_and_closes_during_stalled_provider_io() {
    use std::{
        io::Read,
        net::TcpListener,
        process::{Child, Command},
        thread,
        time::Duration,
    };
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    struct FixtureProcess(Child);
    impl Drop for FixtureProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    unsafe extern "system" fn find(hwnd: HWND, data: isize) -> i32 {
        let search = unsafe { &mut *(data as *mut (u32, HWND)) };
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if pid == search.0 {
            let mut title = [0u16; 32];
            let n = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), 32) };
            if String::from_utf16_lossy(&title[..n as usize]) == "Bareed" {
                search.1 = hwnd;
                return 0;
            }
        }
        1
    }
    let tmp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.connect_account(json!({"email":"fixture@example.test","provider":"imap","imapHost":"127.0.0.1","smtpHost":"127.0.0.1",
        "imapPort":listener.local_addr().unwrap().port(),"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"fixture","password":"fixture","folders":[]})).unwrap();
    drop(store);
    // Test binaries live under target/release/deps or, with newer Cargo,
    // target/release/build/<package>/<hash>; the app is in target/release.
    let exe = std::env::current_exe()
        .unwrap()
        .ancestors()
        .skip(1)
        .map(|dir| dir.join("bareed-desktop.exe"))
        .find(|exe| exe.parent().is_some_and(|d| d.ends_with("release")) && exe.is_file())
        .expect("Build the release executable first");
    let mut app = FixtureProcess(
        Command::new(exe)
            .arg("--data-dir")
            .arg(tmp.path())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(14);
    let mut socket = loop {
        if let Ok((socket, _)) = listener.accept() {
            break socket;
        }
        assert!(
            Instant::now() < deadline,
            "Provider did not reach the local TLS fixture"
        );
        thread::sleep(Duration::from_millis(30));
    };
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut hello = [0; 5];
    socket.read_exact(&mut hello).unwrap();
    assert_eq!(hello[0], 22, "Expected a TLS handshake");
    let mut found: (u32, HWND) = (app.0.id(), std::ptr::null_mut());
    unsafe {
        EnumWindows(Some(find), (&raw mut found) as isize);
    }
    let hwnd = found.1;
    assert!(!hwnd.is_null());
    let mut icon = 0;
    assert_ne!(
        unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                ICON_BIG as usize,
                0,
                SMTO_ABORTIFHUNG,
                500,
                &mut icon,
            )
        },
        0
    );
    assert_ne!(icon, 0, "Desktop window did not receive its icon");
    unsafe {
        ShowWindowAsync(hwnd, SW_MINIMIZE);
    }
    let minimize_deadline = Instant::now() + Duration::from_secs(2);
    while unsafe { IsIconic(hwnd) } == 0 {
        assert!(
            Instant::now() < minimize_deadline,
            "Failed to minimize the desktop fixture"
        );
        thread::sleep(Duration::from_millis(20));
    }
    unsafe {
        PostMessageW(hwnd, crate::tray::TRAY, 1, WM_LBUTTONUP as isize);
    }
    // IsIconic turns false before Windows has moved the window back from
    // its minimized spot (-32000, -32000) and given it its normal size, and
    // the clicks below are placed from the client size. Wait for both.
    let restored = || {
        let mut window = windows_sys::Win32::Foundation::RECT::default();
        let mut client = windows_sys::Win32::Foundation::RECT::default();
        (unsafe { IsIconic(hwnd) == 0 && GetWindowRect(hwnd, &mut window) != 0 && GetClientRect(hwnd, &mut client) != 0 })
            && window.left > -32000
            && client.bottom > 300
    };
    let restore_deadline = Instant::now() + Duration::from_secs(2);
    while !restored() {
        assert!(
            Instant::now() < restore_deadline,
            "Tray callback did not restore Bareed"
        );
        thread::sleep(Duration::from_millis(20));
    }
    // Send a real appearance change through Slint while the provider is still stalled.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDpiForWindow(hwnd: HWND) -> u32;
        fn SetThreadDpiAwarenessContext(context: isize) -> isize;
    }
    let previous = unsafe { SetThreadDpiAwarenessContext(-4) };
    let dpi = unsafe { GetDpiForWindow(hwnd) } as i32;
    let mut rect = windows_sys::Win32::Foundation::RECT::default();
    assert_ne!(unsafe { GetClientRect(hwnd, &mut rect) }, 0);
    let click = |x: i32, y: i32| {
        let point = (((y * dpi / 96) << 16) | (x * dpi / 96)) as isize;
        unsafe {
            PostMessageW(hwnd, WM_MOUSEMOVE, 0, point);
            PostMessageW(hwnd, WM_LBUTTONDOWN, 1, point);
            PostMessageW(hwnd, WM_LBUTTONUP, 0, point);
        }
        thread::sleep(Duration::from_millis(150));
    };
    // Windows consumes the physical release during a native move or resize.
    // Both subsequent clicks must land on their first attempt for Dark to save.
    let native_drag = |x: i32, y: i32| {
        let point = (((y * dpi / 96) << 16) | (x * dpi / 96)) as isize;
        unsafe {
            PostMessageW(hwnd, WM_MOUSEMOVE, 0, point);
            PostMessageW(hwnd, WM_LBUTTONDOWN, 1, point);
        }
        // End Windows' modal sizing loop without injecting a client mouse-up.
        // Otherwise Windows can consume the next test click to end the resize.
        // An Escape that arrives before the loop starts is lost, so wait for
        // it, a while: Windows starts none for a window in the background.
        let in_move_size = || {
            let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            let thread = unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) };
            (unsafe { GetGUIThreadInfo(thread, &mut info) }) != 0 && info.flags & GUI_INMOVESIZE != 0
        };
        let pressed = Instant::now();
        while !in_move_size() && pressed.elapsed() < Duration::from_millis(500) {
            thread::sleep(Duration::from_millis(5));
        }
        unsafe {
            PostMessageW(hwnd, WM_KEYDOWN, 0x1b, 1);
            PostMessageW(hwnd, WM_KEYUP, 0x1b, 0);
        }
        let escaped = Instant::now();
        while in_move_size() {
            assert!(escaped.elapsed() < Duration::from_secs(3), "Escape did not end the native move or resize at ({x}, {y})");
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(160));
    };
    native_drag(300, 16);
    click(25, rect.bottom * 96 / dpi - 24);
    native_drag(2, 220);
    // Settings → Appearance → Dark (one connected account row above it).
    click(272, 362);
    unsafe {
        SetThreadDpiAwarenessContext(previous);
    }
    let start = Instant::now();
    let mut max = Duration::ZERO;
    for _ in 0..8 {
        let probe = Instant::now();
        assert_ne!(
            unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_NULL,
                    0,
                    0,
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    500,
                    std::ptr::null_mut(),
                )
            },
            0
        );
        max = max.max(probe.elapsed());
        thread::sleep(Duration::from_millis(50));
    }
    unsafe {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }
    let close = Instant::now();
    while app.0.try_wait().unwrap().is_none() {
        assert!(
            close.elapsed() < Duration::from_secs(3),
            "Window waited for provider I/O at shutdown"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        Store::open(tmp.path()).unwrap().theme().unwrap(),
        "Dark",
        "The live UI did not save the theme while provider I/O was stalled"
    );
    let mut remainder = Vec::new();
    match socket.read_to_end(&mut remainder) {
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => {}
        Err(e) => panic!("Provider connection survived the desktop process: {e}"),
    }
    println!("Stalled TLS provider: eight Windows message probes, slowest {:?}; close {:?}; fixture {:?}.",max,close.elapsed(),start.elapsed());
}
#[test]
fn native_offline_rule_replays_to_bridge_fixture_after_restart() {
    use crate::provider::fixtures;
    let cert = fixtures::cert();
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState::default()));
    let port = fixtures::imap(cert.server.clone(), server.clone());
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let config = json!({"provider":"proton","email":"fixture@example.test","username":"x","password":"fixture","imapHost":"127.0.0.1","imapPort":port,
        "smtpHost":"127.0.0.1","smtpPort":1025,"smtpTls":"STARTTLS","imapTls":"STARTTLS","certificate":cert.pem,"folders":[]});
    let id = store.connect_account(config).unwrap();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    let rows = store
        .mail(&id, "INBOX", "invoice", 0, false, false, &|| false)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(store.record(&id, "Mail", &rows[0].id).unwrap()["body"]["content"], "Amount due");
    jobs::execute(&store,&id,json!({"op":"rule","body":{"name":"Read invoices","enabled":true,"conditions":[{"field":"subject","op":"wildcard","value":"invoice-??.pdf"}],"actions":[{"type":"mark read"}]}})).unwrap();
    assert_eq!(store.run_rules(&id, "INBOX").unwrap(), 1);
    assert_eq!(store.pending(&id).unwrap().len(), 1);
    assert!(!server.lock().unwrap().seen);
    drop(store);
    let store = Store::open(tmp.path()).unwrap();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert!(server.lock().unwrap().seen);
    assert_eq!(server.lock().unwrap().login_tls, Some(true));
    assert!(store.pending(&id).unwrap().is_empty());
    assert_eq!(
        store.record(&id, "Mail", &rows[0].id).unwrap()["isRead"],
        true
    );
    // A second sync downloads nothing new and keeps the one message.
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(store.mail(&id, "INBOX", "", 0, false, false, &|| false).unwrap().len(), 1);
}
#[test]
fn outlook_sync_saves_rotated_tokens_before_mail() {
    use crate::provider::fixtures;
    let base = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, log) = fixtures::http(move |r| {
        let base = b2.lock().unwrap().clone();
        let p = r.path.as_str();
        if p.ends_with("/token") {
            return (200, json!({"access_token":"fresh","refresh_token":"r2","expires_in":3600}).to_string());
        }
        if p.starts_with("/v1.0/me/mailFolders/inbox?") {
            return (200, json!({"id":"inbox-id"}).to_string());
        }
        if p.starts_with("/v1.0/me/mailFolders?") || p == "/v1.0/me/mailFolders" {
            return (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string());
        }
        if p.contains("/messages/delta") {
            return (200, json!({"value":[{"id":"m1","subject":"Quarterly report","isRead":false,"receivedDateTime":"2026-12-10T09:00:00Z",
                "from":{"emailAddress":{"address":"boss@example.test"}},"body":{"content":"Numbers"}}],
                "@odata.deltaLink":format!("{base}/v1.0/delta-next")}).to_string());
        }
        (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string())
    });
    *base.lock().unwrap() = url.clone();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let id = store.connect_account(json!({"provider":"outlook","clientId":"5182090e-0573-4349-9975-bb5106527f51","email":"me@outlook.com",
        "homeId":"u.t","folders":[],"oauth":{"accessToken":"old","refreshToken":"r1","expiresAt":0},
        "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}})).unwrap();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    let config = store.config(&id).unwrap();
    assert_eq!(config["oauth"]["refreshToken"], "r2");
    assert_eq!(config["oauth"]["accessToken"], "fresh");
    assert_eq!(store.cursors(&id).unwrap()["inbox-id"], format!("{url}/v1.0/delta-next"));
    let rows = store.mail(&id, "inbox-id", "report", 0, false, false, &|| false).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(log.lock().unwrap().iter().filter(|r| !r.path.ends_with("/token")).all(|r| r.headers.contains("Bearer fresh")));
}
#[test]
fn concurrent_reconnects_share_only_the_same_provider_identity() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    let c = json!({"provider":"imap","username":"me","imapPort":993,"imapHost":"a.example.test","email":"me@example.test","folders":[]});
    std::thread::scope(|scope| {
        let handles = (0..8)
            .map(|_| scope.spawn(|| store.connect_account(c.clone()).unwrap()))
            .collect::<Vec<_>>();
        let ids = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(ids.len(), 1);
    });
    let mut other = c;
    other["imapHost"] = json!("b.example.test");
    store.connect_account(other).unwrap();
    assert_eq!(store.accounts().unwrap().len(), 2);
}
#[test]
fn stale_organizer_refresh_cannot_revert_an_edit_or_resurrect_a_deleted_item() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    let before = store.organizer_version("sample", "tasks").unwrap();
    let old = json!({"id":"a","title":"old"});
    store
        .cache_organizer("sample", "tasks", &before, "a", Some(&old))
        .unwrap();
    store
        .save_item("sample", "tasks", json!({"id":"a","title":"new"}))
        .unwrap();
    store
        .cache_organizer("sample", "tasks", &before, "a", Some(&old))
        .unwrap();
    store
        .cache_organizer("sample", "tasks", &before, "a", None)
        .unwrap();
    assert_eq!(
        store.record("sample", "tasks", "a").unwrap()["title"],
        "new"
    );
    let next = store.organizer_version("sample", "tasks").unwrap();
    store.remove("sample", "tasks", "a").unwrap();
    store
        .cache_organizer("sample", "tasks", &next, "a", Some(&old))
        .unwrap();
    assert!(store.record("sample", "tasks", "a").is_err());
}


#[test]
fn empty_profile_and_sample_migration_keep_user_records() {
    let tmp=tempfile::tempdir().unwrap();
    let s=Store::open(tmp.path()).unwrap();
    assert!(s.accounts().unwrap().is_empty());
    s.seed().unwrap();
    s.set_sync_minutes(5).unwrap();
    let draft=s.save_item("sample","drafts",json!({"subject":"Keep this"})).unwrap();
    s.save_config("real",&json!({"id":"real","provider":"imap","email":"test@example.test"})).unwrap();
    drop(s);
    for _ in 0..2 {
        let s=Store::open(tmp.path()).unwrap();
        assert!(s.config("sample").is_err());
        assert_eq!(s.accounts().unwrap().len(),1);
        assert_eq!(s.accounts().unwrap()[0].id,"real");
        assert_eq!(s.record("sample","drafts",&draft).unwrap()["subject"],"Keep this");
        assert_eq!(s.sync_minutes().unwrap(),5);
    }
}

#[test]
fn month_grid_places_events_in_local_days_including_across_midnight() {
    use crate::calendar::{month_in, time_label};
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(3 * 3600).unwrap();
    let events = vec![
        // 21:30–23:30 UTC is 00:30–02:30 the next local day.
        json!({"id":"late","subject":"Late call","start":{"dateTime":"2026-12-14T21:30:00","timeZone":"UTC"},"end":{"dateTime":"2026-12-14T23:30:00","timeZone":"UTC"}}),
        // 22:00 local Dec 20 → 01:00 local Dec 21 crosses midnight.
        json!({"id":"night","subject":"Night shift","location":{"displayName":"Ward 3"},"start":{"dateTime":"2026-12-20T19:00:00","timeZone":"UTC"},"end":{"dateTime":"2026-12-20T22:00:00","timeZone":"UTC"}}),
        json!({"id":"other","subject":"Next year","start":{"dateTime":"2027-03-01T10:00:00+03:00"},"end":{"dateTime":"2027-03-01T11:00:00+03:00"}}),
        json!({"id":"broken","subject":"No dates"}),
    ];
    let anchor = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
    let m = month_in(&tz, anchor, "", events.clone().into_iter().map(Ok)).unwrap();
    assert_eq!(m.days.len(), 42);
    assert_eq!(m.days[0].date, NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()); // Monday
    let ids = |d: u32| {
        m.day(NaiveDate::from_ymd_opt(2026, 12, d).unwrap()).unwrap().events.iter().map(|e| e.id.clone()).collect::<Vec<_>>()
    };
    assert!(ids(14).is_empty());
    assert_eq!(ids(15), ["late"]);
    assert_eq!(ids(20), ["night"]);
    assert_eq!(ids(21), ["night"]);
    let night = &m.day(NaiveDate::from_ymd_opt(2026, 12, 21).unwrap()).unwrap().events[0];
    assert_eq!(time_label(night, NaiveDate::from_ymd_opt(2026, 12, 21).unwrap()), "Until 01:00");
    assert!(m.days.iter().all(|d| d.events.iter().all(|e| e.id != "other" && e.id != "broken")));
    let filtered = month_in(&tz, anchor, "ward", events.into_iter().map(Ok)).unwrap();
    assert_eq!(filtered.days.iter().map(|d| d.events.len()).sum::<usize>(), 2);
    assert_eq!(crate::calendar::shift_month(NaiveDate::from_ymd_opt(2026, 1, 31).unwrap(), -1), NaiveDate::from_ymd_opt(2025, 12, 1).unwrap());
    assert_eq!(crate::calendar::shift_month(NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(), 1), NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
}

#[test]
fn local_calendar_items_need_no_account_and_removal_deletes_only_that_mailbox() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    jobs::execute(&s, crate::calendar::LOCAL, json!({"op":"item","kind":"calendar","body":{"title":"Dentist","start":"2026-12-12T09:00:00+03:00","end":"2026-12-12T10:00:00+03:00","location":"Clinic"}})).unwrap();
    let m = s.month(crate::calendar::LOCAL, chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(), "", &|| false).unwrap();
    assert_eq!(m.days.iter().map(|d| d.events.len()).sum::<usize>(), 1);
    s.seed().unwrap();
    s.save_config("keep", &json!({"id":"keep","provider":"imap","email":"keep@example.test"})).unwrap();
    s.save_item("keep", "tasks", json!({"title":"keep me"})).unwrap();
    jobs::execute(&s, "sample", json!({"op":"remove-account"})).unwrap();
    assert_eq!(jobs::execute(&s, "sample", json!({"op":"due"})).unwrap(), json!({}));
    assert!(s.config("sample").is_err());
    assert!(s.mail("sample", "Inbox", "", 0, false, false, &|| false).unwrap().is_empty());
    assert!(s.items("sample", "Rules", "", 0, &|| false).unwrap().is_empty());
    assert_eq!(s.items("keep", "tasks", "", 0, &|| false).unwrap().len(), 1);
    assert_eq!(s.accounts().unwrap().len(), 1);
    assert!(jobs::execute(&s, "sample", json!({"op":"remove-account"})).is_err());
}

#[test]
fn dst_fallback_and_all_day_events_keep_their_extent() {
    use crate::calendar::event_in;
    use chrono::FixedOffset;
    let tz = FixedOffset::east_opt(0).unwrap();
    // 01:45 EDT → 01:15 EST is a real 30-minute event whose wall-clock end reads earlier.
    let e = event_in(&tz, json!({"id":"d","start":{"dateTime":"2026-11-01T01:45:00-04:00"},"end":{"dateTime":"2026-11-01T01:15:00-05:00"}})).unwrap();
    assert!(e.end > e.start);
    // All-day events keep their written dates instead of shifting by the UTC offset.
    let tz = FixedOffset::west_opt(5 * 3600).unwrap();
    let a = event_in(&tz, json!({"id":"a","isAllDay":true,"start":{"dateTime":"2026-12-24T00:00:00.0000000","timeZone":"UTC"},"end":{"dateTime":"2026-12-25T00:00:00.0000000","timeZone":"UTC"}})).unwrap();
    assert_eq!(a.start.date(), chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap());
    assert_eq!(crate::calendar::time_label(&a, a.start.date()), "All day");
}

#[test]
fn queued_work_for_a_removed_mailbox_cannot_recreate_it() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    jobs::execute(&s, "sample", json!({"op":"remove-account"})).unwrap();
    assert!(jobs::execute(&s, "sample", json!({"op":"item","kind":"tasks","body":{"title":"late"}})).is_err());
    assert!(jobs::execute(&s, "sample", json!({"op":"draft","body":{"subject":"late"}})).is_err());
    assert!(s.items("sample", "tasks", "", 0, &|| false).unwrap().is_empty());
}

#[test]
fn multi_day_events_draw_as_one_bar_per_week_and_overflow_is_counted() {
    use crate::calendar::{layout, month_in, LANES};
    use chrono::{FixedOffset, NaiveDate};
    let tz = FixedOffset::east_opt(0).unwrap();
    let ev = |id: &str, s: &str, e: &str| json!({"id":id,"subject":id,"start":{"dateTime":s,"timeZone":"UTC"},"end":{"dateTime":e,"timeZone":"UTC"}});
    let events = vec![
        // Fri 11 Dec → Tue 15 Dec (exclusive midnight end): wraps into the next week.
        ev("trip", "2026-12-11T00:00:00", "2026-12-16T00:00:00"),
        ev("standup", "2026-12-14T09:00:00", "2026-12-14T09:15:00"),
        // Starts Monday and is longer than the trip's carried-over piece, yet goes below it.
        ev("ski", "2026-12-14T08:00:00", "2026-12-17T18:00:00"),
        ev("a", "2026-12-14T10:00:00", "2026-12-14T11:00:00"),
        ev("b", "2026-12-14T12:00:00", "2026-12-14T13:00:00"),
        ev("c", "2026-12-14T14:00:00", "2026-12-14T15:00:00"),
        ev("late", "2026-12-15T10:00:00", "2026-12-15T11:00:00"),
    ];
    let m = month_in(&tz, NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(), "", events.into_iter().map(Ok)).unwrap();
    let (bars, more) = layout(&m);
    let trip: Vec<_> = bars.iter().filter(|b| b.id == "trip").collect();
    // Grid starts Mon 30 Nov: 11 Dec is week 1 col 4; 14 Dec is week 2 col 0.
    assert_eq!(trip.len(), 2);
    assert_eq!((trip[0].week, trip[0].col, trip[0].span, trip[0].starts, trip[0].ends), (1, 4, 3, true, false));
    assert_eq!((trip[1].week, trip[1].col, trip[1].span, trip[1].starts, trip[1].ends), (2, 0, 2, false, true));
    assert_eq!(trip[1].lane, 0);
    assert!(trip[1].text.starts_with('…'));
    let standup = bars.iter().find(|b| b.id == "standup").unwrap();
    let ski = bars.iter().find(|b| b.id == "ski").unwrap();
    assert_eq!((ski.span, ski.lane, ski.text.as_str()), (4, 1, "08:00 ski"));
    assert_eq!((standup.span, standup.lane, standup.text.as_str()), (1, 2, "09:00 standup"));
    // Monday 14th has trip, ski and 4 timed events: one fits beside the bars, three hidden.
    assert!(bars.iter().all(|b| b.lane < LANES));
    assert_eq!(more[14], 3);
    // Tuesday 15th: trip and ski fill lanes 0–1, "late" takes lane 2, nothing hidden.
    assert_eq!(bars.iter().find(|b| b.id == "late").unwrap().lane, 2);
    assert_eq!(more[15], 0);
}

#[test]
fn all_day_events_are_stored_with_their_written_dates() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    // Midnight +05:00 would shift to 19:00 UTC the day before if converted.
    jobs::execute(&s, crate::calendar::LOCAL, json!({"op":"item","kind":"calendar","body":{"title":"Holiday","start":"2026-12-24T00:00:00+05:00","end":"2026-12-27T00:00:00+05:00","allDay":true}})).unwrap();
    let m = s.month(crate::calendar::LOCAL, chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(), "", &|| false).unwrap();
    let v = &m.days.iter().find_map(|d| d.events.first()).unwrap().raw;
    assert_eq!(v["isAllDay"], true);
    assert_eq!(v["start"]["dateTime"], "2026-12-24T00:00:00");
    assert_eq!(v["end"]["dateTime"], "2026-12-27T00:00:00");
    let days: Vec<u32> = m.days.iter().filter(|d| !d.events.is_empty()).map(|d| chrono::Datelike::day(&d.date)).collect();
    assert_eq!(days, [24, 25, 26]);
    let (bars, _) = crate::calendar::layout(&m);
    assert_eq!((bars.len(), bars[0].span, bars[0].text.as_str()), (1, 3, "Holiday"));
}
#[test]
#[cfg(windows)]
fn upgrade_adopts_the_outlook_sign_in_from_the_old_token_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let client = "5182090e-0573-4349-9975-bb5106527f51";
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({"provider":"outlook","email":"family@example.test","clientId":client,"homeId":"uid-1.tenant-1","folders":[]}))
        .unwrap();
    let other = s
        .connect_account(json!({"provider":"outlook","email":"other@example.test","clientId":client,"homeId":"uid-2.tenant-1","folders":[]}))
        .unwrap();
    drop(s);
    // The layout msal-extensions wrote for Bareed 0.4: DPAPI over MSAL's cache JSON.
    let cache = json!({"RefreshToken":{
        "uid-1.tenant-1-login.microsoftonline.com-refreshtoken-5182090e--":{"credential_type":"RefreshToken","home_account_id":"uid-1.tenant-1","client_id":client,"secret":"legacy-refresh"},
        "uid-2.tenant-1-login.microsoftonline.com-refreshtoken-other--":{"credential_type":"RefreshToken","home_account_id":"uid-2.tenant-1","client_id":"00000000-0000-0000-0000-000000000001","secret":"not-ours"}}});
    let blob = crate::vault::protect(cache.to_string().as_bytes()).unwrap();
    std::fs::write(tmp.path().join(format!("msal-{client}")), &*blob).unwrap();
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.config(&id).unwrap()["oauth"], json!({"refreshToken":"legacy-refresh"}));
    // A token issued to another application can't be redeemed by Bareed.
    assert!(s.config(&other).unwrap()["oauth"].is_null());
    // The adopted token leaves the old cache; the other account's entry stays.
    let file = tmp.path().join(format!("msal-{client}"));
    let left: Value = serde_json::from_slice(&crate::vault::unprotect(&std::fs::read(&file).unwrap()).unwrap()).unwrap();
    assert_eq!(left["RefreshToken"].as_object().unwrap().len(), 1);
    assert_eq!(left["RefreshToken"].as_object().unwrap().values().next().unwrap()["secret"], "not-ours");
    // Removing the last account it held deletes the old cache.
    s.remove_account(&other).unwrap();
    assert!(!file.exists());
    drop(s);
    // A cleanup that failed earlier is finished at the next start: a cache
    // left by a removed mailbox and an interrupted rewrite both go.
    std::fs::write(&file, &*blob).unwrap();
    std::fs::write(file.with_extension("tmp"), b"partial").unwrap();
    let s = Store::open(tmp.path()).unwrap();
    assert!(!file.exists() && !file.with_extension("tmp").exists());
    // A sign-in Bareed already holds is never replaced by the old cache.
    s.merge_credentials(&id, &json!({"oauth":{"refreshToken":"current"}}), Some("legacy-refresh")).unwrap();
    // A job that started from the old token can't undo that newer sign-in.
    s.merge_credentials(&id, &json!({"oauth":{"refreshToken":"stale"}}), Some("legacy-refresh")).unwrap();
    drop(s);
    std::fs::write(&file, &*blob).unwrap();
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.config(&id).unwrap()["oauth"]["refreshToken"], "current");
    assert!(!file.exists());
}

type Call = (String, String, String, Value);
type Log = std::sync::Arc<std::sync::Mutex<Vec<crate::provider::fixtures::Request>>>;
/// A loopback Microsoft Graph. The handler gets the method, the path without
/// its query, the decoded query, the JSON body and the fixture's own URL.
fn graph_fixture(handler: impl Fn(&str, &str, &str, &Value, &str) -> (u16, Value) + Send + Sync + 'static) -> (String, Log) {
    let base = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, log) = crate::provider::fixtures::http(move |r| {
        let (m, p, q, body) = call_of(r);
        let base = b2.lock().unwrap().clone();
        let (status, answer) = handler(&m, &p, &q, &body, &base);
        (status, if answer.is_null() { String::new() } else { answer.to_string() })
    });
    *base.lock().unwrap() = url.clone();
    (url, log)
}
fn call_of(r: &crate::provider::fixtures::Request) -> Call {
    let (path, query) = r.path.split_once('?').unwrap_or((&r.path, ""));
    let query = percent_encoding::percent_decode_str(query).decode_utf8_lossy().into_owned();
    (r.method.clone(), path.to_owned(), query, serde_json::from_str(&r.body).unwrap_or(Value::Null))
}
/// Requests other than reads, as (method, path, body).
fn writes(log: &Log) -> Vec<(String, String, Value)> {
    log.lock().unwrap().iter().map(call_of).filter(|c| c.0 != "GET").map(|c| (c.0, c.1, c.3)).collect()
}
fn outlook_account(s: &Store, url: &str) -> String {
    s.connect_account(json!({"provider":"outlook","clientId":"5182090e-0573-4349-9975-bb5106527f51","email":"me@outlook.com",
        "homeId":"u.t","folders":[],"oauth":{"accessToken":"live","refreshToken":"r1","expiresAt":chrono::Utc::now().timestamp() + 3600},
        "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}}))
        .unwrap()
}
fn graph_error(status: u16, code: &str) -> (u16, Value) {
    (status, json!({"error":{"code":code}}))
}
/// Graph answers times with seven fractional digits.
fn graph_times(mut v: Value) -> Value {
    for key in ["start", "end", "dueDateTime"] {
        if let Some(t) = v[key]["dateTime"].as_str().filter(|t| !t.contains('.')) {
            v[key]["dateTime"] = json!(format!("{t}.0000000"));
        }
    }
    v
}

#[test]
fn outlook_mail_actions_replay_on_sync_and_failures_stay_queued() {
    use std::collections::HashMap;
    let parents = std::sync::Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));
    let failing = std::sync::Arc::new(std::sync::Mutex::new(true));
    let (p2, f2) = (parents.clone(), failing.clone());
    let (url, log) = graph_fixture(move |method, path, query, body, base| {
        let folder = |id: &str, name: &str| json!({"id":id,"displayName":name,"childFolderCount":0});
        match (method, path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
            ("GET", "/v1.0/me/mailFolders/archive") => (200, json!({"id":"archive-id"})),
            ("GET", "/v1.0/me/mailFolders/deleteditems") => (200, json!({"id":"trash-id"})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                graph_error(404, "ErrorFolderNotFound")
            }
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({"value":[folder("inbox-id", "Inbox"), folder("archive-id", "Archive"), folder("trash-id", "Deleted Items")]}),
            ),
            ("GET", p) if p.ends_with("/messages/delta") => {
                let fid = p.split('/').nth(4).unwrap();
                let mail = |id: &str| {
                    json!({"id":id,"subject":format!("Message {id}"),"isRead":false,"flag":{"flagStatus":"notFlagged"},
                    "categories":[],"receivedDateTime":"2026-12-10T09:00:00Z","from":{"emailAddress":{"address":"a@example.test"}},
                    "body":{"contentType":"text","content":"Hello"}})
                };
                let value: Vec<Value> = if fid == "inbox-id" { ["m1", "m2", "m3", "m4"].map(mail).to_vec() } else { vec![] };
                (200, json!({"value":value,"@odata.deltaLink":format!("{base}/v1.0/cursor/{fid}")}))
            }
            ("GET", p) if p.starts_with("/v1.0/cursor/") => (200, json!({"value":[],"@odata.deltaLink":format!("{base}{p}")})),
            ("GET", p) if p.starts_with("/v1.0/me/messages/") => {
                let id = p.rsplit('/').next().unwrap();
                match query {
                    "$select=parentFolderId" => {
                        let parent = p2.lock().unwrap().get(id).cloned().unwrap_or_else(|| "inbox-id".into());
                        (200, json!({"parentFolderId":parent}))
                    }
                    "$select=categories" => (200, json!({"categories":[]})),
                    _ => graph_error(400, "BadRequest"),
                }
            }
            ("POST", p) if p.starts_with("/v1.0/me/messages/") && p.ends_with("/move") => {
                let id = p.split('/').nth(4).unwrap();
                let dest = val(body, "/destinationId");
                p2.lock().unwrap().insert(id.to_owned(), dest.clone());
                (201, json!({"id":format!("{id}-{dest}"),"parentFolderId":dest}))
            }
            ("PATCH", "/v1.0/me/messages/m4") if *f2.lock().unwrap() => graph_error(500, "ErrorInternalServerError"),
            ("PATCH", p) if p.starts_with("/v1.0/me/messages/") => (200, json!({"id":p.rsplit('/').next().unwrap()})),
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    let folders = s.config(&id).unwrap()["folders"].clone();
    let role = |r: &str| folders.as_array().unwrap().iter().find(|f| f["role"] == r).map(|f| val(f, "/id")).unwrap();
    assert_eq!(
        (role("inbox"), role("archive"), role("trash")),
        ("inbox-id".to_owned(), "archive-id".to_owned(), "trash-id".to_owned())
    );
    let local = |remote: &str| s.remote_id(&id, remote).unwrap().unwrap();
    let (m1, m2, m3, m4) = (local("m1"), local("m2"), local("m3"), local("m4"));
    assert!(writes(&log).is_empty(), "a first sync changes nothing on the server");

    for change in [json!({"type":"mark read"}), json!({"type":"flag"}), json!({"type":"categorize","value":"Bills"})] {
        jobs::execute(&s, &id, json!({"op":"mail","id":m1,"body":change})).unwrap();
    }
    // Archive and Trash move the message to the folder with that role, as the toolbar does.
    jobs::execute(&s, &id, json!({"op":"mail","id":m2,"body":{"type":"move","value":role("archive")}})).unwrap();
    jobs::execute(&s, &id, json!({"op":"mail","id":m3,"body":{"type":"move","value":role("trash")}})).unwrap();
    jobs::execute(&s, &id, json!({"op":"mail","id":m4,"body":{"type":"mark read"}})).unwrap();
    // Unflagging what was never flagged is no change and is not queued.
    jobs::execute(&s, &id, json!({"op":"mail","id":m4,"body":{"type":"unflag"}})).unwrap();
    assert_eq!(s.pending(&id).unwrap().len(), 6);

    log.lock().unwrap().clear();
    let err = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err();
    assert!(err.to_string().contains("HTTP 500"), "{err}");
    let m = |id: &str| format!("/v1.0/me/messages/{id}");
    assert_eq!(
        writes(&log),
        [
            ("PATCH".to_owned(), m("m1"), json!({"isRead":true})),
            ("PATCH".to_owned(), m("m1"), json!({"flag":{"flagStatus":"flagged"}})),
            ("PATCH".to_owned(), m("m1"), json!({"categories":["Bills"]})),
            ("POST".to_owned(), format!("{}/move", m("m2")), json!({"destinationId":"archive-id"})),
            ("POST".to_owned(), format!("{}/move", m("m3")), json!({"destinationId":"trash-id"})),
            ("PATCH".to_owned(), m("m4"), json!({"isRead":true})),
        ]
    );
    // The failed change stays queued; the others are done and moved messages carry their new IDs.
    let pending = s.pending(&id).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1["message"], json!(m4));
    let r1 = s.record(&id, "Mail", &m1).unwrap();
    assert_eq!((&r1["isRead"], &r1["flagged"], &r1["categories"]), (&json!(true), &json!(true), &json!(["Bills"])));
    let r2 = s.record(&id, "Mail", &m2).unwrap();
    assert_eq!((val(&r2, "/remote"), val(&r2, "/folder")), ("m2-archive-id".to_owned(), "archive-id".to_owned()));
    let r3 = s.record(&id, "Mail", &m3).unwrap();
    assert_eq!((val(&r3, "/remote"), val(&r3, "/folder")), ("m3-trash-id".to_owned(), "trash-id".to_owned()));
    assert_eq!(s.remote_id(&id, "m2-archive-id").unwrap(), Some(m2));

    // Once Microsoft recovers, the next sync sends only the change that failed.
    *failing.lock().unwrap() = false;
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(writes(&log), [("PATCH".to_owned(), m("m4"), json!({"isRead":true}))]);
    assert!(s.pending(&id).unwrap().is_empty());
}

#[test]
fn outlook_calendar_round_trips_local_times_all_day_and_recurring_occurrences() {
    use crate::calendar::{event_in, month_in, time_label};
    use chrono::{FixedOffset, NaiveDate, Timelike};
    use std::collections::BTreeMap;
    let events = std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::<String, Value>::new()));
    let e2 = events.clone();
    let (url, log) = graph_fixture(move |method, path, query, body, base| {
        let mut events = e2.lock().unwrap();
        let occurrence = |id: &str, day: u32| {
            json!({"id":id,"type":"occurrence","seriesMasterId":"series-1","subject":"Standup","isAllDay":false,
            "start":{"dateTime":format!("2026-12-{day}T05:00:00.0000000"),"timeZone":"UTC"},
            "end":{"dateTime":format!("2026-12-{day}T05:15:00.0000000"),"timeZone":"UTC"},"location":{"displayName":""}})
        };
        match (method, path) {
            ("GET", "/v1.0/me/calendar") => (200, json!({"id":"cal-1"})),
            ("POST", "/v1.0/me/calendars/cal-1/events") if body["subject"] == "Reject" => graph_error(400, "ErrorInvalidRequest"),
            ("POST", "/v1.0/me/calendars/cal-1/events") => {
                let id = format!("ev{}", events.len() + 1);
                let mut event = graph_times(body.clone());
                event["id"] = json!(id);
                events.insert(id, event.clone());
                (201, event)
            }
            (_, p) if p.starts_with("/v1.0/me/calendar/events/") || p.starts_with("/v1.0/me/calendars/cal-1/events/") => {
                let id = p.rsplit('/').next().unwrap().to_owned();
                match (method, events.get_mut(&id)) {
                    ("PATCH", Some(e)) => {
                        for (k, v) in body.as_object().unwrap() {
                            e[k] = v.clone();
                        }
                        *e = graph_times(e.clone());
                        (200, e.clone())
                    }
                    ("DELETE", Some(_)) => {
                        events.remove(&id);
                        (204, Value::Null)
                    }
                    _ => graph_error(404, "ErrorItemNotFound"),
                }
            }
            ("GET", "/v1.0/me/calendars") => (200, json!({"value":[{"id":"cal-1","name":"Calendar","color":"auto","hexColor":"","isDefaultCalendar":true,"canEdit":true}]})),
            ("GET", "/v1.0/me/calendars/cal-1/calendarView") => {
                assert!(query.contains("$select=id,subject,start,end,isAllDay,location,recurrence,seriesMasterId,organizer,attendees"), "{query}");
                assert!(query.contains("startDateTime=") && query.contains("endDateTime=") && query.contains("$top=200"), "{query}");
                let value: Vec<Value> = events.values().cloned().collect();
                (200, json!({"value":value,"@odata.nextLink":format!("{base}/v1.0/calendarView-page2")}))
            }
            // A daily series comes back as its occurrences, not as the series master.
            ("GET", "/v1.0/calendarView-page2") => (200, json!({"value":[occurrence("occ-1", 16), occurrence("occ-2", 17)]})),
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    let riyadh = FixedOffset::east_opt(3 * 3600).unwrap();
    let new_york = FixedOffset::west_opt(5 * 3600).unwrap();
    let day = |d: u32| NaiveDate::from_ymd_opt(2026, 12, d).unwrap();

    // Create: 09:00–10:30 at +03:00 is sent as 06:00–07:30 UTC.
    jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"title":"Planning","start":"2026-12-14T09:00:00+03:00",
        "end":"2026-12-14T10:30:00+03:00","location":"Room 5"}}))
    .unwrap();
    assert_eq!(
        writes(&log),
        [(
            "POST".to_owned(),
            "/v1.0/me/calendars/cal-1/events".to_owned(),
            json!({"subject":"Planning","isAllDay":false,"start":{"dateTime":"2026-12-14T06:00:00","timeZone":"UTC"},
                "end":{"dateTime":"2026-12-14T07:30:00","timeZone":"UTC"},"location":{"displayName":"Room 5"}})
        )]
    );
    // Graph's answer is what is kept, and it reads back at the same local time.
    let stored = s.record(&id, "calendar", "ev1").unwrap();
    assert_eq!(stored["start"]["dateTime"], "2026-12-14T06:00:00.0000000");
    let e = event_in(&riyadh, stored.clone()).unwrap();
    assert_eq!((e.start.date(), e.start.hour(), e.end.hour(), e.end.minute()), (day(14), 9, 10, 30));
    let e = event_in(&new_york, stored).unwrap();
    assert_eq!((e.start.date(), e.start.hour()), (day(14), 1));

    // Edit: a PATCH of the same event, without its ID in the body.
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"id":"ev1","title":"Planning (moved)",
        "start":"2026-12-15T13:00:00+03:00","end":"2026-12-15T14:00:00+03:00","location":"Room 6"}}))
    .unwrap();
    assert_eq!(
        writes(&log),
        [(
            "PATCH".to_owned(),
            "/v1.0/me/calendars/cal-1/events/ev1".to_owned(),
            json!({"subject":"Planning (moved)","isAllDay":false,"start":{"dateTime":"2026-12-15T10:00:00","timeZone":"UTC"},
                "end":{"dateTime":"2026-12-15T11:00:00","timeZone":"UTC"},"location":{"displayName":"Room 6"}})
        )]
    );
    let stored = s.record(&id, "calendar", "ev1").unwrap();
    assert_eq!(stored["subject"], "Planning (moved)");
    let e = event_in(&riyadh, stored).unwrap();
    assert_eq!((e.start.date(), e.start.hour(), e.end.hour()), (day(15), 13, 14));

    // All day: the written dates go to Graph unshifted, whatever the local offset.
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"title":"Holiday","start":"2026-12-24T00:00:00-05:00",
        "end":"2026-12-26T00:00:00-05:00","allDay":true}}))
    .unwrap();
    let (_, _, sent) = writes(&log).remove(0);
    assert_eq!(
        (&sent["isAllDay"], &sent["start"], &sent["end"]),
        (
            &json!(true),
            &json!({"dateTime":"2026-12-24T00:00:00","timeZone":"UTC"}),
            &json!({"dateTime":"2026-12-26T00:00:00","timeZone":"UTC"})
        )
    );
    let holiday = event_in(&FixedOffset::east_opt(9 * 3600).unwrap(), s.record(&id, "calendar", "ev2").unwrap()).unwrap();
    assert_eq!((holiday.start.date(), time_label(&holiday, day(24))), (day(24), "All day".to_owned()));

    // A failed create stores nothing.
    let before = s.items(&id, "calendar", "", 0, &|| false).unwrap().len();
    let err = jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"title":"Reject",
        "start":"2026-12-14T09:00:00Z","end":"2026-12-14T10:00:00Z"}}))
    .unwrap_err();
    assert!(err.to_string().contains("HTTP 400"), "{err}");
    assert_eq!(s.items(&id, "calendar", "", 0, &|| false).unwrap().len(), before);

    // Sync: a local copy Microsoft no longer has is pruned inside the synced window, kept outside it.
    let soon = (chrono::Utc::now() + chrono::Duration::days(3)).format("%Y-%m-%dT10:00:00").to_string();
    s.save_item(&id, "calendar", json!({"id":"gone","subject":"Cancelled","start":{"dateTime":soon,"timeZone":"UTC"},
        "end":{"dateTime":soon,"timeZone":"UTC"}}))
    .unwrap();
    s.save_item(&id, "calendar", json!({"id":"ancient","subject":"Old","start":{"dateTime":"2000-01-01T10:00:00","timeZone":"UTC"},
        "end":{"dateTime":"2000-01-01T11:00:00","timeZone":"UTC"}}))
    .unwrap();
    jobs::execute(&s, &id, json!({"op":"refresh-organizer","kind":"calendar"})).unwrap();
    assert!(s.record(&id, "calendar", "gone").is_err());
    assert!(s.record(&id, "calendar", "ancient").is_ok());
    for occ in ["occ-1", "occ-2"] {
        assert_eq!(s.record(&id, "calendar", occ).unwrap()["seriesMasterId"], "series-1");
    }
    let m = s.month(&id, day(1), "standup", &|| false).unwrap();
    assert_eq!(m.days.iter().map(|d| d.events.len()).sum::<usize>(), 2);
    let all: Vec<Value> = ["ev1", "ev2", "occ-1", "occ-2"].iter().map(|e| s.record(&id, "calendar", e).unwrap()).collect();
    let m = month_in(&riyadh, day(1), "", all.into_iter().map(Ok)).unwrap();
    let on = |d: u32| {
        m.day(day(d)).unwrap().events.iter().map(|e| (e.id.clone(), e.start.format("%H:%M").to_string())).collect::<Vec<_>>()
    };
    assert_eq!(on(15), [("ev1".to_owned(), "13:00".to_owned())]);
    assert_eq!(on(16), [("occ-1".to_owned(), "08:00".to_owned())]);
    assert_eq!(on(17), [("occ-2".to_owned(), "08:00".to_owned())]);
    assert_eq!(on(25), [("ev2".to_owned(), "00:00".to_owned())]);
    assert!(on(26).is_empty(), "an all-day event ends at midnight after its last day");

    // Delete removes the event on Microsoft first, then here, in the calendar that holds it.
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"remove-item","kind":"calendar","id":"ev1"})).unwrap();
    assert_eq!(writes(&log), [("DELETE".to_owned(), "/v1.0/me/calendars/cal-1/events/ev1".to_owned(), Value::Null)]);
    assert!(s.record(&id, "calendar", "ev1").is_err());
    // A delete Microsoft refuses keeps the local copy.
    let err = jobs::execute(&s, &id, json!({"op":"remove-item","kind":"calendar","id":"ancient"})).unwrap_err();
    assert!(err.to_string().contains("HTTP 404"), "{err}");
    assert!(s.record(&id, "calendar", "ancient").is_ok());
}

#[test]
fn outlook_contacts_sync_pages_and_create_and_edit() {
    let (url, log) = graph_fixture(|method, path, query, body, base| match (method, path) {
        ("GET", "/v1.0/me/contacts") => {
            assert_eq!(query, "$select=id,displayName,companyName,emailAddresses");
            (
                200,
                json!({"value":[{"id":"c1","displayName":"Ann","companyName":"Contoso","emailAddresses":[{"address":"ann@example.test"}]}],
                "@odata.nextLink":format!("{base}/v1.0/contacts-page2")}),
            )
        }
        ("GET", "/v1.0/contacts-page2") => {
            (200, json!({"value":[{"id":"c2","displayName":"Ben","emailAddresses":[{"address":"ben@example.test"}]}]}))
        }
        ("POST", "/v1.0/me/contacts") => {
            let mut c = body.clone();
            c["id"] = json!("c-new");
            (201, c)
        }
        // Some PATCH answers have no body; the edit must still be kept.
        ("PATCH", "/v1.0/me/contacts/c-new") => (204, Value::Null),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    s.save_item(&id, "people", json!({"id":"c-old","displayName":"Deleted elsewhere"})).unwrap();
    jobs::execute(&s, &id, json!({"op":"refresh-organizer","kind":"people"})).unwrap();
    assert_eq!(s.record(&id, "people", "c1").unwrap()["companyName"], "Contoso");
    assert_eq!(s.record(&id, "people", "c2").unwrap()["emailAddresses"][0]["address"], "ben@example.test");
    assert!(s.record(&id, "people", "c-old").is_err(), "contacts are synced in full");

    jobs::execute(&s, &id, json!({"op":"item","kind":"people","body":{"name":"Bob","email":"bob@example.test","company":"Fabrikam"}})).unwrap();
    let body = json!({"displayName":"Bob","emailAddresses":[{"address":"bob@example.test"}],"companyName":"Fabrikam"});
    assert_eq!(writes(&log), [("POST".to_owned(), "/v1.0/me/contacts".to_owned(), body.clone())]);
    let mut expected = body;
    expected["id"] = json!("c-new");
    assert_eq!(s.record(&id, "people", "c-new").unwrap(), expected);

    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"item","kind":"people","body":{"id":"c-new","name":"Robert","email":"bob@example.test","company":"Fabrikam"}}))
        .unwrap();
    assert_eq!(
        writes(&log),
        [(
            "PATCH".to_owned(),
            "/v1.0/me/contacts/c-new".to_owned(),
            json!({"displayName":"Robert","emailAddresses":[{"address":"bob@example.test"}],"companyName":"Fabrikam"})
        )]
    );
    assert_eq!(s.record(&id, "people", "c-new").unwrap()["displayName"], "Robert");
    assert_eq!(s.items(&id, "people", "", 0, &|| false).unwrap().len(), 3);

    // A contact without an address is refused before anything is sent.
    log.lock().unwrap().clear();
    let err = jobs::execute(&s, &id, json!({"op":"item","kind":"people","body":{"name":"Nobody","email":" "}})).unwrap_err();
    assert_eq!(err.to_string(), "Enter an email address.");
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn outlook_tasks_sync_create_complete_and_edit_keep_the_due_date_right() {
    use std::collections::BTreeMap;
    let tasks = std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::<String, Value>::new()));
    tasks.lock().unwrap().insert(
        "t1".into(),
        json!({"id":"t1","title":"Renew passport","status":"notStarted","dueDateTime":{"dateTime":"2027-01-10T00:00:00.0000000","timeZone":"UTC"}}),
    );
    tasks.lock().unwrap().insert("t2".into(), json!({"id":"t2","title":"Call bank","status":"completed"}));
    let t2 = tasks.clone();
    let list = "/v1.0/me/todo/lists/list%2F1/tasks";
    let (url, log) = graph_fixture(move |method, path, query, body, base| {
        let mut tasks = t2.lock().unwrap();
        match (method, path) {
            // The default list is on the second page, after another well-known list.
            ("GET", "/v1.0/me/todo/lists") => (
                200,
                json!({"value":[{"id":"flagged","wellknownListName":"flaggedEmails"}],"@odata.nextLink":format!("{base}/v1.0/lists-page2")}),
            ),
            ("GET", "/v1.0/lists-page2") => (
                200,
                json!({"value":[{"id":"list/1","wellknownListName":"defaultList"},{"id":"other","wellknownListName":"none"}]}),
            ),
            ("GET", p) if p == list => {
                assert_eq!(query, "$select=id,title,status,dueDateTime");
                (200, json!({"value":tasks.values().cloned().collect::<Vec<_>>()}))
            }
            ("POST", p) if p == list => {
                let mut t = graph_times(body.clone());
                t["id"] = json!("t-new");
                tasks.insert("t-new".into(), t.clone());
                (201, t)
            }
            ("PATCH", p) if p.starts_with(list) => {
                let Some(t) = tasks.get_mut(p.rsplit('/').next().unwrap()) else {
                    return graph_error(404, "ErrorItemNotFound");
                };
                // Like Graph: fields left out keep their value; null clears one.
                for (k, v) in body.as_object().unwrap() {
                    if v.is_null() {
                        t.as_object_mut().unwrap().remove(k);
                    } else {
                        t[k] = v.clone();
                    }
                }
                *t = graph_times(t.clone());
                (200, t.clone())
            }
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    jobs::execute(&s, &id, json!({"op":"refresh-organizer","kind":"tasks"})).unwrap();
    assert_eq!(s.record(&id, "tasks", "t1").unwrap()["dueDateTime"]["dateTime"], "2027-01-10T00:00:00.0000000");
    assert_eq!(s.record(&id, "tasks", "t2").unwrap()["status"], "completed");
    let paths: Vec<String> = log.lock().unwrap().iter().map(|r| call_of(r).1).collect();
    assert_eq!(paths, ["/v1.0/me/todo/lists", "/v1.0/lists-page2", list]);

    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"item","kind":"tasks","body":{"title":"File taxes","due":"2027-01-15"}})).unwrap();
    let due = json!({"dateTime":"2027-01-15T00:00:00","timeZone":"UTC"});
    assert_eq!(
        writes(&log),
        [("POST".to_owned(), list.to_owned(), json!({"title":"File taxes","status":"notStarted","dueDateTime":due}))]
    );
    let task = s.record(&id, "tasks", "t-new").unwrap();
    assert_eq!(task["dueDateTime"]["dateTime"], "2027-01-15T00:00:00.0000000");

    // Complete, as the toolbar button asks: the due date must survive exactly
    // as stored, time and time zone included.
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, crate::workspace::complete_task("t-new", &task)).unwrap();
    let patch = format!("{list}/t-new");
    assert_eq!(
        writes(&log),
        [("PATCH".to_owned(), patch.clone(), json!({"title":"File taxes","status":"completed","dueDateTime":task["dueDateTime"]}))]
    );
    let task = s.record(&id, "tasks", "t-new").unwrap();
    assert_eq!(
        (val(&task, "/status"), val(&task, "/dueDateTime/dateTime")),
        ("completed".to_owned(), "2027-01-15T00:00:00.0000000".to_owned())
    );
    // And again to reopen it.
    jobs::execute(&s, &id, crate::workspace::complete_task("t-new", &task)).unwrap();
    assert_eq!(s.record(&id, "tasks", "t-new").unwrap()["status"], "notStarted");

    // Edit: a cleared due date must clear it on Microsoft too.
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"item","kind":"tasks","body":{"id":"t-new","title":"File taxes 2026","due":"","done":false}})).unwrap();
    assert_eq!(
        writes(&log),
        [("PATCH".to_owned(), patch, json!({"title":"File taxes 2026","status":"notStarted","dueDateTime":null}))]
    );
    let task = s.record(&id, "tasks", "t-new").unwrap();
    assert_eq!((val(&task, "/title"), val(&task, "/dueDateTime/dateTime")), ("File taxes 2026".to_owned(), String::new()));
    // A failed edit stores nothing.
    let err = jobs::execute(&s, &id, json!({"op":"item","kind":"tasks","body":{"id":"missing","title":"x"}})).unwrap_err();
    assert!(err.to_string().contains("HTTP 404"), "{err}");
    assert!(s.record(&id, "tasks", "missing").is_err());

    // A due time in another time zone is not rewritten to midnight UTC.
    let pacific = json!({"dateTime":"2027-03-01T09:30:00.0000000","timeZone":"Pacific Standard Time"});
    let mut tasks_with_zone = s.record(&id, "tasks", "t-new").unwrap();
    tasks_with_zone["dueDateTime"] = pacific.clone();
    s.save_item(&id, "tasks", tasks_with_zone.clone()).unwrap();
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, crate::workspace::complete_task("t-new", &tasks_with_zone)).unwrap();
    assert_eq!(writes(&log)[0].2["dueDateTime"], pacific);

    // Tasks kept on this computer keep their due date when completed, too.
    let here = crate::calendar::LOCAL;
    jobs::execute(&s, here, json!({"op":"item","kind":"tasks","body":{"id":"plants","title":"Water plants","due":"2027-02-01"}})).unwrap();
    let task = s.record(here, "tasks", "plants").unwrap();
    jobs::execute(&s, here, crate::workspace::complete_task("plants", &task)).unwrap();
    let task = s.record(here, "tasks", "plants").unwrap();
    assert_eq!(
        (val(&task, "/status"), val(&task, "/dueDateTime/dateTime")),
        ("completed".to_owned(), "2027-02-01T00:00:00".to_owned())
    );
}

#[test]
fn outlook_forward_keeps_the_original_body_and_attachments() {
    let (url, log) = graph_fixture(|method, path, _, _, _| match (method, path) {
        ("POST", "/v1.0/me/sendMail") => (202, Value::Null),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    let mut original = mail("Invoice");
    original["body"] = json!({"contentType":"text","content":"Original text\nAmount due: 10"});
    original["hasAttachments"] = json!(true);
    original["attachments"] = json!([{"name":"invoice.pdf","contentType":"application/pdf","contentBytes":"JVBERi0="}]);
    s.ingest(&id, "orig", original, &[]).unwrap();

    let forward = |include: bool, body: &str| {
        json!({"op":"send","body":{"to":"Friend <friend@example.test>","subject":"Fwd: Invoice","body":body,
            "forwardSource":"orig","includeOriginal":include}})
    };
    jobs::execute(&s, &id, forward(true, "FYI")).unwrap();
    let file = json!({"@odata.type":"#microsoft.graph.fileAttachment","name":"invoice.pdf","contentType":"application/pdf","contentBytes":"JVBERi0="});
    let sent = writes(&log);
    assert_eq!((sent.len(), sent[0].0.as_str(), sent[0].1.as_str()), (1, "POST", "/v1.0/me/sendMail"));
    let msg = &sent[0].2["message"];
    assert_eq!(msg["body"], json!({"contentType":"Text","content":"FYI\n\nOriginal text\nAmount due: 10"}));
    assert_eq!(msg["attachments"], json!([file]));
    assert_eq!(msg["toRecipients"][0]["emailAddress"]["address"], "friend@example.test");
    assert_eq!(msg["subject"], "Fwd: Invoice");
    // The editor already holds a short original; attachments still go along.
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, forward(false, "FYI\n\nOriginal text\nAmount due: 10")).unwrap();
    let msg = writes(&log).remove(0).2["message"].clone();
    assert_eq!(msg["body"]["content"], "FYI\n\nOriginal text\nAmount due: 10");
    assert_eq!(msg["attachments"], json!([file]));
    assert!(s.items(&id, "drafts", "", 0, &|| false).unwrap().is_empty(), "sent forwards leave no draft");

    // Sync keeps only that a Graph message has attachments; forwarding it must not drop them silently.
    let mut synced = mail("Contract");
    synced["hasAttachments"] = json!(true);
    s.ingest(&id, "synced", synced, &[]).unwrap();
    log.lock().unwrap().clear();
    let err = jobs::execute(&s, &id, json!({"op":"send","body":{"to":"friend@example.test","subject":"Fwd: Contract",
        "body":"See attached","forwardSource":"synced","includeOriginal":true}}))
    .unwrap_err();
    assert!(err.to_string().contains("attachments"), "{err}");
    assert!(log.lock().unwrap().is_empty());
    assert!(s.items(&id, "drafts", "", 0, &|| false).unwrap().is_empty());
}


#[test]
fn new_mail_notifications_name_one_message_and_sum_up_several() {
    let m = |from: &str, subject: &str| json!({"from":from,"subject":subject});
    assert_eq!(
        crate::new_mail_text(&[m("Ann Lee", "Lunch?")], "me@x.test"),
        ("Ann Lee".to_owned(), "Lunch?".to_owned())
    );
    assert_eq!(
        crate::new_mail_text(&[m("", " ")], ""),
        ("Unknown sender".to_owned(), "(no subject)".to_owned())
    );
    let many = [m("Ann", "a"), m("Bo", "b"), m("Ann", "c"), m("Cy", "d"), m("Di", "e")];
    assert_eq!(
        crate::new_mail_text(&many, "me@x.test"),
        ("5 new messages in me@x.test".to_owned(), "From Ann, Bo, Cy and 1 more".to_owned())
    );
}

#[test]
fn outlook_attachments_download_on_request_then_forward_open_and_save() {
    let (url, log) = graph_fixture(|method, path, _, _, _| match (method, path) {
        ("GET", "/v1.0/me/messages/remote-1/attachments") => (200, json!({"value":[
            {"@odata.type":"#microsoft.graph.fileAttachment","id":"a","name":"invoice.pdf","size":5},
            {"@odata.type":"#microsoft.graph.itemAttachment","id":"i","name":"Fwd: notes","size":50}]})),
        ("GET", "/v1.0/me/messages/remote-1/attachments/a") =>
            (200, json!({"name":"invoice.pdf","contentType":"application/pdf","contentBytes":"JVBERi0="})),
        ("GET", "/v1.0/me/messages/remote-2/attachments") => graph_error(503, "ServiceUnavailable"),
        ("POST", "/v1.0/me/sendMail") => (202, Value::Null),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    for (local, remote) in [("m1", "remote-1"), ("m2", "remote-2")] {
        let mut m = mail("Invoice");
        m["hasAttachments"] = json!(true);
        m["remote"] = json!(remote);
        s.ingest(&id, local, m, &[]).unwrap();
    }
    let notes = crate::attachments::stage("notes.txt", b"hi".to_vec());
    let forward_with = |keep: &str| json!({"op":"send","body":{"to":"friend@example.test","subject":"Fwd: Invoice","body":"FYI",
        "forwardSource":"m1","includeOriginal":false,
        "attachmentPlan":[{"keep":keep},{"new":notes.id}]}});
    // Synced Graph mail knows only that it has files: forwarding waits for them.
    let err = jobs::execute(&s, &id, forward_with("x")).unwrap_err();
    assert!(err.to_string().contains("Download"), "{err}");

    let done = jobs::execute(&s, &id, json!({"op":"download-attachments","id":"m1"})).unwrap();
    let note = val(&done, "/message");
    assert!(note.contains("Downloaded 1 attachment") && note.contains("Fwd: notes"), "{note}");
    let stored = s.record(&id, "Mail", "m1").unwrap();
    assert_eq!(stored["attachments"][0]["name"], "invoice.pdf");
    // Downloaded files are stored with ids, which the reading pane lists.
    let invoice = val(&stored, "/attachments/0/fileId");
    assert!(!invoice.is_empty());
    assert_eq!(crate::attachments::summary(&stored["attachments"])[0]["id"], json!(invoice));
    assert_eq!(stored["attachmentsSkipped"].as_array().unwrap().len(), 1);
    // A second request does not go back to Microsoft.
    let before = log.lock().unwrap().len();
    jobs::execute(&s, &id, json!({"op":"download-attachments","id":"m1"})).unwrap();
    assert_eq!(log.lock().unwrap().len(), before);
    // A failed download stores nothing and says why.
    let err = jobs::execute(&s, &id, json!({"op":"download-attachments","id":"m2"})).unwrap_err();
    assert!(err.to_string().contains("HTTP 503"), "{err}");
    assert!(s.record(&id, "Mail", "m2").unwrap().get("attachments").is_none());

    // A plan naming a file the message doesn't have sends nothing.
    let before = writes(&log).len();
    let err = jobs::execute(&s, &id, forward_with("legacy-0-000000000000000000000000")).unwrap_err();
    assert!(err.to_string().contains("no longer available"), "{err}");
    assert_eq!(writes(&log).len(), before);
    // Forward now carries the downloaded file and one the user added.
    jobs::execute(&s, &id, forward_with(&invoice)).unwrap();
    let sent = writes(&log);
    let msg = &sent.last().unwrap().2["message"];
    assert_eq!(msg["attachments"], json!([
        {"@odata.type":"#microsoft.graph.fileAttachment","name":"invoice.pdf","contentType":"application/pdf","contentBytes":"JVBERi0="},
        {"@odata.type":"#microsoft.graph.fileAttachment","name":"notes.txt","contentType":"text/plain","contentBytes":"aGk="}]));
    // The user removed the forwarded file: it is not sent.
    jobs::execute(&s, &id, json!({"op":"send","body":{"to":"friend@example.test","subject":"Fwd","body":"x",
        "forwardSource":"m1","attachmentPlan":[]}})).unwrap();
    assert_eq!(writes(&log).last().unwrap().2["message"]["attachments"], json!([]));

    // Saving writes the decoded file where the user chose.
    let target = tmp.path().join("saved invoice.pdf");
    let saved = jobs::execute(&s, &id, json!({"op":"save-attachment","kind":"Mail","id":"m1","file":invoice,
        "path":target.to_string_lossy()})).unwrap();
    assert!(val(&saved, "/message").starts_with("Saved"));
    assert_eq!(std::fs::read(&target).unwrap(), b"%PDF-");
    // Programs are never opened, only saved.
    let mut risky = mail("Run me");
    risky["attachments"] = json!([{"name":"invoice.pdf.exe","contentType":"application/octet-stream","contentBytes":"TVo="}]);
    s.ingest(&id, "m3", risky, &[]).unwrap();
    let m3 = s.record(&id, "Mail", "m3").unwrap();
    let exe = crate::attachments::summary(&m3["attachments"])[0]["id"].clone();
    assert_eq!(crate::attachments::summary(&m3["attachments"])[0]["risky"], true);
    let err = jobs::execute(&s, &id, json!({"op":"open-attachment","kind":"Mail","id":"m3","file":exe})).unwrap_err();
    assert!(err.to_string().contains("won't open"), "{err}");
    // A file id from another message, or a stale one, is not found here.
    let err = jobs::execute(&s, &id, json!({"op":"save-attachment","kind":"Mail","id":"m3","file":invoice,"path":"x"})).unwrap_err();
    assert!(err.to_string().contains("no longer in the message"), "{err}");
    let err = jobs::execute(&s, &id, json!({"op":"open-attachment","kind":"Mail","id":"m2","file":invoice})).unwrap_err();
    assert!(err.to_string().contains("Download"), "{err}");
    let err = jobs::execute(&s, &id, json!({"op":"open-attachment","kind":"tasks","id":"m1","file":invoice})).unwrap_err();
    assert!(err.to_string().contains("Only messages"), "{err}");
}

#[test]
fn compose_attachments_reach_smtp_and_drafts_keep_them() {
    use crate::provider::fixtures;
    use mail_parser::MimeHeaders;
    let cert = fixtures::cert();
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::SmtpState::default()));
    let port = fixtures::smtp(cert.server.clone(), server.clone());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s.connect_account(json!({"provider":"proton","email":"fixture@example.test","username":"x","password":"fixture",
        "imapHost":"127.0.0.1","imapPort":1,"smtpHost":"127.0.0.1","smtpPort":port,"smtpTls":"STARTTLS","imapTls":"STARTTLS",
        "certificate":cert.pem,"folders":[]})).unwrap();
    let report = crate::attachments::stage("C:\\Users\\me\\report.pdf", b"%PDF-1.4".to_vec());
    // Save a draft with one file, then edit it: keep that file and add another.
    let saved = jobs::execute(&s, &id, json!({"op":"draft","body":{"to":"friend@example.test","subject":"Report","body":"Attached",
        "attachmentPlan":[{"new":report.id}]}})).unwrap();
    let draft_id = val(&saved, "/id");
    let draft = s.record(&id, "drafts", &draft_id).unwrap();
    assert_eq!(draft["attachments"], json!([{"fileId":report.id,"name":"report.pdf","contentType":"application/pdf","contentBytes":"JVBERi0xLjQ="}]));
    assert!(draft.get("attachmentPlan").is_none());
    let kept = report.id.clone();
    assert_eq!(saved["revision"], 1);
    assert_eq!(draft["revision"], 1);
    // Saving again without touching the files keeps them.
    let again = jobs::execute(&s, &id, json!({"op":"draft","body":{"id":draft_id,"revision":1,"to":"friend@example.test","subject":"Report v2","body":"Attached"}})).unwrap();
    assert_eq!(again["revision"], 2);
    assert_eq!(s.record(&id, "drafts", &draft_id).unwrap()["attachments"].as_array().unwrap().len(), 1);
    // Too much for one message: refused before anything is sent or saved.
    let huge = crate::attachments::stage("big.bin", vec![0u8; crate::attachments::SEND_LIMIT as usize]);
    let err = jobs::execute(&s, &id, json!({"op":"send","body":{"id":draft_id,"revision":2,"to":"friend@example.test","subject":"Report","body":"x",
        "attachmentPlan":[{"keep":kept},{"new":huge.id}]}})).unwrap_err();
    assert!(err.to_string().contains("limit"), "{err}");
    assert!(server.lock().unwrap().message.is_empty());
    assert_eq!(s.record(&id, "drafts", &draft_id).unwrap()["subject"], "Report v2");

    // The form shows the draft as it was, but a save meanwhile swapped its
    // file: the stale plan is refused instead of sending the other file.
    let swapped = crate::attachments::stage("other.pdf", b"%PDF-9".to_vec());
    jobs::execute(&s, &id, json!({"op":"draft","body":{"id":draft_id,"revision":2,"to":"friend@example.test","subject":"Report v2","body":"Attached",
        "attachmentPlan":[{"new":swapped.id}]}})).unwrap();
    let notes = crate::attachments::stage("notes.txt", b"hi".to_vec());
    let err = jobs::execute(&s, &id, json!({"op":"send","body":{"id":draft_id,"revision":3,"to":"friend@example.test","subject":"Report","body":"Attached",
        "attachmentPlan":[{"keep":kept},{"new":notes.id}]}})).unwrap_err();
    assert!(err.to_string().contains("no longer available"), "{err}");
    assert!(server.lock().unwrap().message.is_empty());
    // A form opened before that save names the older revision: refused with
    // a clear message, even with a plan that would resolve, and the newer
    // file stays.
    let older = crate::attachments::stage("older.txt", b"old".to_vec());
    for op in ["draft", "send"] {
        let err = jobs::execute(&s, &id, json!({"op":op,"body":{"id":draft_id,"revision":2,"to":"friend@example.test","subject":"Old","body":"x",
            "attachmentPlan":[{"keep":swapped.id},{"new":older.id}]}})).unwrap_err();
        assert!(err.to_string().contains("saved again"), "{err}");
        // A form without any revision is the oldest of all.
        let err = jobs::execute(&s, &id, json!({"op":op,"body":{"id":draft_id,"to":"friend@example.test","subject":"Old","body":"x",
            "attachmentPlan":[{"keep":swapped.id}]}})).unwrap_err();
        assert!(err.to_string().contains("saved again"), "{err}");
    }
    let stored = s.record(&id, "drafts", &draft_id).unwrap();
    assert_eq!((stored["revision"].as_u64(), stored["attachments"][0]["name"].as_str()), (Some(3), Some("other.pdf")));
    assert!(server.lock().unwrap().message.is_empty());
    // The store itself refuses a stale revision, whatever the job checked first.
    let err = s.store_item(&id, "drafts", json!({"id":draft_id,"revision":2,"subject":"Raced"}), false).unwrap_err();
    assert!(err.to_string().contains("saved again"), "{err}");
    jobs::execute(&s, &id, json!({"op":"draft","body":{"id":draft_id,"revision":3,"to":"friend@example.test","subject":"Report v2","body":"Attached",
        "attachmentPlan":[{"new":report.id}]}})).unwrap();

    jobs::execute(&s, &id, json!({"op":"send","body":{"id":draft_id,"revision":4,"to":"friend@example.test","subject":"Report","body":"Attached",
        "attachmentPlan":[{"keep":kept},{"new":notes.id}]}})).unwrap();
    let raw = String::from_utf8_lossy(&server.lock().unwrap().message).into_owned();
    let parsed = mail_parser::MessageParser::default().parse(raw.as_bytes()).unwrap();
    let files: Vec<(String, String, Vec<u8>)> = parsed
        .attachments()
        .map(|a| {
            let kind = a.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or(""))).unwrap_or_default();
            (a.attachment_name().unwrap_or("").to_owned(), kind, a.contents().to_vec())
        })
        .collect();
    assert_eq!(files, [
        ("report.pdf".to_owned(), "application/pdf".to_owned(), b"%PDF-1.4".to_vec()),
        ("notes.txt".to_owned(), "text/plain".to_owned(), b"hi".to_vec()),
    ]);
    assert!(s.items(&id, "drafts", "", 0, &|| false).unwrap().is_empty(), "a sent draft is gone");
}

#[test]
fn outlook_calendars_sync_from_every_calendar_and_edits_go_to_the_events_own_calendar() {
    let (url, log) = graph_fixture(|method, path, query, body, base| {
        let event = |id: &str, day: u32| {
            json!({"id":id,"subject":format!("Event {id}"),"isAllDay":false,
            "start":{"dateTime":format!("2026-12-{day}T09:00:00.0000000"),"timeZone":"UTC"},
            "end":{"dateTime":format!("2026-12-{day}T10:00:00.0000000"),"timeZone":"UTC"}})
        };
        match (method, path) {
            ("GET", "/v1.0/me/calendars") => {
                assert_eq!(query, "$select=id,name,color,hexColor,isDefaultCalendar,canEdit");
                (200, json!({"value":[{"id":"work/1","name":"Work","color":"lightRed","hexColor":"","isDefaultCalendar":true,"canEdit":true}],
                    "@odata.nextLink":format!("{base}/v1.0/calendars-page2")}))
            }
            ("GET", "/v1.0/calendars-page2") => (200, json!({"value":[
                {"id":"fam","name":"Family","color":"auto","hexColor":"#00aa00","isDefaultCalendar":false,"canEdit":true},
                {"id":"holidays","name":"Holidays","color":"lightBlue","hexColor":"","isDefaultCalendar":false,"canEdit":false}]})),
            ("GET", p) if p.ends_with("/calendarView") => {
                assert!(query.contains("reminderMinutesBeforeStart,isReminderOn") && query.contains("responseStatus"), "{query}");
                let value = match p {
                    "/v1.0/me/calendars/work%2F1/calendarView" => {
                        let mut e = event("w1", 14);
                        e["isOrganizer"] = json!(false);
                        e["organizer"] = json!({"emailAddress":{"name":"Ann Lee","address":"ann@x.test"}});
                        e["responseStatus"] = json!({"response":"notResponded"});
                        e["attendees"] = json!([{"emailAddress":{"name":"Me","address":"me@outlook.com"},"type":"required","status":{"response":"none"}},
                            {"emailAddress":{"name":"Bo","address":"bo@y.test"},"type":"optional","status":{"response":"accepted"}}]);
                        e["isReminderOn"] = json!(true);
                        e["reminderMinutesBeforeStart"] = json!(15);
                        vec![e]
                    }
                    "/v1.0/me/calendars/fam/calendarView" => vec![event("f1", 15)],
                    "/v1.0/me/calendars/holidays/calendarView" => vec![event("h1", 25)],
                    _ => return graph_error(404, "ErrorItemNotFound"),
                };
                (200, json!({"value":value}))
            }
            ("POST", p) if p.ends_with("/events") => {
                let mut e = graph_times(body.clone());
                e["id"] = json!(format!("new-{}", p.split('/').nth(4).unwrap()));
                (201, e)
            }
            ("PATCH", p) if p.contains("/events/") => {
                let mut e = graph_times(body.clone());
                e["id"] = json!(p.rsplit('/').next().unwrap());
                (200, e)
            }
            ("DELETE", p) if p.contains("/events/") => (204, Value::Null),
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    jobs::execute(&s, &id, json!({"op":"refresh-organizer","kind":"calendar"})).unwrap();
    let reads: Vec<String> = log.lock().unwrap().iter().map(|r| call_of(r).1).collect();
    assert_eq!(
        reads,
        [
            "/v1.0/me/calendars",
            "/v1.0/calendars-page2",
            "/v1.0/me/calendars/work%2F1/calendarView",
            "/v1.0/me/calendars/fam/calendarView",
            "/v1.0/me/calendars/holidays/calendarView"
        ]
    );
    // Each event knows its calendar, by ID, name and colour.
    let w1 = s.record(&id, "calendar", "w1").unwrap();
    assert_eq!((val(&w1, "/calendarId"), val(&w1, "/calendarName"), val(&w1, "/calendarColor")), ("work/1".into(), "Work".into(), "#d64545".into()));
    assert_eq!(val(&s.record(&id, "calendar", "f1").unwrap(), "/calendarColor"), "#00aa00");
    assert_eq!(s.calendars(&id).unwrap().len(), 3);
    // The invitation's organizer, attendees and responses are kept and shown.
    let details = crate::calendar::details(&w1);
    assert!(details.contains("Organizer: Ann Lee <ann@x.test>") && details.contains("Your response: No response yet"), "{details}");
    assert!(details.contains("Bo <bo@y.test> · Accepted, optional") && details.contains("Reminder: 15 minutes before"), "{details}");
    assert!(crate::calendar::is_invite(&w1));

    // Switching a calendar off hides its events from the month, and back on shows them.
    let december = chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let shown = |s: &Store| {
        let m = s.month(&id, december, "", &|| false).unwrap();
        let mut ids: Vec<String> = m.days.iter().flat_map(|d| d.events.iter().map(|e| e.id.clone())).collect();
        ids.sort();
        (ids, m.calendars.iter().map(|c| (c.name.clone(), c.shown, c.can_edit)).collect::<Vec<_>>())
    };
    assert_eq!(shown(&s).0, ["f1", "h1", "w1"]);
    jobs::execute(&s, &id, json!({"op":"calendar-visibility","body":{"id":"fam","shown":false}})).unwrap();
    let (ids, calendars) = shown(&s);
    assert_eq!(ids, ["h1", "w1"]);
    assert_eq!(calendars, [("Work".into(), true, true), ("Family".into(), false, true), ("Holidays".into(), true, false)]);
    jobs::execute(&s, &id, json!({"op":"calendar-visibility","body":{"id":"fam","shown":true}})).unwrap();
    assert_eq!(shown(&s).0, ["f1", "h1", "w1"]);

    // A new event goes to the picked calendar with its reminder and invitations.
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"title":"Dinner","start":"2026-12-18T19:00:00+03:00",
        "end":"2026-12-18T21:00:00+03:00","location":"Home","calendar":"fam","reminder":30,"attendees":"Ann <ann@x.test>, bo@y.test"}}))
    .unwrap();
    let sent = writes(&log);
    assert_eq!((sent[0].0.as_str(), sent[0].1.as_str()), ("POST", "/v1.0/me/calendars/fam/events"));
    let body = &sent[0].2;
    assert_eq!((&body["isReminderOn"], &body["reminderMinutesBeforeStart"]), (&json!(true), &json!(30)));
    assert_eq!(body["start"], json!({"dateTime":"2026-12-18T16:00:00","timeZone":"UTC"}));
    let invited: Vec<(String, String)> = body["attendees"].as_array().unwrap().iter().map(|a| (val(a, "/emailAddress/address"), val(a, "/type"))).collect();
    assert_eq!(invited, [("ann@x.test".into(), "required".into()), ("bo@y.test".into(), "required".into())]);
    assert!(body.get("calendar").is_none() && body.get("calendarId").is_none(), "{body}");
    let created = s.record(&id, "calendar", "new-fam").unwrap();
    assert_eq!((val(&created, "/calendarId"), val(&created, "/calendarName")), ("fam".into(), "Family".into()));
    // A reminder can be switched off.
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"title":"Quiet","start":"2026-12-19T09:00:00Z",
        "end":"2026-12-19T10:00:00Z","reminder":-1}}))
    .unwrap();
    let sent = writes(&log);
    // With no calendar picked it goes to the default calendar, by ID, and is
    // stored with that ID so switching the calendar off hides its reminder.
    assert_eq!((sent[0].1.as_str(), &sent[0].2["isReminderOn"]), ("/v1.0/me/calendars/work%2F1/events", &json!(false)));
    assert!(sent[0].2.get("reminderMinutesBeforeStart").is_none());
    let quiet = s.events(&id).unwrap().into_iter().find(|e| e["subject"] == "Quiet").unwrap();
    assert_eq!((val(&quiet, "/calendarId"), val(&quiet, "/calendarName")), ("work/1".into(), "Work".into()));
    // A read-only or unknown calendar takes no new events; nothing is sent.
    log.lock().unwrap().clear();
    for calendar in ["holidays", "nope"] {
        assert!(jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"title":"x","start":"2026-12-19T09:00:00Z",
            "end":"2026-12-19T10:00:00Z","calendar":calendar}})).is_err());
    }
    assert!(writes(&log).is_empty());

    // Edit and delete go to the calendar that holds the event.
    jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"id":"w1","title":"Moved","start":"2026-12-14T11:00:00Z","end":"2026-12-14T12:00:00Z"}})).unwrap();
    jobs::execute(&s, &id, json!({"op":"remove-item","kind":"calendar","id":"f1"})).unwrap();
    let sent: Vec<(String, String)> = writes(&log).into_iter().map(|w| (w.0, w.1)).collect();
    assert_eq!(
        sent,
        [
            ("PATCH".to_owned(), "/v1.0/me/calendars/work%2F1/events/w1".to_owned()),
            ("DELETE".to_owned(), "/v1.0/me/calendars/fam/events/f1".to_owned())
        ]
    );
    assert_eq!(val(&s.record(&id, "calendar", "w1").unwrap(), "/calendarName"), "Work", "an edit keeps the calendar");
    assert!(s.record(&id, "calendar", "f1").is_err());

    // Calendars kept on this computer can't send invitations.
    let err = jobs::execute(&s, crate::calendar::LOCAL, json!({"op":"item","kind":"calendar","body":{"title":"Party","start":"2026-12-19T09:00:00Z",
        "end":"2026-12-19T10:00:00Z","attendees":"ann@x.test"}}))
    .unwrap_err();
    assert!(err.to_string().contains("Microsoft account"), "{err}");
    // Removing the mailbox forgets its calendars and choices.
    jobs::execute(&s, &id, json!({"op":"remove-account"})).unwrap();
    assert!(s.calendars(&id).unwrap().is_empty() && s.hidden_calendars(&id).unwrap().is_empty());
}

#[test]
fn outlook_meeting_responses_post_exact_requests_and_failures_change_nothing() {
    let (url, log) = graph_fixture(|method, path, query, _body, _base| match (method, path) {
        ("POST", "/v1.0/me/events/busy/accept") => graph_error(503, "ServiceUnavailable"),
        ("POST", p) if p.starts_with("/v1.0/me/events/") => (202, Value::Null),
        ("GET", "/v1.0/me/messages/msg-r") => {
            assert_eq!(query, "$expand=microsoft.graph.eventMessage/event($select=id)");
            (200, json!({"@odata.type":"#microsoft.graph.eventMessageRequest","meetingMessageType":"meetingRequest","id":"msg-r","event":{"id":"inv-2"}}))
        }
        ("GET", "/v1.0/me/messages/plain") => (200, json!({"id":"plain"})),
        // A meeting update Graph types only as an eventMessage: not a request to answer.
        ("GET", "/v1.0/me/messages/update") => (200, json!({"@odata.type":"#microsoft.graph.eventMessage","meetingMessageType":"meetingCancelled","id":"update","event":{"id":"inv-1"}})),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    for event in ["inv-1", "inv-2", "inv-3", "busy"] {
        s.save_item(&id, "calendar", json!({"id":event,"subject":"Sync","isOrganizer":false,"responseStatus":{"response":"notResponded"},
            "start":{"dateTime":"2026-12-14T09:00:00","timeZone":"UTC"},"end":{"dateTime":"2026-12-14T10:00:00","timeZone":"UTC"}}))
        .unwrap();
    }
    let mail = |remote: &str| {
        s.merge_remote(&id, remote, &json!({"@odata.type":"#microsoft.graph.eventMessageRequest","folder":"inbox","subject":"Invitation: Sync",
            "receivedDateTime":"2026-12-10T09:00:00Z","from":{"emailAddress":{"address":"ann@x.test"}},"body":{"content":"Join us"}}), &[])
        .unwrap();
        s.remote_id(&id, remote).unwrap().unwrap()
    };
    let (invitation, plain, update) = (mail("msg-r"), mail("plain"), mail("update"));
    let response = |s: &Store, e: &str| val(&s.record(&id, "calendar", e).unwrap(), "/responseStatus/response");

    jobs::execute(&s, &id, json!({"op":"rsvp","body":{"event":"inv-1","response":"accept","comment":"See you","sendResponse":true}})).unwrap();
    // Answered from the invitation message: Bareed finds the meeting it carries.
    jobs::execute(&s, &id, json!({"op":"rsvp","body":{"message":invitation,"response":"tentativelyAccept","comment":"","sendResponse":false}})).unwrap();
    jobs::execute(&s, &id, json!({"op":"rsvp","body":{"event":"inv-3","response":"decline","comment":"Away"}})).unwrap();
    assert_eq!(
        writes(&log),
        [
            ("POST".to_owned(), "/v1.0/me/events/inv-1/accept".to_owned(), json!({"comment":"See you","sendResponse":true})),
            ("POST".to_owned(), "/v1.0/me/events/inv-2/tentativelyAccept".to_owned(), json!({"sendResponse":false})),
            ("POST".to_owned(), "/v1.0/me/events/inv-3/decline".to_owned(), json!({"comment":"Away","sendResponse":true})),
        ]
    );
    assert_eq!((response(&s, "inv-1"), response(&s, "inv-2")), ("accepted".to_owned(), "tentativelyAccepted".to_owned()));
    assert!(s.record(&id, "calendar", "inv-3").is_err(), "a declined meeting leaves the calendar");

    // Failures surface and leave the local copy as it was.
    log.lock().unwrap().clear();
    let err = jobs::execute(&s, &id, json!({"op":"rsvp","body":{"event":"busy","response":"accept"}})).unwrap_err();
    assert!(err.to_string().contains("HTTP 503"), "{err}");
    assert_eq!(response(&s, "busy"), "notResponded");
    let err = jobs::execute(&s, &id, json!({"op":"rsvp","body":{"message":plain,"response":"accept"}})).unwrap_err();
    assert!(err.to_string().contains("no meeting"), "{err}");
    // The answer job checks the message type again before posting anything.
    let err = jobs::execute(&s, &id, json!({"op":"rsvp","body":{"message":update,"response":"accept"}})).unwrap_err();
    assert!(err.to_string().contains("no meeting"), "{err}");
    // Only the refused answer was sent; a message without a meeting sends none.
    assert_eq!(writes(&log), [("POST".to_owned(), "/v1.0/me/events/busy/accept".to_owned(), json!({"sendResponse":true}))]);
    log.lock().unwrap().clear();
    assert!(jobs::execute(&s, &id, json!({"op":"rsvp","body":{"event":"busy","response":"maybe"}})).is_err());
    let err = jobs::execute(&s, crate::calendar::LOCAL, json!({"op":"rsvp","body":{"event":"x","response":"accept"}})).unwrap_err();
    assert!(err.to_string().contains("Microsoft account"), "{err}");
    assert_eq!(log.lock().unwrap().len(), 0, "nothing reached Microsoft");
}

#[test]
fn shown_reminders_survive_a_restart_and_are_forgotten_after_the_event() {
    use crate::reminders::{reminder, to_fire};
    let tmp = tempfile::tempdir().unwrap();
    let here = crate::calendar::LOCAL;
    let now = chrono::Utc::now();
    let start = (now + chrono::Duration::minutes(10)).format("%Y-%m-%dT%H:%M:00").to_string();
    let end = (now + chrono::Duration::minutes(70)).format("%Y-%m-%dT%H:%M:00").to_string();
    {
        let s = Store::open(tmp.path()).unwrap();
        // The event form's reminder is stored with a local event, as Microsoft stores it.
        jobs::execute(&s, here, json!({"op":"item","kind":"calendar","body":{"title":"Call","start":format!("{start}Z"),"end":format!("{end}Z"),"reminder":15}})).unwrap();
        let events = s.events(here).unwrap();
        assert_eq!((&events[0]["isReminderOn"], &events[0]["reminderMinutesBeforeStart"]), (&json!(true), &json!(15)));
        let due: Vec<_> = events.iter().filter_map(|e| reminder(&chrono::Local, here, e)).collect();
        let fire = to_fire(&due, &s.reminded(here).unwrap(), now);
        assert_eq!(fire.len(), 1);
        s.mark_reminded(here, &fire[0].key, fire[0].end).unwrap();
    }
    let s = Store::open(tmp.path()).unwrap();
    let due: Vec<_> = s.events(here).unwrap().iter().filter_map(|e| reminder(&chrono::Local, here, e)).collect();
    assert!(to_fire(&due, &s.reminded(here).unwrap(), now).is_empty(), "shown before the restart");
    s.forget_reminded(now).unwrap();
    assert_eq!(s.reminded(here).unwrap().len(), 1, "kept while the event is on");
    s.forget_reminded(now + chrono::Duration::hours(3)).unwrap();
    assert!(s.reminded(here).unwrap().is_empty());
}

#[test]
fn calendars_refresh_at_startup_and_with_the_mail_sync_but_not_too_often() {
    let accounts = [("o".to_owned(), "outlook".to_owned()), ("i".to_owned(), "imap".to_owned())];
    let ops = |work: Vec<(String, Value)>| work.into_iter().map(|(a, r)| format!("{a}:{}", val(&r, "/op"))).collect::<Vec<_>>();
    // At startup the calendars refresh even when mail syncs only on Refresh.
    let mut last = std::collections::HashMap::new();
    assert_eq!(ops(crate::background_work(&accounts, 0, 0, &mut last)), ["o:refresh-organizer"]);
    assert!(crate::background_work(&accounts, 30, 0, &mut last).is_empty());
    let mut last = std::collections::HashMap::new();
    assert_eq!(ops(crate::background_work(&accounts, 0, 30, &mut last)), ["o:sync", "i:sync", "o:refresh-organizer"]);
    assert!(crate::background_work(&accounts, 1, 30, &mut last).is_empty());
    assert_eq!(ops(crate::background_work(&accounts, 30, 30, &mut last)), ["o:sync", "i:sync"], "calendars at most every 5 minutes");
    // A mailbox connected meanwhile refreshes its calendars at once, without
    // waiting for the others' interval, and its own interval starts then.
    let more = [accounts[0].clone(), accounts[1].clone(), ("n".to_owned(), "outlook".to_owned())];
    assert_eq!(ops(crate::background_work(&more, 31, 30, &mut last)), ["n:refresh-organizer"]);
    assert_eq!(ops(crate::background_work(&more, 150, 30, &mut last)), ["o:sync", "i:sync", "n:sync", "o:refresh-organizer"]);
    assert_eq!(ops(crate::background_work(&more, 210, 30, &mut last)), ["o:sync", "i:sync", "n:sync", "n:refresh-organizer"]);
    // With sync on Refresh only, a new mailbox still gets its first refresh.
    let mut manual = std::collections::HashMap::new();
    assert_eq!(ops(crate::background_work(&accounts, 5, 0, &mut manual)), ["o:refresh-organizer"]);
    assert_eq!(ops(crate::background_work(&more, 6, 0, &mut manual)), ["n:refresh-organizer"]);
    assert!(crate::background_work(&more, 7, 0, &mut manual).is_empty());
    // A removed mailbox is forgotten; connected again, it refreshes again.
    assert!(crate::background_work(&accounts, 8, 0, &mut manual).is_empty());
    assert_eq!(ops(crate::background_work(&more, 9, 0, &mut manual)), ["n:refresh-organizer"]);
}

#[test]
fn a_calendar_that_keeps_failing_in_the_background_warns_once_until_it_recovers() {
    let mut warned = std::collections::HashMap::new();
    let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(crate::new_calendar_failures(&mut warned, "a", &ids(&["shared"])));
    assert!(!crate::new_calendar_failures(&mut warned, "a", &ids(&["shared"])), "same calendar, no new warning");
    assert!(crate::new_calendar_failures(&mut warned, "b", &ids(&["shared"])), "another mailbox's calendar");
    assert!(crate::new_calendar_failures(&mut warned, "a", &ids(&["shared", "team"])), "a second calendar fails");
    assert!(!crate::new_calendar_failures(&mut warned, "a", &ids(&["team"])));
    // Recovered, then failing again: warned again.
    assert!(!crate::new_calendar_failures(&mut warned, "a", &[]));
    assert!(crate::new_calendar_failures(&mut warned, "a", &ids(&["shared"])));
}

/// An event `days` from now in calendar `calendar`, as Graph returns it.
fn soon(id: &str, calendar: &str, days: i64) -> Value {
    let at = |h: i64| (chrono::Utc::now() + chrono::Duration::days(days) + chrono::Duration::hours(h)).format("%Y-%m-%dT%H:00:00.0000000").to_string();
    let mut e = json!({"id":id,"subject":format!("Event {id}"),"start":{"dateTime":at(0),"timeZone":"UTC"},"end":{"dateTime":at(1),"timeZone":"UTC"},
        "isReminderOn":true,"reminderMinutesBeforeStart":15});
    if !calendar.is_empty() {
        e["calendarId"] = json!(calendar);
    }
    e
}

#[test]
fn one_failing_calendar_never_stops_the_others_or_keeps_deleted_calendars_events() {
    let (url, log) = graph_fixture(|method, path, _query, _body, _base| match (method, path) {
        ("GET", "/v1.0/me/calendars") => (200, json!({"value":[
            {"id":"work","name":"Work","canEdit":true,"isDefaultCalendar":true},
            {"id":"shared","name":"Shared","canEdit":false},
            {"id":"fam","name":"Family","canEdit":true}]})),
        ("GET", "/v1.0/me/calendars/work/calendarView") => (200, json!({"value":[soon("w1", "", 2)]})),
        ("GET", "/v1.0/me/calendars/shared/calendarView") => graph_error(403, "ErrorAccessDenied"),
        ("GET", "/v1.0/me/calendars/fam/calendarView") => (200, json!({"value":[soon("f1", "", 3)]})),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    for e in [soon("w-old", "work", 1), soon("s-keep", "shared", 1), soon("gone", "deleted", 1), soon("gone-later", "deleted", 900), soon("f-old", "fam", 1)] {
        s.save_item(&id, "calendar", e).unwrap();
    }
    let err = jobs::execute(&s, &id, json!({"op":"refresh-organizer","kind":"calendar"})).unwrap_err().to_string();
    assert!(err.contains("Shared") && err.contains("403"), "{err}");
    // Every calendar was read, the one after the failure too.
    let reads: Vec<String> = log.lock().unwrap().iter().map(|r| call_of(r).1).collect();
    assert_eq!(reads.last().unwrap(), "/v1.0/me/calendars/fam/calendarView");
    let mut ids: Vec<String> = s.events(&id).unwrap().iter().map(|e| val(e, "/id")).collect();
    ids.sort();
    // Fully read calendars are pruned; the failed one keeps its events;
    // a deleted calendar's events go, even outside the sync window.
    assert_eq!(ids, ["f1", "s-keep", "w1"]);
    // Their reminders go with them.
    let due: Vec<String> = s.events(&id).unwrap().iter().filter_map(|e| crate::reminders::reminder(&chrono::Utc, &id, e)).map(|d| d.subject).collect();
    assert!(!due.iter().any(|d| d.contains("gone")), "{due:?}");
}

#[test]
fn answering_a_series_updates_its_occurrences_and_an_unseen_meeting_is_fetched() {
    let (url, log) = graph_fixture(|method, path, _query, _body, _base| match (method, path) {
        ("POST", p) if p.starts_with("/v1.0/me/events/") => (202, Value::Null),
        ("GET", "/v1.0/me/messages/msg-series") => (200, json!({"@odata.type":"#microsoft.graph.eventMessageRequest","meetingMessageType":"meetingRequest","id":"msg-series","event":{"id":"series-1"}})),
        ("GET", "/v1.0/me/messages/msg-other") => (200, json!({"@odata.type":"#microsoft.graph.eventMessageRequest","meetingMessageType":"meetingRequest","id":"msg-other","event":{"id":"series-2"}})),
        ("GET", "/v1.0/me/calendars") => (200, json!({"value":[{"id":"cal","name":"Calendar","canEdit":true}]})),
        ("GET", "/v1.0/me/calendars/cal/calendarView") => {
            let mut e = soon("new-9", "", 2);
            e["responseStatus"] = json!({"response":"accepted"});
            (200, json!({"value":[e]}))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    for (event, master, day) in [("occ-1", "series-1", 1), ("occ-2", "series-1", 8), ("occ-x", "series-2", 2), ("occ-y", "series-2", 9)] {
        let mut e = soon(event, "cal", day);
        e["seriesMasterId"] = json!(master);
        e["isOrganizer"] = json!(false);
        e["responseStatus"] = json!({"response":"notResponded"});
        s.save_item(&id, "calendar", e).unwrap();
    }
    let mail = |remote: &str| {
        s.merge_remote(&id, remote, &json!({"@odata.type":"#microsoft.graph.eventMessageRequest","folder":"inbox","subject":"Weekly",
            "receivedDateTime":"2026-12-10T09:00:00Z","body":{"content":"Weekly"}}), &[])
        .unwrap();
        s.remote_id(&id, remote).unwrap().unwrap()
    };
    let response = |e: &str| val(&s.record(&id, "calendar", e).unwrap(), "/responseStatus/response");
    jobs::execute(&s, &id, json!({"op":"rsvp","body":{"message":mail("msg-series"),"response":"tentativelyAccept"}})).unwrap();
    assert_eq!((response("occ-1"), response("occ-2"), response("occ-x")), ("tentativelyAccepted".into(), "tentativelyAccepted".into(), "notResponded".into()));
    jobs::execute(&s, &id, json!({"op":"rsvp","body":{"message":mail("msg-other"),"response":"decline"}})).unwrap();
    assert!(s.record(&id, "calendar", "occ-x").is_err() && s.record(&id, "calendar", "occ-y").is_err(), "every occurrence leaves");
    assert!(!log.lock().unwrap().iter().any(|r| r.path.contains("calendarView")), "cached meetings need no fetch");
    // Accepting a meeting Bareed never fetched brings it into the calendar.
    jobs::execute(&s, &id, json!({"op":"rsvp","body":{"event":"new-9","response":"accept"}})).unwrap();
    assert_eq!(response("new-9"), "accepted");
    assert!(crate::reminders::reminder(&chrono::Utc, &id, &s.record(&id, "calendar", "new-9").unwrap()).is_some());
}

#[test]
fn editing_attendees_keeps_optional_and_resource_people_as_they_were() {
    let (url, log) = graph_fixture(|method, path, _query, body, _base| match (method, path) {
        ("PATCH", p) if p.contains("/events/") => {
            let mut e = graph_times(body.clone());
            e["id"] = json!(p.rsplit('/').next().unwrap());
            (200, e)
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    let mut e = soon("e1", "", 2);
    e["attendees"] = json!([
        {"emailAddress":{"name":"Bo","address":"Bo@Y.test"},"type":"optional","status":{"response":"accepted","time":"2026-12-01T00:00:00Z"}},
        {"emailAddress":{"name":"Room 5","address":"room5@x.test"},"type":"resource","status":{"response":"accepted"}},
        {"emailAddress":{"name":"Cy","address":"cy@x.test"},"type":"required","status":{"response":"none"}}]);
    s.save_item(&id, "calendar", e).unwrap();
    jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"id":"e1","title":"Sync","start":"2026-12-20T09:00:00Z","end":"2026-12-20T10:00:00Z",
        "attendees":"bo@y.test, room5@x.test, Ann <ann@x.test>"}}))
    .unwrap();
    let sent = writes(&log);
    let people: Vec<(String, String, String)> = sent[0].2["attendees"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (val(a, "/emailAddress/address"), val(a, "/type"), val(a, "/status/response")))
        .collect();
    assert_eq!(
        people,
        [
            ("bo@y.test".into(), "optional".into(), "accepted".into()),
            ("room5@x.test".into(), "resource".into(), "accepted".into()),
            ("ann@x.test".into(), "required".into(), String::new()),
        ],
        "Cy was removed; Ann is new"
    );
    assert_eq!(val(&sent[0].2["attendees"][0], "/emailAddress/name"), "Bo", "the known name is kept");
}

#[test]
fn the_reminder_clock_wakes_for_calendar_changes_retries_refusals_and_skips_hidden_calendars() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let here = crate::calendar::LOCAL;
    let account = outlook_account(&s, "http://127.0.0.1:9");
    // Due now, but in a calendar switched off: no reminder.
    s.save_item(&account, "calendar", json!({"id":"party","subject":"Hidden party","calendarId":"fam","isReminderOn":true,"reminderMinutesBeforeStart":15,
        "start":{"dateTime":(chrono::Utc::now() + chrono::Duration::minutes(5)).format("%Y-%m-%dT%H:%M:00").to_string(),"timeZone":"UTC"},
        "end":{"dateTime":(chrono::Utc::now() + chrono::Duration::minutes(65)).format("%Y-%m-%dT%H:%M:00").to_string(),"timeZone":"UTC"}}))
    .unwrap();
    s.show_calendar(&account, "fam", false).unwrap();
    let add = |title: &str| {
        let start = (chrono::Utc::now() + chrono::Duration::minutes(10)).format("%Y-%m-%dT%H:%M:00Z").to_string();
        let end = (chrono::Utc::now() + chrono::Duration::minutes(70)).format("%Y-%m-%dT%H:%M:00Z").to_string();
        jobs::execute(&s, here, json!({"op":"item","kind":"calendar","body":{"title":title,"start":start,"end":end,"reminder":15}})).unwrap();
    };
    add("Call");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let refuse = Arc::new(AtomicBool::new(true));
    let r2 = refuse.clone();
    let clock = crate::reminders::spawn(s.clone(), move |title, _| {
        tx.send(title.to_owned()).unwrap();
        // The system refuses the first notification.
        !r2.swap(false, SeqCst)
    });
    let wait = std::time::Duration::from_secs(5);
    assert_eq!(rx.recv_timeout(wait).unwrap(), "Reminder: Call");
    // Refused, so not recorded; it is tried again and then recorded.
    assert_eq!(rx.recv_timeout(wait).unwrap(), "Reminder: Call");
    let recorded = Instant::now();
    while s.reminded(here).unwrap().is_empty() && recorded.elapsed() < wait {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(s.reminded(here).unwrap().len(), 1);
    // A new event's reminder registers at once, not on the next poll.
    let added = Instant::now();
    add("Standup");
    assert_eq!(rx.recv_timeout(wait).unwrap(), "Reminder: Standup");
    assert!(added.elapsed() < std::time::Duration::from_secs(2), "{:?}", added.elapsed());
    // Mail traffic doesn't wake it and nothing shows twice.
    s.ingest(&account, "m1", mail("hello"), &[]).unwrap();
    assert!(rx.recv_timeout(std::time::Duration::from_millis(600)).is_err());
    // Switching the calendar back on reminds for it.
    s.show_calendar(&account, "fam", true).unwrap();
    assert_eq!(rx.recv_timeout(wait).unwrap(), "Reminder: Hidden party");
    let stopping = Instant::now();
    clock.stop();
    assert!(stopping.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn meeting_messages_from_a_graph_delta_page_offer_answers_only_when_they_may_be_invitations() {
    let received = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let (url, _log) = graph_fixture(move |method, path, query, _body, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
        ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => graph_error(404, "ErrorFolderNotFound"),
        ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]})),
        ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") => {
            assert!(query.starts_with("$select=") && !query.contains("meetingMessageType"), "{query}");
            (200, crate::provider::fixtures::graph_invitation_delta(base, &received))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    let mut offered: Vec<(String, bool)> = s
        .mail(&id, "inbox-id", "", 0, false, false, &|| false)
        .unwrap()
        .iter()
        .map(|e| {
            let m = s.record(&id, "Mail", &e.id).unwrap();
            (val(&m, "/subject"), crate::workspace::invitation_candidate(&m, true))
        })
        .collect();
    offered.sort();
    assert_eq!(
        offered,
        [
            ("Accepted: Design review".into(), false),
            ("Canceled: Offsite".into(), false),
            ("Project sync".into(), true),
            ("Quarterly report".into(), false),
            ("Updated: Project sync".into(), true),
        ]
    );
}

#[test]
fn a_new_event_without_a_calendar_choice_is_stored_with_its_calendar_and_hides_with_it() {
    let unknown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let u2 = unknown.clone();
    let (url, log) = graph_fixture(move |method, path, query, body, _base| match (method, path) {
        ("GET", "/v1.0/me/calendar") if u2.load(std::sync::atomic::Ordering::SeqCst) => graph_error(503, "ServiceUnavailable"),
        ("GET", "/v1.0/me/calendar") => {
            assert_eq!(query, "$select=id");
            (200, json!({"id":"main"}))
        }
        ("POST", p) if p.ends_with("/events") => {
            let mut e = graph_times(body.clone());
            e["id"] = json!(format!("new-{}", p.split('/').nth(4).unwrap_or("default")));
            (201, e)
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    let start = (chrono::Utc::now() + chrono::Duration::days(2)).format("%Y-%m-%dT09:00:00Z").to_string();
    let end = (chrono::Utc::now() + chrono::Duration::days(2)).format("%Y-%m-%dT10:00:00Z").to_string();
    let create = |title: &str| {
        jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"title":title,"start":start,"end":end,"reminder":15}})).unwrap();
        s.events(&id).unwrap().into_iter().find(|e| e["subject"] == title).unwrap()
    };
    // Calendars never listed yet and Microsoft won't name the default one:
    // nothing is created, and the error says to try again.
    let err = jobs::execute(&s, &id, json!({"op":"item","kind":"calendar","body":{"title":"Lost","start":start,"end":end}})).unwrap_err();
    assert_eq!(err.to_string(), crate::provider::graph::NO_DEFAULT_CALENDAR);
    assert!(writes(&log).is_empty(), "nothing sent to Microsoft");
    assert!(s.events(&id).unwrap().is_empty(), "nothing stored");
    unknown.store(false, std::sync::atomic::Ordering::SeqCst);
    log.lock().unwrap().clear();
    // Calendars never listed yet: Microsoft names its default calendar.
    let first = create("First");
    assert_eq!(val(&first, "/calendarId"), "main");
    assert_eq!(writes(&log)[0].1, "/v1.0/me/calendars/main/events");
    // One writable calendar (no picker in the form): its ID, from the stored list.
    s.set_calendars(&id, &json!([{"id":"only","name":"Calendar","canEdit":true},{"id":"hol","name":"Holidays","canEdit":false}])).unwrap();
    log.lock().unwrap().clear();
    let second = create("Second");
    assert_eq!((val(&second, "/calendarId"), val(&second, "/calendarName")), ("only".into(), "Calendar".into()));
    assert_eq!(writes(&log)[0].1, "/v1.0/me/calendars/only/events");
    assert!(!log.lock().unwrap().iter().any(|r| call_of(r).1 == "/v1.0/me/calendar"), "the stored list was enough");
    // Switching that calendar off hides the event's reminder.
    let reminders = |s: &Store| {
        let hidden = s.hidden_calendars(&id).unwrap();
        crate::reminders::account_reminders(&chrono::Utc, &id, &s.events(&id).unwrap(), &hidden).into_iter().map(|d| d.subject).collect::<Vec<_>>()
    };
    assert!(reminders(&s).contains(&"Second".to_owned()));
    s.show_calendar(&id, "only", false).unwrap();
    assert!(!reminders(&s).contains(&"Second".to_owned()));
    assert_eq!(crate::jobs::default_calendar(&[json!({"id":"a","canEdit":true}), json!({"id":"b","canEdit":true,"isDefaultCalendar":true})]), "b");
    assert_eq!(crate::jobs::default_calendar(&[json!({"id":"a","canEdit":true}), json!({"id":"b","canEdit":true})]), "", "no way to tell");
}

#[test]
fn opened_messages_that_may_be_invitations_are_confirmed_with_microsoft_and_the_answer_is_kept() {
    let (url, log) = graph_fixture(|method, path, query, _body, _base| match (method, path) {
        ("GET", "/v1.0/me/messages/req") => {
            assert_eq!(query, "$expand=microsoft.graph.eventMessage/event($select=id)");
            (200, json!({"@odata.type":"#microsoft.graph.eventMessageRequest","meetingMessageType":"meetingRequest","id":"req","event":{"id":"ev-1"}}))
        }
        // "Invitation: Conference" with a PDF: an ordinary message.
        ("GET", "/v1.0/me/messages/conf") => (200, json!({"id":"conf","hasAttachments":true})),
        ("GET", "/v1.0/me/messages/busy") => graph_error(503, "ServiceUnavailable"),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    let mail = |remote: &str, subject: &str| {
        s.merge_remote(&id, remote, &json!({"folder":"inbox","subject":subject,"hasAttachments":true,
            "receivedDateTime":"2026-12-10T09:00:00Z","body":{"content":"Details inside."}}), &[])
        .unwrap();
        s.remote_id(&id, remote).unwrap().unwrap()
    };
    let (req, conf, busy) = (mail("req", "Planning"), mail("conf", "Invitation: Conference"), mail("busy", "Invitation: Lunch"));
    let check = |m: &str| jobs::execute(&s, &id, json!({"op":"check-invitation","body":{"message":m}}));
    assert_eq!(check(&req).unwrap()["invitation"], true);
    assert_eq!(check(&conf).unwrap()["invitation"], false);
    assert!(check(&busy).is_err());
    let kept = |m: &str| s.record(&id, "Mail", m).unwrap();
    assert!(crate::workspace::confirmed_invitation(&kept(&req)));
    assert!(!crate::workspace::confirmed_invitation(&kept(&conf)) && kept(&conf)["meeting"].is_object(), "asked once, answer kept");
    assert!(kept(&busy)["meeting"].is_null(), "a failed check is asked again later");
    // A later sync of the message keeps the answer.
    s.merge_remote(&id, "req", &json!({"isRead":true}), &[]).unwrap();
    assert!(crate::workspace::confirmed_invitation(&kept(&req)));
    assert!(writes(&log).is_empty(), "checking only reads");
    // Mailboxes without Microsoft can't be asked.
    let imap = s.connect_account(json!({"provider":"imap","email":"me@x.test","folders":[]})).unwrap();
    assert!(jobs::execute(&s, &imap, json!({"op":"check-invitation","body":{"message":"x"}})).is_err());
}

#[test]
fn a_provider_refresh_wakes_the_reminder_clock_once_per_calendar_but_edits_wake_it_at_once() {
    let (url, _log) = graph_fixture(|method, path, _query, _body, _base| match (method, path) {
        ("GET", "/v1.0/me/calendars") => (200, json!({"value":[{"id":"work","name":"Work","canEdit":true,"isDefaultCalendar":true}]})),
        ("GET", "/v1.0/me/calendars/work/calendarView") => {
            (200, json!({"value":(1..=20).map(|n| soon(&format!("e{n}"), "", n)).collect::<Vec<_>>()}))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    let before = s.calendar.current();
    jobs::execute(&s, &id, json!({"op":"refresh-organizer","kind":"calendar"})).unwrap();
    let signals = s.calendar.current() - before;
    assert!((1..=3).contains(&signals), "20 events, {signals} signals");
    // The user's own change, and one on another thread during a batch, signal at once.
    let before = s.calendar.current();
    s.save_item(crate::calendar::LOCAL, "calendar", soon("mine", "", 1)).unwrap();
    assert_eq!(s.calendar.current() - before, 1);
    let batch = s.calendar_batch();
    std::thread::scope(|scope| {
        scope.spawn(|| s.show_calendar(&id, "work", false).unwrap());
    });
    assert_eq!(s.calendar.current() - before, 2, "another thread is not held back");
    s.save_item(crate::calendar::LOCAL, "calendar", soon("mine2", "", 1)).unwrap();
    assert_eq!(s.calendar.current() - before, 2, "held while batching");
    drop(batch);
    assert_eq!(s.calendar.current() - before, 3, "signalled when the batch ends");
}

#[test]
fn reminders_due_together_each_get_a_banner_dismissed_on_its_own() {
    use slint::Model;
    let list = slint::VecModel::<slint::SharedString>::default();
    let rows = |l: &slint::VecModel<slint::SharedString>| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    // Two reminders at once: the second never replaces the first.
    crate::queue_banner(&list, "Reminder: Standup · 09:00 (now)");
    crate::queue_banner(&list, "Reminder: Review · 09:00 (now)");
    crate::queue_banner(&list, "Reminder: Lunch · 12:00 (in 3 hours)");
    assert_eq!(rows(&list), ["Reminder: Standup · 09:00 (now)", "Reminder: Review · 09:00 (now)", "Reminder: Lunch · 12:00 (in 3 hours)"]);
    // The same reminder again (a retry after a slow window) updates its own
    // banner instead of adding a duplicate.
    crate::queue_banner(&list, "Reminder: Lunch · 12:00 (in 2 hours)");
    assert_eq!(rows(&list), ["Reminder: Standup · 09:00 (now)", "Reminder: Review · 09:00 (now)", "Reminder: Lunch · 12:00 (in 2 hours)"]);
    crate::queue_banner(&list, "Reminder: Lunch · 12:00 (in 2 hours) · Cafe (B)");
    crate::queue_banner(&list, "Reminder: Lunch · 12:00 (in 1 hours) · Cafe (B)");
    assert_eq!(list.row_count(), 4, "a different place is a different reminder, shown once");
    crate::dismiss_banner(&list, 3);
    // Dismissing one leaves the others.
    crate::dismiss_banner(&list, 1);
    assert_eq!(rows(&list), ["Reminder: Standup · 09:00 (now)", "Reminder: Lunch · 12:00 (in 2 hours)"]);
    // A stale index (a double click) changes nothing.
    crate::dismiss_banner(&list, 5);
    crate::dismiss_banner(&list, -1);
    assert_eq!(list.row_count(), 2);
    crate::dismiss_banners(&list);
    assert_eq!(list.row_count(), 0);
}

#[test]
fn outlook_automatic_replies_read_and_set_exact_requests_and_failures_change_nothing() {
    let settings = std::sync::Arc::new(std::sync::Mutex::new(json!({
        "timeZone":"W. Europe Standard Time",
        "automaticRepliesSetting":{"status":"disabled","externalAudience":"all",
            "scheduledStartDateTime":{"dateTime":"2026-12-12T09:00:00.0000000","timeZone":"UTC"},
            "scheduledEndDateTime":{"dateTime":"2026-12-13T09:00:00.0000000","timeZone":"UTC"},
            "internalReplyMessage":"<html><body><p>I'm <b>away</b>.</p></body></html>","externalReplyMessage":""}})));
    let fail = std::sync::Arc::new(std::sync::Mutex::new(false));
    let (s2, f2) = (settings.clone(), fail.clone());
    let (url, log) = graph_fixture(move |method, path, _query, body, _base| match (method, path) {
        ("POST", "/token") => (200, json!({"access_token":"settings-token","refresh_token":"r2","expires_in":3600})),
        ("GET", "/v1.0/me/mailboxSettings") => (200, s2.lock().unwrap().clone()),
        ("PATCH", "/v1.0/me/mailboxSettings") if *f2.lock().unwrap() => graph_error(403, "ErrorAccessDenied"),
        ("PATCH", "/v1.0/me/mailboxSettings") => {
            let mut now = s2.lock().unwrap();
            for (k, v) in body["automaticRepliesSetting"].as_object().unwrap() {
                now["automaticRepliesSetting"][k] = v.clone();
            }
            (200, now.clone())
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    let banner = |s: &Store| {
        let acc = s.accounts().unwrap().into_iter().find(|a| a.id == id).unwrap();
        crate::autoreply::banner(&acc.email, &acc.auto_replies, chrono::DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z").unwrap().to_utc())
    };

    // Read: one GET of the mailbox settings, with a token that may manage them.
    let read = jobs::execute(&s, &id, json!({"op":"auto-replies-read"})).unwrap();
    let setting = &read["autoReplies"];
    assert_eq!(setting["status"], "disabled");
    assert_eq!(setting["internalReplyMessage"], "I'm away.");
    assert_eq!(setting["mailboxTimeZone"], "W. Europe Standard Time");
    let requests = log.lock().unwrap().clone();
    assert_eq!(requests.iter().map(|r| (r.method.as_str(), r.path.as_str())).collect::<Vec<_>>(),
        [("POST", "/token"), ("GET", "/v1.0/me/mailboxSettings")]);
    assert!(requests[0].body.contains("grant_type=refresh_token") && requests[0].body.contains("MailboxSettings.ReadWrite"), "{}", requests[0].body);
    assert!(requests[1].headers.contains("Bearer settings-token"));
    assert_eq!(s.config(&id).unwrap()["oauth"]["refreshToken"], "r2", "the rotated sign-in is kept");
    assert_eq!(s.auto_replies(&id).unwrap(), *setting);
    assert_eq!(banner(&s), "");

    // Schedule in a named time zone: the times go to Microsoft as written, in that zone.
    log.lock().unwrap().clear();
    let change = json!({"status":"scheduled","externalAudience":"contactsOnly",
        "scheduledStartDateTime":{"dateTime":"2026-12-20T08:00:00","timeZone":"Pacific Standard Time"},
        "scheduledEndDateTime":{"dateTime":"2026-12-27T17:00:00","timeZone":"Pacific Standard Time"},
        "internalReplyMessage":"Away until Dec 28.\nAsk Ann <ann@x.test> & Bo."});
    let saved = jobs::execute(&s, &id, json!({"op":"auto-replies","body":change})).unwrap();
    assert_eq!(
        mailbox_writes(&log),
        [("PATCH".to_owned(), "/v1.0/me/mailboxSettings".to_owned(), json!({"automaticRepliesSetting":{
            "status":"scheduled","externalAudience":"contactsOnly",
            "scheduledStartDateTime":{"dateTime":"2026-12-20T08:00:00","timeZone":"Pacific Standard Time"},
            "scheduledEndDateTime":{"dateTime":"2026-12-27T17:00:00","timeZone":"Pacific Standard Time"},
            "internalReplyMessage":"<html><body>Away until Dec 28.<br>Ask Ann &lt;ann@x.test&gt; &amp; Bo.</body></html>"}}))]
    );
    assert_eq!(saved["autoReplies"]["status"], "scheduled");
    assert_eq!(saved["autoReplies"]["internalReplyMessage"], "Away until Dec 28.\nAsk Ann <ann@x.test> & Bo.");
    assert_eq!(saved["autoReplies"]["scheduledEndDateTime"]["timeZone"], "Pacific Standard Time");
    // 08:00 Pacific on Dec 20 was 16:00 UTC: on at noon UTC on Dec 21.
    assert_eq!(banner(&s), "Automatic replies are on for me@outlook.com until Dec 27, 2026 17:00 (Pacific Standard Time).");

    // A refused change surfaces and leaves the local copy (and the banner) as they were.
    *fail.lock().unwrap() = true;
    let before = s.auto_replies(&id).unwrap();
    let err = jobs::execute(&s, &id, json!({"op":"auto-replies","body":{"status":"disabled"}})).unwrap_err();
    assert!(err.to_string().contains("HTTP 403"), "{err}");
    assert_eq!(s.auto_replies(&id).unwrap(), before);
    // A change Bareed can't express is refused before anything is sent.
    log.lock().unwrap().clear();
    assert!(jobs::execute(&s, &id, json!({"op":"auto-replies","body":{"status":"scheduled"}})).is_err());
    assert!(mailbox_writes(&log).is_empty());
    assert_eq!(s.auto_replies(&id).unwrap(), before);

    // Turning them off sends the status alone and keeps the messages on the server.
    *fail.lock().unwrap() = false;
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"auto-replies","body":{"status":"disabled"}})).unwrap();
    assert_eq!(mailbox_writes(&log), [("PATCH".to_owned(), "/v1.0/me/mailboxSettings".to_owned(), json!({"automaticRepliesSetting":{"status":"disabled"}}))]);
    assert_eq!(s.auto_replies(&id).unwrap()["internalReplyMessage"], "Away until Dec 28.\nAsk Ann <ann@x.test> & Bo.");
    assert_eq!(banner(&s), "");
}

#[test]
fn a_background_automatic_replies_read_overtaken_by_a_save_never_brings_back_the_old_setting() {
    use std::sync::{mpsc, Arc, Mutex};
    let settings = Arc::new(Mutex::new(json!({"timeZone":"UTC","automaticRepliesSetting":{"status":"disabled","externalAudience":"none",
        "internalReplyMessage":"Away.","externalReplyMessage":"Away."}})));
    // The first GET answers what Microsoft had when it arrived, but only
    // once the test lets it: by then the user's save has finished.
    let (arrived_tx, arrived) = mpsc::channel::<()>();
    let (release, release_rx) = mpsc::channel::<()>();
    let gate = Arc::new(Mutex::new(Some((arrived_tx, release_rx))));
    let s2 = settings.clone();
    let (url, _log) = graph_fixture(move |method, path, _query, body, _base| match (method, path) {
        ("POST", "/token") => (200, json!({"access_token":"t","refresh_token":"r2","expires_in":3600})),
        ("GET", "/v1.0/me/mailboxSettings") => {
            let snapshot = s2.lock().unwrap().clone();
            if let Some((arrived, release)) = gate.lock().unwrap().take() {
                arrived.send(()).unwrap();
                release.recv().unwrap();
            }
            (200, snapshot)
        }
        ("PATCH", "/v1.0/me/mailboxSettings") => {
            let mut now = s2.lock().unwrap();
            for (k, v) in body["automaticRepliesSetting"].as_object().unwrap() {
                now["automaticRepliesSetting"][k] = v.clone();
            }
            (200, now.clone())
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let id = outlook_account(&s, &url);
    let (s3, id3) = (s.clone(), id.clone());
    let background = std::thread::spawn(move || jobs::execute(&s3, &id3, json!({"op":"auto-replies-read"})).unwrap());
    arrived.recv().unwrap();

    // The user turns replies on while the read is still out.
    let saved = jobs::execute(&s, &id, json!({"op":"auto-replies","body":{"status":"alwaysEnabled"}})).unwrap();
    assert_eq!(saved["autoReplies"]["status"], "alwaysEnabled");
    assert_eq!(saved["stale"], false);
    release.send(()).unwrap();
    let read = background.join().unwrap();

    // The read came back with the old setting: not stored, and marked so the
    // window drops it whatever order the answers arrive in.
    assert_eq!(read["autoReplies"]["status"], "disabled");
    assert_eq!(read["stale"], true);
    assert!(read["version"].as_u64() >= saved["version"].as_u64());
    assert_eq!(s.auto_replies(&id).unwrap()["status"], "alwaysEnabled");
    // A read started after the save stores what Microsoft has now.
    let fresh = jobs::execute(&s, &id, json!({"op":"auto-replies-read"})).unwrap();
    assert_eq!((fresh["stale"].clone(), fresh["autoReplies"]["status"].clone()), (json!(false), json!("alwaysEnabled")));
    assert_eq!(fresh["version"], saved["version"]);
}

#[test]
fn automatic_replies_need_consent_or_a_microsoft_account_and_failures_change_nothing() {
    let (url, log) = graph_fixture(|method, path, _query, _body, _base| match (method, path) {
        // A mailbox signed in before Bareed asked to manage mailbox settings.
        ("POST", "/token") => (400, json!({"error":"invalid_grant","error_description":"AADSTS65001: consent required"})),
        _ => (200, json!({"automaticRepliesSetting":{"status":"alwaysEnabled"}})),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    for request in [json!({"op":"auto-replies-read"}), json!({"op":"auto-replies","body":{"status":"alwaysEnabled"}})] {
        let err = jobs::execute(&s, &id, request).unwrap_err();
        assert_eq!(err.to_string(), crate::autoreply::NEEDS_CONSENT);
    }
    assert!(!log.lock().unwrap().iter().any(|r| r.path.contains("mailboxSettings")), "nothing reached the mailbox");
    assert_eq!(s.auto_replies(&id).unwrap(), Value::Null);
    assert_eq!(s.config(&id).unwrap()["oauth"]["refreshToken"], "r1", "the existing sign-in is untouched");

    let imap = s.connect_account(json!({"email":"me@example.test","provider":"imap","imapHost":"127.0.0.1","smtpHost":"127.0.0.1",
        "imapPort":1,"smtpPort":1,"imapTls":"TLS","smtpTls":"TLS","username":"me","password":"x","folders":[]})).unwrap();
    let err = jobs::execute(&s, &imap, json!({"op":"auto-replies-read"})).unwrap_err();
    assert_eq!(err.to_string(), crate::autoreply::NOT_AVAILABLE);
    assert_eq!(s.auto_replies(&imap).unwrap(), Value::Null);
}

#[test]
fn signatures_are_kept_encrypted_per_account_and_go_with_the_account() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let account = |email: &str| {
        s.connect_account(json!({"email":email,"provider":"imap","imapHost":"127.0.0.1","smtpHost":"127.0.0.1",
            "imapPort":1,"smtpPort":1,"imapTls":"TLS","smtpTls":"TLS","username":email,"password":"x","folders":[]})).unwrap()
    };
    let (work, home) = (account("work@x.test"), account("home@x.test"));
    let saved = jobs::execute(&s, &work, json!({"op":"signature","body":{"text":"Sam Lee\r\nContoso Ltd\r\n\r\n","newMessages":true,"replies":false}})).unwrap();
    assert_eq!(saved["signature"], json!({"text":"Sam Lee\nContoso Ltd","newMessages":true,"replies":false}));
    jobs::execute(&s, &home, json!({"op":"signature","body":{"text":"Sam","newMessages":false,"replies":true}})).unwrap();
    let signature = |id: &str| s.accounts().unwrap().into_iter().find(|a| a.id == id).unwrap().signature;
    assert_eq!(signature(&work).text, "Sam Lee\nContoso Ltd");
    assert!(signature(&work).new_messages && !signature(&work).replies);
    assert_eq!(signature(&home).text, "Sam");
    // Encrypted at rest: the text is nowhere in the database files.
    drop(s);
    for entry in walk(tmp.path()) {
        let bytes = std::fs::read(&entry).unwrap();
        assert!(!bytes.windows(b"Contoso Ltd".len()).any(|w| w == b"Contoso Ltd"), "{}", entry.display());
    }
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.signature(&work).unwrap().text, "Sam Lee\nContoso Ltd", "kept across a restart");
    // A reconnect keeps the signature; removing the account deletes it.
    s.connect_account(json!({"email":"work@x.test","provider":"imap","imapHost":"127.0.0.1","smtpHost":"127.0.0.1",
        "imapPort":1,"smtpPort":1,"imapTls":"TLS","smtpTls":"TLS","username":"work@x.test","password":"y","folders":[]})).unwrap();
    assert_eq!(s.signature(&work).unwrap().text, "Sam Lee\nContoso Ltd");
    jobs::execute(&s, &work, json!({"op":"remove-account"})).unwrap();
    assert_eq!(s.signature(&work).unwrap(), Default::default());
    assert!(s.set_signature(&work, &Default::default()).is_err(), "a removed account gets no settings back");
    assert_eq!(s.signature(&home).unwrap().text, "Sam");
}

/// Every file under `dir`.
fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() { out.extend(walk(&path)) } else { out.push(path) }
    }
    out
}

/// Writes to Microsoft Graph itself, leaving out sign-in token requests.
fn mailbox_writes(log: &Log) -> Vec<(String, String, Value)> {
    writes(log).into_iter().filter(|w| w.1 != "/token").collect()
}


// ---- Show as conversations ----

/// A downloaded IMAP message as `mime::read` stores it.
fn imap_mail(folder: &str, subject: &str, at: &str, from: &str, own: &str, in_reply_to: &str, references: &str) -> Value {
    json!({"folder":folder,"subject":subject,"isRead":false,"categories":[],"from":{"emailAddress":{"name":from,"address":format!("{}@example.test",from.to_lowercase())}},
        "body":{"content":format!("{subject} from {from}")},"receivedDateTime":at,"internetMessageId":own,"inReplyTo":in_reply_to,"references":references})
}
fn grouped(s: &Store, account: &str, folder: &str, expanded: &str) -> Vec<store::Entry> {
    s.conversations(account, folder, 0, expanded, &|| false).unwrap()
}
/// The rows of a grouped list as (subject, count), conversations only.
fn rows_of(s: &Store, account: &str, folder: &str) -> Vec<(String, usize)> {
    grouped(s, account, folder, "").into_iter().map(|e| (e.title, e.count)).collect()
}

#[test]
fn imap_replies_join_their_conversation_by_message_id_headers_in_any_order() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    assert!(s.conversations_ready().unwrap(), "an empty profile needs no indexing");
    // The second reply names only its parent, and arrives before it.
    s.ingest("a", "3", imap_mail("Inbox", "Re: Re: Budget", "2026-12-10T12:00:00Z", "Cy", "<c@x>", "<b@x>", ""), &[]).unwrap();
    s.ingest("a", "1", imap_mail("Inbox", "Budget", "2026-12-10T09:00:00Z", "Ann", "<A@x>", "", ""), &[]).unwrap();
    s.ingest("a", "2", imap_mail("Inbox", "Re: Budget", "2026-12-10T10:00:00Z", "Bo", "<b@x>", "<a@x>", "<a@x>"), &[]).unwrap();
    // Same subject, own thread: headers win over subjects.
    s.ingest("a", "4", imap_mail("Inbox", "Re: Budget", "2026-12-10T11:00:00Z", "Di", "<d@x>", "<other@x>", "<other@x>"), &[]).unwrap();
    // A later message in the thread, written before `3` named its parent.
    s.ingest("a", "5", imap_mail("Inbox", "Re: Budget", "2026-12-10T13:00:00Z", "Ann", "<e@x>", "<c@x>", "<a@x> <b@x> <c@x>"), &[]).unwrap();
    let rows = grouped(&s, "a", "Inbox", "");
    let summary: Vec<_> = rows.iter().map(|e| (e.id.as_str(), e.count, e.child)).collect();
    let thread_of = |id: &str| json!(s.grouped_as("a", id).unwrap());
    assert_eq!(thread_of("1"), json!("h:a@x"));
    assert_eq!(thread_of("2"), json!("h:a@x"));
    assert_eq!(thread_of("5"), json!("h:a@x"));
    assert_eq!(thread_of("4"), json!("h:other@x"));
    // `3` arrived with nothing stored to join; once its parent `2` came,
    // naming the root, it joined the root's conversation.
    assert_eq!(thread_of("3"), json!("h:a@x"));
    assert_eq!(summary, vec![("5", 4, false), ("4", 1, false)]);
    let top = &rows[0];
    assert!(top.unread);
    assert_eq!(top.subtitle, "Ann; Cy; Bo", "senders newest first, once each");
    assert_eq!(top.members, ["5", "3", "2", "1"]);
    let mut counted = s.conversation_counts("a", "Inbox", &top.conversation).unwrap();
    assert_eq!(counted, (4, 4), "the merge moved the counters with the messages");
    // Expanded: its messages, newest first, under it.
    let open = grouped(&s, "a", "Inbox", &top.conversation);
    let ids: Vec<_> = open.iter().map(|e| (e.id.as_str(), e.child)).collect();
    assert_eq!(ids, vec![("5", false), ("5", true), ("3", true), ("2", true), ("1", true), ("4", false)]);
    // The reading pane lists the conversation in every folder, newest first.
    s.ingest("a", "6", imap_mail("Sent", "Re: Budget", "2026-12-10T14:00:00Z", "Me", "<f@x>", "<e@x>", "<a@x> <e@x>"), &[]).unwrap();
    let thread: Vec<_> = s.thread("a", &top.conversation).unwrap().iter().map(|m| val(m, "/id")).collect();
    assert_eq!(thread, ["6", "5", "3", "2", "1"]);
    assert_eq!(rows_of(&s, "a", "Inbox")[0].1, 4, "a Sent reply is not counted in Inbox");
    counted = s.conversation_counts("a", "Sent", &top.conversation).unwrap();
    assert_eq!(counted, (1, 1));
    // A message that answers a stored reply finds that reply's conversation.
    s.ingest("a", "7", imap_mail("Inbox", "Re: Budget", "2026-12-10T15:00:00Z", "Bo", "<g@x>", "<f@x>", ""), &[]).unwrap();
    assert_eq!(thread_of("7"), json!("h:a@x"));
}

#[test]
fn a_late_parent_joins_its_replies_chains_and_the_migration_groups_the_same() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let thread_of = |id: &str| json!(s.grouped_as("a", id).unwrap());
    // D answers C, C answers B, B answers A; they arrive newest first, and
    // only A's arrival names the root of all four.
    s.ingest("a", "d", imap_mail("Inbox", "Re: Plan", "2026-12-10T12:00:00Z", "Di", "<d@x>", "<c@x>", ""), &[]).unwrap();
    s.ingest("a", "c", imap_mail("Inbox", "Re: Plan", "2026-12-10T11:00:00Z", "Cy", "<c@x>", "<b@x>", ""), &[]).unwrap();
    s.ingest("a", "b", imap_mail("Archive", "Re: Plan", "2026-12-10T10:00:00Z", "Bo", "<b@x>", "<a@x>", ""), &[]).unwrap();
    // One conversation, whichever of the merged ones it is known by.
    assert_eq!((thread_of("d"), thread_of("c")), (thread_of("b"), thread_of("b")));
    s.ingest("a", "a", imap_mail("Inbox", "Plan", "2026-12-10T09:00:00Z", "Ann", "<a@x>", "", ""), &[]).unwrap();
    assert_eq!(rows_of(&s, "a", "Inbox"), vec![("Re: Plan".to_owned(), 3)]);
    assert_eq!(rows_of(&s, "a", "Archive"), vec![("Re: Plan".to_owned(), 1)]);
    // A reply that names a message of a merged conversation finds the merge.
    s.ingest("a", "e", imap_mail("Inbox", "Re: Plan", "2026-12-10T13:00:00Z", "Ed", "<e@x>", "<d@x>", ""), &[]).unwrap();
    assert_eq!(thread_of("e"), thread_of("a"));
    // A reply without headers within the window joins by subject.
    s.ingest("a", "f", imap_mail("Inbox", "RE: plan", "2026-12-10T14:00:00Z", "Fay", "", "", ""), &[]).unwrap();
    assert_eq!(rows_of(&s, "a", "Inbox"), vec![("RE: plan".to_owned(), 5)]);
    // Mail from before conversations, indexed in whatever order its IDs
    // sort, ends up the same: one conversation, subject fallback included.
    s.forget_conversation_index().unwrap();
    assert!(s.index_conversations().unwrap());
    let all = ["a", "b", "c", "d", "e", "f"].map(thread_of);
    assert!(all.iter().all(|c| c == &all[0]), "{all:?}");
    assert_eq!(rows_of(&s, "a", "Inbox"), vec![("RE: plan".to_owned(), 5)]);
    assert_eq!(rows_of(&s, "a", "Archive"), vec![("Re: Plan".to_owned(), 1)]);
    let tag = grouped(&s, "a", "Inbox", "")[0].conversation.clone();
    assert_eq!(s.conversation_counts("a", "Inbox", &tag).unwrap(), (5, 5), "indexing counts each message once");
}

#[test]
fn replies_without_headers_join_by_subject_only_within_the_window() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(store::topic("RE: Fwd:  Lunch   Plans"), ("lunch plans".to_owned(), true));
    assert_eq!(store::topic("AW[2]: Lunch plans"), ("lunch plans".to_owned(), true));
    assert_eq!(store::topic("Re-Lunch: today"), ("re-lunch: today".to_owned(), false));
    assert_eq!(store::message_ids("<A@x> <b@y>"), ["a@x", "b@y"]);
    let plain = |id: &str, subject: &str, at: &str| {
        s.ingest("a", id, imap_mail("Inbox", subject, at, "Ann", "", "", ""), &[]).unwrap();
        s.grouped_as("a", id).unwrap()
    };
    let lunch = plain("1", "Lunch plans", "2026-12-01T09:00:00Z");
    assert_eq!(plain("2", "Re: lunch PLANS", "2026-12-03T09:00:00Z"), lunch, "a reply two days later joins");
    // The window runs from the conversation's latest message.
    assert_eq!(plain("3", "RE: Lunch plans", "2026-12-05T20:00:00Z"), lunch, "within 72 hours of the reply");
    assert_ne!(plain("4", "Re: Lunch plans", "2026-12-20T09:00:00Z"), lunch, "two weeks later starts anew");
    assert_ne!(plain("5", "Lunch plans", "2026-12-01T10:00:00Z"), lunch, "a new message with the same subject is not a reply");
    assert_ne!(plain("6", "Re: Dinner plans", "2026-12-01T10:00:00Z"), lunch);
    // A reply whose headers name an unknown thread never joins by subject.
    s.ingest("a", "7", imap_mail("Inbox", "Re: Lunch plans", "2026-12-20T10:00:00Z", "Bo", "<h@x>", "<elsewhere@x>", ""), &[]).unwrap();
    assert_eq!(s.record("a", "Mail", "7").unwrap()["conversation"], json!("h:elsewhere@x"));
}

#[test]
fn outlook_messages_group_by_microsoft_conversation_id() {
    let (url, log) = graph_fixture(move |method, path, _query, _body, base| {
        let folder = |id: &str, name: &str| json!({"id":id,"displayName":name,"childFolderCount":0});
        match (method, path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                graph_error(404, "ErrorFolderNotFound")
            }
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[folder("inbox-id", "Inbox")]})),
            ("GET", p) if p.ends_with("/messages/delta") => {
                let mail = |id: &str, subject: &str, conversation: &str, hour: u32| {
                    json!({"id":id,"subject":subject,"isRead":id != "m2","flag":{"flagStatus":"notFlagged"},"conversationId":conversation,
                    "categories":[],"receivedDateTime":format!("2026-12-10T{hour:02}:00:00Z"),"from":{"emailAddress":{"name":id,"address":"a@example.test"}},
                    "body":{"contentType":"text","content":"Hello"}})
                };
                // Outlook keeps a conversation together even when its subject changes,
                // and keeps two conversations with one subject apart.
                let value = vec![
                    mail("m1", "Quarterly report", "conv-1", 8),
                    mail("m2", "Updated: quarterly numbers", "conv-1", 10),
                    mail("m3", "Quarterly report", "conv-2", 9),
                ];
                (200, json!({"value":value,"@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")}))
            }
            ("GET", p) if p.starts_with("/v1.0/cursor/") => (200, json!({"value":[],"@odata.deltaLink":format!("{base}{p}")})),
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    let asked = log.lock().unwrap().iter().map(call_of).find(|c| c.1.ends_with("/messages/delta")).unwrap();
    assert!(asked.2.contains("conversationId"), "the delta asks for conversation IDs: {}", asked.2);
    let rows = grouped(&s, &id, "inbox-id", "");
    let shown: Vec<_> = rows.iter().map(|e| (e.title.as_str(), e.count, e.unread)).collect();
    assert_eq!(shown, vec![("Updated: quarterly numbers", 2, true), ("Quarterly report", 1, false)]);
    let m1 = s.remote_id(&id, "m1").unwrap().unwrap();
    assert_eq!(s.record(&id, "Mail", &m1).unwrap()["conversation"], json!("g:conv-1"));
}

#[test]
fn outlook_mail_from_before_conversations_gets_its_ids_without_a_resync() {
    let (url, log) = graph_fixture(move |method, path, query, _body, base| {
        let mail = |id: &str, hour: u32| {
            json!({"id":id,"subject":format!("Report {id}"),"isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],
            "receivedDateTime":format!("2026-12-10T{hour:02}:00:00Z"),"from":{"emailAddress":{"name":id,"address":"a@example.test"}},
            "body":{"contentType":"text","content":"Hello"}})
        };
        match (method, path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]})),
            // Bareed 0.6.1 did not ask for conversation IDs.
            ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") => {
                (200, json!({"value":[mail("m1", 8), mail("m2", 9), mail("m3", 10)],"@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")}))
            }
            ("GET", "/v1.0/me/mailFolders/inbox-id/messages") => {
                assert_eq!(query, "$select=id,conversationId&$top=500");
                (200, json!({"value":[{"id":"m1","conversationId":"conv-1"},{"id":"m2","conversationId":"conv-1"}],
                    "@odata.nextLink":format!("{base}/v1.0/backfill/2")}))
            }
            ("GET", "/v1.0/backfill/2") => (200, json!({"value":[{"id":"m3","conversationId":"conv-2"},{"id":"gone","conversationId":"conv-9"}]})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") => graph_error(404, "ErrorFolderNotFound"),
            ("GET", p) if p.starts_with("/v1.0/cursor/") => (200, json!({"value":[],"@odata.deltaLink":format!("{base}{p}")})),
            // m2's local change cannot reach Microsoft yet, so it stays dirty.
            ("PATCH", _) => graph_error(500, "ErrorInternalServerError"),
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    let local = |remote: &str| s.remote_id(&id, remote).unwrap().unwrap();
    let (m1, m2, m3) = (local("m1"), local("m2"), local("m3"));
    s.mail_action(&id, &m2, json!({"type":"mark read"})).unwrap();
    // The profile as Bareed 0.6.1 left it: these messages have no conversation ID.
    s.forget_outlook_conversations().unwrap();
    let cursors = s.cursors(&id).unwrap();
    assert_eq!(cursors, json!({"inbox-id":format!("{url}/v1.0/cursor/inbox")}));
    log.lock().unwrap().clear();
    let err = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err();
    assert!(err.to_string().contains("HTTP 500"), "{err}");
    let paths: Vec<String> = log.lock().unwrap().iter().map(call_of).filter(|c| c.0 == "GET").map(|c| c.1).collect();
    assert!(paths.contains(&"/v1.0/cursor/inbox".to_owned()), "the delta goes on from its checkpoint: {paths:?}");
    assert!(!paths.iter().any(|p| p.ends_with("/messages/delta")), "nothing is downloaded again: {paths:?}");
    assert_eq!(s.cursors(&id).unwrap(), cursors, "the sync checkpoints are kept");
    let conversation = |m: &str| s.record(&id, "Mail", m).unwrap()["conversation"].clone();
    assert_eq!((conversation(&m1), conversation(&m2), conversation(&m3)), (json!("g:conv-1"), json!("g:conv-1"), json!("g:conv-2")));
    assert_eq!(s.record(&id, "Mail", &m2).unwrap()["isRead"], true, "the local change waiting for Microsoft is kept");
    assert_eq!(s.pending(&id).unwrap().len(), 1);
    assert_eq!(rows_of(&s, &id, "inbox-id"), vec![("Report m3".to_owned(), 1), ("Report m2".to_owned(), 2)]);
    // Once done, it is not asked again.
    log.lock().unwrap().clear();
    let _ = jobs::execute(&s, &id, json!({"op":"sync"}));
    assert!(!log.lock().unwrap().iter().map(call_of).any(|c| c.1.ends_with("/messages") || c.1.starts_with("/v1.0/backfill")));
    assert!(s.conversation_backfill(&id).unwrap().is_none());
    // A delta that names a conversation ID reaches a message with local changes too.
    s.merge_remote(&id, "m2", &json!({"conversationId":"conv-3","isRead":false}), &[]).unwrap();
    let kept = s.record(&id, "Mail", &m2).unwrap();
    assert_eq!((&kept["conversation"], &kept["isRead"]), (&json!("g:conv-3"), &json!(true)));
}

#[test]
fn conversation_actions_change_its_messages_in_that_folder_only() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"fixture","folders":[]})).unwrap();
    let thread = [("1", "Inbox", "<a@x>", ""), ("2", "Inbox", "<b@x>", "<a@x>"), ("3", "Inbox", "<c@x>", "<a@x>"), ("4", "Sent", "<d@x>", "<a@x>")];
    for (i, (id, folder, own, parent)) in thread.iter().enumerate() {
        let at = format!("2026-12-10T0{}:00:00Z", i + 1);
        s.ingest("a", id, imap_mail(folder, "Trip", &at, "Ann", own, parent, parent), &[]).unwrap();
    }
    s.ingest("a", "9", imap_mail("Inbox", "Other", "2026-12-10T08:00:00Z", "Bo", "<z@x>", "", ""), &[]).unwrap();
    let rows = grouped(&s, "a", "Inbox", "");
    let trip = rows.iter().find(|e| e.title == "Trip").unwrap().clone();
    assert_eq!(trip.count, 3);
    assert_eq!(trip.members, ["3", "2", "1"]);
    let conversation = |change: Value| {
        jobs::execute(&s, "a", json!({"op":"conversation","body":{"folder":"Inbox","conversation":trip.conversation,"messages":trip.members,"action":change}})).unwrap()
    };
    assert_eq!(conversation(json!({"type":"mark read"}))["messages"], 3);
    let read = |id: &str| s.record("a", "Mail", id).unwrap()["isRead"] == true;
    assert!(read("1") && read("2") && read("3"));
    assert!(!read("4"), "the reply in Sent is another folder's");
    assert!(!read("9"), "other conversations stay as they were");
    assert_eq!(s.pending("a").unwrap().len(), 3, "each message's change goes to the server");
    assert!(!grouped(&s, "a", "Inbox", "").iter().find(|e| e.title == "Trip").unwrap().unread);
    conversation(json!({"type":"flag"}));
    assert_eq!(s.mail("a", "@star", "", 0, true, false, &|| false).unwrap().len(), 3);
    // Delete moves the conversation's messages to Trash, as Outlook does.
    assert_eq!(conversation(json!({"type":"move","value":"Trash"}))["messages"], 3);
    assert_eq!(rows_of(&s, "a", "Inbox"), vec![("Other".to_owned(), 1)]);
    assert_eq!(rows_of(&s, "a", "Trash"), vec![("Trip".to_owned(), 3)]);
    assert_eq!(rows_of(&s, "a", "Sent"), vec![("Trip".to_owned(), 1)]);
    assert!(jobs::execute(&s, "a", json!({"op":"conversation","body":{"folder":"Inbox","conversation":trip.conversation,"messages":trip.members,"action":{"type":"categorize","value":"x"}}})).is_err());
    assert!(jobs::execute(&s, "a", json!({"op":"conversation","body":{"folder":"Inbox","conversation":trip.conversation,"action":{"type":"flag"}}})).is_err(), "the messages seen are required");
    // Search still lists single messages.
    assert_eq!(s.mail("a", "Trash", "trip", 0, false, false, &|| false).unwrap().len(), 3);
}

#[test]
fn a_conversation_action_covers_only_the_messages_the_user_saw() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"fixture","folders":[]})).unwrap();
    for (id, own, parent, hour) in [("1", "<a@x>", "", 1), ("2", "<b@x>", "<a@x>", 2), ("3", "<c@x>", "<a@x>", 3)] {
        s.ingest("a", id, imap_mail("Inbox", "Trip", &format!("2026-12-10T0{hour}:00:00Z"), "Ann", own, parent, parent), &[]).unwrap();
    }
    let trip = grouped(&s, "a", "Inbox", "")[0].clone();
    assert_eq!(trip.members, ["3", "2", "1"]);
    // After the list was shown: a reply arrives, and one message is moved.
    s.ingest("a", "4", imap_mail("Inbox", "Re: Trip", "2026-12-10T05:00:00Z", "Bo", "<d@x>", "<c@x>", "<a@x> <c@x>"), &[]).unwrap();
    s.mail_action("a", "2", json!({"type":"move","value":"Archive"})).unwrap();
    let moved = jobs::execute(&s, "a", json!({"op":"conversation","body":{"folder":"Inbox","conversation":trip.conversation,
        "messages":trip.members,"action":{"type":"move","value":"Trash"}}})).unwrap();
    assert_eq!(moved["messages"], 2);
    let folder = |id: &str| val(&s.record("a", "Mail", id).unwrap(), "/folder");
    assert_eq!(["1", "2", "3", "4"].map(folder), ["Trash", "Archive", "Trash", "Inbox"], "the new reply stays");
    assert_eq!(rows_of(&s, "a", "Inbox"), vec![("Re: Trip".to_owned(), 1)]);
    // An ID the row named that is now in another conversation is left alone.
    s.ingest("a", "5", imap_mail("Inbox", "Elsewhere", "2026-12-10T06:00:00Z", "Cy", "<e@x>", "", ""), &[]).unwrap();
    let other = jobs::execute(&s, "a", json!({"op":"conversation","body":{"folder":"Inbox","conversation":trip.conversation,
        "messages":["4","5"],"action":{"type":"mark read"}}})).unwrap();
    assert_eq!(other["messages"], 1);
    assert_ne!(s.record("a", "Mail", "5").unwrap()["isRead"], true);
}

#[test]
fn long_conversations_count_every_message_and_unread_one() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"fixture","folders":[]})).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap();
    // 150 messages; only the oldest is unread, far past the 100 a row reads.
    let messages: Vec<(String, Value)> = (0..150)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i)).to_rfc3339();
            let mut m = imap_mail("Inbox", "Long", &at, "Ann", &format!("<m{i}@x>"), if i == 0 { "" } else { "<m0@x>" }, if i == 0 { "" } else { "<m0@x>" });
            m["isRead"] = json!(i != 0);
            (format!("{i:03}"), m)
        })
        .collect();
    s.ingest_many("a", messages).unwrap();
    let row = grouped(&s, "a", "Inbox", "")[0].clone();
    assert_eq!((row.count, row.unread, row.members.len()), (150, true, 150));
    assert_eq!(grouped(&s, "a", "Inbox", &row.conversation).len(), 1 + 100, "the expanded rows stay capped");
    s.mail_action("a", "000", json!({"type":"mark read"})).unwrap();
    assert!(!grouped(&s, "a", "Inbox", "")[0].unread);
    s.mail_action("a", "149", json!({"type":"mark unread"})).unwrap();
    s.mail_action("a", "000", json!({"type":"move","value":"Archive"})).unwrap();
    let row = grouped(&s, "a", "Inbox", "")[0].clone();
    assert_eq!((row.count, row.unread), (149, true));
    assert_eq!(s.conversation_counts("a", "Inbox", &row.conversation).unwrap(), (149, 1));
    assert_eq!(s.conversation_counts("a", "Archive", &row.conversation).unwrap(), (1, 0));
    // Read on the whole row covers all 149 and leaves nothing unread.
    jobs::execute(&s, "a", json!({"op":"conversation","body":{"folder":"Inbox","conversation":row.conversation,"messages":row.members,"action":{"type":"mark read"}}})).unwrap();
    assert_eq!(s.conversation_counts("a", "Inbox", &row.conversation).unwrap(), (149, 0));
}

#[test]
fn show_as_conversations_is_on_by_default_and_survives_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    assert!(s.conversations_view().unwrap());
    s.set_conversations_view(false).unwrap();
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert!(!s.conversations_view().unwrap());
    s.set_conversations_view(true).unwrap();
    drop(s);
    assert!(Store::open(tmp.path()).unwrap().conversations_view().unwrap());
}

#[test]
fn mail_stored_before_conversations_is_indexed_once_and_keeps_working() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.ingest("a", "1", imap_mail("Inbox", "Hello", "2026-12-10T09:00:00Z", "Ann", "<a@x>", "", ""), &[]).unwrap();
    s.ingest("a", "2", imap_mail("Inbox", "Re: Hello", "2026-12-10T10:00:00Z", "Bo", "<b@x>", "<a@x>", "<a@x>"), &[]).unwrap();
    s.forget_conversation_index().unwrap();
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert!(!s.conversations_ready().unwrap(), "stored mail waits for the index");
    assert!(grouped(&s, "a", "Inbox", "").is_empty());
    assert!(s.index_conversations().unwrap());
    assert!(s.conversations_ready().unwrap());
    assert!(!s.index_conversations().unwrap(), "only once");
    assert_eq!(rows_of(&s, "a", "Inbox"), vec![("Re: Hello".to_owned(), 2)]);
    // A change to an old message moves its index entries with it.
    s.mail_action("a", "1", json!({"type":"move","value":"Archive"})).unwrap();
    assert_eq!(rows_of(&s, "a", "Inbox"), vec![("Re: Hello".to_owned(), 1)]);
    assert_eq!(rows_of(&s, "a", "Archive"), vec![("Hello".to_owned(), 1)]);
    // A new reply finds the old conversation.
    s.ingest("a", "3", imap_mail("Inbox", "Re: Hello", "2026-12-10T11:00:00Z", "Cy", "<c@x>", "<b@x>", ""), &[]).unwrap();
    assert_eq!(rows_of(&s, "a", "Inbox"), vec![("Re: Hello".to_owned(), 2)]);
}

#[test]
fn a_fifty_thousand_message_folder_groups_in_bounded_linear_time() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    // 10,000 conversations of five messages, interleaved in time.
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let messages: Vec<(String, Value)> = (0..50_000)
        .map(|i| {
            let (c, n) = (i % 10_000, i / 10_000);
            let at = (start + chrono::Duration::seconds(i as i64 * 60)).to_rfc3339();
            let own = format!("<c{c}-{n}@x>");
            let root = format!("<c{c}-0@x>");
            let parent = if n == 0 { String::new() } else { root };
            (format!("{i:06}"), imap_mail("Inbox", &format!("T{c}"), &at, "Ann", &own, &parent, &parent))
        })
        .collect();
    let t = Instant::now();
    s.ingest_many("a", messages).unwrap();
    let stored = t.elapsed();
    let time = |page: usize| {
        (0..3)
            .map(|_| {
                let t = Instant::now();
                let rows = s.conversations("a", "Inbox", page, "", &|| false).unwrap();
                assert_eq!(rows.len(), store::PAGE + usize::from(page < 199), "page {page}");
                assert!(rows.iter().all(|r| r.count == 5));
                t.elapsed()
            })
            .min()
            .unwrap()
    };
    use std::time::Duration;
    // Pages 49 and 198 start 2,450 and 9,900 conversations in; the last one
    // also walks the rest of the folder to find there is no next page.
    let (first, quarter, deep, last) = (time(0), time(49), time(198), time(199));
    println!("50,000 messages stored in {stored:?}; grouped pages: first {first:?}, 49th {quarter:?}, 198th {deep:?}, last {last:?}");
    assert!(first < Duration::from_millis(250), "the first page stays quick: {first:?}");
    assert!(last < Duration::from_secs(5), "the whole folder groups in bounded time: {last:?}");
    // Linear in the page's depth: four times deeper costs about four times as
    // much, far from the sixteen a quadratic grouping would.
    assert!(deep < quarter * 9 + Duration::from_millis(20), "49th {quarter:?}, 198th {deep:?}");
    // Expanding a conversation reads only that conversation.
    let tag = s.conversations("a", "Inbox", 0, "", &|| false).unwrap()[0].conversation.clone();
    assert_eq!(s.conversations("a", "Inbox", 0, &tag, &|| false).unwrap().len(), store::PAGE + 1 + 5);
}

#[test]
fn a_conversation_action_covers_every_message_of_a_row_past_ten_thousand() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"fixture","folders":[]})).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let n = 10_050;
    let messages: Vec<(String, Value)> = (0..n)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            let parent = if i == 0 { "" } else { "<h0@x>" };
            let mut m = imap_mail("Inbox", if i == 0 { "Huge" } else { "Re: Huge" }, &at, "Ann", &format!("<h{i}@x>"), parent, parent);
            m["isRead"] = json!(i % 2 == 0);
            (format!("{i:06}"), m)
        })
        .collect();
    s.ingest_many("a", messages).unwrap();
    let row = grouped(&s, "a", "Inbox", "")[0].clone();
    assert_eq!((row.count, row.members.len()), (n, n), "the row stands for every message it counts");
    assert_eq!(row.members.last().map(String::as_str), Some("000000"), "the oldest too");
    let moved = jobs::execute(&s, "a", json!({"op":"conversation","body":{"folder":"Inbox","conversation":row.conversation,
        "messages":row.members,"action":{"type":"move","value":"Archive"}}})).unwrap();
    assert_eq!(moved["messages"], n);
    assert!(grouped(&s, "a", "Inbox", "").is_empty(), "no message is left behind");
    assert_eq!(s.conversation_counts("a", "Inbox", &row.conversation).unwrap(), (0, 0));
    assert_eq!(s.conversation_counts("a", "Archive", &row.conversation).unwrap(), (n as u64, n as u64 / 2));
    assert_eq!(rows_of(&s, "a", "Archive"), vec![("Re: Huge".to_owned(), n)]);
}

#[test]
fn a_long_chain_arriving_newest_first_merges_in_linear_time_without_rewriting_mail() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"fixture","folders":[]})).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let n = 2_000usize;
    // Each message names only its parent, and every parent arrives after its reply.
    let t = Instant::now();
    for i in (0..n).rev() {
        let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
        let parent = if i == 0 { String::new() } else { format!("<r{}@x>", i - 1) };
        let mut m = imap_mail("Inbox", if i == 0 { "Chain" } else { "Re: Chain" }, &at, "Ann", &format!("<r{i}@x>"), &parent, &parent);
        m["isRead"] = json!(i % 4 == 0);
        s.ingest("a", &format!("{i:05}"), m, &[]).unwrap();
    }
    let took = t.elapsed();
    let moved = s.moved.load(std::sync::atomic::Ordering::Relaxed);
    println!("{n} messages arriving newest first stored in {took:?}; index entries moved: {moved}");
    // A merge moves the smaller side's index entries only: at most n·log2(n),
    // where moving the whole conversation each time would be n²/2.
    assert!(moved <= (n * 11) as u64, "{moved} entries moved");
    assert!(took < std::time::Duration::from_secs(60), "{took:?}");
    let rows = grouped(&s, "a", "Inbox", "");
    assert_eq!(rows.len(), 1, "one conversation");
    assert_eq!((rows[0].count, rows[0].members.len()), (n, n));
    let unread = (n - n / 4) as u64;
    assert_eq!(s.conversation_counts("a", "Inbox", &rows[0].conversation).unwrap(), (n as u64, unread));
    assert_eq!(s.thread("a", &rows[0].conversation).unwrap().len(), store::THREAD_SHOWN);
    let covered = jobs::execute(&s, "a", json!({"op":"conversation","body":{"folder":"Inbox","conversation":rows[0].conversation,
        "messages":rows[0].members,"action":{"type":"mark read"}}})).unwrap();
    assert_eq!(covered["messages"], n);
    assert_eq!(s.conversation_counts("a", "Inbox", &rows[0].conversation).unwrap(), (n as u64, 0));
    // Every other message first, then the rest oldest first: each arrival
    // joins two conversations, and the smaller one's entries move.
    s.save_config("b", &json!({"id":"b","email":"b@example.test","provider":"fixture","folders":[]})).unwrap();
    s.moved.store(0, std::sync::atomic::Ordering::Relaxed);
    let order = (0..n).rev().filter(|i| i % 2 == 1).chain((0..n).filter(|i| i % 2 == 0));
    for i in order {
        let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
        let parent = if i == 0 { String::new() } else { format!("<r{}@x>", i - 1) };
        s.ingest("b", &format!("{i:05}"), imap_mail("Inbox", "Re: Chain", &at, "Bo", &format!("<r{i}@x>"), &parent, &parent), &[]).unwrap();
    }
    let moved = s.moved.load(std::sync::atomic::Ordering::Relaxed);
    assert!(moved > 0 && moved <= (n * 11) as u64, "{moved} entries moved");
    let rows = grouped(&s, "b", "Inbox", "");
    assert_eq!((rows.len(), rows[0].count, rows[0].members.len()), (1, n, n));
    assert_eq!(s.conversation_counts("b", "Inbox", &rows[0].conversation).unwrap(), (n as u64, n as u64));
}

#[test]
fn merged_conversations_list_and_act_through_their_aliases() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"fixture","folders":[]})).unwrap();
    // Two replies whose parent <b@x> is missing, and an unrelated-looking root.
    s.ingest("a", "3", imap_mail("Inbox", "Re: Plan", "2026-12-10T03:00:00Z", "Cy", "<c@x>", "<b@x>", "<b@x>"), &[]).unwrap();
    s.ingest("a", "4", imap_mail("Inbox", "Re: Plan", "2026-12-10T04:00:00Z", "Di", "<d@x>", "<c@x>", "<c@x>"), &[]).unwrap();
    s.ingest("a", "1", imap_mail("Inbox", "Plan", "2026-12-10T01:00:00Z", "Ann", "<a@x>", "", ""), &[]).unwrap();
    let before = grouped(&s, "a", "Inbox", "");
    assert_eq!(before.len(), 2);
    let root = before.iter().find(|e| e.title == "Plan").unwrap().clone();
    assert_eq!(root.members, ["1"]);
    // The smaller side now has a promoted thread key, while its member
    // entry still sorts by the original received time.
    s.mail_action("a", "1", json!({"type":"snooze","value":"Snoozed","at":1800000000,"inbox":"Inbox"})).unwrap();
    s.mail_action("a", "1", json!({"type":"wake","inbox":"Inbox","now":1800000000000000_i64})).unwrap();
    // The missing parent arrives and joins the two.
    s.ingest("a", "2", imap_mail("Inbox", "Re: Plan", "2026-12-10T02:00:00Z", "Bo", "<b@x>", "<a@x>", "<a@x>"), &[]).unwrap();
    let after = grouped(&s, "a", "Inbox", "");
    assert_eq!(after.len(), 1);
    assert_eq!((after[0].count, after[0].members.clone()), (4, vec!["4".to_owned(), "3".into(), "2".into(), "1".into()]));
    assert_eq!(s.conversation_counts("a", "Inbox", &after[0].conversation).unwrap(), (4, 4));
    // No record was written again: the root keeps the conversation it was stored with.
    assert_eq!(val(&s.record("a", "Mail", "1").unwrap(), "/conversation"), "h:a@x");
    assert_ne!(root.conversation, after[0].conversation, "the smaller side became an alias");
    assert_eq!(s.thread_tags("a", "Inbox", "1"), [after[0].conversation.clone()]);
    // The reading pane and actions from the row listed before the merge still reach it.
    let thread: Vec<_> = s.thread("a", &root.conversation).unwrap().iter().map(|m| val(m, "/id")).collect();
    assert_eq!(thread, ["4", "3", "2", "1"]);
    let covered = jobs::execute(&s, "a", json!({"op":"conversation","body":{"folder":"Inbox","conversation":root.conversation,
        "messages":root.members,"action":{"type":"move","value":"Archive"}}})).unwrap();
    assert_eq!(covered["messages"], 1, "only the message the row stood for");
    assert!(s.thread_tags("a", "Inbox", "1").is_empty());
    assert_eq!(rows_of(&s, "a", "Archive"), vec![("Plan".to_owned(), 1)]);
    assert_eq!(s.conversation_counts("a", "Inbox", &after[0].conversation).unwrap(), (3, 3));
    // Later replies to any part of it join the same conversation, and moves keep the counters exact.
    s.ingest("a", "5", imap_mail("Inbox", "Re: Plan", "2026-12-10T05:00:00Z", "Ed", "<e@x>", "<a@x>", "<a@x>"), &[]).unwrap();
    assert_eq!(rows_of(&s, "a", "Inbox"), vec![("Re: Plan".to_owned(), 4)]);
    s.mail_action("a", "5", json!({"type":"move","value":"Archive"})).unwrap();
    assert_eq!(rows_of(&s, "a", "Archive"), vec![("Re: Plan".to_owned(), 2)]);
    assert_eq!(s.conversation_counts("a", "Archive", &after[0].conversation).unwrap(), (2, 2));
    // Removing the account leaves no alias, nor a woken message's key, behind.
    s.mail_action("a", "3", json!({"type":"snooze","value":"Snoozed","at":1800000000,"inbox":"Inbox"})).unwrap();
    s.mail_action("a", "3", json!({"type":"wake","inbox":"Inbox","now":1800000000000000_i64})).unwrap();
    assert!(s.has_keys("woke", "a"));
    s.remove_account("a").unwrap();
    assert!(s.thread("a", &root.conversation).unwrap().is_empty());
    assert!(!s.has_keys("woke", "a"));
}

#[test]
fn snooze_and_schedule_survive_restart_and_dst() {
    use chrono::{DateTime, Duration, Utc};
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let now = "2027-03-13T13:00:00Z".parse::<DateTime<Utc>>().unwrap();
    let zone = zones::zone("America/New_York").unwrap();
    let at = timed::when(timed::PRESETS[0], "", now, &zone).unwrap();
    assert_eq!(at, (now + Duration::hours(23)).timestamp());
    assert_eq!(timed::when(timed::PRESETS[1], "", now, &zone).unwrap(), at + 86400);
    assert_eq!(
        timed::when("Custom", "2027-03-14 02:30", now, &zone).unwrap(),
        at - 16200
    );
    let mut m = mail("Wake this up");
    m["isRead"] = json!(true);
    s.ingest("sample", "sleep", m, &[]).unwrap();
    jobs::run_at(&s, "sample", json!({"op":"snooze","id":"sleep","at":at}), now).unwrap();
    assert_eq!(s.record("sample", "Mail", "sleep").unwrap()["folder"], "Snoozed");
    let scheduled = jobs::run_at(
        &s,
        "sample",
        json!({"op":"send","body":{"sendAt":at,"to":"a@b.test","subject":"Later","body":"Body"}}),
        now,
    )
    .unwrap();
    assert_eq!(s.items("sample", "scheduled", "Later", 0, &|| false).unwrap().len(), 1);
    assert!(s.items("sample", "drafts", "Later", 0, &|| false).unwrap().is_empty());
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let tick = |t| reminders::Clock::mail_due(&s, "sample", DateTime::from_timestamp(t, 0).unwrap()).unwrap();
    tick(at - 1);
    assert_eq!(s.record("sample", "Mail", "sleep").unwrap()["folder"], "Snoozed");
    assert!(tick(at + 90)["notice"].as_str().unwrap().contains("overdue"));
    assert_eq!(s.record("sample", "Mail", "sleep").unwrap()["isRead"], false);
    assert_eq!(
        s.mail("sample", "Inbox", "", 0, false, false, &|| false).unwrap()[0].id,
        "sleep"
    );
    assert!(s.record("sample", "drafts", &val(&scheduled, "/id")).is_err());
    assert!(tick(at + 180)["notice"].is_null());
    assert_eq!(
        s.mail("sample", "Sent", "Later", 0, false, false, &|| false)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn cancel_edit_clears_delivery_state_before_saving_or_rescheduling() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    let mut selected = s.store_item("sample", "drafts", json!({
        "to":"a@example.test","subject":"Edit","sendAt":1800000100,
        "cancelling":true,"recovering":true,"deliveryNote":"stale","retryAt":1,"attempt":2
    }), false).unwrap();
    let result = jobs::run_at(&s, "sample", json!({"op":"schedule-change","id":selected["id"],
        "revision":selected["revision"],"cancel":true,"edit":true}), now).unwrap();
    assert_eq!(result["edit"], true);
    let saved = s.record("sample", "drafts", selected["id"].as_str().unwrap()).unwrap();
    timed::clear_schedule(&mut selected);
    selected["revision"] = result["revision"].clone();
    assert_eq!(saved, selected);
    for key in ["sendAt","cancelling","recovering","deliveryNote","retryAt","attempt"] {
        assert!(saved.get(key).is_none());
    }
    selected["recovering"] = json!(true);
    selected["sendAt"] = json!(1800000200);
    jobs::run_at(&s, "sample", json!({"op":"send","body":selected}), now).unwrap();
    assert!(s.due("sample", "outbox", 1800000199).unwrap().is_empty());
    assert_eq!(s.due("sample", "outbox", 1800000200).unwrap().len(), 1);
}

#[test]
fn schedule_edit_cancel_send_now_and_manual_wake() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    let run = |req| jobs::run_at(&s, "sample", req, now);
    let schedule = || {
        run(json!({"op":"send","body":{"sendAt":1800000100,"to":"a@b.test","subject":"Change","body":"text"}})).unwrap()
    };
    let d = schedule();
    let edited = run(json!({"op":"schedule-change","id":d["id"],"revision":d["revision"],"at":1800000300})).unwrap();
    assert!(s.due("sample", "outbox", 1800000100).unwrap().is_empty());
    assert!(run(json!({"op":"schedule-change","id":d["id"],"revision":d["revision"],"cancel":true})).is_err());
    run(json!({"op":"schedule-change","id":d["id"],"revision":edited["revision"],"cancel":true})).unwrap();
    assert!(s.due("sample", "outbox", 1800000400).unwrap().is_empty());
    assert_eq!(s.items("sample", "drafts", "Change", 0, &|| false).unwrap().len(), 1);
    let d = schedule();
    run(json!({"op":"schedule-change","id":d["id"],"revision":d["revision"]})).unwrap();
    assert_eq!(
        s.mail("sample", "Sent", "Change", 0, false, false, &|| false)
            .unwrap()
            .len(),
        1
    );
    s.ingest("sample", "manual", mail("Wake"), &[]).unwrap();
    run(json!({"op":"snooze","id":"manual","at":1800000100})).unwrap();
    run(json!({"op":"wake","id":"manual","at":1800000100})).unwrap();
    assert!(s.due("sample", "wake", 1800000400).unwrap().is_empty());
    assert_eq!(s.record("sample", "Mail", "manual").unwrap()["folder"], "Inbox");
}

#[test]
fn fall_back_uses_the_first_occurrence_and_preserves_local_eight() {
    let now = "2027-11-06T12:00:00Z".parse::<chrono::DateTime<chrono::Utc>>().unwrap();
    let zone = zones::zone("Eastern Standard Time").unwrap();
    assert_eq!(
        timed::when(timed::PRESETS[0], "", now, &zone).unwrap(),
        now.timestamp() + 25 * 3600
    );
    assert_eq!(
        timed::when("Custom", "2027-11-07 01:30", now, &zone).unwrap(),
        now.timestamp() + 17 * 3600 + 1800
    );
}

#[test]
fn broken_timers_do_not_block_later_items_and_scheduled_replies_keep_headers() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    for field in ["to", "cc", "bcc"] {
        let mut d = json!({"to":"a@example.test","sendAt":1800000100});
        d[field] = json!("b@example.test, invalid");
        assert!(jobs::run_at(&s, "sample", json!({"op":"send","body":d}), now).is_err());
    }
    let mut m = mail("original");
    m["internetMessageId"] = json!("<original@example.test>");
    m["references"] = json!("<parent@example.test>");
    s.ingest("sample", "orig", m, &[]).unwrap();
    for id in ["missing", "orig"] {
        s.save_item("sample", "wake", json!({"id":id,"inbox":"Inbox","at":1800000001}))
            .unwrap();
    }
    s.save_item("sample", "outbox", json!({"id":"missing","revision":1,"at":1800000001}))
        .unwrap();
    let result=jobs::run_at(&s,"sample",json!({"op":"send","body":{"replySource":"orig","to":"a@example.test","sendAt":1800000100,"subject":"later reply"}}),now).unwrap();
    let d = s.record("sample", "drafts", &val(&result, "/id")).unwrap();
    assert_eq!(d["inReplyTo"], "<original@example.test>");
    assert_eq!(d["references"], "<parent@example.test> <original@example.test>");
    reminders::Clock::mail_due(&s, "sample", now + chrono::Duration::seconds(101)).unwrap();
    for k in ["wake", "outbox"] {
        assert!(s.due("sample", k, i64::MAX).unwrap().is_empty());
    }
    assert_eq!(
        s.mail("sample", "Sent", "later reply", 0, false, false, &|| false)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn concurrent_due_and_send_now_submit_only_once() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    let d = jobs::run_at(
        &s,
        "sample",
        json!({"op":"send","body":{"sendAt":1800000100,"to":"a@example.test","subject":"racing"}}),
        now,
    )
    .unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            jobs::run_at(&s, "sample", json!({"op":"due"}), now + chrono::Duration::seconds(101)).unwrap();
        });
        barrier.wait();
        let _ = jobs::run_at(
            &s,
            "sample",
            json!({"op":"schedule-change","id":d["id"],"revision":d["revision"]}),
            now,
        );
    });
    jobs::run_at(&s, "sample", json!({"op":"due"}), now + chrono::Duration::seconds(102)).unwrap();
    assert_eq!(
        s.mail("sample", "Sent", "racing", 0, false, false, &|| false)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn interrupted_submission_reopens_as_an_editable_draft_without_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("local", &json!({"id":"local","provider":"imap"}))
        .unwrap();
    let d = s
        .store_item("local", "drafts", json!({"sendAt":100,"body":"important"}), true)
        .unwrap();
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    let id = val(&d, "/id");
    let saved = s.record("local", "drafts", &id).unwrap();
    assert_eq!(saved["body"], "important");
    assert!(saved["deliveryNote"].as_str().unwrap().contains("May have been sent"));
    assert!(saved["sendAt"].is_null() && saved["delivery"].is_null());
    s.store_item("local", "drafts", saved, false).unwrap();
    s.remove("local", "drafts", &id).unwrap();
}

#[test]
fn conversation_snooze_covers_the_list_row_and_waking_keeps_member_order() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    for (id, day, folder) in [
        ("older", 10, "Inbox"),
        ("newer", 11, "Inbox"),
        ("elsewhere", 12, "Sent"),
    ] {
        let mut m = mail("Thread snooze");
        m["conversationId"] = json!("snooze-test");
        m["folder"] = json!(folder);
        m["receivedDateTime"] = json!(format!("2026-12-{day}T10:00:00Z"));
        s.ingest("sample", id, m, &[]).unwrap();
    }
    let row = grouped(&s, "sample", "Inbox", "")
        .into_iter()
        .find(|r| r.title == "Thread snooze")
        .unwrap();
    let run = |req| jobs::run_at(&s, "sample", req, now).unwrap();
    let result = run(
        json!({"op":"snooze","at":1800000100,"body":{"folder":"Inbox","conversation":row.conversation,"messages":row.members}}),
    );
    assert_eq!(result["messages"], 2);
    assert_eq!(s.record("sample", "Mail", "elsewhere").unwrap()["folder"], "Sent");
    let snoozed = grouped(&s, "sample", "Snoozed", "").remove(0);
    assert!(snoozed.preview.contains("Wakes"));
    run(json!({"op":"wake","body":{"folder":"Snoozed","conversation":row.conversation,"messages":snoozed.members}}));
    assert_eq!(
        s.thread("sample", &row.conversation)
            .unwrap()
            .iter()
            .map(|m| val(m, "/id"))
            .collect::<Vec<_>>(),
        ["elsewhere", "newer", "older"]
    );
    assert!(s.due("sample", "wake", i64::MAX).unwrap().is_empty());
}

#[test]
fn due_work_is_coalesced_until_completion_and_retried_after_full_queue() {
    let (local, _rx) = mpsc::sync_channel(1);
    let (provider, rx) = mpsc::sync_channel(2);
    let queues = WorkQueues { toggles: local.clone(), local, provider };
    let submit = |account: &str, op: &str| queues.submit(Work {
        account: account.into(), view: u64::MAX, form: u64::MAX,
        request: json!({"op":op}), category_toggle: None, _files: vec![],
    }, true, false);
    for _ in 0..32 {
        assert!(submit("a", "due"));
    }
    assert!(submit("a", "send"));
    assert!(!submit("b", "due"));
    assert_eq!(rx.try_recv().unwrap().request["op"], "due");
    assert!(submit("b", "due"));
    assert_eq!(rx.try_recv().unwrap().request["op"], "send");
    assert!(submit("a", "due"));
    assert_eq!(rx.try_recv().unwrap().account, "b");
    assert!(rx.try_recv().is_err());
    due_finished("a");
    assert!(submit("a", "due"));
    assert_eq!(rx.try_recv().unwrap().account, "a");
    due_finished("a");
    due_finished("b");
}

#[test]
fn sent_copy_notices_report_submission_and_preserve_cancellation_warnings() {
    assert_eq!(submission_status(&json!({"notice":"Copy failed"})), "Message submitted. Copy failed");
    assert_eq!(submission_status(&json!({"cancelled":true,"notice":"Check Sent"})), "Returned to Drafts. Check Sent");
}

#[test]
fn store_master_categories_crud_assignment_and_rename_propagation() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"imap","folders":[]})).unwrap();
    s.save_config("b", &json!({"id":"b","email":"b@example.test","provider":"imap","folders":[]})).unwrap();

    // Master list CRUD: create, duplicate rejection (case-insensitive), invalid colour, recolour, account isolation.
    assert!(s.categories("a").unwrap().is_empty());
    let bills = s.create_category("a", "Bills", "preset0", None).unwrap();
    let urgent = s.create_category("a", "Urgent", "preset1", None).unwrap();
    assert!(s.create_category("a", "bills", "preset2", None).is_err(), "duplicate name");
    assert!(s.create_category("a", "   ", "preset2", None).is_err(), "empty name");
    assert!(s.create_category("a", "Bad", "preset99", None).is_err(), "invalid colour");
    assert!(s.categories("b").unwrap().is_empty(), "categories are per-account");

    let bills = s.recolor_category("a", &bills.id, "preset4").unwrap();
    assert_eq!(bills.color, "preset4");
    assert_eq!(s.accounts().unwrap().iter().find(|a| a.id == "a").unwrap().categories.len(), 2);

    // Assign & unassign on messages go through the offline pending queue and appear on Entry.categories.
    s.ingest("a", "m1", imap_mail("Inbox", "Power bill", "2026-12-10T01:00:00Z", "Ann", "<1@x>", "", ""), &[]).unwrap();
    s.ingest("a", "m2", imap_mail("Inbox", "Re: Power bill", "2026-12-10T02:00:00Z", "Bo", "<2@x>", "<1@x>", "<1@x>"), &[]).unwrap();
    s.ingest("a", "m3", imap_mail("Inbox", "Hello", "2026-12-10T03:00:00Z", "Cy", "<3@x>", "", ""), &[]).unwrap();
    s.save_item("a", "calendar", json!({"id":"ev1","subject":"Pay bill","categories":["Bills"],
        "start":{"dateTime":"2026-12-15T10:00:00Z"},"end":{"dateTime":"2026-12-15T11:00:00Z"}})).unwrap();

    s.mail_action("a", "m1", json!({"type":"categorize","value":"Bills"})).unwrap();
    s.mail_action("a", "m1", json!({"type":"categorize","value":"bills"})).unwrap(); // case-insensitive no-op
    s.mail_action("a", "m1", json!({"type":"categorize","value":"Urgent"})).unwrap();
    s.mail_action("a", "m2", json!({"type":"categorize","value":"Bills"})).unwrap();
    assert_eq!(s.pending("a").unwrap().len(), 3, "no-op duplicate does not queue");

    let listed = s.mail("a", "Inbox", "", 0, false, false, &|| false).unwrap();
    assert_eq!(listed.iter().find(|e| e.id == "m1").unwrap().categories, ["Bills", "Urgent"]);
    assert_eq!(listed.iter().find(|e| e.id == "m2").unwrap().categories, ["Bills"]);
    assert!(listed.iter().find(|e| e.id == "m3").unwrap().categories.is_empty());

    // Grouped conversation aggregates categories from its messages.
    let convs = grouped(&s, "a", "Inbox", "");
    assert_eq!(convs.iter().find(|e| e.title == "Re: Power bill").unwrap().categories, ["Bills", "Urgent"]);

    // Uncategorize removes locally and queues offline change.
    s.mail_action("a", "m1", json!({"type":"uncategorize","value":"urgent"})).unwrap();
    s.mail_action("a", "m1", json!({"type":"uncategorize","value":"Urgent"})).unwrap(); // no-op
    assert_eq!(s.record("a", "Mail", "m1").unwrap()["categories"], json!(["Bills"]));
    assert_eq!(s.pending("a").unwrap().len(), 4);

    // Rename propagates to every message carrying the old name (and calendar events) and queues server updates.
    let before_pending = s.pending("a").unwrap().len();
    let (renamed, affected) = s.rename_category("a", &bills.id, "Invoices", Some("preset7"), None).unwrap();
    assert_eq!((renamed.name.as_str(), renamed.color.as_str(), affected), ("Invoices", "preset7", 2));
    assert_eq!(s.record("a", "Mail", "m1").unwrap()["categories"], json!(["Invoices"]));
    assert_eq!(s.record("a", "Mail", "m2").unwrap()["categories"], json!(["Invoices"]));
    assert_eq!(s.record("a", "Mail", "m3").unwrap()["categories"], json!([]));
    assert_eq!(s.record("a", "calendar", "ev1").unwrap()["categories"], json!(["Invoices"]));
    // Label index moved from Bills to Invoices.
    assert!(s.mail("a", "Bills", "", 0, false, true, &|| false).unwrap().is_empty());
    assert_eq!(s.mail("a", "Invoices", "", 0, false, true, &|| false).unwrap().len(), 2);
    // Each of the 2 affected messages queued uncategorize(Bills) + categorize(Invoices).
    let added_pending = &s.pending("a").unwrap()[before_pending..];
    assert_eq!(added_pending.len(), 4);
    assert_eq!(added_pending[0].1["action"], json!({"type":"uncategorize","value":"Bills"}));
    assert_eq!(added_pending[1].1["action"], json!({"type":"categorize","value":"Invoices"}));

    // Stale sync guard: a sync that started before a user edit cannot overwrite it.
    let v = s.category_version("a");
    let _ = s.begin_category_change("a");
    assert!(!s.store_synced_categories("a", &[], v).unwrap());
    assert_eq!(s.categories("a").unwrap().len(), 2);

    // Delete removes from master list; removing account wipes categories.
    s.delete_category("a", &urgent.id).unwrap();
    assert_eq!(s.categories("a").unwrap().len(), 1);
    s.remove_account("a").unwrap();
    assert!(s.categories("a").unwrap().is_empty());
}

#[test]
fn outlook_master_categories_sync_edit_rename_and_calendar_categories() {
    use std::sync::{Arc, Mutex};
    let master = Arc::new(Mutex::new(vec![
        json!({"id":"g-red","displayName":"Bills","color":"preset0"}),
    ]));
    let msg_cats = Arc::new(Mutex::new(vec![json!("Bills")]));
    let ev_cats = Arc::new(Mutex::new(vec![json!("Bills")]));
    let (m2, mc2, ec2) = (master.clone(), msg_cats.clone(), ev_cats.clone());
    let (url, log) = graph_fixture(move |method, path, query, body, base| {
        let folder = |id: &str, name: &str| json!({"id":id,"displayName":name,"childFolderCount":0});
        match (method, path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                graph_error(404, "ErrorItemNotFound")
            }
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[folder("inbox-id", "Inbox")]})),
            ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":m2.lock().unwrap().clone()})),
            ("POST", "/v1.0/me/outlook/masterCategories") => {
                let mut list = m2.lock().unwrap();
                let item = json!({"id":format!("g-{}", list.len() + 1),"displayName":body["displayName"],"color":body["color"]});
                list.push(item.clone());
                (201, item)
            }
            ("PATCH", p) if p.starts_with("/v1.0/me/outlook/masterCategories/") => {
                let id = p.rsplit('/').next().unwrap();
                let mut list = m2.lock().unwrap();
                if let Some(c) = list.iter_mut().find(|c| val(c, "/id") == id) {
                    c["color"] = body["color"].clone();
                    (200, c.clone())
                } else {
                    graph_error(404, "ErrorItemNotFound")
                }
            }
            ("DELETE", p) if p.starts_with("/v1.0/me/outlook/masterCategories/") => {
                let id = p.rsplit('/').next().unwrap();
                m2.lock().unwrap().retain(|c| val(c, "/id") != id);
                (204, Value::Null)
            }
            ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") => (
                200,
                json!({
                    "value":[{"id":"m1","subject":"Invoice","isRead":false,"flag":{"flagStatus":"notFlagged"},
                        "categories":mc2.lock().unwrap().clone(),"receivedDateTime":"2026-12-10T09:00:00Z",
                        "from":{"emailAddress":{"address":"a@example.test"}},"body":{"contentType":"text","content":"Pay"}}],
                    "@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")
                }),
            ),
            ("GET", "/v1.0/cursor/inbox") => (200, json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")})),
            ("GET", "/v1.0/me/messages/m1") if query == "$select=categories" => {
                (200, json!({"categories":mc2.lock().unwrap().clone()}))
            }
            ("PATCH", "/v1.0/me/messages/m1") => {
                if let Some(a) = body["categories"].as_array() {
                    *mc2.lock().unwrap() = a.clone();
                }
                (200, json!({"id":"m1"}))
            }
            ("GET", "/v1.0/me/calendars") => {
                (200, json!({"value":[{"id":"cal1","name":"Calendar","isDefaultCalendar":true,"canEdit":true}]}))
            }
            ("GET", "/v1.0/me/calendars/cal1/calendarView") => (
                200,
                json!({"value":[{"id":"ev1","subject":"Budget","categories":ec2.lock().unwrap().clone(),
                    "start":{"dateTime":"2026-12-15T10:00:00","timeZone":"UTC"},
                    "end":{"dateTime":"2026-12-15T11:00:00","timeZone":"UTC"}}]}),
            ),
            ("PATCH", "/v1.0/me/calendars/cal1/events/ev1") => {
                if let Some(a) = body["categories"].as_array() {
                    *ec2.lock().unwrap() = a.clone();
                }
                (200, json!({"id":"ev1","categories":body["categories"]}))
            }
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acc = outlook_account(&s, &url);

    // Sync pulls masterCategories and message categories; refresh calendar so ev1 is cached locally.
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
    assert_eq!(s.categories(&acc).unwrap().len(), 1);
    assert_eq!(s.categories(&acc).unwrap()[0].name, "Bills");
    jobs::execute(&s, &acc, json!({"op":"refresh-organizer","kind":"calendar"})).unwrap();
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], json!(["Bills"]));

    // Create, recolor, and rename through jobs::execute -> Graph -> local store + message & calendar propagation.
    let created = jobs::execute(&s, &acc, json!({"op":"categories-create","body":{"name":"VIP","color":"preset8"}})).unwrap();
    let vip_id = val(&created, "/category/id");
    assert_eq!(vip_id, "g-2");

    jobs::execute(&s, &acc, json!({"op":"categories-recolor","body":{"id":vip_id,"color":"preset23"}})).unwrap();
    assert_eq!(s.categories(&acc).unwrap().iter().find(|c| c.id == vip_id).unwrap().color, "preset23");

    let renamed = jobs::execute(&s, &acc, json!({"op":"categories-rename","body":{"id":"g-red","name":"Finance","color":"preset4"}})).unwrap();
    assert_eq!(renamed["affected"], 1);
    assert_eq!(s.pending(&acc).unwrap().len(), 2);
    assert_eq!(s.pending_calendar(&acc).unwrap().len(), 1);
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], json!(["Finance"]));

    // Next sync drains uncategorize(Bills) + categorize(Finance) to Graph /me/messages/m1 AND PATCHes ev1!
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
    assert!(s.pending(&acc).unwrap().is_empty());
    assert!(s.pending_calendar(&acc).unwrap().is_empty());
    assert_eq!(*msg_cats.lock().unwrap(), vec![json!("Finance")]);
    assert_eq!(*ev_cats.lock().unwrap(), vec![json!("Finance")]);

    // Calendar refresh preserves the renamed category ("Finance"), and event-categories PATCHes Graph and updates store.
    jobs::execute(&s, &acc, json!({"op":"refresh-organizer","kind":"calendar"})).unwrap();
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], json!(["Finance"]));
    jobs::execute(&s, &acc, json!({"op":"event-categories","body":{"id":"ev1","type":"categorize","value":"VIP"}})).unwrap();
    assert_eq!(*ev_cats.lock().unwrap(), vec![json!("Finance"), json!("VIP")]);
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], json!(["Finance", "VIP"]));

    // Delete removes category on Graph and locally.
    jobs::execute(&s, &acc, json!({"op":"categories-delete","body":{"id":vip_id}})).unwrap();
    assert!(!s.categories(&acc).unwrap().iter().any(|c| c.id == vip_id));
    assert!(log.lock().unwrap().iter().any(|r| r.method == "DELETE" && r.path.contains("/masterCategories/g-2")));
}

#[test]
fn sync_during_category_rename_never_clobbers_master_list_or_drops_propagation() {
    use std::sync::{Arc, Barrier, Mutex};
    let master = Arc::new(Mutex::new(vec![
        json!({"id":"g-old","displayName":"Bills","color":"preset0"}),
    ]));
    let msg_cats = Arc::new(Mutex::new(vec![json!("Bills")]));
    let post_hit = Arc::new(Barrier::new(2));
    let allow_delete = Arc::new(Barrier::new(2));
    let (m2, mc2, ph2, ad2) = (master.clone(), msg_cats.clone(), post_hit.clone(), allow_delete.clone());
    let (url, _log) = graph_fixture(move |method, path, query, body, base| {
        let folder = |id: &str, name: &str| json!({"id":id,"displayName":name,"childFolderCount":0});
        match (method, path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                graph_error(404, "ErrorItemNotFound")
            }
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[folder("inbox-id", "Inbox")]})),
            ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":m2.lock().unwrap().clone()})),
            ("POST", "/v1.0/me/outlook/masterCategories") => {
                let mut list = m2.lock().unwrap();
                let item = json!({"id":"g-new","displayName":body["displayName"],"color":body["color"]});
                // Server already reflects the new category and drops old before sync fetches.
                list.clear();
                list.push(item.clone());
                drop(list);
                ph2.wait();
                ad2.wait();
                (201, item)
            }
            ("DELETE", "/v1.0/me/outlook/masterCategories/g-old") => (204, Value::Null),
            ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") => (
                200,
                json!({
                    "value":[{"id":"m1","subject":"Power","isRead":false,"flag":{"flagStatus":"notFlagged"},
                        "categories":mc2.lock().unwrap().clone(),"receivedDateTime":"2026-12-10T09:00:00Z",
                        "from":{"emailAddress":{"address":"a@example.test"}},"body":{"contentType":"text","content":"Pay"}}],
                    "@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")
                }),
            ),
            ("GET", "/v1.0/cursor/inbox") => (200, json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")})),
            ("GET", "/v1.0/me/messages/m1") if query == "$select=categories" => {
                (200, json!({"categories":mc2.lock().unwrap().clone()}))
            }
            ("PATCH", "/v1.0/me/messages/m1") => {
                if let Some(a) = body["categories"].as_array() {
                    *mc2.lock().unwrap() = a.clone();
                }
                (200, json!({"id":"m1"}))
            }
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acc = outlook_account(&s, &url);
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
    assert_eq!(s.categories(&acc).unwrap()[0].id, "g-old");

    let s_rename = s.clone();
    let acc_rename = acc.clone();
    let handle = std::thread::spawn(move || {
        jobs::execute(
            &s_rename,
            &acc_rename,
            json!({"op":"categories-rename","body":{"id":"g-old","name":"Finance","color":"preset4"}}),
        )
        .map_err(|e| e.to_string())
    });

    // Wait until rename is mid-flight inside Graph POST (server already shows "Finance" / "g-new").
    post_hit.wait();

    // Concurrent sync starts DURING rename and fetches the already-renamed masterCategories from Graph.
    // It MUST NOT overwrite the local master list while the rename edit is in flight.
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
    assert_eq!(
        s.categories(&acc).unwrap()[0].id,
        "g-old",
        "in-flight rename must block sync from clobbering the old category id"
    );

    // Let rename finish DELETE + local migration.
    allow_delete.wait();
    let renamed = handle.join().unwrap().unwrap();
    assert_eq!(renamed["affected"], 1);
    assert_eq!(s.categories(&acc).unwrap()[0].id, "g-new");
    assert_eq!(s.categories(&acc).unwrap()[0].name, "Finance");
    assert_eq!(s.pending(&acc).unwrap().len(), 2, "message uncategorize + categorize were queued");

    // Next sync drains the queued message updates to Graph.
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
    assert!(s.pending(&acc).unwrap().is_empty());
    assert_eq!(*msg_cats.lock().unwrap(), vec![json!("Finance")]);
}

#[test]
fn graph_rename_resumes_idempotently_after_post_success_delete_failure_and_local_failure() {
    use std::sync::{Arc, Mutex};
    let master = Arc::new(Mutex::new(vec![
        json!({"id":"g-old","displayName":"Bills","color":"preset0"}),
    ]));
    let fail_delete = Arc::new(Mutex::new(true));
    let (m2, fd2) = (master.clone(), fail_delete.clone());
    let (url, log) = graph_fixture(move |method, path, _query, body, base| {
        let folder = |id: &str, name: &str| json!({"id":id,"displayName":name,"childFolderCount":0});
        match (method, path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                graph_error(404, "ErrorItemNotFound")
            }
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[folder("inbox-id", "Inbox")]})),
            ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":m2.lock().unwrap().clone()})),
            ("POST", "/v1.0/me/outlook/masterCategories") => {
                let mut list = m2.lock().unwrap();
                let item = json!({"id":"g-new","displayName":body["displayName"],"color":body["color"]});
                list.push(item.clone());
                (201, item)
            }
            ("DELETE", "/v1.0/me/outlook/masterCategories/g-old") => {
                if *fd2.lock().unwrap() {
                    return graph_error(500, "ErrorInternalServerError");
                }
                m2.lock().unwrap().retain(|c| val(c, "/id") != "g-old");
                (204, Value::Null)
            }
            ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") => (
                200,
                json!({
                    "value":[{"id":"m1","subject":"Bill","isRead":false,"flag":{"flagStatus":"notFlagged"},
                        "categories":["Bills"],"receivedDateTime":"2026-12-10T09:00:00Z",
                        "from":{"emailAddress":{"address":"a@example.test"}},"body":{"contentType":"text","content":"Pay"}}],
                    "@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")
                }),
            ),
            ("GET", "/v1.0/cursor/inbox") => (200, json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")})),
            ("GET", "/v1.0/me/messages/m1") => (200, json!({"categories":["Bills"]})),
            ("PATCH", "/v1.0/me/messages/m1") => (200, json!({"id":"m1"})),
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acc = outlook_account(&s, &url);
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();

    // Attempt 1: POST succeeds, DELETE fails (500). Migration record persists remote_created=true, remote_deleted=false.
    let err = jobs::execute(
        &s,
        &acc,
        json!({"op":"categories-rename","body":{"id":"g-old","name":"Finance","color":"preset4"}}),
    );
    assert!(err.is_err());
    let mig = s.category_rename_migration(&acc).unwrap().expect("migration record must be persisted");
    assert!(mig.remote_created && !mig.remote_deleted);
    assert_eq!(mig.new_id.as_deref(), Some("g-new"));
    // While migration is pending, sync cannot overwrite masterCategories.
    let v = s.category_version(&acc);
    assert!(!s.store_synced_categories(&acc, &[], v).unwrap());

    // Attempt 2: DELETE succeeds now -> resumes from DELETE without repeating POST!
    *fail_delete.lock().unwrap() = false;
    log.lock().unwrap().clear();
    let resumed = jobs::execute(
        &s,
        &acc,
        json!({"op":"categories-rename","body":{"id":"g-old","name":"Finance","color":"preset4"}}),
    )
    .unwrap();
    assert_eq!(resumed["affected"], 1);
    assert!(s.category_rename_migration(&acc).unwrap().is_none(), "migration record cleared when finished");
    let posts = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/v1.0/me/outlook/masterCategories")
        .count();
    let deletes = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "DELETE" && r.path == "/v1.0/me/outlook/masterCategories/g-old")
        .count();
    assert_eq!(posts, 0, "resume after POST success must not repeat POST");
    assert_eq!(deletes, 1, "resume executes DELETE once");
    assert_eq!(s.categories(&acc).unwrap()[0].name, "Finance");
    assert_eq!(s.categories(&acc).unwrap()[0].id, "g-new");
    let mid = s.mail(&acc, "inbox-id", "", 0, false, false, &|| false).unwrap()[0].id.clone();
    assert_eq!(s.record(&acc, "Mail", &mid).unwrap()["categories"], json!(["Finance"]));

    // Case B: simulate crash right after remote POST succeeded before remote_created was persisted.
    master.lock().unwrap().push(json!({"id":"g-dup","displayName":"Tax","color":"preset2"}));
    s.save_category_rename_migration(
        &acc,
        &crate::store::CategoryRenameMigration {
            old_id: "g-new".into(),
            old_name: "Finance".into(),
            new_name: "Tax".into(),
            color: "preset2".into(),
            new_id: None,
            delete_attempted: false,
            restoring: false,
            remote_attempted: true,
            remote_created: false,
            remote_deleted: false,
            master_updated: false,
            messages_done: false,
            events_done: false,
            affected_messages: 0,
            cursor: None,
        },
    )
    .unwrap();
    log.lock().unwrap().clear();
    let adopted = jobs::execute(
        &s,
        &acc,
        json!({"op":"categories-rename","body":{"id":"g-new","name":"Tax","color":"preset2"}}),
    )
    .unwrap();
    assert_eq!(adopted["affected"], 1);
    assert_eq!(
        log.lock().unwrap().iter().filter(|r| r.method == "POST" && r.path.contains("masterCategories")).count(),
        0,
        "resume checks masterCategories first and adopts existing new name without POST"
    );
    assert_eq!(s.categories(&acc).unwrap()[0].id, "g-dup");
    assert_eq!(s.record(&acc, "Mail", &mid).unwrap()["categories"], json!(["Tax"]));
}

#[test]
fn calendar_rename_queues_graph_patch_advances_organizer_version_and_survives_refresh() {
    use std::sync::{Arc, Mutex};
    let master = Arc::new(Mutex::new(vec![
        json!({"id":"g-1","displayName":"Bills","color":"preset0"}),
    ]));
    let ev_cats = Arc::new(Mutex::new(vec![json!("Bills")]));
    let fail_patch = Arc::new(Mutex::new(true));
    let (m2, ec2, fp2) = (master.clone(), ev_cats.clone(), fail_patch.clone());
    let (url, _log) = graph_fixture(move |method, path, _query, body, _base| match (method, path) {
        ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":m2.lock().unwrap().clone()})),
        ("POST", "/v1.0/me/outlook/masterCategories") => {
            let item = json!({"id":"g-2","displayName":body["displayName"],"color":body["color"]});
            m2.lock().unwrap().push(item.clone());
            (201, item)
        }
        ("DELETE", "/v1.0/me/outlook/masterCategories/g-1") => {
            m2.lock().unwrap().retain(|c| val(c, "/id") != "g-1");
            (204, Value::Null)
        }
        ("GET", "/v1.0/me/calendars") => {
            (200, json!({"value":[{"id":"cal1","name":"Calendar","isDefaultCalendar":true,"canEdit":true}]}))
        }
        ("GET", "/v1.0/me/calendars/cal1/calendarView") => (
            200,
            json!({"value":[{"id":"ev1","subject":"Tax Prep","categories":ec2.lock().unwrap().clone(),
                "start":{"dateTime":"2026-12-15T10:00:00","timeZone":"UTC"},
                "end":{"dateTime":"2026-12-15T11:00:00","timeZone":"UTC"}}]}),
        ),
        ("PATCH", "/v1.0/me/calendars/cal1/events/ev1") => {
            if *fp2.lock().unwrap() {
                return graph_error(503, "ErrorServiceUnavailable");
            }
            if let Some(a) = body["categories"].as_array() {
                *ec2.lock().unwrap() = a.clone();
            }
            (200, json!({"id":"ev1","categories":body["categories"]}))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acc = outlook_account(&s, &url);
    jobs::execute(&s, &acc, json!({"op":"categories-sync"})).unwrap();
    jobs::execute(&s, &acc, json!({"op":"refresh-organizer","kind":"calendar"})).unwrap();
    let version_before = s.organizer_version(&acc, "calendar").unwrap();

    // Rename "Bills" -> "Finance": updates local event, advances organizer-version, queues calendar PATCH.
    jobs::execute(&s, &acc, json!({"op":"categories-rename","body":{"id":"g-1","name":"Finance","color":"preset4"}})).unwrap();
    assert_ne!(s.organizer_version(&acc, "calendar").unwrap(), version_before, "organizer version must advance");
    assert_eq!(s.pending_calendar(&acc).unwrap().len(), 1);
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], json!(["Finance"]));

    // A stale refresh captured before the rename cannot restore "Bills".
    let stale_ev = json!({"id":"ev1","subject":"Tax Prep","categories":["Bills"],"calendarId":"cal1"});
    s.cache_organizer(&acc, "calendar", &version_before, "ev1", Some(&stale_ev)).unwrap();
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], json!(["Finance"]));

    // Even when calendar PATCH fails during refresh (503), cal-dirty protects local ["Finance"] from being wiped.
    assert!(jobs::execute(&s, &acc, json!({"op":"refresh-organizer","kind":"calendar"})).is_err());
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], json!(["Finance"]));
    assert_eq!(s.pending_calendar(&acc).unwrap().len(), 1);

    // Once Graph accepts PATCH, refresh drains the queue to Graph and keeps ["Finance"].
    *fail_patch.lock().unwrap() = false;
    jobs::execute(&s, &acc, json!({"op":"refresh-organizer","kind":"calendar"})).unwrap();
    assert!(s.pending_calendar(&acc).unwrap().is_empty());
    assert_eq!(*ev_cats.lock().unwrap(), vec![json!("Finance")]);
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], json!(["Finance"]));
}

#[test]
fn concurrent_calendar_event_toggles_serialize_patch_only_categories_and_preserve_edits() {
    use std::sync::{Arc, Mutex};
    let ev_cats = Arc::new(Mutex::new(Vec::<Value>::new()));
    let patch_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (ec2, pb2) = (ev_cats.clone(), patch_bodies.clone());
    let (url, _log) = graph_fixture(move |method, path, _query, body, _base| match (method, path) {
        ("PATCH", "/v1.0/me/calendars/cal1/events/ev1") => {
            // Brief delay to widen any race window if serialization were missing.
            std::thread::sleep(std::time::Duration::from_millis(40));
            pb2.lock().unwrap().push(body.clone());
            if let Some(a) = body["categories"].as_array() {
                *ec2.lock().unwrap() = a.clone();
            }
            (200, json!({"id":"ev1","categories":body["categories"]}))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acc = outlook_account(&s, &url);
    s.save_item(
        &acc,
        "calendar",
        json!({
            "id":"ev1","calendarId":"cal1","subject":"Initial Title","categories":[],
            "start":{"dateTime":"2026-12-15T10:00:00","timeZone":"UTC"},
            "end":{"dateTime":"2026-12-15T11:00:00","timeZone":"UTC"}
        }),
    )
    .unwrap();

    // Two workers toggle different categories concurrently while a third updates the event subject.
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut handles = vec![];
    for cat in ["Bills", "VIP"] {
        let (s, acc, b) = (s.clone(), acc.clone(), barrier.clone());
        handles.push(std::thread::spawn(move || {
            b.wait();
            jobs::execute(
                &s,
                &acc,
                json!({"op":"event-categories","body":{"id":"ev1","type":"categorize","value":cat}}),
            )
            .unwrap();
        }));
    }
    {
        let (s, acc, b) = (s.clone(), acc.clone(), barrier.clone());
        handles.push(std::thread::spawn(move || {
            b.wait();
            std::thread::sleep(std::time::Duration::from_millis(20));
            // Simulate a local edit to subject while category PATCH is in flight.
            let mut ev = s.record(&acc, "calendar", "ev1").unwrap();
            ev["subject"] = json!("Renamed Subject");
            s.save_item(&acc, "calendar", ev).unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    // Both toggles survived (no last-write-wins drop), PATCH bodies sent ONLY `categories`,
    // and the concurrent subject edit was NOT clobbered!
    let bodies = patch_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    for b in bodies.iter() {
        let keys: Vec<&String> = b.as_object().unwrap().keys().collect();
        assert_eq!(keys, vec!["categories"], "must PATCH only the categories field");
    }
    let stored = s.record(&acc, "calendar", "ev1").unwrap();
    let cats = crate::categories::names_of(&stored);
    assert!(cats.contains(&"Bills".to_owned()) && cats.contains(&"VIP".to_owned()), "both toggles kept: {cats:?}");
    assert_eq!(stored["subject"], "Renamed Subject", "category toggle must not clobber concurrent event edits");
    let server_cats: Vec<String> = ev_cats
        .lock()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    assert!(
        server_cats.contains(&"Bills".to_owned()) && server_cats.contains(&"VIP".to_owned()),
        "Graph has both categories: {server_cats:?}"
    );
}

#[test]
fn proton_categories_stay_local_and_recover_stuck_pending_queue() {
    use crate::provider::fixtures;
    let cert = fixtures::cert();
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState::default()));
    let port = fixtures::imap(cert.server.clone(), server.clone());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acc = s
        .connect_account(json!({
            "provider":"proton","email":"me@proton.me","username":"me","password":"pw",
            "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
            "smtpHost":"127.0.0.1","smtpPort":1025,"smtpTls":"STARTTLS",
            "certificate":cert.pem,"folders":[]
        }))
        .unwrap();

    // Initial sync brings in INBOX message.
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
    let mid = s.mail(&acc, "INBOX", "", 0, false, false, &|| false).unwrap()[0].id.clone();

    // Create, assign, rename, and unassign categories on Proton -> never queued remotely!
    let cat = jobs::execute(&s, &acc, json!({"op":"categories-create","body":{"name":"Bills","color":"preset0"}})).unwrap();
    let cid = val(&cat, "/category/id");
    jobs::execute(&s, &acc, json!({"op":"mail","id":mid,"body":{"type":"categorize","value":"Bills"}})).unwrap();
    assert!(s.pending(&acc).unwrap().is_empty(), "Proton categorize must stay local-only");
    jobs::execute(&s, &acc, json!({"op":"categories-rename","body":{"id":cid,"name":"Finance","color":"preset4"}})).unwrap();
    assert!(s.pending(&acc).unwrap().is_empty(), "Proton rename must not queue remote uncategorize/categorize");
    assert_eq!(s.record(&acc, "Mail", &mid).unwrap()["categories"], json!(["Finance"]));

    // Sync preserves local colour categories on Proton (does not wipe them).
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
    assert_eq!(s.record(&acc, "Mail", &mid).unwrap()["categories"], json!(["Finance"]));

    // Recovery: seed legacy stuck Proton categorize/uncategorize ops into pending + dirty (e.g. from older build).
    let mut cfg = s.config(&acc).unwrap();
    cfg["provider"] = json!("imap");
    s.save_config(&acc, &cfg).unwrap();
    s.mail_action(&acc, &mid, json!({"type":"uncategorize","value":"Finance"})).unwrap();
    s.mail_action(&acc, &mid, json!({"type":"categorize","value":"Recovered"})).unwrap();
    assert_eq!(s.pending(&acc).unwrap().len(), 2, "seeded legacy stuck queue");
    cfg["provider"] = json!("proton");
    s.save_config(&acc, &cfg).unwrap();

    // Sync drains and recovers the stuck Proton queue locally without error!
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
    assert!(s.pending(&acc).unwrap().is_empty(), "stuck Proton category queue must recover cleanly");
    assert_eq!(s.record(&acc, "Mail", &mid).unwrap()["categories"], json!(["Recovered"]));
}

#[test]
fn imap_empty_permanentflags_and_oversized_unicode_categories_end_to_end() {
    use crate::provider::fixtures;
    let cert = fixtures::cert();
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState {
        allow_keywords: false,
        permanent_flags_override: Some(Some(String::new())), // PERMANENTFLAGS ()
        ..Default::default()
    }));
    let port = fixtures::imap(cert.server.clone(), server.clone());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acc = s
        .connect_account(json!({
            "provider":"imap","email":"u@example.test","username":"u","password":"pw",
            "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
            "smtpHost":"127.0.0.1","smtpPort":1025,"smtpTls":"STARTTLS",
            "certificate":cert.pem,"folders":[]
        }))
        .unwrap();
    // Wait: imap::open uses public roots for provider == "imap", so exercise sync/merge directly
    // via imap::sync + Store::merge_remote and jobs::execute for local-only status & queueing!
    let key = crate::provider::imap::remote_key("INBOX", 42, 7);
    s.merge_remote(
        &acc,
        &key,
        &json!({"folder":"INBOX","subject":"Hi",
               "isRead":false,"categories":[],"from":{"emailAddress":{"address":"a@x.test"}},
               "body":{"content":"Body"},"receivedDateTime":"2026-12-10T09:00:00Z"}),
        &[],
    )
    .unwrap();
    let mid = s.remote_id(&acc, &key).unwrap().unwrap();

    // Assign local category, verify empty PERMANENTFLAGS sync does NOT overwrite it.
    jobs::execute(&s, &acc, json!({"op":"mail","id":mid,"body":{"type":"categorize","value":"Bills"}})).unwrap();
    let mut c = crate::provider::imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        crate::provider::net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("u", "pw").unwrap();
    let cfg = s.config(&acc).unwrap();
    let folders = crate::provider::imap::folders(&cfg, &mut c).unwrap();
    // An apply must replace stale capability data before the local-only ack.
    s.set_cursor(&acc, "INBOX", &json!({"validity":42,"keywords":true,"checkedAt":chrono::Utc::now().timestamp()})).unwrap();
    for (pk, job) in s.pending(&acc).unwrap() {
        let next = crate::provider::imap::apply(&cfg, &mut c, &key, &job["action"], |event| {
            s.set_cursor(&acc, &val(event, "/cursor"), &event["value"])
        }).unwrap();
        s.ack(&acc, &mid, &pk, next["remote"].as_str().unwrap()).unwrap();
    }
    assert!(server.lock().unwrap().stored.is_empty());
    // Local-only assignments survive even when the server returns no keywords.
    let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    struct Buf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut io = crate::provider::Io::new(
        std::io::BufReader::new(std::io::Cursor::new(b"[]\n".to_vec())),
        Buf(out.clone()),
    );
    let cursors = s.cursors(&acc).unwrap();
    assert_eq!(cursors["INBOX"]["keywords"], false);
    crate::provider::imap::sync(&mut io, &cfg, &mut c, &folders, &cursors).unwrap();
    let raw_out = String::from_utf8(out.lock().unwrap().clone()).unwrap();
    for line in raw_out.lines().filter(|l| !l.trim().is_empty()) {
        let ev: Value = serde_json::from_str(line).unwrap();
        if let Some(heads) = ev["heads"].as_array() {
            for h in heads {
                s.merge_remote(&acc, &val(h, "/remote"), h, &[]).unwrap();
            }
        }
    }
    assert_eq!(s.record(&acc, "Mail", &mid).unwrap()["categories"], json!(["Bills"]));

    // Oversized Unicode category name returns a local-only status note, does NOT queue remote STORE,
    // and survives subsequent sync on a keyword-capable server!
    let long_unicode = "📁".repeat(60);
    let created = jobs::execute(&s, &acc, json!({"op":"categories-create","body":{"name":long_unicode,"color":"preset3"}})).unwrap();
    assert!(val(&created, "/note").to_lowercase().contains("local"), "must return local-only status: {created}");
    let assigned = jobs::execute(&s, &acc, json!({"op":"mail","id":mid,"body":{"type":"categorize","value":long_unicode}})).unwrap();
    assert!(val(&assigned, "/note").to_lowercase().contains("local"), "must return local-only status: {assigned}");
    assert!(s.pending(&acc).unwrap().is_empty(), "oversized Unicode keyword must not be queued for IMAP");
    // Simulate a keyword-capable IMAP server sync returning only ["Bills"]: oversized local category must survive!
    s.merge_remote(&acc, &key, &json!({"isRead":true,"flagged":false,"categories":["Bills"]}), &[]).unwrap();
    assert_eq!(s.record(&acc, "Mail", &mid).unwrap()["categories"], json!(["Bills", long_unicode]));
    c.logout();
}

#[test]
fn rotated_oauth_credentials_update_refresh_token_across_double_rotation() {
    use std::sync::{Arc, Mutex};
    let seen_refresh_tokens = Arc::new(Mutex::new(Vec::<String>::new()));
    let srt2 = seen_refresh_tokens.clone();
    let (url, _log) = crate::provider::fixtures::http(move |r| {
        if r.method == "POST" && r.path == "/token" {
            let rt = r
                .body
                .split('&')
                .find_map(|p| p.strip_prefix("refresh_token="))
                .unwrap_or("")
                .to_owned();
            srt2.lock().unwrap().push(rt.clone());
            return match rt.as_str() {
                "r1" => (200, json!({"access_token":"tok-2","refresh_token":"r2","expires_in":3600}).to_string()),
                "r2" => (200, json!({"access_token":"tok-3","refresh_token":"r3","expires_in":3600}).to_string()),
                _ => (400, json!({"error":"invalid_grant"}).to_string()),
            };
        }
        if r.path == "/v1.0/me/outlook/masterCategories" {
            if !r.headers.contains("Bearer tok-3") {
                return (403, json!({"error":{"code":"ErrorAccessDenied"}}).to_string());
            }
            return (
                200,
                json!({"value":[{"id":"c1","displayName":"Bills","color":"preset0"}]}).to_string(),
            );
        }
        (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    // Start with an EXPIRED access token and refreshToken "r1" so oauth::access rotates r1->r2,
    // then 403 triggers oauth::settings_access which MUST use r2 and rotate r2->r3!
    let acc = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "clientId":"5182090e-0573-4349-9975-bb5106527f51","folders":[],
            "oauth":{"accessToken":"expired","refreshToken":"r1","expiresAt":0},
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();

    jobs::execute(&s, &acc, json!({"op":"categories-sync"})).unwrap();
    assert_eq!(*seen_refresh_tokens.lock().unwrap(), vec!["r1", "r2"], "second refresh must use rotated r2");
    assert_eq!(
        s.config(&acc).unwrap()["oauth"]["refreshToken"],
        "r3",
        "Transport must update its refresh comparison token so the second rotation r3 is saved"
    );
    assert_eq!(s.categories(&acc).unwrap().len(), 1);
}

#[test]
fn large_mailbox_rename_batches_resumable_dedupe_and_account_removal_clears_versions() {
    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(Store::open(tmp.path()).unwrap());
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"outlook","folders":[]})).unwrap();
    s.save_config("b", &json!({"id":"b","email":"b@example.test","provider":"outlook","folders":[]})).unwrap();

    // Case-insensitive deduplication of imported master categories, messages, and calendar events.
    let v = s.category_version("a");
    let imported = vec![
        crate::categories::Category { id: "c1".into(), name: "Bills".into(), color: "preset0".into() },
        crate::categories::Category { id: "c2".into(), name: "bills".into(), color: "preset1".into() },
        crate::categories::Category { id: "c3".into(), name: "Work".into(), color: "preset7".into() },
    ];
    assert!(s.store_synced_categories("a", &imported, v).unwrap());
    let stored_cats = s.categories("a").unwrap();
    assert_eq!(stored_cats.len(), 2, "duplicate-cased imported master categories must dedupe");
    assert_eq!(stored_cats[0].name, "Bills");

    s.merge_remote(
        "a",
        "r-dedup",
        &json!({"folder":"Inbox","subject":"Dedup","isRead":false,"categories":["Bills","bills","WORK","work"],
                "from":{"emailAddress":{"address":"x@y.test"}},"body":{"content":"Hi"},
                "receivedDateTime":"2026-12-10T09:00:00Z"}),
        &[],
    )
    .unwrap();
    let did = s.remote_id("a", "r-dedup").unwrap().unwrap();
    assert_eq!(s.record("a", "Mail", &did).unwrap()["categories"], json!(["Bills", "WORK"]));
    let cal_ver = s.organizer_version("a", "calendar").unwrap();
    s.cache_organizer(
        "a",
        "calendar",
        &cal_ver,
        "ev-dedup",
        Some(&json!({"id":"ev-dedup","subject":"Sync","categories":["Bills","BILLS","Work"]})),
    )
    .unwrap();
    assert_eq!(s.record("a", "calendar", "ev-dedup").unwrap()["categories"], json!(["Bills", "Work"]));

    // Seed 260 messages in Account A with "Bills" (> 2 batches of 50).
    let mut batch = vec![];
    for i in 0..260usize {
        batch.push((
            format!("m{i:04}"),
            json!({"folder":"Inbox","subject":format!("Bill {i}"),"isRead":false,"categories":["Bills"],
                   "from":{"emailAddress":{"address":"a@x.test"}},"body":{"content":"Due"},
                   "receivedDateTime":"2026-12-10T08:00:00Z"}),
        ));
    }
    s.ingest_many("a", batch).unwrap();

    // Per-account coordination: holding Account A's edit guard does NOT block Account B!
    let guard_a = s.begin_category_change("a");
    let s_b = s.clone();
    let other_done = std::thread::spawn(move || {
        let _g = s_b.begin_category_change("b");
        s_b.create_category("b", "Personal", "preset4", None).unwrap()
    })
    .join()
    .unwrap();
    assert_eq!(other_done.name, "Personal");

    // Resumable bounded batches: run only 2 batches of 50 -> pauses cleanly with migration persisted.
    let mut mig = crate::store::CategoryRenameMigration {
        old_id: "c1".into(),
        old_name: "Bills".into(),
        new_name: "Invoices".into(),
        color: "preset7".into(),
        new_id: None,
        delete_attempted: false,
        restoring: false,
        remote_attempted: true,
        remote_created: true,
        remote_deleted: true,
        master_updated: false,
        messages_done: false,
        events_done: false,
        affected_messages: 0,
        cursor: None,
    };
    s.apply_rename_master_step("a", &mut mig).unwrap();
    let finished = s.apply_rename_batches("a", &mut mig, 50, 2).unwrap();
    assert!(!finished, "should pause after 2 bounded batches");
    // A batch bounds scanned keys, including the shorter "WORK" label
    // that sorts before "Bills" in the length-prefixed index.
    assert_eq!(mig.affected_messages, 99);
    assert!(mig.cursor.is_some());
    assert!(s.category_rename_migration("a").unwrap().is_some(), "checkpoint persisted for resume");

    // Resume from persisted checkpoint to finish all 261 messages + 1 calendar event.
    let mut resumed = s.category_rename_migration("a").unwrap().unwrap();
    let done = s.apply_rename_batches("a", &mut resumed, 50, usize::MAX).unwrap();
    assert!(done);
    assert_eq!(resumed.affected_messages, 261);
    assert!(s.category_rename_migration("a").unwrap().is_none());
    assert!(s.mail("a", "Bills", "", 0, false, true, &|| false).unwrap().is_empty());
    assert_eq!(s.record("a", "Mail", "m0259").unwrap()["categories"], json!(["Invoices"]));
    assert_eq!(s.record("a", "calendar", "ev-dedup").unwrap()["categories"], json!(["Invoices", "Work"]));
    drop(guard_a);

    // Account removal clears the in-memory category version map entry.
    assert!(s.has_category_version_entry("a"));
    s.remove_account("a").unwrap();
    assert!(!s.has_category_version_entry("a"), "in-memory version map must be cleared on account removal");
}

#[test]
fn graph_case_rename_releases_name_and_rejected_create_never_adopts_a_conflict() {
    let (url, log) = graph_fixture(|method, path, _, body, _| match (method, path) {
        ("DELETE", "/v1.0/me/outlook/masterCategories/old") => (204, Value::Null),
        ("POST", "/v1.0/me/outlook/masterCategories") => match body["displayName"].as_str() {
            Some("Work") => (201, json!({"id":"new","displayName":"Work","color":"preset0"})),
            Some("Invalid") => graph_error(400, "ErrorInvalidRequest"),
            Some("Lost") => graph_error(503, "ServerBusy"),
            _ => graph_error(409, "Conflict"),
        },
        ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":[
            {"id":"new","displayName":"Work","color":"preset0"},
            {"id":"foreign","displayName":"Taken","color":"preset1"}
        ]})),
        _ => graph_error(404, "Missing"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acc = outlook_account(&s, &url);
    s.create_category(&acc, "work", "preset0", Some("old")).unwrap();
    let rename = |id: &str, name: &str| jobs::execute(&s, &acc, json!({"op":"categories-rename","body":{"id":id,"name":name}}));
    rename("old", "Work").unwrap();
    assert_eq!(writes(&log).iter().map(|w| w.0.as_str()).collect::<Vec<_>>(), ["DELETE", "POST"]);
    for target in ["Invalid", "Taken"] {
        assert!(rename("new", target).is_err());
        assert!(s.category_rename_migration(&acc).unwrap().is_none());
        assert_eq!(s.categories(&acc).unwrap()[0].name, "Work");
    }
    jobs::execute(&s, &acc, json!({"op":"categories-sync"})).unwrap();
    assert_eq!(s.categories(&acc).unwrap().len(), 2);
    assert_eq!(writes(&log).iter().filter(|w| w.0 == "DELETE").count(), 1);
    assert!(rename("new", "Lost").is_err());
    let m = s.category_rename_migration(&acc).unwrap().unwrap();
    assert!(m.remote_attempted && !m.remote_created && !m.remote_deleted);
}

#[test]
fn outlook_missing_category_consent_is_cached_until_explicit_retry_or_reconnect() {
    let (url, log) = graph_fixture(|method, path, _, _, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox"})),
        ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox","displayName":"Inbox","childFolderCount":0}]})),
        ("GET", "/v1.0/me/mailFolders/inbox/messages/delta" | "/v1.0/next") =>
            (200, json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/next")})),
        ("POST", "/token") => (200, json!({"access_token":"fresh","refresh_token":"rotated","expires_in":3600})),
        (_, "/v1.0/me/outlook/masterCategories") => graph_error(403, "ErrorAccessDenied"),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acc = outlook_account(&s, &url);
    for _ in 0..2 {
        jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
        assert_eq!(s.config(&acc).unwrap()["categoryConsentMissing"], true);
    }
    assert_eq!(log.lock().unwrap().iter().filter(|r| r.path == "/token").count(), 1);
    s.create_category(&acc, "Work", "preset0", Some("old")).unwrap();
    let err = jobs::execute(&s, &acc, json!({"op":"categories-rename","body":{"id":"old","name":"Other"}})).unwrap_err();
    assert_eq!(err.to_string(), crate::categories::NEEDS_CONSENT);
    assert!(s.category_rename_migration(&acc).unwrap().is_none());
    assert_eq!(s.config(&acc).unwrap()["categoryConsentMissing"], true);
    jobs::execute(&s, &acc, json!({"op":"sync"})).unwrap();
    assert_eq!(s.config(&acc).unwrap()["categoryConsentMissing"], true);
    assert_eq!(outlook_account(&s, &url), acc);
    assert_ne!(s.config(&acc).unwrap()["categoryConsentMissing"], true);
}

#[test]
fn paused_event_patch_serializes_rename_and_dirty_edit_survives_until_ack() {
    use std::sync::{Arc, Barrier};
    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let (entered, resume) = (started.clone(), release.clone());
    let (url, _) = graph_fixture(move |method, path, _, body, _| match (method, path) {
        ("PATCH", "/v1.0/me/calendars/cal1/events/ev1") => {
            entered.wait();
            resume.wait();
            (200, json!({"id":"ev1","categories":body["categories"]}))
        }
        _ => graph_error(404, "Missing"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acc = outlook_account(&s, &url);
    s.create_category(&acc, "Bills", "preset0", Some("old")).unwrap();
    let stale = json!({"id":"ev1","calendarId":"cal1","categories":["Bills"],"subject":"Edited"});
    s.save_item(&acc, "calendar", stale.clone()).unwrap();
    std::thread::scope(|scope| {
        let patch = scope.spawn(|| {
            jobs::execute(&s, &acc, json!({"op":"event-categories","body":{"id":"ev1","type":"categorize","value":"VIP"}})).unwrap();
        });
        started.wait();
        let rename = scope.spawn(|| {
            s.rename_category(&acc, "old", "Finance", None, None).unwrap();
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !rename.is_finished() && s.categories(&acc).unwrap()[0].name == "Bills" && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        let blocked = !rename.is_finished();
        release.wait();
        patch.join().unwrap();
        rename.join().unwrap();
        assert!(blocked);
    });
    s.save_item(&acc, "calendar", stale.clone()).unwrap();
    let expected = json!(["Finance","VIP"]);
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], expected);
    let version = s.organizer_version(&acc, "calendar").unwrap();
    let key = &s.pending_calendar(&acc).unwrap()[0].0;
    assert!(s.calendar_pending(key).unwrap());
    s.ack_calendar(&acc, "ev1", key).unwrap();
    assert!(!s.calendar_pending(key).unwrap());
    assert_ne!(s.organizer_version(&acc, "calendar").unwrap(), version);
    s.cache_organizer(&acc, "calendar", &version, "ev1", Some(&stale)).unwrap();
    assert_eq!(s.record(&acc, "calendar", "ev1").unwrap()["categories"], expected);
}

#[test]
fn bridge_refetch_merges_latest_local_categories_without_bridge_key() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","provider":"proton"})).unwrap();
    s.merge_remote("a", "r", &json!({"folder":"Inbox","categories":["LABEL"]}), &[]).unwrap();
    let id = s.remote_id("a", "r").unwrap().unwrap();
    let fetched = json!({"folder":"Inbox","categories":["new"]});
    s.mail_action("a", &id, json!({"type":"categorize","value":"VIP"})).unwrap();
    s.merge_remote_labels("a", "r", &fetched, &[], &["label".to_owned()].into()).unwrap();
    assert_eq!(s.record("a", "Mail", &id).unwrap()["categories"], json!(["new","VIP"]));
}

#[test]
fn imap_cleaned_category_is_queued_and_reported_as_syncable() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","provider":"imap"})).unwrap();
    s.ingest("a", "m", json!({"folder":"Inbox","remote":"r"}), &[]).unwrap();
    let name = format!("{}Wo\x01rk  ", " ".repeat(300));
    let result = jobs::execute(&s, "a", json!({"op":"mail","id":"m","body":{"type":"categorize","value":name}})).unwrap();
    assert!(result["note"].is_null());
    assert_eq!(s.pending("a").unwrap()[0].1["action"]["value"], "Work");
}

#[test]
fn concurrent_calendar_drains_patch_each_pending_key_once() {
    let (url, log) = graph_fixture(|method, path, _, body, _| match (method, path) {
        ("PATCH", "/v1.0/me/calendars/cal1/events/ev1") => {
            std::thread::sleep(std::time::Duration::from_millis(60));
            (200, json!({"id":"ev1","categories":body["categories"]}))
        }
        _ => graph_error(404, "Missing"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acc = outlook_account(&s, &url);
    let config = s.config(&acc).unwrap();
    s.create_category(&acc, "Old", "preset0", Some("old")).unwrap();
    s.save_item(&acc, "calendar", json!({"id":"ev1","calendarId":"cal1","categories":["Old"]})).unwrap();
    s.rename_category(&acc, "old", "New", None, None).unwrap();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                start.wait();
                jobs::drain_calendar_queue(&s, &acc, &config).unwrap();
            });
        }
    });
    assert_eq!(writes(&log).len(), 1);
    assert!(s.pending_calendar(&acc).unwrap().is_empty());
}

#[test]
fn graph_case_delete_refusal_and_pre_request_expiry_leave_no_checkpoint() {
    for status in [400, 403, 422, 0] {
        let (url, log) = graph_fixture(move |method, path, _, _, _| match (method, path) {
            ("POST", "/token") => (200, json!({"access_token":"new","refresh_token":"fresh","expires_in":3600})),
            _ => graph_error(status, "Denied"),
        });
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let a = outlook_account(&s, &url);
        s.create_category(&a, "work", "preset0", Some("old")).unwrap();
        if status == 0 {
            s.merge_credentials(&a, &json!({"oauth":{}}), Some("r1")).unwrap();
        }
        let name = if matches!(status, 400 | 403) { "Work" } else { "Other" };
        let err = jobs::execute(&s, &a, json!({"op":"categories-rename","body":{"id":"old","name":name}})).unwrap_err();
        assert!(s.category_rename_migration(&a).unwrap().is_none());
        assert_eq!(s.categories(&a).unwrap()[0].id, "old");
        if status == 403 {
            assert_eq!(err.to_string(), crate::categories::NEEDS_CONSENT);
            assert_eq!(s.config(&a).unwrap()["categoryConsentMissing"], true);
        } else if status == 0 {
            assert!(err.to_string().contains("expired"));
            assert!(writes(&log).is_empty());
        } else {
            assert_eq!(writes(&log)[0].0, if status == 400 { "DELETE" } else { "POST" });
        }
    }
}

#[test]
fn graph_case_create_refusal_restores_original_or_confirms_exact_target() {
    for (status, exists) in [(400, false), (409, false), (409, true)] {
        let (url, log) = graph_fixture(move |method, path, _, body, _| match (method, path) {
            ("DELETE", "/v1.0/me/outlook/masterCategories/old") => (204, Value::Null),
            ("POST", _) if body["displayName"] == "Work" => graph_error(status, "Conflict"),
            ("GET", _) if exists => (200, json!({"value":[{"id":"found","displayName":"Work","color":"preset3"}]})),
            ("GET", _) => (200, json!({"value":[]})),
            ("POST", _) => (201, json!({"id":"restored","displayName":"work","color":"preset0"})),
            _ => graph_error(404, "Missing"),
        });
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let a = outlook_account(&s, &url);
        s.create_category(&a, "work", "preset0", Some("old")).unwrap();
        s.ingest(&a, "m", json!({"folder":"Inbox","categories":["work"]}), &[]).unwrap();
        s.save_item(&a, "calendar", json!({"id":"e","categories":["work"]})).unwrap();
        let result = jobs::execute(&s, &a, json!({"op":"categories-rename","body":{"id":"old","name":"Work","color":"preset3"}}));
        assert_eq!(result.is_ok(), exists);
        let master = s.categories(&a).unwrap().remove(0);
        assert_eq!(master.id, if exists { "found" } else { "restored" });
        assert_eq!(master.name, if exists { "Work" } else { "work" });
        if !exists {
            assert_eq!(writes(&log)[2].2, json!({"displayName":"work","color":"preset0"}));
            assert_eq!(master.color, "preset0");
        }
        for (kind, id) in [("Mail","m"), ("calendar","e")] {
            assert_eq!(s.record(&a, kind, id).unwrap()["categories"], json!([master.name]));
        }
        assert!(s.category_rename_migration(&a).unwrap().is_none());
    }
}

#[test]
fn graph_uncertain_creation_rejects_foreign_spelling_colour_and_empty_id() {
    for (id, name, color) in [("other","NEW","preset0"), ("other","New","preset1"), ("","New","preset0")] {
        let (url, log) = graph_fixture(move |method, _, _, _, _| match method {
            "GET" => (200, json!({"value":[{"id":id,"displayName":name,"color":color}]})),
            _ => graph_error(503, "Busy"),
        });
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let a = outlook_account(&s, &url);
        s.create_category(&a, "Old", "preset0", Some("old")).unwrap();
        let rename = |name, color| jobs::execute(&s, &a,
            json!({"op":"categories-rename","body":{"id":"old","name":name,"color":color}}));
        assert!(rename("New", "preset0").is_err());
        // A different action first settles the previous uncertain write.
        assert!(rename("NEW", "preset1").unwrap_err().to_string().contains("already exists"));
        assert!(s.category_rename_migration(&a).unwrap().is_none());
        assert_eq!(s.categories(&a).unwrap()[0].id, "old");
        assert_eq!(writes(&log).len(), 1);
    }
}

#[test]
fn successful_category_request_clears_cached_consent_after_failed_retry() {
    let (url, _) = graph_fixture(|method, _, _, _, _| match method {
        "GET" => (200, json!({"value":[]})),
        _ => graph_error(422, "Invalid"),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.merge_credentials(&a, &json!({"categoryConsentMissing":true}), Some("r1")).unwrap();
    assert!(jobs::execute(&s, &a, json!({"op":"categories-create","body":{"name":"New","color":"preset0"}})).is_err());
    assert_eq!(s.config(&a).unwrap()["categoryConsentMissing"], true);
    jobs::execute(&s, &a, json!({"op":"categories-sync"})).unwrap();
    assert_eq!(s.config(&a).unwrap()["categoryConsentMissing"], false);
}

#[test]
fn sync_behind_completed_cursors_rewrites_and_queues_mail_and_events() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, "http://127.0.0.1:1");
    s.create_category(&a, "Old", "preset0", Some("old")).unwrap();
    let mut m = crate::store::CategoryRenameMigration {
        old_id: "old".into(), old_name: "Old".into(), new_name: "New".into(), color: "preset0".into(),
        new_id: Some("new".into()), delete_attempted: false, restoring: false,
        remote_attempted: true, remote_created: true, remote_deleted: true, master_updated: false,
        messages_done: true, events_done: true, affected_messages: 0, cursor: None,
    };
    s.apply_rename_master_step(&a, &mut m).unwrap();
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    s.merge_remote(&a, "remote", &json!({"folder":"Inbox","categories":["Old"]}), &[]).unwrap();
    let version = s.organizer_version(&a, "calendar").unwrap();
    s.cache_organizer(&a, "calendar", &version, "e", Some(&json!({"id":"e","categories":["Old"]}))).unwrap();
    assert_eq!(jobs::execute(&s, &a, json!({"op":"continue-rename"})).unwrap()["done"], true);
    assert!(s.category_rename_migration(&a).unwrap().is_none());
    let mid = s.remote_id(&a, "remote").unwrap().unwrap();
    assert_eq!(s.record(&a, "Mail", &mid).unwrap()["categories"], json!(["New"]));
    assert_eq!(s.record(&a, "calendar", "e").unwrap()["categories"], json!(["New"]));
    assert_eq!(s.pending(&a).unwrap().len(), 2);
    assert_eq!(s.pending_calendar(&a).unwrap().len(), 1);
}

#[test]
fn rsvp_waits_for_event_edit_then_updates_the_latest_record() {
    let (url, log) = graph_fixture(|_, _, _, _, _| (202, Value::Null));
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.save_item(&a, "calendar", json!({"id":"e","subject":"Before"})).unwrap();
    let guard = s.lock_event(&a, "e");
    std::thread::scope(|scope| {
        let job = scope.spawn(|| {
            jobs::execute(&s, &a, json!({"op":"rsvp","body":{"event":"e","response":"accept"}}))
                .map_err(|e| e.to_string())
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while writes(&log).is_empty() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        let waiting = !job.is_finished();
        s.save_item(&a, "calendar", json!({"id":"e","subject":"After","categories":["New"]})).unwrap();
        drop(guard);
        job.join().unwrap().unwrap();
        assert!(waiting);
    });
    let event = s.record(&a, "calendar", "e").unwrap();
    assert_eq!(event["subject"], "After");
    assert_eq!(event["categories"], json!(["New"]));
    assert_eq!(event["responseStatus"]["response"], "accepted");
}

#[test]
fn graph_interrupted_restore_reuses_original_without_repeating_delete_or_create() {
    let restored = std::sync::atomic::AtomicBool::new(false);
    let (url, log) = graph_fixture(move |method, _, _, body, _| match method {
        "DELETE" => (204, Value::Null),
        "POST" if body["displayName"] == "Work" => graph_error(400, "Invalid"),
        "POST" => {
            restored.store(true, std::sync::atomic::Ordering::SeqCst);
            (0, Value::Null)
        }
        "GET" if restored.load(std::sync::atomic::Ordering::SeqCst) =>
            (200, json!({"value":[{"id":"restored","displayName":"work","color":"preset0"}]})),
        _ => (200, json!({"value":[]})),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.create_category(&a, "work", "preset0", Some("old")).unwrap();
    let rename = || jobs::execute(&s, &a, json!({"op":"categories-rename","body":{"id":"old","name":"Work"}}));
    assert!(rename().is_err());
    assert!(s.category_rename_migration(&a).unwrap().unwrap().restoring);
    assert!(rename().unwrap_err().to_string().contains("restored"));
    assert!(s.category_rename_migration(&a).unwrap().is_none());
    assert_eq!(s.categories(&a).unwrap()[0].id, "restored");
    assert_eq!(writes(&log).len(), 3);
}

#[test]
fn category_search_pages_label_results_and_follows_renames() {
    use crate::store::{PAGE, Scope};
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    s.save_config("a", &json!({"id":"a","provider":"imap"})).unwrap();
    s.create_category("a", "Tax prep", "preset0", Some("old")).unwrap();
    for n in 0..=PAGE {
        s.ingest("a", &format!("m{n}"), json!({"folder":"Inbox","subject":"Plans",
            "receivedDateTime":"2026-12-10T09:00:00Z","categories":["Tax prep","Work"]}), &[]).unwrap();
    }
    let scope = Scope::Label("Work".into());
    let filter = crate::search::parse(r#"category:"TAX PREP" subject:plans"#).unwrap();
    let first = s.search_mail("a", &scope, &filter, 0, &|| false).unwrap();
    assert_eq!(first.len(), PAGE + 1);
    let next = s.search_mail("a", &scope, &filter, first[PAGE - 1].cursor.as_ref().unwrap(), &|| false).unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].id, first[PAGE].id);
    assert!(next[0].categories.iter().any(|name| name == "Tax prep"));
    s.rename_category("a", "old", "Finance", None, None).unwrap();
    assert!(s.search_mail("a", &scope, &filter, 0, &|| false).unwrap().is_empty());
    let renamed = crate::search::parse("category:finance").unwrap();
    let results = s.search_mail("a", &Scope::Label("Finance".into()), &renamed, 0, &|| false).unwrap();
    assert_eq!(results.len(), PAGE + 1);
}

#[test]
fn terminal_graph_categories_release_mail_and_calendar_updates() {
    for status in [403, 404] {
        let (url, _) = graph_fixture(move |method, _, _, _, _| {
            if method == "GET" && status == 403 {
                return (200, json!({"categories":["Old"]}));
            }
            graph_error(status, "Denied")
        });
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let a = outlook_account(&s, &url);
        let config = s.config(&a).unwrap();
        s.create_category(&a, "Old", "preset0", Some("old")).unwrap();
        s.set_calendars(&a, &json!([{"id":"shared","canEdit":false}])).unwrap();
        for cal in ["shared", "work"] {
            s.save_item(&a, "calendar", json!({"id":cal,"calendarId":cal,"categories":["Old"]})).unwrap();
        }
        s.merge_remote(&a, "r", &json!({"folder":"Inbox","categories":["Old"]}), &[]).unwrap();
        let id = s.remote_id(&a, "r").unwrap().unwrap();
        s.rename_category(&a, "old", "New", None, None).unwrap();
        assert_eq!(s.pending(&a).unwrap().len(), 2);
        let calendar = s.pending_calendar(&a).unwrap();
        assert_eq!(calendar.len(), 1);
        assert_eq!(calendar[0].1["event"], "work");
        jobs::drain(&s, &a, &config).unwrap();
        jobs::drain_calendar_queue(&s, &a, &config).unwrap();
        assert!(s.pending(&a).unwrap().is_empty());
        assert!(s.pending_calendar(&a).unwrap().is_empty());
        s.merge_remote(&a, "r", &json!({"subject":"Updated"}), &[]).unwrap();
        assert_eq!(s.record(&a, "Mail", &id).unwrap()["subject"], "Updated");
        let version = s.organizer_version(&a, "calendar").unwrap();
        s.cache_organizer(&a, "calendar", &version, "work", Some(&json!({"id":"work","categories":[]}))).unwrap();
        assert_eq!(s.record(&a, "calendar", "work").unwrap()["categories"], json!([]));
    }
}

#[test]
fn over_limit_imap_rename_removes_old_keyword_and_keeps_local_target() {
    use crate::provider::mime::category_flag_checked;
    assert!(category_flag_checked(&"x".repeat(26)).is_some());
    let name = "x".repeat(27);
    assert!(category_flag_checked(&name).is_none());
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    s.save_config("a", &json!({"id":"a","provider":"imap"})).unwrap();
    s.create_category("a", "Old", "preset0", Some("old")).unwrap();
    s.merge_remote("a", "r", &json!({"folder":"INBOX","categories":["Old"]}), &[]).unwrap();
    let id = s.remote_id("a", "r").unwrap().unwrap();
    s.rename_category("a", "old", &name, None, None).unwrap();
    let queue = s.pending("a").unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].1["action"], json!({"type":"uncategorize","value":"Old"}));
    s.ack("a", &id, &queue[0].0, "r").unwrap();
    s.merge_remote("a", "r", &json!({"categories":[]}), &[]).unwrap();
    assert_eq!(s.record("a", "Mail", &id).unwrap()["categories"], json!([name]));
}

#[test]
fn missing_restore_source_releases_master_sync() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, "http://127.0.0.1:1");
    let mut m = case_checkpoint();
    m.remote_deleted = true;
    m.restoring = true;
    s.save_category_rename_migration(&a, &m).unwrap();
    let e = jobs::execute(&s, &a, json!({"op":"continue-rename"})).unwrap_err();
    assert_eq!(e.to_string(), "Category not found.");
    assert!(s.category_rename_migration(&a).unwrap().is_none());
}

pub(crate) fn case_checkpoint() -> crate::store::CategoryRenameMigration {
    crate::store::CategoryRenameMigration {
        old_id: "old".into(), old_name: "work".into(), new_name: "Work".into(), color: "preset3".into(),
        new_id: None, delete_attempted: false, restoring: false,
        remote_attempted: false, remote_created: false, remote_deleted: false, master_updated: false,
        messages_done: false, events_done: false, affected_messages: 0, cursor: None,
    }
}

#[test]
fn graph_case_rename_failure_and_restart_matrix() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    for (case, expected) in [
        ("pre-request", "work"), ("delete refused", "work"), ("delete uncertain", "Work"),
        ("post refused", "work"), ("post uncertain", "Work"), ("post never sent", "Work"),
        ("restore refused", "work"), ("foreign colour", "work"), ("foreign variant", "WORK"), ("restore race", "WORK"),
        ("before delete", "Work"), ("after delete intent", "Work"), ("after delete", "Work"),
        ("before post", "Work"), ("after post", "Work"), ("before master", "Work"),
        ("after master", "Work"), ("after mail", "Work"), ("after events", "Work"),
        ("before restore", "work"), ("after restore", "work"),
    ] {
        let reads = AtomicUsize::new(0);
        let (url, log) = graph_fixture(move |method, _, _, body, _| match method {
            "POST" if body["displayName"] == "Fresh" => (201, json!({"id":"fresh","displayName":"Fresh","color":"preset1"})),
            "DELETE" if case == "delete refused" => graph_error(400, "Denied"),
            "DELETE" if case == "delete uncertain" => (0, Value::Null),
            "DELETE" => (204, Value::Null),
            "POST" if body["displayName"] == "Work" => match case {
                "post refused" | "restore refused" | "foreign colour" | "foreign variant" | "restore race" => graph_error(409, "Conflict"),
                "post uncertain" => (0, Value::Null),
                _ => (201, json!({"id":"new","displayName":"Work","color":"preset3"})),
            },
            "POST" if matches!(case, "restore refused" | "restore race") => graph_error(409, "Conflict"),
            "POST" => (201, json!({"id":"restored","displayName":"work","color":"preset0"})),
            "GET" => {
                let n = reads.fetch_add(1, SeqCst);
                let cats = match case {
                    "after delete intent" => json!([{"id":"old","displayName":"work","color":"preset0"}]),
                    "after post" | "post uncertain" => json!([{"id":"new","displayName":"Work","color":"preset3"}]),
                    "after restore" => json!([{"id":"restored","displayName":"work","color":"preset0"}]),
                    "foreign colour" => json!([{"id":"other","displayName":"work","color":"preset5"}]),
                    "foreign variant" | "restore race" if case == "foreign variant" || n > 0 =>
                        json!([{"id":"other","displayName":"WORK","color":"preset5"}]),
                    "restore refused" if n > 0 => json!([{"id":"untouched","displayName":"Other","color":"preset1"}]),
                    _ => json!([]),
                };
                (200, json!({"value":cats}))
            }
            _ => graph_error(404, "Missing"),
        });
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let a = outlook_account(&s, &url);
        let config = s.config(&a).unwrap();
        s.create_category(&a, "work", "preset0", Some("old")).unwrap();
        s.ingest(&a, "m", json!({"folder":"Inbox","categories":["work"]}), &[]).unwrap();
        s.save_item(&a, "calendar", json!({"id":"e","categories":["work"]})).unwrap();
        let mut m = case_checkpoint();
        m.delete_attempted = matches!(case, "after delete intent" | "after delete" | "before post" | "after post"
            | "post never sent" | "before master" | "after master" | "after mail" | "after events" | "before restore" | "after restore");
        m.remote_deleted = m.delete_attempted && !matches!(case, "after delete intent" | "after delete");
        m.remote_attempted = m.remote_deleted && !matches!(case, "before post" | "post never sent");
        m.restoring = matches!(case, "before restore" | "after restore");
        if matches!(case, "before master" | "after master" | "after mail" | "after events") {
            m.remote_created = true;
            m.new_id = Some("new".into());
        }
        s.save_category_rename_migration(&a, &m).unwrap();
        if m.remote_created && case != "before master" {
            s.apply_rename_master_step(&a, &mut m).unwrap();
            if matches!(case, "after mail" | "after events") {
                s.apply_rename_batches(&a, &mut m, 50, 1).unwrap();
                assert!(m.messages_done);
                if case == "after events" {
                    s.apply_rename_batches(&a, &mut m, 50, 1).unwrap();
                    assert!(m.events_done);
                    s.save_category_rename_migration(&a, &m).unwrap();
                }
            }
        }
        if case == "post never sent" {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let mut offline = config.clone();
            offline["testEnv"]["graph"] = json!(format!("http://{}/v1.0", listener.local_addr().unwrap()));
            drop(listener);
            s.save_config(&a, &offline).unwrap();
        } else if case == "pre-request" {
            s.merge_credentials(&a, &json!({"oauth":{}}), Some("r1")).unwrap();
        }
        drop(s);
        let s = Store::open(dir.path()).unwrap();
        let run = || jobs::execute(&s, &a, json!({"op":"continue-rename"}));
        let result = run();
        if matches!(case, "pre-request" | "post never sent") {
            assert!(result.is_err());
            assert!(writes(&log).is_empty());
            s.save_config(&a, &config).unwrap();
        }
        if matches!(case, "delete uncertain" | "post uncertain" | "post never sent") {
            let saved = s.category_rename_migration(&a).unwrap().unwrap();
            assert!(!saved.restoring);
            assert_eq!(saved.remote_attempted, case == "post uncertain");
            run().unwrap();
        }
        if expected == "WORK" || case == "foreign colour" {
            assert!(result.unwrap_err().to_string().contains("server copy"));
        }
        assert!(s.category_rename_migration(&a).unwrap().is_none(), "{case}");
        let list = s.categories(&a).unwrap();
        assert_eq!(list.len(), 1, "{case}");
        if case == "restore refused" {
            // Graph removed the master. Keep the orphaned labels available for recreation.
            assert_eq!(list[0].id, "untouched");
            s.create_category(&a, "work", "preset0", Some("recreated")).unwrap();
        } else {
            assert_eq!(list[0].name, expected, "{case}");
            assert_eq!(list[0].color, match expected { _ if case == "foreign colour" => "preset5", "WORK" => "preset5", "Work" => "preset3", _ => "preset0" }, "{case}");
        }
        for (kind, id) in [("Mail", "m"), ("calendar", "e")] {
            assert_eq!(s.record(&a, kind, id).unwrap()["categories"], json!([expected]), "{case}");
        }
        assert!(writes(&log).iter().filter(|w| w.0 == "DELETE").count() <= 1, "{case}");
        if matches!(case, "foreign variant" | "post never sent" | "post uncertain") {
            assert_eq!(writes(&log).iter().filter(|w| w.0 == "POST").count(), 1, "{case}");
        }
        jobs::execute(&s, &a, json!({"op":"categories-create","body":{"name":"Fresh","color":"preset1"}})).unwrap();
        assert!(s.categories(&a).unwrap().iter().any(|c| c.id == "fresh"), "{case}");
    }
}

#[test]
fn local_pre_master_restart_and_empty_calendar_fence() {
    for op in ["continue-rename", "categories-rename"] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let a = crate::calendar::LOCAL;
        s.create_category(a, "work", "preset0", Some("old")).unwrap();
        s.save_category_rename_migration(a, &case_checkpoint()).unwrap();
        let version = s.organizer_version(a, "calendar").unwrap();
        jobs::execute(&s, a, json!({"op":op,"body":{"id":"old","name":"Next"}})).unwrap();
        assert!(s.category_rename_migration(a).unwrap().is_none());
        assert_eq!(s.categories(a).unwrap()[0].name, if op == "continue-rename" { "Work" } else { "Next" });
        s.cache_organizer(a, "calendar", &version, "late", Some(&json!({"id":"late","categories":["work"]}))).unwrap();
        assert!(s.record_if_present(a, "calendar", "late").unwrap().is_none());
    }
}

#[test]
fn active_rename_skips_unchanged_sync_writes() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, "http://127.0.0.1:1");
    s.create_category(&a, "work", "preset0", Some("old")).unwrap();
    s.apply_rename_master_step(&a, &mut case_checkpoint()).unwrap();
    let v = s.organizer_version(&a, "calendar").unwrap();
    let sync = || {
        s.merge_remote(&a, "r", &json!({"folder":"Inbox","categories":["Other"]}), &[]).unwrap();
        s.cache_organizer(&a, "calendar", &v, "e", Some(&json!({"id":"e","categories":["Other"]}))).unwrap();
    };
    sync();
    let before = s.revision.load(std::sync::atomic::Ordering::Acquire);
    sync();
    assert_eq!(before, s.revision.load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn case_rename_reapplies_target_after_case_insensitive_removal() {
    for provider in ["imap", "outlook"] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.save_config("a", &json!({"id":"a","provider":provider,"email":"a@example.test"})).unwrap();
        s.create_category("a", "urgent", "preset0", Some("old")).unwrap();
        s.ingest("a", "m", json!({"folder":"Inbox","categories":["urgent","Urgent"]}), &[]).unwrap();
        s.rename_category("a", "old", "Urgent", None, None).unwrap();
        let queue = s.pending("a").unwrap();
        assert_eq!(queue.len(), 2, "{provider}");
        assert_eq!(queue[0].1["action"], json!({"type":"uncategorize","value":"urgent"}));
        assert_eq!(queue[1].1["action"], json!({"type":"categorize","value":"Urgent"}));
        assert_eq!(s.record("a", "Mail", "m").unwrap()["categories"], json!(["Urgent"]));
    }
}

#[test]
fn consent_after_delete_pauses_until_reconnect_then_creates_intended_name() {
    let (url, log) = graph_fixture(|method, path, _, _, _| match (method, path) {
        ("POST", "/token") => (200, json!({"access_token":"new","refresh_token":"fresh","expires_in":3600})),
        _ => graph_error(403, "Denied"),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.create_category(&a, "work", "preset0", Some("old")).unwrap();
    let mut m = case_checkpoint();
    m.remote_deleted = true;
    s.save_category_rename_migration(&a, &m).unwrap();
    let run = || jobs::execute(&s, &a, json!({"op":"continue-rename"}));
    assert_eq!(run().unwrap_err().to_string(), crate::categories::NEEDS_CONSENT);
    let saved = s.category_rename_migration(&a).unwrap().unwrap();
    assert!(!saved.restoring && !saved.remote_attempted);
    let count = writes(&log).len();
    assert_eq!(run().unwrap_err().to_string(), crate::categories::NEEDS_CONSENT);
    assert_eq!(writes(&log).len(), count);
    let (fresh, requests) = graph_fixture(|_, _, _, _, _| {
        (201, json!({"id":"new","displayName":"Work","color":"preset3"}))
    });
    assert_eq!(outlook_account(&s, &fresh), a);
    assert_eq!(run().unwrap()["done"], true);
    assert_eq!(writes(&requests)[0].2["displayName"], "Work");
    assert_eq!(s.categories(&a).unwrap()[0].name, "Work");
}
