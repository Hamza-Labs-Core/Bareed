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

/// A loopback Graph mailbox with an Inbox and an Archive. `inbox` and
/// `archive` list what each folder's first delta round returns; `later`
/// gives each later round's items by folder ID. `message` answers GET,
/// PATCH and POST .../move for one message ID: (status, body).
fn graph_mailbox(
    inbox: Vec<Value>,
    later: impl Fn(&str) -> Vec<Value> + Send + Sync + 'static,
    message: impl Fn(&str, &str, &str, &Value) -> (u16, Value) + Send + Sync + 'static,
) -> (String, Log) {
    graph_fixture(move |method, path, query, body, base| {
        let folder = |id: &str, name: &str| json!({"id":id,"displayName":name,"childFolderCount":0});
        match (method, path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
            ("GET", "/v1.0/me/mailFolders/archive") => (200, json!({"id":"archive-id"})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => graph_error(404, "ErrorFolderNotFound"),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[folder("inbox-id", "Inbox"), folder("archive-id", "Archive")]})),
            ("GET", p) if p.ends_with("/messages/delta") => {
                let fid = p.split('/').nth(4).unwrap();
                let value = if fid == "inbox-id" { inbox.clone() } else { vec![] };
                (200, json!({"value":value,"@odata.deltaLink":format!("{base}/v1.0/cursor/{fid}")}))
            }
            ("GET", p) if p.starts_with("/v1.0/cursor/") => {
                (200, json!({"value":later(p.rsplit('/').next().unwrap()),"@odata.deltaLink":format!("{base}{p}")}))
            }
            (m, p) if p.starts_with("/v1.0/me/messages/") => message(m, p.split('/').nth(4).unwrap(), query, body),
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    })
}
fn graph_mail(id: &str) -> Value {
    json!({"id":id,"subject":format!("Message {id}"),"isRead":false,"flag":{"flagStatus":"notFlagged"},
        "categories":[],"receivedDateTime":"2026-12-10T09:00:00Z","from":{"emailAddress":{"address":"a@example.test"}},
        "body":{"contentType":"text","content":"Hello"}})
}

#[test]
fn outlook_a_message_deleted_while_its_move_waited_is_deleted_here_not_restored() {
    use std::sync::{atomic::{AtomicBool, Ordering::SeqCst}, Arc};
    let (deleted, busy) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (d1, d2, b2) = (deleted.clone(), deleted.clone(), busy.clone());
    let (url, log) = graph_mailbox(
        vec![graph_mail("m1"), graph_mail("m2")],
        move |fid| if fid == "inbox-id" && d1.load(SeqCst) { vec![json!({"id":"m1","@removed":{"reason":"deleted"}})] } else { vec![] },
        move |method, id, _, _| match (method, id) {
            (_, "m1") if b2.load(SeqCst) => graph_error(503, "ServiceUnavailable"),
            (_, "m1") if d2.load(SeqCst) => graph_error(404, "ErrorItemNotFound"),
            ("GET", _) => (200, json!({"id":id,"parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[]})),
            // Microsoft won't take m2 where it was asked to go.
            ("POST", "m2") => graph_error(400, "ErrorInvalidRequest"),
            _ => (200, json!({"id":id})),
        },
    );
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    let (m1, m2) = (s.remote_id(&id, "m1").unwrap().unwrap(), s.remote_id(&id, "m2").unwrap().unwrap());
    s.mail_action(&id, &m1, json!({"type":"move","value":"archive-id"})).unwrap();
    s.mail_action(&id, &m2, json!({"type":"move","value":"archive-id"})).unwrap();
    s.mail_action(&id, &m2, json!({"type":"flag"})).unwrap();
    // Microsoft is busy for m1; meanwhile another client deletes it, and
    // the sync that hears of it can't apply that yet.
    busy.store(true, SeqCst);
    deleted.store(true, SeqCst);
    let e = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(e.starts_with("The server refused to move a message to Archive: Microsoft Graph returned HTTP 400. ErrorInvalidRequest. It's in Inbox."), "{e}");
    assert!(e.contains("HTTP 503"), "{e}");
    // m2 stays in the inbox where Microsoft has it, flagged as asked.
    let r2 = s.record(&id, "Mail", &m2).unwrap();
    assert_eq!((val(&r2, "/folder"), r2["flagged"].clone()), ("inbox-id".to_owned(), json!(true)));
    assert!(writes(&log).contains(&("PATCH".to_owned(), "/v1.0/me/messages/m2".to_owned(), json!({"flag":{"flagStatus":"flagged"}}))));
    assert_eq!(val(&s.record(&id, "Mail", &m1).unwrap(), "/folder"), "archive-id", "still waiting");
    assert_eq!(s.rechecks(&id).unwrap(), [m1.clone()]);

    busy.store(false, SeqCst);
    let e = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert_eq!(e, "A message you moved to Archive was deleted on the server first.");
    // Gone here too: not put back in the inbox as a copy nothing will ever remove.
    assert!(s.record(&id, "Mail", &m1).is_err());
    assert_eq!(s.remote_id(&id, "m1").unwrap(), None);
    assert!(s.pending(&id).unwrap().is_empty());
    assert!(s.rechecks(&id).unwrap().is_empty());
    let shown = |folder: &str| s.mail(&id, folder, "", 0, false, false, &|| false).unwrap().len();
    assert_eq!((shown("inbox-id"), shown("archive-id")), (1, 0));
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    assert_eq!((shown("inbox-id"), shown("archive-id")), (1, 0));
}

#[test]
fn outlook_a_removal_heard_while_changes_wait_is_settled_once_they_are_through() {
    use std::sync::{atomic::{AtomicBool, Ordering::SeqCst}, Arc};
    let (changed, failing) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (c1, c2, f2) = (changed.clone(), changed.clone(), failing.clone());
    let (url, _log) = graph_mailbox(
        vec![graph_mail("m1"), graph_mail("m2")],
        move |fid| match (fid, c1.load(SeqCst)) {
            // Another client moves m1 to Archive and deletes m2.
            ("inbox-id", true) => vec![json!({"id":"m1","@removed":{"reason":"changed"}}), json!({"id":"m2","@removed":{"reason":"deleted"}})],
            ("archive-id", true) => {
                let mut m = graph_mail("m1");
                m["isRead"] = json!(true);
                vec![m]
            }
            _ => vec![],
        },
        move |method, id, _, _| match (method, id) {
            ("PATCH", _) if f2.load(SeqCst) => graph_error(500, "ErrorInternalServerError"),
            // Microsoft still takes a change of m2 for a moment after deleting it.
            ("PATCH", _) => (200, json!({"id":id})),
            ("GET", "m1") if c2.load(SeqCst) => (200, json!({"id":"m1","parentFolderId":"archive-id","isRead":true,"flag":{"flagStatus":"notFlagged"},"categories":[]})),
            ("GET", "m2") if c2.load(SeqCst) => graph_error(404, "ErrorItemNotFound"),
            ("GET", _) => (200, json!({"id":id,"parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[]})),
            _ => graph_error(400, "BadRequest"),
        },
    );
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    let (m1, m2) = (s.remote_id(&id, "m1").unwrap().unwrap(), s.remote_id(&id, "m2").unwrap().unwrap());
    s.mail_action(&id, &m1, json!({"type":"mark read"})).unwrap();
    s.mail_action(&id, &m2, json!({"type":"flag"})).unwrap();
    failing.store(true, SeqCst);
    changed.store(true, SeqCst);
    let e = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(e.contains("HTTP 500"), "{e}");
    // Both removals came while their changes waited: noted, not lost.
    let mut marked = s.rechecks(&id).unwrap();
    marked.sort();
    let mut both = vec![m1.clone(), m2.clone()];
    both.sort();
    assert_eq!(marked, both);
    assert_eq!(val(&s.record(&id, "Mail", &m1).unwrap(), "/folder"), "inbox-id");

    failing.store(false, SeqCst);
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    let r1 = s.record(&id, "Mail", &m1).unwrap();
    assert_eq!((val(&r1, "/folder"), r1["isRead"].clone()), ("archive-id".to_owned(), json!(true)));
    assert!(s.record(&id, "Mail", &m2).is_err(), "the deletion applies once the change is through");
    assert!(s.pending(&id).unwrap().is_empty());
    assert!(s.rechecks(&id).unwrap().is_empty());
    let shown = |folder: &str| s.mail(&id, folder, "", 0, false, false, &|| false).unwrap().len();
    assert_eq!((shown("inbox-id"), shown("archive-id")), (0, 1));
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
    let queues = WorkQueues { local, provider };
    let submit = |account: &str, op: &str| queues.submit(Work {
        account: account.into(), view: u64::MAX, form: u64::MAX,
        request: json!({"op":op}), _files: vec![],
    }, true);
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

/// An IMAP account with an inbox, an archive and a Junk folder, and no server.
fn junk_account(s: &Store) -> String {
    s.connect_account(json!({"provider":"imap","email":"me@example.test","imapHost":"imap.example.test","imapPort":993,"username":"me",
        "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"},{"id":"Archive","name":"Archive","role":"archive"},
                   {"id":"Spam","name":"Spam","role":"junk"}]}))
        .unwrap()
}
fn from(address: &str, subject: &str) -> Value {
    let mut m = mail(subject);
    m["folder"] = json!("INBOX");
    m["from"] = json!({"emailAddress":{"name":"Sender","address":address}});
    m
}
fn folder_of(s: &Store, account: &str, remote: &str) -> String {
    val(&s.record(account, "Mail", &s.remote_id(account, remote).unwrap().unwrap()).unwrap(), "/folder")
}

#[test]
fn blocked_senders_new_inbox_mail_goes_to_junk_and_safe_senders_never_does() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    let senders = crate::junk::Senders {
        blocked: vec!["spammer@bad.test".into(), "@bad.test".into(), "pal@friends.test".into()],
        safe: vec!["boss@bad.test".into(), "pal@friends.test".into()],
    };
    s.set_junk_senders(&id, &senders).unwrap();
    // A rule that would put a safe sender's mail in Junk, and one that files a blocked sender's.
    let rules = [
        json!({"enabled":true,"conditions":[{"field":"sender","op":"equals","value":"pal@friends.test"}],"actions":[{"type":"move","value":"Spam"}]}),
        json!({"enabled":true,"conditions":[{"field":"sender","op":"equals","value":"spammer@bad.test"}],"actions":[{"type":"move","value":"Archive"},{"type":"flag"}]}),
    ];
    let junk = s.junk_folder(&id).unwrap();
    assert_eq!(junk.as_deref(), Some("Spam"));
    for (remote, address) in [("r1", "Spammer@Bad.test"), ("r2", "boss@bad.test"), ("r3", "pal@friends.test"), ("r4", "news@mail.bad.test"), ("r5", "a@ok.test")] {
        s.merge_incoming(&id, remote, &from(address, remote), &rules, junk.as_deref()).unwrap();
    }
    assert_eq!(folder_of(&s, &id, "r1"), "Spam", "blocked wins over the rule's move, which still ran");
    assert_eq!(s.record(&id, "Mail", &s.remote_id(&id, "r1").unwrap().unwrap()).unwrap()["flagged"], true);
    assert_eq!(folder_of(&s, &id, "r2"), "INBOX", "a safe address in a blocked domain stays");
    assert_eq!(folder_of(&s, &id, "r3"), "INBOX", "safe beats blocked and the rule's move to Junk");
    assert_eq!(folder_of(&s, &id, "r4"), "Spam", "a blocked domain covers subdomains");
    assert_eq!(folder_of(&s, &id, "r5"), "INBOX");
    // Each move waits in the change queue for the server, ready to create a missing Junk folder.
    let moves: Vec<Value> = s.pending(&id).unwrap().into_iter().map(|p| p.1["action"].clone()).filter(|a| a["value"] == "Spam").collect();
    assert_eq!(moves, [crate::junk::move_to("Spam", None), crate::junk::move_to("Spam", None)]);
    // Mail already stored is never moved again by a later sync.
    s.set_junk_senders(&id, &crate::junk::Senders { blocked: vec!["a@ok.test".into()], safe: vec![] }).unwrap();
    s.merge_incoming(&id, "r5", &from("a@ok.test", "edited"), &rules, junk.as_deref()).unwrap();
    assert_eq!(folder_of(&s, &id, "r5"), "INBOX");
    // Running the rules by hand never moves a safe sender's mail to Junk either.
    s.set_junk_senders(&id, &senders).unwrap();
    jobs::execute(&s, &id, json!({"op":"rule","body":{"name":"Pal to junk","enabled":true,
        "conditions":[{"field":"sender","op":"equals","value":"pal@friends.test"}],"actions":[{"type":"move","value":"Spam"}]}})).unwrap();
    s.run_rules(&id, "INBOX").unwrap();
    assert_eq!(folder_of(&s, &id, "r3"), "INBOX");
}

#[test]
fn sender_lists_persist_encrypted_and_go_with_the_account() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    let saved = jobs::execute(&s, &id, json!({"op":"junk-senders","body":{"blocked":"Ads@Shop.test, @spam.test, nonsense","safe":"mom@family.test; ads@shop.test"}}))
        .unwrap();
    let expected = crate::junk::Senders { blocked: vec!["@spam.test".into()], safe: vec!["mom@family.test".into(), "ads@shop.test".into()] };
    assert_eq!(saved["junk"], serde_json::to_value(&expected).unwrap());
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.junk_senders(&id).unwrap(), expected);
    assert_eq!(s.accounts().unwrap().iter().find(|a| a.id == id).unwrap().junk, expected);
    // Encrypted like every other setting: the address is nowhere in the files.
    drop(s);
    for entry in walk(tmp.path()) {
        let bytes = std::fs::read(&entry).unwrap();
        assert!(!bytes.windows(15).any(|w| w == b"mom@family.test"), "{}", entry.display());
    }
    let s = Store::open(tmp.path()).unwrap();
    jobs::execute(&s, &id, json!({"op":"remove-account"})).unwrap();
    assert_eq!(s.junk_senders(&id).unwrap(), crate::junk::Senders::default());
    assert!(s.set_junk_senders(&id, &expected).is_err(), "a removed mailbox gets no lists back");
}

#[test]
fn block_sender_moves_their_mail_to_junk_and_never_block_brings_it_back() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    for (remote, address, folder) in [("r1", "spam@x.test", "INBOX"), ("r2", "SPAM@x.test", "INBOX"), ("r3", "spam@x.test", "Archive"), ("r4", "other@x.test", "INBOX")] {
        let mut m = from(address, remote);
        m["folder"] = json!(folder);
        s.merge_remote(&id, remote, &m, &[]).unwrap();
    }
    let done = jobs::execute(&s, &id, json!({"op":"sender","body":{"address":"spam@x.test","list":"blocked","folder":"INBOX",
        "messages":[s.remote_id(&id, "r1").unwrap()]}})).unwrap();
    assert_eq!(val(&done, "/status"), "Blocked spam@x.test and moved 2 messages to Junk.");
    assert_eq!(done["junk"]["blocked"], json!(["spam@x.test"]));
    assert_eq!((folder_of(&s, &id, "r1"), folder_of(&s, &id, "r2")), ("Spam".to_owned(), "Spam".to_owned()));
    assert_eq!(folder_of(&s, &id, "r3"), "Archive", "only the inbox and the folder shown");
    assert_eq!(folder_of(&s, &id, "r4"), "INBOX");
    assert_eq!(s.pending(&id).unwrap().len(), 2);

    let r1 = s.remote_id(&id, "r1").unwrap().unwrap();
    let done = jobs::execute(&s, &id, json!({"op":"sender","body":{"address":"spam@x.test","list":"safe","folder":"Spam","messages":[r1]}})).unwrap();
    assert_eq!(done["junk"], json!({"blocked":[],"safe":["spam@x.test"]}));
    assert_eq!(folder_of(&s, &id, "r1"), "INBOX");
    assert_eq!(folder_of(&s, &id, "r2"), "Spam", "only the messages acted on move back");
    let last = s.pending(&id).unwrap().pop().unwrap().1;
    assert_eq!(last["action"], json!({"type":"move","value":"INBOX"}));
    assert!(jobs::execute(&s, &id, json!({"op":"sender","body":{"address":"","list":"blocked"}})).is_err());
    assert!(jobs::execute(&s, &id, json!({"op":"sender","body":{"address":"a@x.test","list":"other"}})).is_err());
}

#[test]
fn every_account_shows_a_junk_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let id = s
        .connect_account(json!({"provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}]}))
        .unwrap();
    let accounts = s.accounts().unwrap();
    let junk = |account: &str| accounts.iter().find(|a| a.id == account).unwrap().folders.iter().find(|f| f.2 == "junk").cloned();
    assert_eq!(junk(&id), Some(("junkemail".into(), "Junk Email".into(), "junk".into())), "Graph's well-known name");
    assert_eq!(junk("sample"), Some(("Junk".into(), "Junk".into(), "junk".into())));
    // A sync's folder list keeps the provider's own Junk folder, or maps one.
    s.change_folders(&id, Some(&json!([{"id":"inbox-id","name":"Inbox","role":"inbox"},{"id":"junk-id","name":"Junk Email","role":"junk"}])), None)
        .unwrap();
    assert_eq!(s.junk_folder(&id).unwrap().as_deref(), Some("junk-id"));
    s.change_folders(&id, Some(&json!([{"id":"inbox-id","name":"Inbox","role":"inbox"}])), None).unwrap();
    assert_eq!(s.junk_folder(&id).unwrap().as_deref(), Some("junkemail"));
}

#[test]
fn bridge_sync_moves_a_blocked_senders_mail_to_junk_and_creates_it_on_the_server() {
    use crate::provider::fixtures;
    let cert = fixtures::cert();
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState::default()));
    let port = fixtures::imap(cert.server.clone(), server.clone());
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let config = json!({"provider":"proton","email":"fixture@example.test","username":"x","password":"fixture","imapHost":"127.0.0.1","imapPort":port,
        "smtpHost":"127.0.0.1","smtpPort":1025,"smtpTls":"STARTTLS","imapTls":"STARTTLS","certificate":cert.pem,"folders":[]});
    let id = store.connect_account(config).unwrap();
    jobs::execute(&store, &id, json!({"op":"junk-senders","body":{"blocked":"bills@example.test","safe":""}})).unwrap();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    // The server has no Junk folder: Bareed maps one and files the message there.
    assert_eq!(store.junk_folder(&id).unwrap().as_deref(), Some("Junk"));
    let invoice = store.remote_id(&id, &crate::provider::imap::remote_key("INBOX", 42, 7)).unwrap().unwrap();
    assert_eq!(val(&store.record(&id, "Mail", &invoice).unwrap(), "/folder"), "Junk");
    assert!(store.mail(&id, "INBOX", "", 0, false, false, &|| false).unwrap().is_empty());
    assert!(server.lock().unwrap().created.is_empty(), "nothing on the server changes until the queue runs");
    // The next sync replays the move through the change queue, creating Junk first.
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(server.lock().unwrap().created, ["Junk"]);
    assert_eq!(server.lock().unwrap().moved_to.as_deref(), Some("Junk"));
    // The fixture keeps listing the message in INBOX, as if a server rule
    // had moved it back: Bareed filed it once and leaves it there now.
    assert_eq!(store.mail(&id, "INBOX", "", 0, false, false, &|| false).unwrap().len(), 1);
    assert!(store.pending(&id).unwrap().is_empty());
    server.lock().unwrap().moved_to = None;
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(store.mail(&id, "INBOX", "", 0, false, false, &|| false).unwrap().len(), 1);
    assert!(store.pending(&id).unwrap().is_empty());
    assert_eq!(server.lock().unwrap().moved_to, None, "no move loop");
}

/// A Bridge fixture account, synced once: its invoice is in INBOX.
fn fixture_account(server: &std::sync::Arc<std::sync::Mutex<crate::provider::fixtures::ImapState>>) -> (tempfile::TempDir, Store, String, String) {
    use crate::provider::fixtures;
    let cert = fixtures::cert();
    let port = fixtures::imap(cert.server.clone(), server.clone());
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let config = json!({"provider":"proton","email":"fixture@example.test","username":"x","password":"fixture","imapHost":"127.0.0.1","imapPort":port,
        "smtpHost":"127.0.0.1","smtpPort":1025,"smtpTls":"STARTTLS","imapTls":"STARTTLS","certificate":cert.pem,"folders":[]});
    let id = store.connect_account(config).unwrap();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    let invoice = store.remote_id(&id, &crate::provider::imap::remote_key("INBOX", 42, 7)).unwrap().unwrap();
    (tmp, store, id, invoice)
}

#[test]
fn any_move_to_a_junk_folder_the_server_lacks_creates_it_in_the_personal_namespace() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        namespace: Some(("INBOX.".into(), ".".into())),
        ..Default::default()
    }));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    // The name the server's namespace calls for is kept with the account.
    assert_eq!(store.junk_folder(&id).unwrap().as_deref(), Some("INBOX.Junk"));
    drop(store);
    let store = Store::open(_tmp.path()).unwrap();
    assert_eq!(store.junk_folder(&id).unwrap().as_deref(), Some("INBOX.Junk"));
    // An ordinary Move there (not the Junk command) also gets it created.
    store.mail_action(&id, &invoice, json!({"type":"move","value":"INBOX.Junk"})).unwrap();
    assert_eq!(store.pending(&id).unwrap()[0].1["action"], json!({"type":"move","value":"INBOX.Junk"}));
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(server.lock().unwrap().created, ["INBOX.Junk"]);
    assert_eq!(server.lock().unwrap().moved_to.as_deref(), Some("INBOX.Junk"));
    assert_eq!(store.junk_folder(&id).unwrap().as_deref(), Some("INBOX.Junk"), "now a real folder of that name");
    assert!(store.pending(&id).unwrap().is_empty());
}

#[test]
fn a_move_the_server_refuses_is_filed_where_the_server_has_it_and_blocks_no_later_change() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState { refuse_create: true, ..Default::default() }));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    assert_eq!(store.junk_folder(&id).unwrap().as_deref(), Some("Junk"));
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Junk"})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"mark read"})).unwrap();
    assert_eq!(val(&store.record(&id, "Mail", &invoice).unwrap(), "/folder"), "Junk");
    let e = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert_eq!(e, "The server refused to move a message to Junk: [CANNOT] Mailbox can't be created. It's in INBOX.");
    // Where the server has it, out of the queue; the next change went through.
    let msg = store.record(&id, "Mail", &invoice).unwrap();
    assert_eq!((val(&msg, "/folder"), msg["isRead"].clone()), ("INBOX".to_owned(), json!(true)));
    assert!(store.pending(&id).unwrap().is_empty());
    assert!(store.rechecks(&id).unwrap().is_empty());
    assert!(server.lock().unwrap().seen);
    assert_eq!(server.lock().unwrap().moved_to, None);
    assert_eq!(store.mail(&id, "INBOX", "", 0, false, false, &|| false).unwrap().len(), 1);
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
}

/// The fixture account's invoice, as Bareed has it: (folder, read, remote).
fn invoice_state(store: &Store, id: &str, invoice: &str) -> (String, Value, String) {
    let m = store.record(id, "Mail", invoice).unwrap();
    (val(&m, "/folder"), m["isRead"].clone(), val(&m, "/remote"))
}

#[test]
fn passing_imap_refusals_keep_a_move_queued_until_it_goes_through() {
    let replies = ["NO [INUSE] Mailbox in use", "NO [LIMIT] Too many", "NO [OVERQUOTA] Quota exceeded", "NO [UNAVAILABLE] Try later", "NO [SERVERBUG] Oops", "NO Server busy"];
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        move_replies: replies.iter().map(|r| r.to_string()).collect(),
        relocate: true,
        ..Default::default()
    }));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    for reply in replies {
        let e = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
        assert_eq!(e, reply.split_once(' ').unwrap().1);
        // Still queued and still shown where the user put it.
        assert_eq!(store.pending(&id).unwrap().len(), 1, "{reply}");
        assert_eq!(invoice_state(&store, &id, &invoice).0, "Archive");
    }
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(server.lock().unwrap().moves.len(), replies.len() + 1);
    assert_eq!(invoice_state(&store, &id, &invoice), ("Archive".into(), json!(false), r#"["Archive",99,12]"#.into()));
    assert!(store.pending(&id).unwrap().is_empty());
    assert!(store.rechecks(&id).unwrap().is_empty());
    assert_eq!(store.mail(&id, "Archive", "", 0, false, false, &|| false).unwrap().len(), 1);
    assert!(store.mail(&id, "INBOX", "", 0, false, false, &|| false).unwrap().is_empty());
}

#[test]
fn final_imap_refusals_file_the_message_where_the_server_has_it() {
    for reply in ["NO [NONEXISTENT] No such mailbox", "NO [NOPERM] Not allowed", "BAD Invalid arguments"] {
        let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
            move_replies: [reply.to_owned()].into(),
            ..Default::default()
        }));
        let (_tmp, store, id, invoice) = fixture_account(&server);
        store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
        store.mail_action(&id, &invoice, json!({"type":"mark read"})).unwrap();
        let e = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
        let said = reply.split_once(' ').unwrap().1;
        assert_eq!(e, format!("The server refused to move a message to Archive: {said}. It's in INBOX."));
        assert_eq!(invoice_state(&store, &id, &invoice), ("INBOX".into(), json!(true), crate::provider::imap::remote_key("INBOX", 42, 7)));
        assert!(server.lock().unwrap().seen, "the read change still went through");
        assert!(store.pending(&id).unwrap().is_empty());
        jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
        assert_eq!(server.lock().unwrap().moves, ["Archive"], "never sent again");
    }
}

#[test]
fn refused_chained_moves_end_where_the_server_has_the_message() {
    // Offline, Inbox to Archive, then Archive to Junk; chained moves coalesce
    // to the final destination (Junk). When the server refuses that move, the
    // message stays in INBOX and the read change still goes through.
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        move_replies: ["NO [NOPERM] Not allowed".to_owned()].into(),
        listed: vec![r#"(\HasNoChildren \Junk) "/" "Junk""#.into()],
        ..Default::default()
    }));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Junk"})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"mark read"})).unwrap();
    let e = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert_eq!(e, "The server refused to move a message to Junk: [NOPERM] Not allowed. It's in INBOX.");
    assert_eq!(server.lock().unwrap().moves, ["Junk"]);
    assert_eq!(invoice_state(&store, &id, &invoice).0, "INBOX", "not Archive or Junk");
    assert!(server.lock().unwrap().seen, "the read change is kept");
    assert!(store.pending(&id).unwrap().is_empty());

    // Moved by another client while Bareed's moves waited: the coalesced move
    // finds it gone from INBOX, locates it by Message-ID, and files it there.
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Junk"})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"move","value":"INBOX"})).unwrap();
    server.lock().unwrap().elsewhere = Some("Archive".into());
    let e = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert_eq!(e, "A message you moved to INBOX was moved on the server first. It's in Archive.");
    assert!(server.lock().unwrap().moves.is_empty());
    assert_eq!(invoice_state(&store, &id, &invoice), ("Archive".into(), json!(false), r#"["Archive",99,12]"#.into()));
    assert!(store.pending(&id).unwrap().is_empty());
    assert_eq!(store.mail(&id, "Archive", "", 0, false, false, &|| false).unwrap().len(), 1, "one copy");
}

#[test]
fn a_move_of_a_message_deleted_on_the_imap_server_deletes_it_here() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    server.lock().unwrap().deleted = true;
    let e = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert_eq!(e, "A message you moved to Archive was deleted on the server first.");
    assert!(store.record(&id, "Mail", &invoice).is_err());
    assert!(store.pending(&id).unwrap().is_empty());
    assert!(store.mail(&id, "Archive", "", 0, false, false, &|| false).unwrap().is_empty());
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
}

#[test]
fn a_message_moved_to_junk_once_is_not_moved_again_when_it_comes_back() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    s.set_junk_senders(&id, &crate::junk::Senders { blocked: vec!["bad@x.test".into()], safe: vec![] }).unwrap();
    let junk = s.junk_folder(&id).unwrap();
    let offer = |subject: &str, message_id: &str| {
        let mut m = from("bad@x.test", subject);
        m["internetMessageId"] = json!(message_id);
        m
    };
    let incoming = |remote: &str, m: Value| s.merge_incoming(&id, remote, &m, &[], junk.as_deref()).unwrap();
    let junk_moves = || s.pending(&id).unwrap().into_iter().filter(|p| p.1["action"]["value"] == "Spam").count();
    incoming("r1", offer("Offer", "<offer@x.test>"));
    assert_eq!(folder_of(&s, &id, "r1"), "Spam");
    // A server rule puts it back in the inbox: a new UID, the same message.
    incoming("r2", offer("Offer", "<offer@x.test>"));
    assert_eq!(folder_of(&s, &id, "r2"), "INBOX");
    // Without a Message-ID, the sender, date and subject tell it apart.
    incoming("r3", offer("Deal", ""));
    incoming("r4", offer("Deal", ""));
    incoming("r5", offer("Other deal", ""));
    assert_eq!((folder_of(&s, &id, "r3"), folder_of(&s, &id, "r4"), folder_of(&s, &id, "r5")), ("Spam".into(), "INBOX".into(), "Spam".into()));
    assert_eq!(junk_moves(), 3);
    // The record is kept for a while, then forgotten.
    let now = chrono::Utc::now().timestamp();
    assert_eq!(s.prune_junk_filtered(&id, now - crate::junk::FILTERED_DAYS * 86_400).unwrap(), 0);
    assert_eq!(s.prune_junk_filtered(&id, now + 10).unwrap(), 3);
    incoming("r6", offer("Offer", "<offer@x.test>"));
    assert_eq!(folder_of(&s, &id, "r6"), "Spam");
    s.remove_account(&id).unwrap();
}

#[test]
fn never_block_on_a_conversation_moves_back_only_the_trusted_senders_mail() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    s.set_junk_senders(&id, &crate::junk::Senders { blocked: vec!["spam@x.test".into(), "other@x.test".into()], safe: vec![] }).unwrap();
    for (remote, address) in [("r1", "spam@x.test"), ("r2", "other@x.test"), ("r3", "Spam@X.test")] {
        let mut m = from(address, "Re: offer");
        m["folder"] = json!("Spam");
        s.merge_remote(&id, remote, &m, &[]).unwrap();
    }
    // A collapsed conversation row carries every participant's messages.
    let ids: Vec<String> = ["r1", "r2", "r3"].iter().map(|r| s.remote_id(&id, r).unwrap().unwrap()).collect();
    let done = jobs::execute(&s, &id, json!({"op":"sender","body":{"address":"spam@x.test","list":"safe","folder":"Spam","messages":ids}})).unwrap();
    assert_eq!(val(&done, "/status"), "Bareed won't move mail from spam@x.test to Junk. Moved back to the inbox.");
    assert_eq!((folder_of(&s, &id, "r1"), folder_of(&s, &id, "r3")), ("INBOX".to_owned(), "INBOX".to_owned()));
    assert_eq!(folder_of(&s, &id, "r2"), "Spam", "another participant's mail stays in Junk");
    assert_eq!(done["junk"], json!({"blocked":["other@x.test"],"safe":["spam@x.test"]}));
}

#[test]
fn block_and_never_block_report_a_full_list_and_change_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    let full: Vec<String> = (0..crate::junk::MAX_ENTRIES).map(|i| format!("b{i}@full.test")).collect();
    let lists = crate::junk::Senders { blocked: full, safe: vec!["pal@x.test".into()] };
    s.set_junk_senders(&id, &lists).unwrap();
    let mut m = from("pal@x.test", "hi");
    m["folder"] = json!("INBOX");
    s.merge_remote(&id, "r1", &m, &[]).unwrap();
    let e = jobs::execute(&s, &id, json!({"op":"sender","body":{"address":"pal@x.test","list":"blocked","folder":"INBOX"}})).unwrap_err();
    assert_eq!(e.to_string(), crate::junk::BLOCKED_FULL);
    assert_eq!(s.junk_senders(&id).unwrap(), lists);
    assert_eq!(folder_of(&s, &id, "r1"), "INBOX");
    assert!(s.pending(&id).unwrap().is_empty());
}

#[test]
fn unqueue_holds_the_message_so_a_change_queued_meanwhile_keeps_its_count() {
    use std::sync::{mpsc, Mutex};
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.ingest("acct", "m", mail("race"), &[]).unwrap();
    s.mail_action("acct", "m", json!({"type":"move","value":"Archive"})).unwrap();
    s.mail_action("acct", "m", json!({"type":"flag"})).unwrap();
    let refused = s.pending("acct").unwrap()[0].0.clone();
    // unqueue stops right after counting the message's queue, until released.
    let (reached_tx, reached) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let (reached_tx, release_rx) = (Mutex::new(reached_tx), Mutex::new(release_rx));
    *s.unqueue_hook.lock().unwrap() = Some(Box::new(move || {
        let _ = reached_tx.lock().unwrap().send(());
        let _ = release_rx.lock().unwrap().recv_timeout(std::time::Duration::from_secs(5));
    }));
    let (s, refused) = (&s, &refused);
    std::thread::scope(|scope| {
        let unqueue = scope.spawn(move || s.unqueue("acct", "m", refused, true).unwrap());
        reached.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let (done_tx, done) = mpsc::channel();
        let writer = scope.spawn(move || {
            s.mail_action("acct", "m", json!({"type":"mark read"})).unwrap();
            done_tx.send(()).unwrap();
        });
        // The new change waits for the message while unqueue holds it.
        assert!(done.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "queued while unqueue counted");
        release.send(()).unwrap();
        assert!(unqueue.join().unwrap());
        writer.join().unwrap();
    });
    *s.unqueue_hook.lock().unwrap() = None;
    // The flag and the read change wait, and the count says so.
    let pending: Vec<_> = s.pending("acct").unwrap();
    let kinds: Vec<_> = pending.iter().map(|(_, j)| val(j, "/action/type")).collect();
    assert_eq!(kinds, ["flag", "mark read"]);
    assert_eq!(s.queue_count("acct", "m").unwrap(), 2);
    for (k, _) in pending {
        s.ack("acct", "m", &k, "").unwrap();
    }
    assert_eq!(s.queue_count("acct", "m").unwrap(), 0);
    assert!(s.queued_actions("acct", "m").unwrap().is_empty());
}

#[test]
fn a_profile_queued_before_the_queue_index_is_indexed_on_open() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    for id in ["m1", "m2"] {
        s.ingest("acct", id, mail(id), &[]).unwrap();
    }
    s.mail_action("acct", "m1", json!({"type":"move","value":"Archive"})).unwrap();
    s.mail_action("acct", "m2", json!({"type":"flag"})).unwrap();
    s.mail_action("acct", "m1", json!({"type":"mark read"})).unwrap();
    s.forget_queue_index().unwrap();
    assert!(s.queued_actions("acct", "m1").unwrap().is_empty());
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    let types = |id: &str| s.queued_actions("acct", id).unwrap().iter().map(|a| val(a, "/type")).collect::<Vec<_>>();
    assert_eq!((types("m1"), types("m2")), (vec!["move".to_owned(), "mark read".to_owned()], vec!["flag".to_owned()]));
    // A refused move leaves with its message's queue counted from the index.
    let first = s.pending("acct").unwrap()[0].0.clone();
    assert!(s.unqueue("acct", "m1", &first, true).unwrap());
    assert_eq!((s.queue_count("acct", "m1").unwrap(), types("m1")), (1, vec!["mark read".to_owned()]));
    assert_eq!(s.queue_count("acct", "m2").unwrap(), 1);
}

#[test]
fn settle_changes_nothing_on_an_answer_that_does_not_say_where_and_keeps_the_users_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut a = mail("Same");
    a["folder"] = json!("Inbox");
    s.merge_remote("acct", "r-old", &a, &[]).unwrap();
    let mut b = a.clone();
    b["folder"] = json!("Archive");
    s.merge_remote("acct", "r-new", &b, &[]).unwrap();
    let (ours, theirs) = (s.remote_id("acct", "r-old").unwrap().unwrap(), s.remote_id("acct", "r-new").unwrap().unwrap());
    s.mail_action("acct", &ours, json!({"type":"mark read"})).unwrap();
    // Only a marked message is filed by the queue's answer.
    assert!(!s.settle("acct", &ours, &json!({"gone":true})).unwrap());
    assert!(s.record("acct", "Mail", &ours).is_ok());
    s.recheck("acct", &ours).unwrap();
    // Malformed answers are errors: nothing is deleted or moved.
    for place in [json!({}), json!({"folder":"Archive"}), json!({"remote":"r-new"}), json!({"gone":false})] {
        assert!(s.settle("acct", &ours, &place).is_err(), "{place}");
        assert_eq!(val(&s.record("acct", "Mail", &ours).unwrap(), "/remote"), "r-old");
    }
    // The copy Bareed keeps under the server's key has changes waiting: later.
    s.mail_action("acct", &theirs, json!({"type":"flag"})).unwrap();
    assert!(!s.settle("acct", &ours, &json!({"remote":"r-new","folder":"Archive"})).unwrap());
    assert!(s.record("acct", "Mail", &theirs).is_ok());
    let (k, _) = s.pending("acct").unwrap().into_iter().find(|(_, j)| j["message"] == json!(theirs)).unwrap();
    s.ack("acct", &theirs, &k, "r-new").unwrap();
    // Now it makes way for ours, which keeps the user's waiting change.
    assert!(s.settle("acct", &ours, &json!({"remote":"r-new","folder":"Archive"})).unwrap());
    assert!(s.record("acct", "Mail", &theirs).is_err());
    let m = s.record("acct", "Mail", &ours).unwrap();
    assert_eq!((val(&m, "/remote"), val(&m, "/folder"), m["isRead"].clone()), ("r-new".into(), "Archive".into(), json!(true)));
    assert_eq!((s.remote_id("acct", "r-new").unwrap(), s.remote_id("acct", "r-old").unwrap()), (Some(ours.clone()), None));
    assert_eq!(s.queue_count("acct", &ours).unwrap(), 1);
    // A move queued since keeps the folder it chose, and replays from there.
    s.mail_action("acct", &ours, json!({"type":"move","value":"Trash"})).unwrap();
    s.recheck("acct", &ours).unwrap();
    assert!(s.settle("acct", &ours, &json!({"remote":"r-3","folder":"Inbox"})).unwrap());
    let m = s.record("acct", "Mail", &ours).unwrap();
    assert_eq!((val(&m, "/remote"), val(&m, "/folder")), ("r-3".into(), "Trash".into()));
    assert_eq!(s.queue_count("acct", &ours).unwrap(), 2);
}

#[test]
fn read_changes_after_an_outside_move_wait_for_its_new_place_and_replay_there() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"mark read"})).unwrap();
    // Another client moved it first: the move finds it gone from INBOX.
    server.lock().unwrap().elsewhere = Some("Archive".into());
    let e = jobs::execute(&store, &id, json!({"op":"sync"}));
    assert!(e.is_ok(), "{e:?}");
    // The read change went to it in Archive, not to the stale INBOX UID (which
    // would have answered "gone" and dropped it).
    assert!(server.lock().unwrap().seen);
    assert!(server.lock().unwrap().moves.is_empty());
    assert_eq!(invoice_state(&store, &id, &invoice), ("Archive".into(), json!(true), r#"["Archive",99,12]"#.into()));
    assert!(store.pending(&id).unwrap().is_empty());
    assert!(store.rechecks(&id).unwrap().is_empty());
}

#[test]
fn a_message_the_server_cannot_place_for_certain_is_kept_with_its_changes() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"mark read"})).unwrap();
    // Gone from INBOX; Archive has another message with its Message-ID.
    let impostor = b"From: Someone <else@example.test>\r\nSubject: Other\r\nMessage-ID: <invoice-07@example.test>\r\n\r\nHi".to_vec();
    {
        let mut s = server.lock().unwrap();
        s.deleted = true;
        s.extra = vec![("Archive".into(), 30, impostor, crate::provider::fixtures::INVOICE_DATE.into())];
    }
    let _ = jobs::execute(&store, &id, json!({"op":"sync"}));
    // Not deleted, the read change not dropped, the mark kept.
    let m = store.record(&id, "Mail", &invoice).unwrap();
    assert_eq!(val(&m, "/remote"), crate::provider::imap::remote_key("INBOX", 42, 7));
    assert_eq!(store.queued_actions(&id, &invoice).unwrap(), [json!({"type":"mark read"})]);
    assert_eq!(store.rechecks(&id).unwrap(), [invoice.clone()]);
    assert!(!server.lock().unwrap().seen);
    // Once the server answers for certain, it settles.
    server.lock().unwrap().extra.clear();
    let e = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert_eq!(e, "A message you moved to Archive was deleted on the server first.");
    assert!(store.record(&id, "Mail", &invoice).is_err());
    assert!(store.pending(&id).unwrap().is_empty());
    assert!(store.rechecks(&id).unwrap().is_empty());
}

#[test]
fn a_move_to_a_folder_the_server_no_longer_has_does_not_recreate_it() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        move_replies: ["NO [TRYCREATE] No such mailbox".to_owned()].into(),
        ..Default::default()
    }));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    let e = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert_eq!(e, "The server refused to move a message to Archive: [TRYCREATE] No such mailbox. It's in INBOX.");
    assert!(server.lock().unwrap().created.is_empty());
    assert_eq!(server.lock().unwrap().moves, ["Archive"]);
    assert_eq!(invoice_state(&store, &id, &invoice).0, "INBOX");
    assert!(store.pending(&id).unwrap().is_empty());
}

#[test]
fn a_read_change_that_finds_its_message_moved_elsewhere_is_sent_there() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"mark read"})).unwrap();
    server.lock().unwrap().elsewhere = Some("Archive".into());
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    // Not dropped on the stale UID: it reached the message in Archive.
    assert!(server.lock().unwrap().seen);
    assert_eq!(invoice_state(&store, &id, &invoice), ("Archive".into(), json!(true), r#"["Archive",99,12]"#.into()));
    assert!(store.pending(&id).unwrap().is_empty());
    assert!(store.rechecks(&id).unwrap().is_empty());
    assert_eq!(store.mail(&id, "Archive", "", 0, false, false, &|| false).unwrap().len(), 1, "one copy");
}

#[test]
fn placing_a_message_backs_off_up_to_a_day_and_keeps_its_note_until_settled() {
    use crate::store::{placement_delay, placement_due};
    assert_eq!((1..=4).map(placement_delay).collect::<Vec<_>>(), [0, 300, 600, 1200]);
    assert_eq!(placement_delay(12), 86_400);
    assert_eq!(placement_delay(u64::MAX), 86_400);
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.merge_remote("acct", "r1", &mail("Lost"), &[]).unwrap();
    let m = s.remote_id("acct", "r1").unwrap().unwrap();
    // Not marked: nothing to record.
    assert_eq!(s.unplaced("acct", &m, "Several copies.", 1_000).unwrap(), None);
    s.mail_action("acct", &m, json!({"type":"mark read"})).unwrap();
    s.recheck("acct", &m).unwrap();
    assert!(placement_due(&s.recheck_note("acct", &m).unwrap(), 0), "a fresh mark is looked for at once");
    assert_eq!(s.unplaced_count("acct").unwrap(), 0, "not reported before a lookup failed");
    let note = s.unplaced("acct", &m, "Several copies.", 1_000).unwrap().unwrap();
    assert_eq!((note["attempts"].clone(), note["next"].clone(), val(&note, "/why")), (json!(1), json!(1_000), "Several copies.".to_owned()));
    let note = s.unplaced("acct", &m, "Several copies.", 1_000).unwrap().unwrap();
    assert!(!placement_due(&note, 1_299) && placement_due(&note, 1_300), "{note}");
    assert_eq!((note["since"].clone(), s.unplaced_count("acct").unwrap()), (json!(1_000), 1));
    // Retry: looked for at once, from the start, its changes kept.
    assert!(s.retry_placement("acct", &m).unwrap());
    let note = s.recheck_note("acct", &m).unwrap();
    assert!(placement_due(&note, 0) && note.get("attempts").is_none(), "{note}");
    assert_eq!(s.queued_actions("acct", &m).unwrap(), [json!({"type":"mark read"})]);
    // Discard: its changes and mark go; the message stays until the server says otherwise.
    s.unplaced("acct", &m, "Several copies.", 2_000).unwrap();
    assert_eq!(s.discard_unplaced("acct", &m).unwrap(), Some(1));
    assert!(s.rechecks("acct").unwrap().is_empty() && s.pending("acct").unwrap().is_empty());
    assert_eq!(s.queue_count("acct", &m).unwrap(), 0);
    assert!(s.record("acct", "Mail", &m).is_ok());
    // An answer that arrives after the user discarded changes nothing.
    assert_eq!(s.discard_unplaced("acct", &m).unwrap(), None);
    assert!(!s.retry_placement("acct", &m).unwrap());
    assert_eq!(s.unplaced("acct", &m, "late", 3_000).unwrap(), None);
    assert!(!s.settle("acct", &m, &json!({"gone":true})).unwrap());
    assert!(s.record("acct", "Mail", &m).is_ok());
}

/// The invoice moved to Archive locally and marked read, then deleted on
/// the server, Archive holding another message with its Message-ID: the
/// queue can't place it.
fn unplaceable_invoice() -> (tempfile::TempDir, Store, String, String, std::sync::Arc<std::sync::Mutex<crate::provider::fixtures::ImapState>>) {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"mark read"})).unwrap();
    let impostor = b"From: Someone <else@example.test>\r\nSubject: Other\r\nMessage-ID: <invoice-07@example.test>\r\n\r\nHi".to_vec();
    {
        let mut s = server.lock().unwrap();
        s.deleted = true;
        s.extra = vec![("Archive".into(), 30, impostor, crate::provider::fixtures::INVOICE_DATE.into())];
    }
    (tmp, store, id, invoice, server)
}

#[test]
fn a_message_that_cannot_be_placed_is_reported_and_looked_for_less_often() {
    let (_tmp, store, id, invoice, server) = unplaceable_invoice();
    // Reported with the sync, and on the message.
    let done = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(done["unplaced"], 1);
    assert!(crate::workspace::sync_status(&done).starts_with("Sync complete. 1 message couldn't be found on the server for certain"));
    let note = store.recheck_note(&id, &invoice).unwrap();
    assert_eq!(note["attempts"], 1);
    assert!(crate::workspace::unplaced_note(&json!({"unplaced":note})).contains("Retry placing or Discard waiting changes"));
    // The next sync looks again; after that, not for a while.
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(store.recheck_note(&id, &invoice).unwrap()["attempts"], 2);
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(store.recheck_note(&id, &invoice).unwrap()["attempts"], 2, "not due: not looked for");
    // The server could answer now, but isn't asked until it's due...
    {
        let mut s = server.lock().unwrap();
        s.extra.clear();
        s.deleted = false;
        s.elsewhere = Some("Archive".into());
    }
    let done = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(done["unplaced"], 1);
    assert_eq!(store.queued_actions(&id, &invoice).unwrap(), [json!({"type":"mark read"})]);
    assert!(!server.lock().unwrap().seen);
    // ...or the user retries: placed, and the waiting read change replays there.
    let done = jobs::execute(&store, &id, json!({"op":"placement","body":{"message":invoice,"discard":false}})).unwrap();
    assert_eq!(val(&done, "/status"), "Bareed looks for this message on the server again at the next sync.");
    let done = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!((done["unplaced"].clone(), crate::workspace::sync_status(&done)), (json!(0), "Sync complete.".to_owned()));
    assert!(server.lock().unwrap().seen);
    assert_eq!(invoice_state(&store, &id, &invoice), ("Archive".into(), json!(true), r#"["Archive",99,12]"#.into()));
    assert!(store.rechecks(&id).unwrap().is_empty() && store.pending(&id).unwrap().is_empty());
}

#[test]
fn discarding_the_waiting_changes_of_a_message_that_cannot_be_placed_shows_the_servers_copy() {
    let (_tmp, store, id, invoice, server) = unplaceable_invoice();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    // Kept, with its change, however often sync runs.
    for _ in 0..2 {
        jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
        assert!(store.record(&id, "Mail", &invoice).is_ok());
        assert_eq!(store.queued_actions(&id, &invoice).unwrap(), [json!({"type":"mark read"})]);
    }
    // Only the user's word discards it.
    let done = jobs::execute(&store, &id, json!({"op":"placement","body":{"message":invoice,"discard":true}})).unwrap();
    assert_eq!(val(&done, "/status"), "Discarded 1 waiting change. The next sync shows the message as the server has it.");
    assert!(store.record(&id, "Mail", &invoice).is_ok(), "nothing deleted yet");
    let done = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(done["unplaced"], 0);
    // Archive now lists what the server has there: the other message, not ours.
    assert!(store.record(&id, "Mail", &invoice).is_err());
    let archive = store.mail(&id, "Archive", "", 0, false, false, &|| false).unwrap();
    assert_eq!(archive.len(), 1);
    assert!(store.remote_id(&id, r#"["Archive",99,30]"#).unwrap().is_some());
    assert!(!server.lock().unwrap().seen, "the discarded change was never sent");
    assert!(store.pending(&id).unwrap().is_empty() && store.rechecks(&id).unwrap().is_empty());
}

#[test]
fn a_sender_blocked_or_trusted_while_a_sync_runs_counts_for_the_mail_it_stores_after() {
    const PROMO: &[u8] = b"From: Shop <promo@shop.test>\r\nSubject: Sale\r\nMessage-ID: <sale@shop.test>\r\n\r\nSale now on";
    for block in [true, false] {
        let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
        let (_tmp, store, id, _) = fixture_account(&server);
        let junk = store.junk_folder(&id).unwrap().unwrap();
        if !block {
            store.set_junk_senders(&id, &crate::junk::Senders { blocked: vec!["promo@shop.test".into()], safe: vec![] }).unwrap();
        }
        // The server holds its answer for the new message until the list changed.
        let (reached, wait) = std::sync::mpsc::channel();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        {
            let mut s = server.lock().unwrap();
            s.extra = vec![("INBOX".into(), 20, PROMO.to_vec(), crate::provider::fixtures::INVOICE_DATE.into())];
            s.on_body_fetch = Some(Box::new(move || {
                reached.send(()).unwrap();
                gate.recv().unwrap();
            }));
        }
        std::thread::scope(|scope| {
            let sync = scope.spawn(|| jobs::execute(&store, &id, json!({"op":"sync"})).map_err(|e| e.to_string()));
            wait.recv_timeout(std::time::Duration::from_secs(60)).expect("the sync fetched the new message");
            let list = if block { "blocked" } else { "safe" };
            jobs::execute(&store, &id, json!({"op":"sender","body":{"address":"promo@shop.test","list":list,"folder":"INBOX","messages":[]}})).unwrap();
            go.send(()).unwrap();
            sync.join().unwrap().unwrap();
        });
        let promo = folder_of(&store, &id, &crate::provider::imap::remote_key("INBOX", 42, 20));
        let moves = store.pending(&id).unwrap().into_iter().filter(|p| p.1["action"]["value"] == json!(junk)).count();
        if block {
            assert_eq!((promo, moves), (junk.clone(), 1), "a newly blocked sender's mail doesn't escape");
        } else {
            assert_eq!((promo, moves), ("INBOX".to_owned(), 0), "a newly trusted sender's mail isn't sent to Junk");
        }
    }
}

#[test]
fn discarding_the_changes_of_a_message_moved_to_a_junk_folder_the_server_lacks_returns_it_where_the_server_had_it() {
    let impostor = b"From: Someone <else@example.test>\r\nSubject: Other\r\nMessage-ID: <invoice-07@example.test>\r\n\r\nHi".to_vec();
    for found_later in [false, true] {
        let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState { refuse_create: true, ..Default::default() }));
        let (_tmp, store, id, invoice) = fixture_account(&server);
        let junk = store.junk_folder(&id).unwrap().unwrap();
        assert_eq!(crate::junk::synthetic(&store.config(&id).unwrap()).as_deref(), Some(junk.as_str()));
        // Moved to Junk here; the server won't create Junk, and meanwhile its
        // UID in INBOX vanished, Archive holding another message with its
        // Message-ID: it can't be placed.
        store.mail_action(&id, &invoice, json!({"type":"move","value":junk})).unwrap();
        {
            let mut s = server.lock().unwrap();
            s.deleted = true;
            s.extra = vec![("Archive".into(), 30, impostor.clone(), crate::provider::fixtures::INVOICE_DATE.into())];
        }
        let _ = jobs::execute(&store, &id, json!({"op":"sync"}));
        assert_eq!(store.unplaced_count(&id).unwrap(), 1);
        assert_eq!(invoice_state(&store, &id, &invoice).0, junk, "still where the user put it");
        // Discard: back in INBOX, where the server last confirmed it, not
        // left in a Junk folder no sync reads.
        jobs::execute(&store, &id, json!({"op":"placement","body":{"message":invoice,"discard":true}})).unwrap();
        assert_eq!(invoice_state(&store, &id, &invoice).0, "INBOX");
        assert!(store.mail(&id, &junk, "", 0, false, false, &|| false).unwrap().is_empty());
        if found_later {
            // The server's copy turns up in Archive: shown there, once.
            let mut s = server.lock().unwrap();
            s.deleted = false;
            s.elsewhere = Some("Archive".into());
            s.extra.clear();
        }
        jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
        // The next sync settles it: its INBOX UID is gone, so this copy goes.
        assert!(store.record(&id, "Mail", &invoice).is_err());
        assert!(store.mail(&id, "INBOX", "", 0, false, false, &|| false).unwrap().is_empty());
        assert!(store.mail(&id, &junk, "", 0, false, false, &|| false).unwrap().is_empty());
        let archive = store.mail(&id, "Archive", "", 0, false, false, &|| false).unwrap();
        assert_eq!(archive.len(), 1);
        let shown = if found_later { r#"["Archive",99,12]"# } else { r#"["Archive",99,30]"# };
        assert!(store.remote_id(&id, shown).unwrap().is_some(), "{found_later}");
        assert!(store.pending(&id).unwrap().is_empty() && store.rechecks(&id).unwrap().is_empty());
        assert!(server.lock().unwrap().moves.is_empty());
    }
}

#[test]
fn discarding_leaves_no_copy_in_a_folder_no_sync_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("acct", &json!({"provider":"imap","folders":[{"id":"INBOX","name":"INBOX","role":"inbox"},{"id":"Junk","name":"Junk","role":"junk","synthetic":true}]})).unwrap();
    let discard = |remote: &str, folder: &str| {
        let mut m = mail(remote);
        m["folder"] = json!(folder);
        s.merge_remote("acct", remote, &m, &[]).unwrap();
        let id = s.remote_id("acct", remote).unwrap().unwrap();
        s.mail_action("acct", &id, json!({"type":"mark read"})).unwrap();
        s.recheck("acct", &id).unwrap();
        s.unplaced("acct", &id, "Several copies.", 1_000).unwrap();
        assert_eq!(s.discard_unplaced("acct", &id).unwrap(), Some(1));
        assert!(s.pending("acct").unwrap().is_empty() && s.rechecks("acct").unwrap().is_empty());
        s.mail_record("acct", &id).unwrap()
    };
    // Last confirmed in a folder sync no longer reads, and in Junk here,
    // which no sync reads either: forgotten. The server's copy, in a folder
    // sync reads, comes back with the next sync.
    assert_eq!(discard(&crate::provider::imap::remote_key("Old", 5, 3), "Junk"), None);
    // In a folder sync reads: left for its sync to settle.
    let kept = discard(&crate::provider::imap::remote_key("Old", 5, 4), "INBOX").unwrap();
    assert_eq!(val(&kept, "/folder"), "INBOX");
    // Confirmed in INBOX: back there.
    let back = discard(&crate::provider::imap::remote_key("INBOX", 42, 9), "Junk").unwrap();
    assert_eq!(val(&back, "/folder"), "INBOX");
    assert!(s.mail("acct", "Junk", "", 0, false, false, &|| false).unwrap().is_empty());
}

#[test]
fn a_lookup_the_server_refuses_or_that_loses_the_connection_counts_and_backs_off() {
    // INBOX, where Bareed last saw it, refused for good, as the move from
    // it was: the lookup isn't finished, so the message waits to be placed.
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    {
        let mut s = server.lock().unwrap();
        s.refuse_open = vec!["INBOX".into()];
        s.refuse_open_reply = Some("NO [NOPERM] Not allowed".into());
    }
    let _ = jobs::execute(&store, &id, json!({"op":"sync"}));
    let note = store.recheck_note(&id, &invoice).unwrap();
    assert_eq!(note["attempts"], 1, "{note}");
    assert!(val(&note, "/why").contains("INBOX"), "{note}");
    assert_eq!(store.unplaced_count(&id).unwrap(), 1);
    assert!(store.record(&id, "Mail", &invoice).is_ok());
    let _ = jobs::execute(&store, &id, json!({"op":"sync"}));
    assert_eq!(store.recheck_note(&id, &invoice).unwrap()["attempts"], 2);
    let _ = jobs::execute(&store, &id, json!({"op":"sync"}));
    assert_eq!(store.recheck_note(&id, &invoice).unwrap()["attempts"], 2, "not due: not looked for");

    // A connection that drops during the lookup fails it, and counts too.
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, json!({"type":"mark read"})).unwrap();
    {
        let mut s = server.lock().unwrap();
        s.elsewhere = Some("Archive".into());
        s.hang_up_on_lookup = true;
    }
    assert!(jobs::execute(&store, &id, json!({"op":"sync"})).is_err(), "the failure is reported");
    assert_eq!(store.recheck_note(&id, &invoice).unwrap()["attempts"], 1);
    assert_eq!(store.queued_actions(&id, &invoice).unwrap(), [json!({"type":"mark read"})]);
    let _ = jobs::execute(&store, &id, json!({"op":"sync"}));
    assert_eq!(store.recheck_note(&id, &invoice).unwrap()["attempts"], 2);
    let _ = jobs::execute(&store, &id, json!({"op":"sync"}));
    assert_eq!(store.recheck_note(&id, &invoice).unwrap()["attempts"], 2, "not hammered every sync");
    assert!(store.record(&id, "Mail", &invoice).is_ok());
}

#[test]
fn known_folders_stay_required_until_missing_from_several_listings_over_a_week() {
    use crate::store::remember_folders;
    let both = json!([{"id":"INBOX","role":"inbox"},{"id":"Archive","role":"archive"},{"id":"Junk","role":"junk","synthetic":true},{"id":"Labels/x","role":"label"}]);
    let inbox = json!([{"id":"INBOX","role":"inbox"}]);
    let known = remember_folders(&Value::Null, &both, 0);
    assert_eq!(known, json!({"INBOX":{},"Archive":{}}), "no Junk the server lacks, no labels");
    // Missing from one short listing, or several within a week: kept.
    let mut k = known.clone();
    for (i, now) in [10, 20, 30, 40].into_iter().enumerate() {
        k = remember_folders(&k, &inbox, now);
        assert_eq!(k["Archive"], json!({"missing":i as u64 + 1,"since":10}));
    }
    // Listed again: as before.
    assert_eq!(remember_folders(&k, &both, 50), known);
    // Missing a week later, but only twice: kept; a third time: forgotten.
    let k = remember_folders(&known, &inbox, 0);
    let k = remember_folders(&k, &inbox, 8 * 86_400);
    assert!(k.get("Archive").is_some());
    let k = remember_folders(&k, &inbox, 8 * 86_400 + 1);
    assert_eq!(k, json!({"INBOX":{}}));
    // Kept with the account by each sync's folder list.
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("acct", &json!({"provider":"imap","folders":[]})).unwrap();
    s.change_folders("acct", Some(&both), None).unwrap();
    s.change_folders("acct", Some(&inbox), None).unwrap();
    let config = s.config("acct").unwrap();
    assert_eq!(config["knownFolders"]["Archive"]["missing"], 1);
    assert!(config["knownFolders"]["INBOX"].is_object());
}

#[test]
fn a_background_sync_tells_how_many_messages_wait_to_be_placed_only_when_that_changes() {
    use crate::workspace::unplaced_changed;
    let mut shown = std::collections::HashMap::new();
    assert_eq!(unplaced_changed(&mut shown, "a", &json!({"unplaced":0})), None, "nothing to tell");
    let line = unplaced_changed(&mut shown, "a", &json!({"unplaced":2})).unwrap();
    assert!(line.starts_with("2 messages couldn't be found on the server for certain"), "{line}");
    assert_eq!(unplaced_changed(&mut shown, "a", &json!({"unplaced":2})), None, "not every tick");
    assert!(unplaced_changed(&mut shown, "b", &json!({"unplaced":1})).unwrap().starts_with("1 message "));
    assert!(unplaced_changed(&mut shown, "a", &json!({"unplaced":1})).is_some());
    assert!(unplaced_changed(&mut shown, "a", &json!({"unplaced":0})).unwrap().contains("settled"));
    assert_eq!(unplaced_changed(&mut shown, "a", &json!({})), None, "a sync that didn't say");
}

#[test]
fn graph_junkemail_messages_are_migrated_rescued_and_spared_when_safe() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}]
        }))
        .unwrap();
    assert_eq!(s.junk_folder(&id).unwrap().as_deref(), Some("junkemail"));
    let mut m1 = from("pal@x.test", "Stranded");
    m1["folder"] = json!("inbox-id");
    s.merge_remote(&id, "r1", &m1, &[]).unwrap();
    let mid = s.remote_id(&id, "r1").unwrap().unwrap();
    // Moved to synthetic "junkemail" before real folder ID was known.
    s.mail_action(&id, &mid, json!({"type":"move","value":"junkemail"})).unwrap();
    s.save_item(
        &id,
        "Rules",
        json!({"name":"Junk rule","mode":"all","enabled":true,"stop":false,
            "conditions":[{"field":"subject","op":"contains","value":"Stranded"}],
            "actions":[{"type":"move","value":"junkemail"}],"exceptions":[]}),
    )
    .unwrap();
    // Never block sender rescues a message in "junkemail" even once junk_folder is resolved.
    let mut m2 = from("pal@x.test", "Stranded 2");
    m2["folder"] = json!("junkemail");
    s.merge_remote(&id, "r2", &m2, &[]).unwrap();
    let mid2 = s.remote_id(&id, "r2").unwrap().unwrap();
    // Simulate sync learning the real Junk folder ID.
    s.change_folders(
        &id,
        Some(&json!([
            {"id":"inbox-id","name":"Inbox","role":"inbox"},
            {"id":"real-junk-id","name":"Junk Email","role":"junk"}
        ])),
        None,
    )
    .unwrap();
    assert_eq!(val(&s.record(&id, "Mail", &mid).unwrap(), "/folder"), "real-junk-id", "migrated off junkemail");
    assert_eq!(val(&s.record(&id, "Mail", &mid2).unwrap(), "/folder"), "real-junk-id");
    assert_eq!(s.pending(&id).unwrap()[0].1["action"]["value"], "real-junk-id", "queued move migrated");
    assert_eq!(s.rules(&id).unwrap()[0]["actions"][0]["value"], "real-junk-id", "rule migrated");

    // Put a third message directly in "junkemail" (legacy state) and rescue via Never block sender.
    let mut m3 = from("pal@x.test", "Legacy stranded");
    m3["folder"] = json!("junkemail");
    s.merge_remote(&id, "r3", &m3, &[]).unwrap();
    let mid3 = s.remote_id(&id, "r3").unwrap().unwrap();
    let res = jobs::execute(
        &s,
        &id,
        json!({"op":"sender","body":{"address":"pal@x.test","list":"safe","folder":"real-junk-id","messages":[mid2, mid3]}}),
    )
    .unwrap();
    assert!(val(&res, "/status").contains("Moved back to the inbox"), "{res}");
    assert_eq!(val(&s.record(&id, "Mail", &mid2).unwrap(), "/folder"), "inbox-id");
    assert_eq!(val(&s.record(&id, "Mail", &mid3).unwrap(), "/folder"), "inbox-id", "rescued from junkemail");
}

#[test]
fn ack_retries_held_lock_and_chained_moves_coalesce_without_dropping_destination() {
    // Part A: ack retries transient RocksDB lock conflicts.
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.ingest("acct", "m1", mail("Retry ack"), &[]).unwrap();
    s.mail_action("acct", "m1", json!({"type":"flag"})).unwrap();
    let pending_key = s.pending("acct").unwrap()[0].0.clone();
    let (held, ready) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let s_ref = &s;
        scope.spawn(move || {
            // Hold a write lock on m1 briefly via another mail_action / unqueue_hook.
            *s_ref.unqueue_hook.lock().unwrap() = Some(Box::new(move || {
                let _ = held.send(());
                std::thread::sleep(std::time::Duration::from_millis(2400));
            }));
            s_ref.mail_action("acct", "m1", json!({"type":"mark read"})).unwrap();
            let k2 = s_ref.pending("acct").unwrap()[1].0.clone();
            let _ = s_ref.unqueue("acct", "m1", &k2, false);
            *s_ref.unqueue_hook.lock().unwrap() = None;
        });
        ready.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        // ack meets the held record lock, retries after it releases, and succeeds.
        s.ack("acct", "m1", &pending_key, "r-new").unwrap();
    });
    assert!(s.pending("acct").unwrap().is_empty());
    assert_eq!(val(&s.record("acct", "Mail", "m1").unwrap(), "/remote"), "r-new");

    // Part B: A -> Junk -> Archive queued back-to-back coalesces to A -> Archive
    // even when the server refuses to create Junk.
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        refuse_create: true,
        relocate: true,
        ..Default::default()
    }));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    let junk = store.junk_folder(&id).unwrap().unwrap();
    store.mail_action(&id, &invoice, json!({"type":"move","value":junk})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(server.lock().unwrap().moves, ["Archive"], "Junk move coalesced away");
    assert!(server.lock().unwrap().created.is_empty(), "Junk never created");
    assert_eq!(invoice_state(&store, &id, &invoice).0, "Archive");
    assert!(store.pending(&id).unwrap().is_empty());

    // Part C: INBOX -> Junk -> INBOX coalesces to a no-op when still in INBOX.
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        refuse_create: true,
        ..Default::default()
    }));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    let junk = store.junk_folder(&id).unwrap().unwrap();
    store.mail_action(&id, &invoice, json!({"type":"move","value":junk})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"move","value":"INBOX"})).unwrap();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert!(server.lock().unwrap().moves.is_empty(), "already in INBOX: no UID MOVE");
    assert!(store.pending(&id).unwrap().is_empty());
    assert_eq!(invoice_state(&store, &id, &invoice).0, "INBOX");
}

#[test]
fn graph_throttle_backs_off_without_hammering_remaining_queue() {
    use crate::provider::fixtures::http;
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    let (url, log) = http(move |r| {
        if r.method == "PATCH" {
            return (403, json!({"error":{"code":"ErrorQuotaExceeded"}}).to_string());
        }
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", p) if p.ends_with("/messages/delta") || p == "/v1.0/delta-start" => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta")}).to_string())
            }
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/junkemail") => (200, json!({"id":"junk-id","displayName":"Junk Email"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") => (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string()),
            _ => (200, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    // Established delta cursor so delta sync returns only changes (empty here),
    // exercising the exact scenario where Graph previously left refused flags stale forever.
    s.set_cursor(&id, "inbox-id", &json!(format!("{url}/v1.0/delta-start"))).unwrap();
    for (r, subj) in [("m1", "First"), ("m2", "Second")] {
        let mut m = mail(subj);
        m["folder"] = json!("inbox-id");
        s.merge_remote(&id, r, &m, &[]).unwrap();
        let mid = s.remote_id(&id, r).unwrap().unwrap();
        s.mail_action(&id, &mid, json!({"type":"mark read"})).unwrap();
    }
    let _ = jobs::execute(&s, &id, json!({"op":"sync"}));
    let patches: Vec<_> = log.lock().unwrap().iter().filter(|r| r.method == "PATCH").cloned().collect();
    assert_eq!(patches.len(), 1, "backed off after first ErrorQuotaExceeded instead of sending second PATCH");
    assert_eq!(s.pending(&id).unwrap().len(), 2, "both changes stay queued for next sync");
}

#[test]
fn junk_filtered_keys_use_hmac_and_migrate_legacy_unkeyed_hashes() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    s.set_junk_senders(&id, &crate::junk::Senders { blocked: vec!["bad@x.test".into()], safe: vec![] }).unwrap();
    let mut legacy_msg = from("bad@x.test", "Old offer");
    legacy_msg["internetMessageId"] = json!("<legacy@x.test>");
    let legacy_hex = crate::junk::legacy_identity(&legacy_msg);
    let now = chrono::Utc::now().timestamp();
    s.write_legacy_junk_filtered(&id, &legacy_msg, now).unwrap();
    assert_eq!(s.junk_filtered_keys(&id).unwrap(), [legacy_hex.clone()]);
    drop(s);

    // Reopening migrates every unkeyed SHA-256 key to a keyed v0: HMAC key.
    let s = Store::open(tmp.path()).unwrap();
    let keys = s.junk_filtered_keys(&id).unwrap();
    assert_eq!(keys.len(), 1);
    assert!(keys[0].starts_with("v0:"), "migrated to keyed v0: {keys:?}");
    assert!(!keys[0].contains(&legacy_hex), "unkeyed SHA-256 digest is gone");

    // Incoming copy of the legacy-filtered message is still recognized and NOT re-moved to Junk.
    let junk = s.junk_folder(&id).unwrap();
    s.merge_incoming(&id, "r-old", &legacy_msg, &[], junk.as_deref()).unwrap();
    assert_eq!(folder_of(&s, &id, "r-old"), "INBOX");

    // Newly filtered message writes a keyed v1: HMAC key, never unkeyed SHA-256.
    let mut fresh_msg = from("bad@x.test", "Fresh offer");
    fresh_msg["internetMessageId"] = json!("<fresh@x.test>");
    let fresh_legacy = crate::junk::legacy_identity(&fresh_msg);
    s.merge_incoming(&id, "r-new", &fresh_msg, &[], junk.as_deref()).unwrap();
    assert_eq!(folder_of(&s, &id, "r-new"), "Spam");
    let keys = s.junk_filtered_keys(&id).unwrap();
    assert!(keys.iter().any(|k| k.starts_with("v1:") && !k.contains(&fresh_legacy)), "{keys:?}");
}

#[test]
fn block_sender_job_rejects_starred_and_label_views() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"proton","email":"me@proton.me","imapHost":"127.0.0.1","imapPort":1143,
            "username":"me@proton.me","folders":[
                {"id":"INBOX","name":"INBOX","role":"inbox"},
                {"id":"Labels/Work","name":"Labels/Work","role":"label"},
                {"id":"Spam","name":"Spam","role":"junk"}
            ]
        }))
        .unwrap();
    for virtual_folder in ["@star", "Labels/Work"] {
        let err = jobs::execute(
            &s,
            &id,
            json!({"op":"sender","body":{"address":"bad@x.test","list":"blocked","folder":virtual_folder,"messages":[]}}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Starred or label"), "{virtual_folder}: {err}");
        assert!(s.junk_senders(&id).unwrap().blocked.is_empty());
    }
}

#[test]
fn set_junk_senders_retries_lock_conflicts_and_guards_stale_overwrites() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    let v0 = s.junk_senders_version(&id).unwrap();
    // Concurrent block advances the version from v0 -> v1.
    let (_, v1) = s.change_junk_senders(&id, |list| list.block("bad@x.test")).unwrap();
    assert_eq!(v1, v0 + 1);
    // A settings save started at v0 is rejected instead of clobbering bad@x.test.
    let stale = crate::junk::Senders { blocked: vec!["other@x.test".into()], safe: vec![] };
    let err = s.set_junk_senders_checked(&id, &stale, Some(v0)).unwrap_err().to_string();
    assert_eq!(err, crate::store::STALE_JUNK_SENDERS);
    assert_eq!(s.junk_senders(&id).unwrap().blocked, ["bad@x.test"]);
    // Saving with the current version v1 succeeds and bumps to v2.
    let v2 = s.set_junk_senders_checked(&id, &stale, Some(v1)).unwrap();
    assert_eq!(v2, v1 + 1);
    assert_eq!(s.junk_senders(&id).unwrap().blocked, ["other@x.test"]);
}

#[test]
fn orphan_queued_op_is_dropped_without_bricking_the_accounts_queue() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    // Queue an op for a ghost message whose Mail record is missing ahead of the real invoice op.
    store.ingest(&id, "ghost", mail("Ghost"), &[]).unwrap();
    store.mail_action(&id, "ghost", json!({"type":"flag"})).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"mark read"})).unwrap();
    // Delete the ghost Mail record directly (simulating an orphan pending op).
    store.remove(&id, "Mail", "ghost").unwrap();
    assert!(store.mail_record(&id, "ghost").unwrap().is_none());
    assert_eq!(store.pending(&id).unwrap().len(), 2);

    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert!(server.lock().unwrap().seen, "real message's op was not bricked by the orphan op");
    assert!(store.pending(&id).unwrap().is_empty(), "orphan op was dropped and real op acked");
    assert_eq!(store.queue_count(&id, "ghost").unwrap(), 0);
}

#[test]
fn refused_move_note_is_preserved_when_settle_returns_false() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        move_replies: ["NO [NOPERM] Not allowed".to_owned()].into(),
        ..Default::default()
    }));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    // Create `other` under the remote key `locate` will return (`["Archive",99,12]`),
    // and keep `other` dirty so `settle` on `invoice` returns Ok(false).
    let mut copy = store.record(&id, "Mail", &invoice).unwrap();
    copy["folder"] = json!("Archive");
    let archive_key = crate::provider::imap::remote_key("Archive", 99, 12);
    store.merge_remote(&id, &archive_key, &copy, &[]).unwrap();
    let other = store.remote_id(&id, &archive_key).unwrap().unwrap();
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    store.mail_action(&id, &other, json!({"type":"flag"})).unwrap();
    server.lock().unwrap().store_reply = Some("NO Server busy".into());
    // Right after `invoice`'s refused move is unqueued, relocate it to Archive on
    // the server so `locate` finds `["Archive",99,12]` (which `other` holds dirty)
    // and `settle` returns Ok(false).
    let server_for_hook = server.clone();
    *store.unqueue_hook.lock().unwrap() = Some(Box::new(move || {
        server_for_hook.lock().unwrap().elsewhere = Some("Archive".into());
    }));
    let err = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
    *store.unqueue_hook.lock().unwrap() = None;
    assert!(
        err.contains("The server refused to move a message to Archive: [NOPERM] Not allowed."),
        "refused-move note must not be lost when settle returns Ok(false): {err}"
    );
}

#[test]
fn graph_refused_non_move_reconciles_local_state_like_imap() {
    use crate::provider::fixtures::http;
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("PATCH", "/v1.0/me/messages/m1") => (403, json!({"error":{"code":"ErrorAccessDenied"}}).to_string()),
            ("GET", "/v1.0/me/messages/m1") => (
                200,
                json!({"id":"m1","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[]}).to_string(),
            ),
            ("GET", p) if p.ends_with("/messages/delta") || p == "/v1.0/delta-start" => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta")}).to_string())
            }
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/junkemail") => (200, json!({"id":"junk-id","displayName":"Junk Email"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") => (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string()),
            _ => (200, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    // Established delta cursor so delta sync returns only changes (empty here),
    // exercising the exact scenario where Graph previously left refused flags stale forever.
    s.set_cursor(&id, "inbox-id", &json!(format!("{url}/v1.0/delta-start"))).unwrap();
    let mut m = mail("Read-only");
    m["folder"] = json!("inbox-id");
    m["isRead"] = json!(false);
    s.merge_remote(&id, "m1", &m, &[]).unwrap();
    let mid = s.remote_id(&id, "m1").unwrap().unwrap();
    s.mail_action(&id, &mid, json!({"type":"mark read"})).unwrap();
    assert_eq!(s.record(&id, "Mail", &mid).unwrap()["isRead"], true);

    let err = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("The server refused a change"), "{err}");
    assert!(s.pending(&id).unwrap().is_empty());
    assert!(s.rechecks(&id).unwrap().is_empty());
    assert_eq!(s.record(&id, "Mail", &mid).unwrap()["isRead"], false, "Graph reverted refused mark-read just like IMAP");

    // Verify IMAP refused non-move behaves consistently.
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        store_reply: Some("NO [NOPERM] Read-only".into()),
        ..Default::default()
    }));
    let (_tmp2, store, imap_id, invoice) = fixture_account(&server);
    store.mail_action(&imap_id, &invoice, json!({"type":"mark read"})).unwrap();
    let err = jobs::execute(&store, &imap_id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("The server refused a change"), "{err}");
    assert!(store.pending(&imap_id).unwrap().is_empty());
    assert!(store.rechecks(&imap_id).unwrap().is_empty());
    assert_eq!(store.record(&imap_id, "Mail", &invoice).unwrap()["isRead"], false);
}

#[test]
fn queue_ipc_payloads_omit_bodies_and_attachments() {
    let huge = json!({
        "internetMessageId": "<m@x.test>",
        "subject": "Report",
        "receivedDateTime": "2026-12-10T08:00:00+00:00",
        "from": {"emailAddress": {"name": "Alice", "address": "alice@x.test"}},
        "body": {"content": "x".repeat(500_000)},
        "html": format!("<p>{}</p>", "y".repeat(500_000)),
        "attachments": [{"name": "big.bin", "contentBytes": "A".repeat(1_000_000)}]
    });
    let slim = crate::jobs::reconcile_identity(&huge);
    assert!(slim.to_string().len() < 300, "reconcile payload must be tiny, got {} bytes", slim.to_string().len());
    assert!(slim.get("body").is_none() && slim.get("html").is_none() && slim.get("attachments").is_none());
    assert_eq!(slim["internetMessageId"], "<m@x.test>");
    assert_eq!(slim["subject"], "Report");
    assert_eq!(slim["receivedDateTime"], "2026-12-10T08:00:00+00:00");
    assert_eq!(slim["from"]["emailAddress"]["address"], "alice@x.test");
}

#[test]
fn discard_unplaced_uses_targeted_graph_recheck_and_preserves_imap_missing_folder() {
    // Part A (Graph): discard keeps delta cursors untouched and marks the
    // message `{"discarded":true}` for a targeted authoritative GET on the next
    // sync, preserving the remote identity (even for unsynced folders like
    // "junkemail") and immediately clearing user-facing unplaced state.
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"archive-id","name":"Archive","role":"archive"},
                {"id":"real-junk-id","name":"Junk Email","role":"junk"}
            ]
        }))
        .unwrap();
    s.set_cursor(&id, "inbox-id", &json!("https://graph.test/delta-inbox")).unwrap();
    s.set_cursor(&id, "archive-id", &json!("https://graph.test/delta-archive")).unwrap();
    let expected_cursors = json!({
        "inbox-id": "https://graph.test/delta-inbox",
        "archive-id": "https://graph.test/delta-archive"
    });
    let mut m1 = mail("In archive locally");
    m1["folder"] = json!("archive-id");
    s.merge_remote(&id, "opaque-graph-id-1", &m1, &[]).unwrap();
    let mid1 = s.remote_id(&id, "opaque-graph-id-1").unwrap().unwrap();
    s.mail_action(&id, &mid1, json!({"type":"mark read"})).unwrap();
    s.recheck(&id, &mid1).unwrap();
    s.unplaced(&id, &mid1, "Unsure", 1_000).unwrap();
    assert_eq!(s.unplaced_count(&id).unwrap(), 1);
    assert_eq!(s.discard_unplaced(&id, &mid1).unwrap(), Some(1));
    assert_eq!(s.cursors(&id).unwrap(), expected_cursors, "Graph delta cursors preserved on discard");
    assert_eq!(s.unplaced_count(&id).unwrap(), 0, "discarded message no longer user-unplaced");
    assert_eq!(s.recheck_note(&id, &mid1).unwrap(), json!({"discarded":true}));
    assert_eq!(s.queue_count(&id, &mid1).unwrap(), 0);
    assert_eq!(s.discard_unplaced(&id, &mid1).unwrap(), None, "second discard is a no-op");
    assert!(!s.retry_placement(&id, &mid1).unwrap(), "discarded message cannot be retried");
    assert_eq!(s.unplaced(&id, &mid1, "Late in-flight lookup", 2_000).unwrap(), None, "late pre-discard lookup cannot resurface unplaced");
    assert!(s.mail_record(&id, &mid1).unwrap().is_some(), "copy kept until targeted GET settles it");

    // Graph message stranded in unsynced folder (e.g. "junkemail") is also kept
    // with `discarded: true` so targeted GET settles it back to its real server
    // folder (or forgets on 404) without wiping cursors or re-importing as new.
    let mut m2 = mail("In junkemail alias");
    m2["folder"] = json!("junkemail");
    s.merge_remote(&id, "opaque-graph-id-2", &m2, &[]).unwrap();
    let mid2 = s.remote_id(&id, "opaque-graph-id-2").unwrap().unwrap();
    s.recheck(&id, &mid2).unwrap();
    assert_eq!(s.discard_unplaced(&id, &mid2).unwrap(), Some(0));
    assert_eq!(s.cursors(&id).unwrap(), expected_cursors, "Graph delta cursors preserved on discard");
    assert!(s.mail_record(&id, &mid2).unwrap().is_some());
    assert_eq!(s.recheck_note(&id, &mid2).unwrap(), json!({"discarded":true}));

    // Part B (IMAP): never forget a message whose folder is merely missing from
    // config["folders"] (e.g. after a transient short LIST), and move synthetic
    // folder copies back to a confirmed folder still in knownFolders.
    let imap_id = "imap-acct";
    s.save_config(
        imap_id,
        &json!({
            "provider":"imap",
            "folders":[
                {"id":"INBOX","name":"INBOX","role":"inbox"},
                {"id":"Junk","name":"Junk","role":"junk","synthetic":true}
            ],
            "knownFolders":{"INBOX":{},"Work":{"missing":1,"since":10}}
        }),
    )
    .unwrap();
    let r_work = crate::provider::imap::remote_key("Work", 7, 1);
    let mut m_work = mail("In Work");
    m_work["folder"] = json!("Work");
    s.merge_remote(imap_id, &r_work, &m_work, &[]).unwrap();
    let wid = s.remote_id(imap_id, &r_work).unwrap().unwrap();
    s.recheck(imap_id, &wid).unwrap();
    assert_eq!(s.discard_unplaced(imap_id, &wid).unwrap(), Some(0));
    assert_eq!(val(&s.mail_record(imap_id, &wid).unwrap().unwrap(), "/folder"), "Work", "never forgotten when folder is merely missing from config");

    let r_known = crate::provider::imap::remote_key("Work", 7, 2);
    let mut m_known = mail("Moved to synthetic Junk");
    m_known["folder"] = json!("Junk");
    s.merge_remote(imap_id, &r_known, &m_known, &[]).unwrap();
    let kid = s.remote_id(imap_id, &r_known).unwrap().unwrap();
    s.recheck(imap_id, &kid).unwrap();
    assert_eq!(s.discard_unplaced(imap_id, &kid).unwrap(), Some(0));
    assert_eq!(val(&s.mail_record(imap_id, &kid).unwrap().unwrap(), "/folder"), "Work", "moved back to knownFolder instead of forgotten");
}

#[test]
fn unqueue_atomically_writes_recheck_marker_and_keeps_concurrent_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut m = mail("Atomic unqueue");
    m["folder"] = json!("INBOX");
    s.merge_remote("acct", "r1", &m, &[]).unwrap();
    let id = s.remote_id("acct", "r1").unwrap().unwrap();
    s.mail_action("acct", &id, json!({"type":"move","value":"Archive"})).unwrap();
    let first_key = s.pending("acct").unwrap()[0].0.clone();
    // Simulate a second move queued concurrently while the first was in flight.
    s.mail_action("acct", &id, json!({"type":"move","value":"Trash"})).unwrap();
    assert!(s.unqueue("acct", &id, &first_key, true).unwrap());
    // Recheck marker (with moved destination) was written in the same transaction,
    // AND the later concurrent move survived!
    assert_eq!(val(&s.recheck_note("acct", &id).unwrap(), "/moved"), "Archive");
    assert_eq!(s.queued_actions("acct", &id).unwrap(), [json!({"type":"move","value":"Trash"})]);
    assert_eq!(s.queue_count("acct", &id).unwrap(), 1);
    // Even if there were no later changes (dirty == 0), a concurrent remove_remote
    // sees the recheck marker immediately and holds the message instead of deleting it.
    let mut m2 = mail("Single refused op");
    m2["folder"] = json!("INBOX");
    s.merge_remote("acct", "r2", &m2, &[]).unwrap();
    let id2 = s.remote_id("acct", "r2").unwrap().unwrap();
    s.mail_action("acct", &id2, json!({"type":"flag"})).unwrap();
    let k2 = s.pending("acct").unwrap().into_iter().find(|(_, j)| j["message"] == id2).unwrap().0;
    assert!(s.unqueue("acct", &id2, &k2, true).unwrap());
    assert_eq!(s.queue_count("acct", &id2).unwrap(), 0);
    assert_eq!(s.rechecks("acct").unwrap().iter().filter(|x| *x == &id2).count(), 1);
    s.remove_remote("acct", "INBOX", "r2").unwrap();
    assert!(s.mail_record("acct", &id2).unwrap().is_some(), "recheck written atomically prevented deletion");
}

#[test]
fn concurrent_move_queued_during_in_flight_gone_move_replays_after_locate() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        relocate: true,
        listed: vec![r#"(\HasNoChildren \Trash) "/" "Trash""#.into()],
        ..Default::default()
    }));
    let (_tmp, store, id, invoice) = fixture_account(&server);
    // Another client moved the message to Archive first, so Move 1 returns `gone`.
    // Move 1 carries report:"junk" (so coalesce_move keeps it) and Move 2 targets
    // Trash (modeling a move still queued behind an in-flight move that returns `gone`).
    // Move 2 MUST survive the `gone` result and replay from Archive -> Trash.
    server.lock().unwrap().elsewhere = Some("Archive".into());
    store.mail_action(&id, &invoice, crate::junk::move_to("Junk", Some("junk"))).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Trash"})).unwrap();
    let res = jobs::execute(&store, &id, json!({"op":"sync"}));
    assert!(res.is_ok(), "superseded gone move with later queued move succeeds: {res:?}");
    assert_eq!(invoice_state(&store, &id, &invoice).0, "Trash");
    assert_eq!(server.lock().unwrap().moves, ["Trash"], "later move replayed after locate");
    assert!(store.pending(&id).unwrap().is_empty());
    assert!(store.rechecks(&id).unwrap().is_empty());
}

#[test]
fn accounts_reads_junk_and_version_atomically_from_single_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    std::thread::scope(|scope| {
        let s_ref = &s;
        let id_ref = &id;
        let writer = scope.spawn(move || {
            for i in 0..40 {
                let addr = format!("s{i}@example.test");
                s_ref.change_junk_senders(id_ref, |list| list.block(&addr)).unwrap();
            }
        });
        for _ in 0..40 {
            let accs = s_ref.accounts().unwrap();
            let acc = accs.iter().find(|a| a.id == id).unwrap();
            // Every change_junk_senders adds exactly 1 unique blocked sender and
            // bumps junk_version by 1; a single snapshot guarantees equality.
            assert_eq!(
                acc.junk.blocked.len() as u64,
                acc.junk_version,
                "torn read: {} blocked vs version {}",
                acc.junk.blocked.len(),
                acc.junk_version
            );
        }
        writer.join().unwrap();
    });
}

#[test]
fn poisoned_imap_stops_queue_without_burning_attempts_on_remaining_rechecks() {
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState::default()));
    let (_tmp, store, id, inv1) = fixture_account(&server);
    // Add a second message and mark both for recheck; give m2 a pre-existing attempt/why.
    let mut m2 = store.record(&id, "Mail", &inv1).unwrap();
    m2["subject"] = json!("Second");
    m2["internetMessageId"] = json!("<second@example.test>");
    let r2 = crate::provider::imap::remote_key("INBOX", 42, 8);
    store.merge_remote(&id, &r2, &m2, &[]).unwrap();
    let inv2 = store.remote_id(&id, &r2).unwrap().unwrap();
    store.recheck(&id, &inv1).unwrap();
    store.recheck(&id, &inv2).unwrap();
    store.unplaced(&id, &inv2, "Original reason", 0).unwrap();
    // Hang up on lookup so the first recheck poisons the IMAP connection.
    {
        let mut s = server.lock().unwrap();
        s.elsewhere = Some("Archive".into());
        s.hang_up_on_lookup = true;
    }
    let _ = jobs::execute(&store, &id, json!({"op":"sync"}));
    let n1 = store.recheck_note(&id, &inv1).unwrap();
    let n2 = store.recheck_note(&id, &inv2).unwrap();
    // Whichever of inv1/inv2 was attempted first got 1 attempt added; the other
    // must NOT have burned an attempt or had its `why` overwritten!
    let (a1, a2) = (n1["attempts"].as_u64().unwrap_or(0), n2["attempts"].as_u64().unwrap_or(0));
    assert_eq!(a1 + a2, 2, "only one lookup attempt should occur before stopping on poison: n1={n1}, n2={n2}");
    if a1 == 1 {
        assert_eq!(a2, 1, "m2 did not burn an attempt");
        assert_eq!(val(&n2, "/why"), "Original reason", "m2's why was preserved");
    }
}

#[test]
fn change_folders_seeds_known_folders_and_skips_partial_imap_list_without_inbox() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    // Legacy account without knownFolders, with INBOX + Archive in folders.
    s.save_config(
        "acct",
        &json!({
            "provider":"imap",
            "folders":[
                {"id":"INBOX","name":"INBOX","role":"inbox"},
                {"id":"Archive","name":"Archive","role":"archive"}
            ]
        }),
    )
    .unwrap();
    // A partial IMAP LIST lacking selectable INBOX must seed knownFolders from
    // prior folders and NOT age out Archive or INBOX.
    s.change_folders("acct", Some(&json!([{"id":"Archive","name":"Archive","role":"archive"}])), None)
        .unwrap();
    let cfg = s.config("acct").unwrap();
    assert_eq!(cfg["knownFolders"], json!({"INBOX":{},"Archive":{}}), "seeded from prior folders without incrementing missing");

    // Now a valid IMAP LIST with INBOX but missing Archive records Archive missing=1.
    s.change_folders("acct", Some(&json!([{"id":"INBOX","name":"INBOX","role":"inbox"}])), None)
        .unwrap();
    let cfg = s.config("acct").unwrap();
    assert_eq!(cfg["knownFolders"]["Archive"]["missing"], 1);
    assert!(cfg["knownFolders"]["INBOX"].is_object());
}

#[test]
fn merge_remote_clears_recheck_only_on_complete_authoritative_state() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut m = mail("Exact confirm");
    m["folder"] = json!("INBOX");
    m["isRead"] = json!(false);
    m["flagged"] = json!(true);
    m["categories"] = json!(["Work"]);
    s.merge_remote("acct", "r1", &m, &[]).unwrap();
    let id = s.remote_id("acct", "r1").unwrap().unwrap();

    // Clean + recheck set + PARTIAL Graph delta patch (omits flagged/categories):
    // applies changed fields, but MUST NOT clear recheck so refused local flags
    // or categories don't stay stuck.
    s.recheck("acct", &id).unwrap();
    s.merge_remote("acct", "r1", &json!({"folder":"INBOX","isRead":false}), &[]).unwrap();
    assert_eq!(s.rechecks("acct").unwrap(), [id.clone()], "partial patch omitting flagged/categories keeps recheck");
    s.merge_remote("acct", "r1", &json!({"folder":"INBOX","isRead":true}), &[]).unwrap();
    assert_eq!(s.rechecks("acct").unwrap(), [id.clone()], "partial patch changing only isRead keeps recheck");
    assert_eq!(s.record("acct", "Mail", &id).unwrap()["isRead"], true);
    s.merge_remote("acct", "r1", &json!({"folder":"INBOX","isRead":true,"flagged":false}), &[]).unwrap();
    assert_eq!(s.rechecks("acct").unwrap(), [id.clone()], "partial patch omitting categories keeps recheck");
    s.merge_remote("acct", "r1", &json!({"folder":"INBOX","isRead":true,"categories":[]}), &[]).unwrap();
    assert_eq!(s.rechecks("acct").unwrap(), [id.clone()], "partial patch omitting flagged keeps recheck");

    // Clean (dirty == 0) + recheck set + COMPLETE authoritative state matching
    // local fields: clears recheck.
    s.merge_remote("acct", "r1", &json!({"folder":"INBOX","isRead":true,"flagged":false,"categories":[]}), &[]).unwrap();
    assert!(s.rechecks("acct").unwrap().is_empty(), "complete matching patch clears recheck");

    // Clean + recheck set + COMPLETE authoritative state with changed server flags:
    // updates flags AND clears recheck.
    s.recheck("acct", &id).unwrap();
    s.merge_remote("acct", "r1", &json!({"folder":"INBOX","isRead":false,"flagged":true,"categories":["Blue"]}), &[]).unwrap();
    assert!(s.rechecks("acct").unwrap().is_empty(), "complete changed patch clears recheck");
    let rec = s.record("acct", "Mail", &id).unwrap();
    assert_eq!((&rec["isRead"], &rec["flagged"], &rec["categories"]), (&json!(false), &json!(true), &json!(["Blue"])));

    // Dirty (queued change) + recheck set + complete patch: must NOT clear recheck.
    s.mail_action("acct", &id, json!({"type":"flag"})).unwrap();
    s.mail_action("acct", &id, json!({"type":"mark read"})).unwrap();
    s.recheck("acct", &id).unwrap();
    s.merge_remote("acct", "r1", &json!({"folder":"INBOX","isRead":false,"flagged":false,"categories":[]}), &[]).unwrap();
    assert_eq!(s.rechecks("acct").unwrap(), [id]);
}

#[test]
fn coalesce_move_preserves_graph_report_and_drain_omits_its_in_folder_when_later_move_queued() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut m1 = mail("Report keep");
    m1["folder"] = json!("Junk");
    s.ingest("acct", "m1", m1, &[]).unwrap();
    // Not-junk (with report) followed by plain move to Archive: must NOT drop report move.
    s.mail_action("acct", "m1", json!({"type":"move","value":"Inbox","report":"notJunk"})).unwrap();
    s.mail_action("acct", "m1", json!({"type":"move","value":"Archive"})).unwrap();
    let k1 = s.pending("acct").unwrap()[0].0.clone();
    assert!(!s.coalesce_move("acct", "m1", &k1).unwrap(), "must preserve report move");
    assert_eq!(s.queue_count("acct", "m1").unwrap(), 2);

    // Incompatible reports (junk then notJunk): must NOT drop earlier report move.
    s.ingest("acct", "m2", mail("Report flip"), &[]).unwrap();
    s.mail_action("acct", "m2", crate::junk::move_to("Junk", Some("junk"))).unwrap();
    s.mail_action("acct", "m2", json!({"type":"move","value":"Inbox","report":"notJunk"})).unwrap();
    let k2 = s.pending("acct").unwrap().into_iter().find(|(_, j)| j["message"] == "m2").unwrap().0;
    assert!(!s.coalesce_move("acct", "m2", &k2).unwrap());

    // Compatible reports (junk then junk): coalescing drops earlier move and recomputes dirty.
    s.ingest("acct", "m3", mail("Report same"), &[]).unwrap();
    s.mail_action("acct", "m3", crate::junk::move_to("JunkA", Some("junk"))).unwrap();
    s.mail_action("acct", "m3", crate::junk::move_to("JunkB", Some("junk"))).unwrap();
    let k3 = s.pending("acct").unwrap().into_iter().find(|(_, j)| j["message"] == "m3").unwrap().0;
    assert!(s.coalesce_move("acct", "m3", &k3).unwrap());
    assert_eq!(s.queue_count("acct", "m3").unwrap(), 1);

    // In drain_at, a refused move followed by another queued move must not claim
    // "It's in {folder}" while the later move is still queued.
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        move_replies: ["NO [NOPERM] Junk blocked".to_owned()].into(),
        relocate: true,
        ..Default::default()
    }));
    let (_tmp2, store, id, invoice) = fixture_account(&server);
    store.mail_action(&id, &invoice, crate::junk::move_to("Junk", Some("junk"))).unwrap();
    store.mail_action(&id, &invoice, json!({"type":"move","value":"Archive"})).unwrap();
    let err = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("The server refused to move a message to Junk"), "{err}");
    assert!(!err.contains("It's in INBOX"), "must not say It's in INBOX while Archive move is queued: {err}");
    assert_eq!(invoice_state(&store, &id, &invoice).0, "Archive", "later move replayed to Archive");
}

#[test]
fn migrate_junk_filtered_handles_batches_and_non_utf8_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    let now = chrono::Utc::now().timestamp();
    // Write >1050 legacy keys to span multiple 1000-entry migration batches.
    for i in 0..1050 {
        let mut msg = from("bad@x.test", &format!("Legacy {i}"));
        msg["internetMessageId"] = json!(format!("<legacy-{i}@x.test>"));
        s.write_legacy_junk_filtered(&id, &msg, now).unwrap();
    }
    // Also inject a malformed non-UTF8 key under junk-filtered.
    s.write_raw_junk_filtered(b"acct", &[0xff, 0xfe, 0x00, 0x80], now).unwrap();
    drop(s);

    // Store::open must succeed, migrate all 1050 valid keys across batches, and
    // delete the non-UTF8 key instead of failing.
    let s = Store::open(tmp.path()).unwrap();
    let keys = s.junk_filtered_keys(&id).unwrap();
    assert_eq!(keys.len(), 1050);
    assert!(keys.iter().all(|k| k.starts_with("v0:")));
    assert!(s.junk_filtered_keys("acct").unwrap().is_empty(), "non-UTF8 key deleted");
    assert_eq!(s.junk_filtered_migration_marker().unwrap().as_deref(), Some("1"));

    // Two-phase compaction marker: if a crash left the marker at "compact"
    // before compact_range finished, reopening resumes compaction and advances
    // the marker to "1" while preserving every migrated key.
    s.set_junk_filtered_migration_marker("compact").unwrap();
    assert_eq!(s.junk_filtered_migration_marker().unwrap().as_deref(), Some("compact"));
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.junk_filtered_migration_marker().unwrap().as_deref(), Some("1"));
    assert_eq!(s.junk_filtered_keys(&id).unwrap().len(), 1050);
}

#[test]
fn reconcile_throttle_breaks_without_calling_unplaced() {
    use crate::provider::fixtures::http;
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    let (url, log) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/messages/m1") | ("GET", "/v1.0/me/messages/m2") => {
                (429, json!({"error":{"code":"TooManyRequests"}}).to_string())
            }
            ("GET", p) if p.ends_with("/messages/delta") || p == "/v1.0/delta-start" => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta")}).to_string())
            }
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/junkemail") => (200, json!({"id":"junk-id","displayName":"Junk Email"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") => (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string()),
            _ => (200, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.set_cursor(&id, "inbox-id", &json!(format!("{url}/v1.0/delta-start"))).unwrap();
    let mut ids = vec![];
    for (r, subj) in [("m1", "First"), ("m2", "Second")] {
        let mut m = mail(subj);
        m["folder"] = json!("inbox-id");
        s.merge_remote(&id, r, &m, &[]).unwrap();
        let mid = s.remote_id(&id, r).unwrap().unwrap();
        s.recheck(&id, &mid).unwrap();
        ids.push(mid);
    }
    let err = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("429") || err.contains("TooManyRequests"), "{err}");
    let locates: Vec<_> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "GET" && r.path.starts_with("/v1.0/me/messages/m"))
        .cloned()
        .collect();
    assert_eq!(locates.len(), 1, "stopped after first throttled locate: {locates:?}");
    for mid in &ids {
        let note = s.recheck_note(&id, mid).unwrap();
        assert_eq!(note.get("attempts"), None, "throttled reconcile must not call unplaced: {note}");
    }
    assert_eq!(s.unplaced_count(&id).unwrap(), 0);
}

#[test]
fn discard_unplaced_outlook_settles_via_targeted_lookup_without_reapplying_blocked_sender() {
    use crate::provider::fixtures::http;
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    // Junk is enumerated BEFORE Inbox; incremental delta cursors are already
    // established; m1 is still in inbox-id on Graph, m2 was deleted (404).
    let (url, log) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/junkemail") => (200, json!({"id":"junk-id","displayName":"Junk Email"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({"value":[
                    {"id":"junk-id","displayName":"Junk Email","childFolderCount":0},
                    {"id":"inbox-id","displayName":"Inbox","childFolderCount":0}
                ]})
                .to_string(),
            ),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("GET", "/v1.0/me/messages/m1") => (
                200,
                json!({
                    "id":"m1",
                    "parentFolderId":"inbox-id",
                    "isRead":false,
                    "flag":{"flagStatus":"notFlagged"},
                    "categories":[]
                })
                .to_string(),
            ),
            ("GET", "/v1.0/me/messages/m2") => {
                (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string())
            }
            // Simulate delta endpoints returning incremental empty delta (with
            // next cursor) — verifying no full resync is triggered by discard.
            ("GET", "/v1.0/delta-junk") => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta-junk-2")}).to_string())
            }
            ("GET", "/v1.0/delta-inbox") => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta-inbox-2")}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[
                {"id":"junk-id","name":"Junk Email","role":"junk"},
                {"id":"inbox-id","name":"Inbox","role":"inbox"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.set_cursor(&id, "junk-id", &json!(format!("{url}/v1.0/delta-junk"))).unwrap();
    s.set_cursor(&id, "inbox-id", &json!(format!("{url}/v1.0/delta-inbox"))).unwrap();

    // Seed m1 (from blocked sender) in inbox-id, and m2 in inbox-id.
    let mut m1 = from("spammer@bad.test", "Promo");
    m1["folder"] = json!("inbox-id");
    m1["isRead"] = json!(false);
    m1["flagged"] = json!(false);
    m1["categories"] = json!([]);
    s.merge_remote(&id, "m1", &m1, &[]).unwrap();
    let mid1 = s.remote_id(&id, "m1").unwrap().unwrap();

    let mut m2 = from("spammer@bad.test", "Deleted on server");
    m2["folder"] = json!("inbox-id");
    s.merge_remote(&id, "m2", &m2, &[]).unwrap();
    let mid2 = s.remote_id(&id, "m2").unwrap().unwrap();

    // User blocks spammer@bad.test -> moves m1 & m2 locally to junk-id and queues moves.
    jobs::execute(
        &s,
        &id,
        json!({"op":"sender","body":{"address":"spammer@bad.test","list":"blocked","folder":"inbox-id","messages":[]}}),
    )
    .unwrap();
    assert_eq!(val(&s.record(&id, "Mail", &mid1).unwrap(), "/folder"), "junk-id");
    assert_eq!(val(&s.record(&id, "Mail", &mid2).unwrap(), "/folder"), "junk-id");
    // Also locally flip a flag on m1 so we verify targeted GET restores flags too.
    s.mail_action(&id, &mid1, json!({"type":"flag"})).unwrap();
    s.mail_action(&id, &mid1, json!({"type":"mark read"})).unwrap();

    // Suppose reconciliation failed and marked both unplaced, and the user clicks Discard.
    s.recheck(&id, &mid1).unwrap();
    s.unplaced(&id, &mid1, "Lookup failed", 1_000).unwrap();
    s.recheck(&id, &mid2).unwrap();
    s.unplaced(&id, &mid2, "Lookup failed", 1_000).unwrap();
    assert_eq!(s.unplaced_count(&id).unwrap(), 2);

    assert_eq!(s.discard_unplaced(&id, &mid1).unwrap(), Some(3));
    assert_eq!(s.discard_unplaced(&id, &mid2).unwrap(), Some(1));
    assert_eq!(s.unplaced_count(&id).unwrap(), 0);

    // Even if an in-flight sync prunes junk-id right now (where m1 is not listed
    // on Graph) and writes its delta cursor back, m1 is protected by `recheck`
    // and NOT deleted or re-imported.
    s.prune(&id, "junk-id", &std::collections::HashSet::new()).unwrap();
    assert!(s.mail_record(&id, &mid1).unwrap().is_some(), "recheck protects discarded message from in-flight prune");
    s.set_cursor(&id, "junk-id", &json!(format!("{url}/v1.0/delta-junk"))).unwrap();

    // Next sync settles m1 in place via targeted GET /me/messages/m1 and forgets
    // m2 on 404 ErrorItemNotFound — without wiping cursors or re-applying the
    // blocked-sender filter!
    let done = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(done["unplaced"], 0);
    let rec1 = s.mail_record(&id, &mid1).unwrap().expect("m1 restored in inbox-id");
    assert_eq!(val(&rec1, "/folder"), "inbox-id", "m1 restored to inbox-id without re-triggering blocked sender");
    assert_eq!(rec1["isRead"], false, "authoritative isRead restored");
    assert_eq!(rec1["flagged"], false, "authoritative flagged restored");
    assert_eq!(rec1["categories"], json!([]), "authoritative categories restored");
    assert_eq!(s.mail_record(&id, &mid2).unwrap(), None, "m2 forgotten on 404 ErrorItemNotFound");
    assert!(s.pending(&id).unwrap().is_empty(), "no re-queued Junk move");
    assert!(s.rechecks(&id).unwrap().is_empty(), "all discarded rechecks settled");
    // Verify incremental delta links were used (no full /messages/delta resync).
    let calls: Vec<String> = log.lock().unwrap().iter().map(|r| r.path.clone()).collect();
    assert!(!calls.iter().any(|p| p.contains("/messages/delta")), "must not trigger account-wide full resync: {calls:?}");
}

#[test]
fn discard_unplaced_outlook_transient_error_keeps_recheck_and_retries_quietly() {
    use crate::provider::fixtures::http;
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    let mode = std::sync::Arc::new(std::sync::Mutex::new("500"));
    let mode_for_http = mode.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("GET", "/v1.0/me/messages/m1") => match *mode_for_http.lock().unwrap() {
                "500" => (500, json!({"error":{"code":"ErrorInternalServerError"}}).to_string()),
                "429" => (429, json!({"error":{"code":"TooManyRequests"}}).to_string()),
                "403" => (403, json!({"error":{"code":"ErrorAccessDenied"}}).to_string()),
                _ => (
                    200,
                    json!({
                        "id":"m1",
                        "parentFolderId":"inbox-id",
                        "isRead":false,
                        "flag":{"flagStatus":"notFlagged"},
                        "categories":[]
                    })
                    .to_string(),
                ),
            },
            ("GET", "/v1.0/delta-inbox") => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta-inbox")}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.set_cursor(&id, "inbox-id", &json!(format!("{url}/v1.0/delta-inbox"))).unwrap();
    let mut m1 = mail("Transient");
    m1["folder"] = json!("junkemail");
    m1["isRead"] = json!(true);
    s.merge_remote(&id, "m1", &m1, &[]).unwrap();
    let mid = s.remote_id(&id, "m1").unwrap().unwrap();
    s.recheck(&id, &mid).unwrap();
    s.unplaced(&id, &mid, "Earlier", 1_000).unwrap();
    assert_eq!(s.discard_unplaced(&id, &mid).unwrap(), Some(0));

    let t = |secs: i64| chrono::DateTime::from_timestamp(secs, 0).unwrap();

    // Sync 1 (t=1000): transient 500 backs off (`attempts: 1`, `next: 1300`)
    // while keeping `discarded: true` and `unplaced_count == 0`.
    let err = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_000)).unwrap_err().to_string();
    assert!(err.contains("500"), "{err}");
    let note = s.recheck_note(&id, &mid).unwrap();
    assert_eq!(note["discarded"], true);
    assert_eq!(note["attempts"], 1);
    assert_eq!(note["next"], 1_300);
    assert_eq!(s.unplaced_count(&id).unwrap(), 0);
    assert!(s.mail_record(&id, &mid).unwrap().is_some());

    // Sync 2 (t=1100, within backoff): skips targeted GET and reports no error.
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_100)).unwrap();
    assert_eq!(done["unplaced"], 0);
    assert_eq!(s.recheck_note(&id, &mid).unwrap()["attempts"], 1);

    // Sync 3 (t=1300, after backoff): transient 429 reports throttled without
    // bumping attempts or resurfacing unplaced.
    *mode.lock().unwrap() = "429";
    let err = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_300)).unwrap_err().to_string();
    assert!(err.contains("429") || err.contains("TooManyRequests"), "{err}");
    assert_eq!(s.recheck_note(&id, &mid).unwrap()["attempts"], 1);
    assert_eq!(s.unplaced_count(&id).unwrap(), 0);

    // Sync 4 (t=1300): permanent 403 (`unsure`) after prior backoff clears
    // `discarded` so the user sees it as unplaced with Retry and Discard.
    *mode.lock().unwrap() = "403";
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_300)).unwrap();
    assert_eq!(done["unplaced"], 1);
    let note = s.recheck_note(&id, &mid).unwrap();
    assert!(note.get("discarded").is_none(), "resurfaced as unplaced: {note}");
    assert_eq!(note["attempts"], 2);
    assert_eq!(s.unplaced_count(&id).unwrap(), 1);

    // User clicks Retry -> server recovers with 200 OK -> settles folder and
    // isRead, clearing recheck.
    assert!(s.retry_placement(&id, &mid).unwrap());
    *mode.lock().unwrap() = "200";
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_300)).unwrap();
    assert_eq!(done["unplaced"], 0);
    assert!(s.rechecks(&id).unwrap().is_empty());
    let rec = s.mail_record(&id, &mid).unwrap().unwrap();
    assert_eq!(val(&rec, "/folder"), "inbox-id");
    assert_eq!(rec["isRead"], false);
}

#[test]
fn woken_message_blocked_moves_to_junk_loses_woke_at_and_preserves_conditional_snooze_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    let mut m = from("noisy@promo.test", "Snoozed promo");
    m["folder"] = json!("INBOX");
    s.merge_remote(&id, "r-snooze", &m, &[]).unwrap();
    let mid = s.remote_id(&id, "r-snooze").unwrap().unwrap();

    // Snooze the message, then wake it back into INBOX so it carries `wokeAt`.
    let wake_at = 1_800_000_100i64;
    let woke_now = 1_800_000_200i64;
    s.mail_action(
        &id,
        &mid,
        json!({"type":"snooze","value":"@snoozed","inbox":"INBOX","at":wake_at}),
    )
    .unwrap();
    assert_eq!(s.record(&id, "Mail", &mid).unwrap()["wakeAt"], wake_at);
    s.mail_action(
        &id,
        &mid,
        json!({"type":"wake","inbox":"INBOX","at":wake_at,"now":woke_now}),
    )
    .unwrap();
    let woken = s.record(&id, "Mail", &mid).unwrap();
    assert_eq!(val(&woken, "/folder"), "INBOX");
    assert_eq!(woken["wokeAt"], woke_now);

    // Blocking the sender moves the woken message to Spam (Junk) and clears
    // `wokeAt`/`wakeAt`, while coalesce_move refuses to drop the earlier
    // conditional snooze/wake moves (which carry `source` preconditions).
    jobs::execute(
        &s,
        &id,
        json!({"op":"sender","body":{"address":"noisy@promo.test","list":"blocked","folder":"INBOX","messages":[]}}),
    )
    .unwrap();
    let blocked = s.record(&id, "Mail", &mid).unwrap();
    assert_eq!(val(&blocked, "/folder"), "Spam");
    assert!(blocked.get("wokeAt").is_none(), "moving woken mail to Junk must clear wokeAt: {blocked}");
    assert!(blocked.get("wakeAt").is_none(), "moving woken mail to Junk must clear wakeAt: {blocked}");
    let pending = s.pending(&id).unwrap();
    assert!(pending.len() >= 3, "snooze, wake, and junk moves all queued: {pending:?}");
    let snooze_key = &pending[0].0;
    assert!(
        !s.coalesce_move(&id, &mid, snooze_key).unwrap(),
        "conditional snooze move must not be coalesced by later junk move"
    );

    // Removing the account deletes both junk families and `woke` keys cleanly.
    s.remove_account(&id).unwrap();
    assert!(s.pending(&id).unwrap().is_empty());
    assert!(s.rechecks(&id).unwrap().is_empty());
    assert!(s.junk_filtered_keys(&id).unwrap().is_empty());
}

#[test]
fn migrate_junk_filtered_crash_after_last_batch_and_mid_migration_still_compacts() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    let now = chrono::Utc::now().timestamp();
    // Case 1: crash mid-migration after batch 1 (unfinished legacy keys remain).
    for i in 0..1050 {
        let mut msg = from("bad@x.test", &format!("Mid {i}"));
        msg["internetMessageId"] = json!(format!("<mid-{i}@x.test>"));
        s.write_legacy_junk_filtered(&id, &msg, now).unwrap();
    }
    assert!(s.migrate_junk_filtered_rewrites_only(Some(1)).unwrap());
    assert_eq!(s.junk_filtered_migration_marker().unwrap().as_deref(), Some("migrating"));
    let mid_keys = s.junk_filtered_keys(&id).unwrap();
    assert!(mid_keys.iter().any(|k| !k.starts_with("v0:")), "unfinished batch remains");
    drop(s);

    // Reopen resumes remaining batches, runs compaction, then writes "1".
    let s = Store::open(tmp.path()).unwrap();
    assert!(s.junk_compacted, "mid-migration crash must compact before writing 1");
    assert_eq!(s.junk_filtered_migration_marker().unwrap().as_deref(), Some("1"));
    let keys = s.junk_filtered_keys(&id).unwrap();
    assert_eq!(keys.len(), 1050);
    assert!(keys.iter().all(|k| k.starts_with("v0:")));

    // Case 2: crash AFTER the last rewrite batch commits, BEFORE "compact" is written.
    // All keys are wrapped ("v0:"), zero legacy keys remain, marker is "migrating".
    let mut last = from("bad@x.test", "Final batch crash");
    last["internetMessageId"] = json!("<final-batch-crash@x.test>");
    s.write_legacy_junk_filtered(&id, &last, now).unwrap();
    assert!(s.migrate_junk_filtered_rewrites_only(None).unwrap());
    let after_rewrites = s.junk_filtered_keys(&id).unwrap();
    assert_eq!(after_rewrites.len(), 1051);
    assert!(after_rewrites.iter().all(|k| k.starts_with("v0:")), "only wrapped keys remain");
    assert_eq!(
        s.junk_filtered_migration_marker().unwrap().as_deref(),
        Some("migrating"),
        "rewrite batch wrote migrating marker atomically"
    );
    drop(s);

    // Next open sees "migrating" even with zero legacy keys left, compacts, then writes "1".
    let s = Store::open(tmp.path()).unwrap();
    assert!(s.junk_compacted, "crash after last rewrite batch must still compact before writing 1");
    assert_eq!(s.junk_filtered_migration_marker().unwrap().as_deref(), Some("1"));
    assert_eq!(s.junk_filtered_keys(&id).unwrap().len(), 1051);
    drop(s);

    // Subsequent open when already "1" does not compact again.
    let s = Store::open(tmp.path()).unwrap();
    assert!(!s.junk_compacted, "already migrated store skips compaction");
}

#[test]
fn graph_targeted_lookup_requires_complete_state_before_settling() {
    use crate::provider::fixtures::http;
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    let complete = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let complete_for_http = complete.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("PATCH", "/v1.0/me/messages/m1") => (403, json!({"error":{"code":"ErrorAccessDenied"}}).to_string()),
            ("GET", "/v1.0/me/messages/m1") => {
                if complete_for_http.load(std::sync::atomic::Ordering::SeqCst) {
                    (
                        200,
                        json!({
                            "id":"m1",
                            "parentFolderId":"inbox-id",
                            "isRead":false,
                            "flag":{"flagStatus":"notFlagged"},
                            "categories":[]
                        })
                        .to_string(),
                    )
                } else {
                    // Incomplete 200: has folder and isRead, omits flag and categories.
                    (200, json!({"id":"m1","parentFolderId":"inbox-id","isRead":false}).to_string())
                }
            }
            ("GET", "/v1.0/delta-inbox") => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta-inbox")}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.set_cursor(&id, "inbox-id", &json!(format!("{url}/v1.0/delta-inbox"))).unwrap();

    let mut m = mail("Refused flag");
    m["folder"] = json!("inbox-id");
    m["isRead"] = json!(false);
    m["flagged"] = json!(false);
    m["categories"] = json!([]);
    s.merge_remote(&id, "m1", &m, &[]).unwrap();
    let mid = s.remote_id(&id, "m1").unwrap().unwrap();

    // User flags the message locally; Graph refuses PATCH with 403.
    s.mail_action(&id, &mid, json!({"type":"flag"})).unwrap();
    assert_eq!(s.record(&id, "Mail", &mid).unwrap()["flagged"], true);

    let t = |secs: i64| chrono::DateTime::from_timestamp(secs, 0).unwrap();
    // Incomplete 200 on locate: must NOT settle or delete recheck; backs off instead.
    let err = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_000)).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");
    assert_eq!(s.rechecks(&id).unwrap(), vec![mid.clone()], "recheck must stay after incomplete locate");
    let note = s.recheck_note(&id, &mid).unwrap();
    assert_eq!(note["attempts"], 1, "incomplete locate recorded attempt for backoff: {note}");
    assert_eq!(s.unplaced_count(&id).unwrap(), 1);

    // Store::settle directly also refuses an incomplete answer for Outlook.
    assert!(
        s.settle(&id, &mid, &json!({"remote":"m1","folder":"inbox-id","isRead":false})).is_err(),
        "settle must reject incomplete Outlook state"
    );
    assert_eq!(s.rechecks(&id).unwrap(), vec![mid.clone()]);

    // Complete 200 on next sync settles authoritative state and clears recheck.
    complete.store(true, std::sync::atomic::Ordering::SeqCst);
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_000)).unwrap();
    assert_eq!(done["unplaced"], 0);
    assert!(s.rechecks(&id).unwrap().is_empty(), "complete locate clears recheck");
    let settled = s.record(&id, "Mail", &mid).unwrap();
    assert_eq!(settled["flagged"], false, "refused local flag reverted to server state");
    assert_eq!(settled["categories"], json!([]));
}

#[test]
fn move_coalescing_barrier_at_conditional_snooze_and_source_gone_preserves_plain_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);

    // Exact scenario: Archive -> INBOX (plain move), then snooze from INBOX
    // (conditional timed move with source/@snoozed), then plain move to Junk,
    // all before replay.
    let mut m = mail("Barrier test");
    m["folder"] = json!("Archive");
    m["internetMessageId"] = json!("");
    s.merge_remote(&id, r#"["Archive",42,7]"#, &m, &[]).unwrap();
    let mid = s.remote_id(&id, r#"["Archive",42,7]"#).unwrap().unwrap();

    s.mail_action(&id, &mid, json!({"type":"move","value":"INBOX"})).unwrap();
    s.mail_action(&id, &mid, json!({"type":"snooze","value":"@snoozed","inbox":"INBOX","at":1_800_000_100i64})).unwrap();
    s.mail_action(&id, &mid, crate::junk::move_to("Spam", None)).unwrap();

    let pending = s.pending(&id).unwrap();
    assert_eq!(pending.len(), 3, "all three moves queued: {pending:?}");
    let (k_inbox, _) = &pending[0];
    let (k_snooze, _) = &pending[1];
    assert!(
        !s.coalesce_move(&id, &mid, k_inbox).unwrap(),
        "plain move before conditional snooze must NOT be dropped across snooze barrier"
    );
    assert_eq!(s.queue_count(&id, &mid).unwrap(), 3);

    // If source_gone fires for the conditional snooze without a remote identity
    // (as IMAP without Message-ID produces) while a later plain Junk move is
    // still queued, it must NOT delete the local record or the Junk move.
    assert!(
        s.source_gone(&id, &mid, k_snooze, &json!({"gone":true})).unwrap(),
        "source_gone with later plain changes marks recheck"
    );
    let kept = s.mail_record(&id, &mid).unwrap().expect("local record must NOT be silently deleted");
    assert_eq!(val(&kept, "/folder"), "Spam");
    assert!(kept.get("wakeAt").is_none());
    let left = s.queued_actions(&id, &mid).unwrap();
    assert_eq!(left.len(), 2, "only the conditional snooze was dropped; plain moves kept: {left:?}");
    assert_eq!(left.last().unwrap()["value"], "Spam");
    assert_eq!(s.rechecks(&id).unwrap(), vec![mid.clone()]);

    // End-to-end IMAP test without Message-ID: message starts in INBOX on the
    // client (and was moved to Archive on the server before replay). Snooze
    // (from INBOX) meets the wrong source so locate_timed answers gone without
    // remote, and a later Junk move is queued. Sync must NOT delete the record
    // or drop the Junk move silently.
    let server = std::sync::Arc::new(std::sync::Mutex::new(crate::provider::fixtures::ImapState {
        snoozed_folder: true,
        extra: vec![(
            "INBOX".into(),
            21,
            b"From: Sender <s@example.test>\r\nSubject: NoMsgId\r\n\r\nBody".to_vec(),
            crate::provider::fixtures::INVOICE_DATE.into(),
        )],
        ..Default::default()
    }));
    let (_tmp2, store, acct, _) = fixture_account(&server);
    let no_mid = store.remote_id(&acct, r#"["INBOX",42,21]"#).unwrap().unwrap();
    // Snooze from INBOX, then user moves to Junk while server moves it to Archive.
    store
        .mail_action(&acct, &no_mid, json!({"type":"snooze","value":"@snoozed","inbox":"INBOX","at":1_800_000_100i64}))
        .unwrap();
    store
        .mail_action(&acct, &no_mid, crate::junk::move_to("Junk", None))
        .unwrap();
    // Another client moved UID 21 out of INBOX to Archive before replay.
    server.lock().unwrap().extra[0].0 = "Archive".into();
    let done = jobs::execute(&store, &acct, json!({"op":"sync"})).unwrap();
    assert!(
        store.mail_record(&acct, &no_mid).unwrap().is_some(),
        "IMAP source_gone without Message-ID must keep record when plain Junk move waits"
    );
    let remaining = store.queued_actions(&acct, &no_mid).unwrap();
    assert_eq!(remaining.len(), 1, "plain Junk move preserved: {remaining:?}");
    assert_eq!(remaining[0]["value"], "Junk");
    assert_eq!(done["unplaced"], 1, "surfaced as unplaced so user can Retry or Discard");

    // Also verify the full Archive -> Inbox -> Snooze -> Junk sequence replays
    // in order without coalescing dropping the Archive -> Inbox move!
    let current_folder = std::sync::Arc::new(std::sync::Mutex::new("archive-id".to_owned()));
    let folder_for_http = current_folder.clone();
    let seen_moves = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let moves_for_http = seen_moves.clone();
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    let (url, _) = crate::provider::fixtures::http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/archive") => (200, json!({"id":"archive-id","displayName":"Archive"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/junkemail") => (200, json!({"id":"junk-id","displayName":"Junk Email"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({"value":[
                    {"id":"inbox-id","displayName":"Inbox","childFolderCount":0},
                    {"id":"archive-id","displayName":"Archive","childFolderCount":0},
                    {"id":"snoozed-id","displayName":"Snoozed","childFolderCount":0},
                    {"id":"junk-id","displayName":"Junk Email","childFolderCount":0}
                ]})
                .to_string(),
            ),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("GET", "/v1.0/me/messages/m-seq") => {
                let f = folder_for_http.lock().unwrap().clone();
                (200, json!({"id":"m-seq","parentFolderId":f,"isRead":false}).to_string())
            }
            ("POST", "/v1.0/me/messages/m-seq/move") | ("POST", "/v1.0/me/mailFolders/inbox-id/messages/m-seq/move") => {
                let dest = val(&serde_json::from_str::<Value>(&r.body).unwrap_or_default(), "/destinationId");
                *folder_for_http.lock().unwrap() = dest.clone();
                moves_for_http.lock().unwrap().push(dest.clone());
                (200, json!({"id":"m-seq","parentFolderId":dest}).to_string())
            }
            ("GET", p) if p.starts_with("/v1.0/delta-") => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}{p}")}).to_string())
            }
            _ => (200, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp3 = tempfile::tempdir().unwrap();
    let store3 = Store::open(tmp3.path()).unwrap();
    let acct3 = store3
        .connect_account(json!({
            "provider":"outlook","email":"seq@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"archive-id","name":"Archive","role":"archive"},
                {"id":"snoozed-id","name":"Snoozed","role":""},
                {"id":"junk-id","name":"Junk Email","role":"junk"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    for fid in ["inbox-id", "archive-id", "snoozed-id", "junk-id"] {
        store3.set_cursor(&acct3, fid, &json!(format!("{url}/v1.0/delta-{fid}"))).unwrap();
    }
    let mut seq_m = mail("Barrier sequence");
    seq_m["folder"] = json!("archive-id");
    store3.merge_remote(&acct3, "m-seq", &seq_m, &[]).unwrap();
    let mid3 = store3.remote_id(&acct3, "m-seq").unwrap().unwrap();
    store3.mail_action(&acct3, &mid3, json!({"type":"move","value":"inbox-id"})).unwrap();
    store3.mail_action(&acct3, &mid3, json!({"type":"snooze","value":"@snoozed","inbox":"inbox-id","at":1_800_000_100i64})).unwrap();
    store3.mail_action(&acct3, &mid3, crate::junk::move_to("junk-id", None)).unwrap();
    jobs::execute(&store3, &acct3, json!({"op":"sync"})).unwrap();
    assert_eq!(
        *seen_moves.lock().unwrap(),
        vec!["inbox-id", "snoozed-id", "junk-id"],
        "Archive -> Inbox -> Snoozed -> Junk replayed in full without coalescing across snooze"
    );
    assert_eq!(val(&store3.record(&acct3, "Mail", &mid3).unwrap(), "/folder"), "junk-id");
    assert!(store3.pending(&acct3).unwrap().is_empty());
}

#[test]
fn discarded_outlook_unsure_resurfaces_after_backoff_and_5xx_backs_off() {
    use crate::provider::fixtures::http;
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    let mode = std::sync::Arc::new(std::sync::Mutex::new("403"));
    let mode_for_http = mode.clone();
    let (url, log) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("GET", "/v1.0/me/messages/m-unsure") | ("GET", "/v1.0/me/messages/m-500") => {
                match *mode_for_http.lock().unwrap() {
                    "403" => (403, json!({"error":{"code":"ErrorAccessDenied"}}).to_string()),
                    _ => (500, json!({"error":{"code":"ErrorInternalServerError"}}).to_string()),
                }
            }
            ("GET", "/v1.0/delta-inbox") => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta-inbox")}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"me@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.set_cursor(&id, "inbox-id", &json!(format!("{url}/v1.0/delta-inbox"))).unwrap();
    let t = |secs: i64| chrono::DateTime::from_timestamp(secs, 0).unwrap();

    // (a) Persistent `unsure` on a discarded Outlook message backs off once,
    // then surfaces again as unplaced so the user sees Retry and Discard.
    let mut m1 = mail("Persistent unsure");
    m1["folder"] = json!("inbox-id");
    s.merge_remote(&id, "m-unsure", &m1, &[]).unwrap();
    let mid1 = s.remote_id(&id, "m-unsure").unwrap().unwrap();
    s.recheck(&id, &mid1).unwrap();
    s.unplaced(&id, &mid1, "Earlier", 900).unwrap();
    assert_eq!(s.discard_unplaced(&id, &mid1).unwrap(), Some(0));

    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_000)).unwrap();
    assert_eq!(done["unplaced"], 0, "first unsure backs off quietly");
    assert_eq!(s.recheck_note(&id, &mid1).unwrap()["discarded"], true);
    assert_eq!(s.recheck_note(&id, &mid1).unwrap()["next"], 1_300);

    // During backoff: no targeted GET.
    let before = log.lock().unwrap().iter().filter(|r| r.path.contains("/me/messages/m-unsure")).count();
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_100)).unwrap();
    assert_eq!(done["unplaced"], 0);
    let after = log.lock().unwrap().iter().filter(|r| r.path.contains("/me/messages/m-unsure")).count();
    assert_eq!(before, after, "skipped during backoff");

    // After backoff (t=1300): still `unsure` -> resurfaces as unplaced!
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_300)).unwrap();
    assert_eq!(done["unplaced"], 1, "resurfaced as unplaced after backoff");
    assert_eq!(s.unplaced_count(&id).unwrap(), 1);
    assert!(s.recheck_note(&id, &mid1).unwrap().get("discarded").is_none());
    // Both Retry and Discard are available again.
    assert!(s.retry_placement(&id, &mid1).unwrap());
    assert_eq!(s.discard_unplaced(&id, &mid1).unwrap(), Some(0));

    // Settle mid1 out of the way before testing (b).
    assert!(s.settle(&id, &mid1, &json!({"gone":true})).unwrap());

    // (b) Discarded + transient 5xx backs off instead of re-reporting error on every sync.
    *mode.lock().unwrap() = "500";
    let mut m2 = mail("Transient 5xx");
    m2["folder"] = json!("inbox-id");
    s.merge_remote(&id, "m-500", &m2, &[]).unwrap();
    let mid2 = s.remote_id(&id, "m-500").unwrap().unwrap();
    s.recheck(&id, &mid2).unwrap();
    s.unplaced(&id, &mid2, "Earlier", 900).unwrap();
    assert_eq!(s.discard_unplaced(&id, &mid2).unwrap(), Some(0));

    let err = jobs::run_at(&s, &id, json!({"op":"sync"}), t(2_000)).unwrap_err().to_string();
    assert!(err.contains("500"), "{err}");
    assert_eq!(s.recheck_note(&id, &mid2).unwrap()["next"], 2_300);

    // Next sync within backoff: no HTTP GET and no repeated 500 error!
    let before500 = log.lock().unwrap().iter().filter(|r| r.path.contains("/me/messages/m-500")).count();
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(2_100)).unwrap();
    assert_eq!(done["unplaced"], 0);
    let after500 = log.lock().unwrap().iter().filter(|r| r.path.contains("/me/messages/m-500")).count();
    assert_eq!(before500, after500, "5xx on discarded backs off without re-querying");

    // Once backoff elapses (t=2300), retries and backs off further (600s).
    let err = jobs::run_at(&s, &id, json!({"op":"sync"}), t(2_300)).unwrap_err().to_string();
    assert!(err.contains("500"), "{err}");
    assert_eq!(s.recheck_note(&id, &mid2).unwrap()["next"], 2_900);
}
