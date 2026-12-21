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
            ("GET", _) => (200, json!({"id":id,"parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":"focused"})),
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
            ("GET", _) => (200, json!({"id":id,"parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":"focused"})),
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
                assert!(query.contains(",type,originalStart"), "{query}");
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
        ("\u{2068}Ann Lee\u{2069}".to_owned(), "\u{2068}Lunch?\u{2069}".to_owned())
    );
    assert_eq!(
        crate::new_mail_text(&[m("", " ")], ""),
        ("Unknown sender".to_owned(), "(no subject)".to_owned())
    );
    let many = [m("Ann", "a"), m("Bo", "b"), m("Ann", "c"), m("Cy", "d"), m("Di", "e")];
    assert_eq!(
        crate::new_mail_text(&many, "me@x.test"),
        (
            "5 new messages in \u{2066}me@x.test\u{2069}".to_owned(),
            "From \u{2068}Ann\u{2069}, \u{2068}Bo\u{2069}, \u{2068}Cy\u{2069} and 1 more".to_owned()
        )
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
    // A shortcut or library file is never saved, under its own name or another.
    let mut leaky = mail("Library");
    leaky["attachments"] = json!([{"name":"x.library-ms","contentType":"application/octet-stream","contentBytes":"TVo="}]);
    s.ingest(&id, "m4", leaky, &[]).unwrap();
    let library = crate::attachments::summary(&s.record(&id, "Mail", "m4").unwrap()["attachments"])[0]["id"].clone();
    for (message, file, name) in [("m4", &library, "x.library-ms"), ("m4", &library, "x.txt"), ("m1", &json!(invoice), "invoice.lnk")] {
        let target = tmp.path().join(name);
        let err = jobs::execute(&s, &id, json!({"op":"save-attachment","kind":"Mail","id":message,"file":file,
            "path":target.to_string_lossy()})).unwrap_err();
        assert!(err.to_string().contains("won't save"), "{err}");
        assert!(!target.exists());
    }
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
    let clean_details = crate::bidi::strip_bidi_controls(&details);
    assert!(clean_details.contains("Organizer: Ann Lee <ann@x.test>") && clean_details.contains("Your response: No response yet"), "{details}");
    assert!(clean_details.contains("Bo <bo@y.test> · Accepted, optional") && clean_details.contains("Reminder: 15 minutes before"), "{details}");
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
    assert_eq!(rx.recv_timeout(wait).unwrap(), "Reminder: \u{2068}Call\u{2069}");
    // Refused, so not recorded; it is tried again and then recorded.
    assert_eq!(rx.recv_timeout(wait).unwrap(), "Reminder: \u{2068}Call\u{2069}");
    let recorded = Instant::now();
    while s.reminded(here).unwrap().is_empty() && recorded.elapsed() < wait {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(s.reminded(here).unwrap().len(), 1);
    // A new event's reminder registers at once, not on the next poll.
    let added = Instant::now();
    add("Standup");
    assert_eq!(rx.recv_timeout(wait).unwrap(), "Reminder: \u{2068}Standup\u{2069}");
    assert!(added.elapsed() < std::time::Duration::from_secs(2), "{:?}", added.elapsed());
    // Mail traffic doesn't wake it and nothing shows twice.
    s.ingest(&account, "m1", mail("hello"), &[]).unwrap();
    assert!(rx.recv_timeout(std::time::Duration::from_millis(600)).is_err());
    // Switching the calendar back on reminds for it.
    s.show_calendar(&account, "fam", true).unwrap();
    assert_eq!(rx.recv_timeout(wait).unwrap(), "Reminder: \u{2068}Hidden party\u{2069}");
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
    assert_eq!(banner(&s), "Automatic replies are on for \u{2066}me@outlook.com\u{2069} until Dec 27, 2026 17:00 (Pacific Standard Time).");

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
fn trusted_auth_host_rejects_ip_literals_in_any_spelling() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let account = |email: &str, host: &str| {
        s.connect_account(json!({"email":email,"provider":"imap","imapHost":host,"smtpHost":"127.0.0.1",
            "imapPort":1,"smtpPort":1,"imapTls":"TLS","smtpTls":"TLS","username":email,"password":"x","folders":[]})).unwrap()
    };
    for (i, host) in ["[::1]", "[2001:db8::1]", " [::1]. ", "127.0.0.1", "::1", "LOCALHOST.", "[127.0.0.1]"].iter().enumerate() {
        let id = account(&format!("ip{i}@x.test"), host);
        assert_eq!(s.trusted_auth_host(&id).unwrap(), None, "{host:?} must never be a trusted authserv-id");
    }
    let named = account("named@x.test", " Mail.Example.TEST. ");
    assert_eq!(s.trusted_auth_host(&named).unwrap().as_deref(), Some("mail.example.test"));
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
    let queues = WorkQueues { inspect: local.clone(), sign_in: local.clone(), toggles: local.clone(), local, provider };
    let submit = |account: &str, op: &str| queues.submit(Work { pending: None,
        sign_in: None,
        account: account.into(), view: u64::MAX, form: u64::MAX,
        request: json!({"op":op}), category_toggle: None, _files: vec![],
    }, "outlook");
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
    {
        let _en = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        assert_eq!(submission_status(&json!({"notice":"Copy failed"})), "Message submitted. Copy failed");
        assert_eq!(submission_status(&json!({"cancelled":true,"notice":"Check Sent"})), "Returned to Drafts. Check Sent");
    }
    {
        let _ar = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        assert_eq!(
            submission_status(&json!({"notice":"Copy failed"})),
            format!("{} Copy failed", crate::i18n::tr("Message submitted."))
        );
        assert_eq!(
            submission_status(&json!({"cancelled":true,"notice":"Check Sent"})),
            format!("{} Check Sent", crate::i18n::tr("Returned to Drafts."))
        );
    }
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
    assert_eq!(junk(&id), Some(("junkemail".into(), "Junk Email".into(), "junk".into(), false)), "Graph's well-known name");
    assert_eq!(junk("sample"), Some(("Junk".into(), "Junk".into(), "junk".into(), false)));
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
                json!({"id":"m1","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":"focused"}).to_string(),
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
                    "categories":[],
                    "inferenceClassification":"focused"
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
                        "categories":[],
                        "inferenceClassification":"focused"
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

    // Sync 4 (t=1300): first permanent 403 (`unsure`) after a transient 500 must NOT
    // count the prior 500 toward resurfacing: stays `discarded: true` with `unsureAttempts: 1`.
    *mode.lock().unwrap() = "403";
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_300)).unwrap();
    assert_eq!(done["unplaced"], 0, "transient 500 must not count toward resurfacing");
    let note = s.recheck_note(&id, &mid).unwrap();
    assert_eq!(note["discarded"], true);
    assert_eq!(note["attempts"], 2);
    assert_eq!(note["unsureAttempts"], 1);
    assert_eq!(note["next"], 1_900);
    assert_eq!(s.unplaced_count(&id).unwrap(), 0);

    // Sync 5 (t=1900): second permanent 403 (`unsure`) past backoff clears
    // `discarded` so the user sees it as unplaced with Retry and Discard.
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_900)).unwrap();
    assert_eq!(done["unplaced"], 1);
    let note = s.recheck_note(&id, &mid).unwrap();
    assert!(note.get("discarded").is_none(), "resurfaced as unplaced on 2nd unsure: {note}");
    assert!(note.get("unsureAttempts").is_none());
    assert_eq!(note["attempts"], 3);
    assert_eq!(s.unplaced_count(&id).unwrap(), 1);

    // User clicks Retry -> server recovers with 200 OK -> settles folder and
    // isRead, clearing recheck.
    assert!(s.retry_placement(&id, &mid).unwrap());
    *mode.lock().unwrap() = "200";
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_900)).unwrap();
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
                            "categories":[],
                            "inferenceClassification":"focused"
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

#[test]
fn snoozed_category_is_not_a_pending_move_and_survives_reclassification() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","provider":"outlook","folders":[]})).unwrap();
    s.ingest("a", "m1", imap_mail("Inbox", "Bill", "2026-12-10T01:00:00Z", "Ann", "<1@x>", "", ""), &[]).unwrap();
    s.mail_action("a", "m1", json!({"type":"categorize","value":"@snoozed"})).unwrap();
    assert_eq!(s.pending("a").unwrap().len(), 1);
    assert!(!s.has_pending_moves("a").unwrap());
    s.mail_action("a", "m1", json!({"type":"classify","value":"other"})).unwrap();
    let other = s.mail_tab("a", "Inbox", "", 0, false, false, Some("other"), &|| false).unwrap();
    assert_eq!(other[0].categories, ["@snoozed"]);
    assert_eq!(s.mail("a", "Inbox", "category:@snoozed", 0, false, false, &|| false).unwrap()[0].tab, "other");
    s.mail_action("a", "m1", json!({"type":"move","value":"@snoozed"})).unwrap();
    assert!(s.has_pending_moves("a").unwrap());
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
    for (status, code) in [(403, "ErrorAccessDenied"), (404, "ErrorItemNotFound")] {
        let (url, _) = graph_fixture(move |method, _, _, _, _| {
            if method == "GET" && status == 403 {
                return (
                    200,
                    json!({
                        "id": "r",
                        "parentFolderId": "Inbox",
                        "isRead": false,
                        "flag": {"flagStatus": "notFlagged"},
                        "categories": ["Old"],
                        "inferenceClassification": "focused"
                    }),
                );
            }
            graph_error(status, code)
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
        let drain_result = jobs::drain(&s, &a, &config);
        jobs::drain_calendar_queue(&s, &a, &config).unwrap();
        assert!(s.pending(&a).unwrap().is_empty(), "terminal {status}/{code} must not wedge mail queue");
        assert!(s.rechecks(&a).unwrap().is_empty(), "terminal {status}/{code} must finish settling");
        assert!(s.pending_calendar(&a).unwrap().is_empty());
        if status == 403 {
            let err = drain_result.unwrap_err().to_string();
            assert!(err.contains("refused"), "expected refused error, got: {err}");
            assert_eq!(
                s.record(&a, "Mail", &id).unwrap()["categories"],
                json!(["Old"]),
                "refused 403 must reconcile categories back to server state"
            );
            s.merge_remote(&a, "r", &json!({"subject":"Updated"}), &[]).unwrap();
            assert_eq!(s.record(&a, "Mail", &id).unwrap()["subject"], "Updated");
        } else {
            drain_result.unwrap();
            assert!(
                s.record(&a, "Mail", &id).is_err(),
                "404 ErrorItemNotFound must go through gone -> settle -> forget"
            );
            assert!(s.remote_id(&a, "r").unwrap().is_none());
        }
        let version = s.organizer_version(&a, "calendar").unwrap();
        s.cache_organizer(&a, "calendar", &version, "work", Some(&json!({"id":"work","categories":[]}))).unwrap();
        assert_eq!(s.record(&a, "calendar", "work").unwrap()["categories"], json!([]));
    }

    // Transient 404 (not ErrorItemNotFound / ErrorFolderNotFound) must retry instead of dropping.
    let (url, _) = graph_fixture(move |_, _, _, _, _| graph_error(404, "ErrorTransientNotFound"));
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    let config = s.config(&a).unwrap();
    s.merge_remote(&a, "r", &json!({"folder":"Inbox","categories":[]}), &[]).unwrap();
    let id = s.remote_id(&a, "r").unwrap().unwrap();
    s.mail_action(&a, &id, json!({"type":"categorize","value":"Work"})).unwrap();
    assert!(jobs::drain(&s, &a, &config).is_err(), "transient 404 must fail for retry");
    assert_eq!(s.pending(&a).unwrap().len(), 1, "transient 404 must keep category change queued");
    assert!(s.rechecks(&a).unwrap().is_empty());
}

fn active_old_to_new_rename() -> crate::store::CategoryRenameMigration {
    crate::store::CategoryRenameMigration {
        old_name: "Old".into(),
        new_name: "New".into(),
        master_updated: true,
        ..case_checkpoint()
    }
}

#[test]
fn sync_replays_rule_before_category_rename() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    s.save_config("a", &json!({"id":"a","provider":"outlook"})).unwrap();
    s.save_category_rename_migration("a", &active_old_to_new_rename()).unwrap();
    let rule = json!({
        "enabled":true,
        "conditions":[{"field":"subject","op":"equals","value":"Match"}],
        "actions":[{"type":"categorize","value":"Old"}]
    });
    s.merge_remote("a", "r", &json!({"folder":"Inbox","subject":"Match"}), &[rule]).unwrap();
    let id = s.remote_id("a", "r").unwrap().unwrap();
    assert_eq!(s.record("a", "Mail", &id).unwrap()["categories"], json!(["New"]));
    let actions: Vec<_> = s.pending("a").unwrap().into_iter().map(|(_, entry)| {
        assert_eq!(entry["message"], id);
        entry["action"].clone()
    }).collect();
    assert_eq!(actions, [
        json!({"type":"categorize","value":"Old"}),
        json!({"type":"uncategorize","value":"Old"}),
        json!({"type":"categorize","value":"New"}),
    ]);
}

#[test]
fn rename_batches_reclassify_and_mail_action_share_conversation_without_deadlocks() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    s.save_config("a", &json!({"id":"a","provider":"outlook"})).unwrap();
    for i in 0..66 {
        let sender = if i == 0 { "alice@example.test" } else { "bob@example.test" };
        let categories = if i < 2 { vec![] } else { vec!["Old"] };
        s.ingest("a", &format!("m{i:02}"), json!({
            "folder":"Inbox","conversationId":"shared","categories":categories,
            "inferenceClassification":"focused","from":{"emailAddress":{"address":sender}}
        }), &[]).unwrap();
    }
    let rows = s.conversations("a", "Inbox", 0, "", &|| false).unwrap();
    assert_eq!(rows[0].count, 66);
    let mut migration = active_old_to_new_rename();
    s.save_category_rename_migration("a", &migration).unwrap();
    let gate = Barrier::new(3);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            gate.wait();
            s.apply_rename_batches("a", &mut migration, 2, usize::MAX).unwrap();
        });
        scope.spawn(|| {
            gate.wait();
            for i in 0..64 {
                let tab = if i % 2 == 0 { "other" } else { "focused" };
                assert_eq!(s.reclassify_sender_in_inbox("a", "Inbox", "alice@example.test", tab, true).unwrap(), 1);
            }
        });
        scope.spawn(|| {
            gate.wait();
            for i in 0..64 {
                let op = if i % 2 == 0 { "flag" } else { "unflag" };
                s.mail_action("a", "m01", json!({"type":op})).unwrap();
            }
        });
    });
    assert_eq!(migration.affected_messages, 64);
    assert_eq!(s.deadlocks.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert_eq!(s.conversation_counts("a", "Inbox", &rows[0].conversation).unwrap().0, 66);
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

#[test]
fn outlook_focused_inbox_sync_tabs_unread_counts_and_overrides() {
    let overrides_state = Arc::new(Mutex::new(vec![json!({
        "id": "ov-initial",
        "classifyAs": "other",
        "senderEmailAddress": {"name": "Promo", "address": "promo@shop.test"}
    })]));
    let ov_ref = overrides_state.clone();
    let (url, log) = graph_fixture(move |method, path, _query, body, base| {
        let folder = |id: &str, name: &str| json!({"id":id,"displayName":name,"childFolderCount":0});
        match (method, path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                graph_error(404, "ErrorFolderNotFound")
            }
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[folder("inbox-id", "Inbox")]})),
            ("GET", p) if p.ends_with("/messages/delta") => {
                let mail = |id: &str, subject: &str, sender: &str, tab: &str, read: bool, hour: u32| {
                    json!({
                        "id": id,
                        "subject": subject,
                        "isRead": read,
                        "flag": {"flagStatus": "notFlagged"},
                        "conversationId": format!("conv-{id}"),
                        "inferenceClassification": tab,
                        "categories": [],
                        "receivedDateTime": format!("2026-12-10T{hour:02}:00:00Z"),
                        "from": {"emailAddress": {"name": sender, "address": sender}},
                        "body": {"contentType": "text", "content": "Body"}
                    })
                };
                (
                    200,
                    json!({
                        "value": [
                            mail("m1", "Board deck", "boss@corp.test", "focused", false, 10),
                            mail("m2", "Lunch", "friend@corp.test", "focused", true, 9),
                            mail("m3", "Weekly deals", "deals@shop.test", "other", false, 8),
                            mail("m4", "More deals", "deals@shop.test", "other", false, 7),
                        ],
                        "@odata.deltaLink": format!("{base}/v1.0/cursor/inbox")
                    }),
                )
            }
            ("GET", p) if p.starts_with("/v1.0/cursor/") => {
                (200, json!({"value":[],"@odata.deltaLink":format!("{base}{p}")}))
            }
            ("GET", "/v1.0/me/inferenceClassification/overrides") => {
                (200, json!({"value": ov_ref.lock().unwrap().clone()}))
            }
            ("POST", "/v1.0/me/inferenceClassification/overrides") => {
                let mut created = body.clone();
                created["id"] = json!("ov-deals");
                ov_ref.lock().unwrap().push(created.clone());
                (201, created)
            }
            ("PATCH", p) if p.starts_with("/v1.0/me/messages/") => {
                (200, json!({"id": p.rsplit('/').next().unwrap_or("")}))
            }
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &url);
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();

    // Synced override from Graph is persisted locally.
    assert_eq!(s.sender_override(&id, "promo@shop.test").unwrap().as_deref(), Some("other"));
    // Unread counts per tab: 1 unread in Focused (m1), 2 unread in Other (m3, m4).
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (1, 2));

    let focused_rows = s.mail_tab(&id, "inbox-id", "", 0, false, false, Some("focused"), &|| false).unwrap();
    let other_rows = s.mail_tab(&id, "inbox-id", "", 0, false, false, Some("other"), &|| false).unwrap();
    let all_rows = s.mail_tab(&id, "inbox-id", "", 0, false, false, None, &|| false).unwrap();
    assert_eq!(focused_rows.len(), 2);
    assert_eq!(other_rows.len(), 2);
    assert_eq!(all_rows.len(), 4);

    // Conversation view also filters by tab.
    let focused_convs = s.conversations_tab(&id, "inbox-id", 0, "", Some("focused"), &|| false).unwrap();
    let other_convs = s.conversations_tab(&id, "inbox-id", 0, "", Some("other"), &|| false).unwrap();
    assert_eq!(focused_convs.len(), 2);
    assert_eq!(other_convs.len(), 2);

    // Moving m1 from Focused to Other queues PATCH inferenceClassification and updates counts.
    let m1_local = s.remote_id(&id, "m1").unwrap().unwrap();
    jobs::execute(&s, &id, json!({"op":"mail","id":m1_local,"body":{"type":"classify","value":"other"}})).unwrap();
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (0, 3));
    assert_eq!(s.pending(&id).unwrap().len(), 1);
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    assert!(s.pending(&id).unwrap().is_empty(), "queued classify PATCH drained on sync");
    let patch_call = log.lock().unwrap().iter().map(call_of).find(|c| c.0 == "PATCH" && c.1 == "/v1.0/me/messages/m1").unwrap();
    assert_eq!(patch_call.3, json!({"inferenceClassification":"other"}));

    // "Always move to Focused" for deals@shop.test calls Graph overrides + moves both m3 & m4 locally & queues PATCHes.
    log.lock().unwrap().clear();
    let res = jobs::execute(&s, &id, json!({
        "op": "classification-override",
        "body": {"address":"deals@shop.test","name":"Deals","classifyAs":"focused","folder":"inbox-id"}
    })).unwrap();
    assert_eq!(res["moved"], 2);
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (2, 1));
    assert_eq!(s.pending(&id).unwrap().len(), 2);
    let post = log.lock().unwrap().iter().map(call_of).find(|c| c.0 == "POST" && c.1 == "/v1.0/me/inferenceClassification/overrides").unwrap();
    assert_eq!(post.3, json!({"classifyAs":"focused","senderEmailAddress":{"name":"Deals","address":"deals@shop.test"}}));

    // Toggle setting and overrides persist across restart.
    s.set_focused_inbox(false).unwrap();
    drop(s);
    let reopened = Store::open(tmp.path()).unwrap();
    assert!(!reopened.focused_inbox().unwrap());
    assert_eq!(reopened.sender_override(&id, "deals@shop.test").unwrap().as_deref(), Some("focused"));
    assert_eq!(reopened.inbox_unread_counts(&id, "inbox-id").unwrap(), (2, 1));
}

#[test]
fn imap_focused_inbox_local_classifier_correspondence_and_override_persistence() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s.connect_account(json!({
        "email": "me@example.test",
        "provider": "imap",
        "imapHost": "imap.example.test",
        "imapPort": 993,
        "imapTls": "TLS",
        "smtpHost": "smtp.example.test",
        "smtpPort": 465,
        "smtpTls": "TLS",
        "username": "me@example.test",
        "password": "secret",
        "folders": [
            {"id":"INBOX","name":"INBOX","role":"inbox"},
            {"id":"Sent","name":"Sent","role":"sent"}
        ]
    })).unwrap();

    // Record a Sent email to partner@example.test so prior correspondence is known.
    s.merge_remote(&acct, "sent-1", &json!({
        "folder": "Sent",
        "subject": "Quick question",
        "isRead": true,
        "from": {"emailAddress": {"address": "me@example.test"}},
        "toRecipients": [{"emailAddress": {"name": "Partner", "address": "partner@example.test"}}],
        "body": {"content": "Hi"},
        "receivedDateTime": "2026-12-09T10:00:00Z"
    }), &[]).unwrap();
    assert!(s.is_correspondent(&acct, "partner@example.test").unwrap());

    let mk = |remote: &str, addr: &str, subject: &str, extra: Value| {
        let mut m = json!({
            "folder": "INBOX",
            "subject": subject,
            "isRead": false,
            "categories": [],
            "from": {"emailAddress": {"name": addr, "address": addr}},
            "body": {"content": "Hello"},
            "receivedDateTime": "2026-12-10T10:00:00Z"
        });
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                m[k] = v.clone();
            }
        }
        s.merge_remote(&acct, remote, &m, &[]).unwrap();
        let local = s.remote_id(&acct, remote).unwrap().unwrap();
        s.record(&acct, "Mail", &local).unwrap()
    };

    // Personal email with no bulk headers -> Focused.
    assert_eq!(mk("r1", "alice@example.test", "Coffee?", json!({}))["inferenceClassification"], "focused");
    // List-Unsubscribe -> Other.
    assert_eq!(mk("r2", "news@shop.test", "Sale", json!({"listUnsubscribe":true}))["inferenceClassification"], "other");
    // Precedence: bulk -> Other.
    assert_eq!(mk("r3", "digest@list.test", "Weekly", json!({"precedence":"bulk"}))["inferenceClassification"], "other");
    // noreply sender -> Other.
    assert_eq!(mk("r4", "noreply@bank.test", "Statement ready", json!({}))["inferenceClassification"], "other");
    // Prior correspondence keeps sender in Focused even with List-Unsubscribe.
    assert_eq!(mk("r5", "partner@example.test", "Update", json!({"listUnsubscribe":true}))["inferenceClassification"], "focused");

    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (2, 3));

    // User override "Always move to Focused" for noreply@bank.test: stored locally, no IMAP queue item.
    let res = jobs::execute(&s, &acct, json!({
        "op": "classification-override",
        "body": {"address":"noreply@bank.test","name":"Bank","classifyAs":"focused","folder":"INBOX"}
    })).unwrap();
    assert_eq!(res["moved"], 1);
    assert!(s.pending(&acct).unwrap().is_empty(), "IMAP overrides are purely local");
    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (3, 2));

    // Reopen store: override persists and governs new incoming IMAP mail.
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.sender_override(&acct, "noreply@bank.test").unwrap().as_deref(), Some("focused"));
    assert_eq!(s.list_sender_overrides(&acct).unwrap().len(), 1);
    s.merge_remote(&acct, "r6", &json!({
        "folder": "INBOX",
        "subject": "Next statement",
        "isRead": false,
        "listUnsubscribe": true,
        "from": {"emailAddress": {"address": "noreply@bank.test"}},
        "body": {"content": "Ready"},
        "receivedDateTime": "2026-12-11T10:00:00Z"
    }), &[]).unwrap();
    let r6_id = s.remote_id(&acct, "r6").unwrap().unwrap();
    assert_eq!(s.record(&acct, "Mail", &r6_id).unwrap()["inferenceClassification"], "focused");
    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (4, 2));

    // Override to Other beats prior correspondence.
    jobs::execute(&s, &acct, json!({
        "op": "classification-override",
        "body": {"address":"partner@example.test","name":"Partner","classifyAs":"other","folder":"INBOX"}
    })).unwrap();
    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (3, 3));

    // Removing the account deletes overrides, their version, correspondents, and tab counters.
    assert_ne!(s.override_version(&acct), 0);
    s.remove_account(&acct).unwrap();
    assert_eq!(s.override_version(&acct), 0);
    assert!(s.list_sender_overrides(&acct).unwrap().is_empty());
    assert!(!s.is_correspondent(&acct, "partner@example.test").unwrap());
    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (0, 0));
}

#[test]
fn focused_inbox_concurrent_tab_moves_keep_exact_unread_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    for i in 0..40 {
        let mut m = mail(&format!("Msg {i}"));
        m["inferenceClassification"] = json!(if i % 2 == 0 { "focused" } else { "other" });
        s.ingest("acct", &format!("m{i:02}"), m, &[]).unwrap();
    }
    assert_eq!(s.inbox_unread_counts("acct", "Inbox").unwrap(), (20, 20));
    let gate = Barrier::new(4);
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let s = &s;
            let gate = &gate;
            scope.spawn(move || {
                gate.wait();
                for round in 0..20 {
                    let idx = (worker * 10 + round) % 40;
                    let target = if (worker + round) % 2 == 0 { "other" } else { "focused" };
                    s.mail_action("acct", &format!("m{idx:02}"), json!({"type":"classify","value":target})).unwrap();
                    if round % 3 == 0 {
                        let read_op = if worker % 2 == 0 { "mark read" } else { "mark unread" };
                        s.mail_action("acct", &format!("m{idx:02}"), json!({"type":read_op})).unwrap();
                    }
                }
            });
        }
    });
    let (mut want_f, mut want_o) = (0u64, 0u64);
    for i in 0..40 {
        let r = s.record("acct", "Mail", &format!("m{i:02}")).unwrap();
        if r["isRead"] != true {
            if r["inferenceClassification"] == "other" {
                want_o += 1;
            } else {
                want_f += 1;
            }
        }
    }
    assert_eq!(s.inbox_unread_counts("acct", "Inbox").unwrap(), (want_f, want_o));
}

#[test]
fn focused_index_migration_indexes_legacy_profile_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut f_msg = mail("Important");
    f_msg["inferenceClassification"] = json!("focused");
    let mut o_msg = mail("Newsletter");
    o_msg["inferenceClassification"] = json!("other");
    s.ingest("a", "1", f_msg, &[]).unwrap();
    s.ingest("a", "2", o_msg, &[]).unwrap();
    s.forget_focused_index().unwrap();
    assert!(!s.focused_index_ready().unwrap());
    // Fallback counts and tab filtering still work before migration completes.
    assert_eq!(s.inbox_unread_counts("a", "Inbox").unwrap(), (1, 1));
    assert_eq!(s.mail_tab("a", "Inbox", "", 0, false, false, Some("other"), &|| false).unwrap().len(), 1);
    assert_eq!(s.conversations_tab("a", "Inbox", 0, "", Some("focused"), &|| false).unwrap().len(), 1);
    // Migration populates the tab index and counters cleanly.
    assert!(s.index_focused().unwrap());
    assert!(s.focused_index_ready().unwrap());
    assert_eq!(s.inbox_unread_counts("a", "Inbox").unwrap(), (1, 1));
    assert_eq!(s.mail_tab("a", "Inbox", "", 0, false, false, Some("other"), &|| false).unwrap().len(), 1);
}

#[test]
fn print_jobs_generate_sanitized_message_and_calendar_files_without_launching_printer() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let msg = json!({
        "folder": "Inbox",
        "subject": "Tax <2026> & Notes",
        "isRead": false,
        "categories": [],
        "from": {"emailAddress": {"name": "Accountant", "address": "cpa@example.test"}},
        "toRecipients": [{"emailAddress": {"name": "Me", "address": "me@example.test"}}],
        "ccRecipients": [{"emailAddress": {"name": "Spouse", "address": "spouse@example.test"}}],
        "body": {"content": "See <script>bad()</script> attached"},
        "html": "<p>See <b>attached</b><script>bad()</script><img src=\"https://evil.test/x.png\"></p>",
        "attachments": [{"name": "return_<2026>.pdf", "contentBytes": "JVBERi0="}],
        "receivedDateTime": "2026-12-10T15:00:00Z"
    });
    s.ingest("sample", "print-msg-1", msg, &[]).unwrap();

    // Print message job generates sanitized HTML outside the profile without launching OS printer.
    let ans = jobs::execute(&s, "sample", json!({"op":"print-message","kind":"Mail","id":"print-msg-1"})).unwrap();
    let path = std::path::PathBuf::from(val(&ans, "/path"));
    assert!(!path.starts_with(tmp.path()));
    let html = std::fs::read_to_string(&path).unwrap();
    assert!(html.contains("Content-Security-Policy"));
    assert!(html.contains("Tax &lt;2026&gt; &amp; Notes"));
    assert!(html.contains("\u{2068}Accountant\u{2069} &lt;\u{2066}cpa@example.test\u{2069}&gt;"));
    assert!(html.contains("\u{2068}Me\u{2069} &lt;\u{2066}me@example.test\u{2069}&gt;"));
    assert!(html.contains("\u{2068}Spouse\u{2069} &lt;\u{2066}spouse@example.test\u{2069}&gt;"));
    assert!(html.contains("return_&lt;2026&gt;.pdf"));
    assert!(html.contains("<b>attached</b>"));
    assert!(!html.contains("<script>"));
    assert!(!html.contains("evil.test"));

    // Print calendar day and week, respecting hidden calendars.
    s.save_item(calendar::LOCAL, "calendar", json!({
        "id": "ev-visible",
        "subject": "Design <Review>",
        "calendarId": "cal-work",
        "calendarName": "Work",
        "start": {"dateTime": "2026-12-16T10:00:00Z", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-16T11:00:00Z", "timeZone": "UTC"},
        "location": {"displayName": "Room 4"}
    })).unwrap();
    s.save_item(calendar::LOCAL, "calendar", json!({
        "id": "ev-hidden",
        "subject": "Secret Event",
        "calendarId": "cal-private",
        "calendarName": "Private",
        "start": {"dateTime": "2026-12-16T14:00:00Z", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-16T15:00:00Z", "timeZone": "UTC"}
    })).unwrap();
    s.save_item(calendar::LOCAL, "calendar", json!({
        "id": "ev-recurring",
        "subject": "Weekly Standup",
        "calendarId": "cal-work",
        "calendarName": "Work",
        "start": {"dateTime": "2026-12-14T15:00:00Z", "timeZone": "UTC"},
        "end": {"dateTime": "2026-12-14T15:30:00Z", "timeZone": "UTC"},
        "recurrence": {
            "pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday", "wednesday", "friday"]},
            "range": {"type": "noEnd", "startDate": "2026-12-14", "recurrenceTimeZone": "UTC"}
        }
    })).unwrap();
    s.show_calendar(calendar::LOCAL, "cal-private", false).unwrap();

    let day_ans = jobs::execute(&s, calendar::LOCAL, json!({
        "op": "print-calendar",
        "body": {"day": "2026-12-16", "week": false}
    })).unwrap();
    let day_html = std::fs::read_to_string(val(&day_ans, "/path")).unwrap();
    assert!(day_html.contains("Design &lt;Review&gt;"));
    assert!(day_html.contains("Weekly Standup"), "day print includes expanded recurring occurrence");
    assert!(day_html.contains("Room 4"));
    assert!(!day_html.contains("Secret Event"), "hidden calendars stay out of printed schedule");

    let week_ans = jobs::execute(&s, calendar::LOCAL, json!({
        "op": "print-calendar",
        "body": {"day": "2026-12-16", "week": true}
    })).unwrap();
    let week_html = std::fs::read_to_string(val(&week_ans, "/path")).unwrap();
    assert!(week_html.contains("Week of December 14, 2026"));
    assert!(week_html.contains("Design &lt;Review&gt;"));
    assert_eq!(week_html.matches("Weekly Standup").count(), 3, "week print includes Mon/Wed/Fri expanded occurrences");
    assert!(!week_html.contains("Secret Event"));
}

#[test]
fn pre_upgrade_graph_cursor_resets_once_to_fetch_inference_classification() {
    let (url, log) = graph_fixture(move |method, path, query, _body, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
        ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
            graph_error(404, "ErrorFolderNotFound")
        }
        ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]})),
        ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") => {
            assert!(query.contains("inferenceClassification"), "re-sync must select inferenceClassification: {query}");
            (
                200,
                json!({
                    "value": [
                        {"id":"m1","subject":"Important","inferenceClassification":"focused","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"receivedDateTime":"2026-12-10T10:00:00Z","from":{"emailAddress":{"address":"boss@corp.test"}},"body":{"contentType":"text","content":"Hi"}},
                        {"id":"m2","subject":"Promo","inferenceClassification":"other","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"receivedDateTime":"2026-12-10T09:00:00Z","from":{"emailAddress":{"address":"deals@shop.test"}},"body":{"contentType":"text","content":"Sale"}}
                    ],
                    "@odata.deltaLink": format!("{base}/v1.0/cursor/v2-inbox")
                }),
            )
        }
        ("GET", "/v1.0/cursor/v2-inbox") => {
            (200, json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/cursor/v2-inbox")}))
        }
        ("GET", "/v1.0/cursor/legacy-no-select") => {
            panic!("stale pre-upgrade delta cursor should have been dropped");
        }
        ("GET", "/v1.0/me/inferenceClassification/overrides") => (200, json!({"value":[]})),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let outlook = outlook_account(&s, &url);
    let imap = s.connect_account(json!({
        "email":"a@b.test","provider":"imap","imapHost":"i.b.test","smtpHost":"s.b.test",
        "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"a","password":"p","folders":[]
    })).unwrap();
    // Pre-upgrade messages had no inferenceClassification, and both accounts had cursors.
    s.merge_remote(&outlook, "m1", &json!({"folder":"inbox-id","subject":"Important","isRead":false,"receivedDateTime":"2026-12-10T10:00:00Z","from":{"emailAddress":{"address":"boss@corp.test"}},"body":{"content":"Hi"}}), &[]).unwrap();
    s.merge_remote(&outlook, "m2", &json!({"folder":"inbox-id","subject":"Promo","isRead":false,"receivedDateTime":"2026-12-10T09:00:00Z","from":{"emailAddress":{"address":"deals@shop.test"}},"body":{"content":"Sale"}}), &[]).unwrap();
    assert_eq!(s.inbox_unread_counts(&outlook, "inbox-id").unwrap(), (2, 0));

    s.set_cursor(&imap, "INBOX", &json!({"uidvalidity":1,"last":5})).unwrap();
    s.set_legacy_cursor(&outlook, "inbox-id", &json!(format!("{url}/v1.0/cursor/legacy-no-select"))).unwrap();
    drop(s);

    // Reopening upgrades schema: Outlook legacy delta cursor is dropped, IMAP cursor survives.
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.cursors(&outlook).unwrap(), json!({}), "pre-upgrade Outlook delta cursor dropped");
    assert_eq!(s.cursors(&imap).unwrap(), json!({"INBOX":{"uidvalidity":1,"last":5}}), "IMAP cursor preserved");

    // Next sync re-selects with inferenceClassification and updates existing messages.
    jobs::execute(&s, &outlook, json!({"op":"sync"})).unwrap();
    assert_eq!(s.inbox_unread_counts(&outlook, "inbox-id").unwrap(), (1, 1));
    let m2_id = s.remote_id(&outlook, "m2").unwrap().unwrap();
    assert_eq!(s.record(&outlook, "Mail", &m2_id).unwrap()["inferenceClassification"], "other");
    assert_eq!(s.cursors(&outlook).unwrap()["inbox-id"], format!("{url}/v1.0/cursor/v2-inbox"));

    // Subsequent restart keeps the v2 cursor and syncs incrementally without resetting again.
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.cursors(&outlook).unwrap()["inbox-id"], format!("{url}/v1.0/cursor/v2-inbox"));
    log.lock().unwrap().clear();
    jobs::execute(&s, &outlook, json!({"op":"sync"})).unwrap();
    let paths: Vec<String> = log.lock().unwrap().iter().map(call_of).map(|c| c.1).collect();
    assert!(paths.contains(&"/v1.0/cursor/v2-inbox".to_owned()), "resumes from v2 cursor: {paths:?}");
    assert!(!paths.iter().any(|p| p.ends_with("/messages/delta")), "does not full-resync again: {paths:?}");
}

#[test]
fn focused_migration_fault_injection_checkpoint_restart_and_targeted_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    for i in 0..9u32 {
        let mut m = mail(&format!("Msg {i}"));
        m["inferenceClassification"] = json!(if i % 2 == 0 { "focused" } else { "other" });
        s.ingest("acct", &format!("{i}"), m, &[]).unwrap();
    }
    let backup_4 = s.raw_mail_record("acct", "4").unwrap().unwrap();
    s.forget_focused_index().unwrap();
    assert!(!s.focused_index_ready().unwrap());
    let raw_before_0 = s.raw_mail_record("acct", "0").unwrap().unwrap();
    let raw_before_1 = s.raw_mail_record("acct", "1").unwrap().unwrap();

    // Corrupt record "4" before migration runs.
    s.corrupt_mail_record("acct", "4").unwrap();

    // Step 1: Partial run of 2 batches of 2 stops at checkpoint without marking complete.
    assert!(s.index_focused_in(2, 2).unwrap());
    assert!(!s.focused_index_ready().unwrap());
    assert!(s.has_focused_checkpoint().unwrap(), "checkpoint persisted across batches");

    // Step 2: Run to end hits corrupted record "4" -> persists failed ID, returns Err, keeps fallback active.
    let err = s.index_focused().unwrap_err();
    assert!(err.to_string().contains("1 failed"), "{err}");
    assert!(!s.focused_index_ready().unwrap(), "must NOT mark complete while any message failed");
    assert_eq!(s.focused_reindex_ids().unwrap(), vec![("acct".to_owned(), "4".to_owned())]);
    // Unchanged encrypted message records were NOT rewritten by targeted migration.
    assert_eq!(s.raw_mail_record("acct", "0").unwrap().unwrap(), raw_before_0, "focused record not rewritten");
    assert_eq!(s.raw_mail_record("acct", "1").unwrap().unwrap(), raw_before_1, "other record not rewritten");
    // Fallback reads still work while incomplete.
    assert_eq!(s.inbox_unread_counts("acct", "Inbox").unwrap(), (5, 4));
    assert_eq!(s.mail_tab("acct", "Inbox", "", 0, false, false, Some("other"), &|| false).unwrap().len(), 4);

    // Step 3: Restart while still corrupted -> stays incomplete and still reports error.
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert!(!s.focused_index_ready().unwrap(), "stays incomplete across restart");
    assert!(s.index_focused().is_err(), "error persists until failed record recovers");
    assert!(!s.focused_index_ready().unwrap());

    // Step 4: Repair record "4", restart, and retry -> retries persisted failed ID and completes cleanly.
    s.restore_raw_mail_record("acct", "4", &backup_4).unwrap();
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert!(!s.focused_index_ready().unwrap(), "still incomplete until migration retries");
    assert!(s.index_focused().unwrap(), "retries failed ID and completes");
    assert!(s.focused_index_ready().unwrap(), "marked complete once full coverage achieved");
    assert!(s.focused_reindex_ids().unwrap().is_empty());
    assert_eq!(s.inbox_unread_counts("acct", "Inbox").unwrap(), (5, 4));
    assert_eq!(s.mail_tab("acct", "Inbox", "", 0, false, false, Some("focused"), &|| false).unwrap().len(), 5);
    assert_eq!(s.mail_tab("acct", "Inbox", "", 0, false, false, Some("other"), &|| false).unwrap().len(), 4);
}

#[test]
fn focused_migration_concurrent_with_deletes_and_sync_keeps_exact_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    for i in 0..120u32 {
        let mut m = mail(&format!("Legacy {i}"));
        m["remote"] = json!(format!("rem-{i:03}"));
        m["inferenceClassification"] = json!(if i % 3 == 0 { "other" } else { "focused" });
        m["isRead"] = json!(i % 5 == 0);
        s.merge_remote("acct", &format!("rem-{i:03}"), &m, &[]).unwrap();
    }
    s.forget_focused_index().unwrap();
    assert!(!s.focused_index_ready().unwrap());

    let gate = Barrier::new(3);
    std::thread::scope(|scope| {
        // Thread 1: Focused index migration in small batches.
        scope.spawn(|| {
            gate.wait();
            s.index_focused_in(12, usize::MAX).unwrap();
        });
        // Thread 2: Concurrent deletes on every 4th message.
        scope.spawn(|| {
            gate.wait();
            for i in (0..120u32).step_by(4) {
                s.remove_remote("acct", "Inbox", &format!("rem-{i:03}")).unwrap();
            }
        });
        // Thread 3: Concurrent sync updates (toggling read/tab) + brand-new messages arriving.
        scope.spawn(|| {
            gate.wait();
            for i in (1..120u32).step_by(3) {
                let mut patch = mail(&format!("Updated {i}"));
                patch["isRead"] = json!(false);
                patch["inferenceClassification"] = json!("other");
                s.merge_remote("acct", &format!("rem-{i:03}"), &patch, &[]).unwrap();
            }
            for n in 0..20u32 {
                let mut fresh = mail(&format!("Fresh {n}"));
                fresh["inferenceClassification"] = json!(if n % 2 == 0 { "focused" } else { "other" });
                s.merge_remote("acct", &format!("new-{n:02}"), &fresh, &[]).unwrap();
            }
        });
    });

    assert!(s.focused_index_ready().unwrap());
    // Compute exact ground-truth unread counts and tab totals from all surviving records.
    let mut want_f_unread = 0u64;
    let mut want_o_unread = 0u64;
    let mut want_f_total = 0usize;
    let mut want_o_total = 0usize;
    for i in 0..120u32 {
        if let Some(id) = s.remote_id("acct", &format!("rem-{i:03}")).unwrap() {
            let r = s.record("acct", "Mail", &id).unwrap();
            let is_other = r["inferenceClassification"] == "other";
            if is_other { want_o_total += 1; } else { want_f_total += 1; }
            if r["isRead"] != true {
                if is_other { want_o_unread += 1; } else { want_f_unread += 1; }
            }
        }
    }
    for n in 0..20u32 {
        let id = s.remote_id("acct", &format!("new-{n:02}")).unwrap().unwrap();
        let r = s.record("acct", "Mail", &id).unwrap();
        let is_other = r["inferenceClassification"] == "other";
        if is_other { want_o_total += 1; } else { want_f_total += 1; }
        if r["isRead"] != true {
            if is_other { want_o_unread += 1; } else { want_f_unread += 1; }
        }
    }
    assert_eq!(s.inbox_unread_counts("acct", "Inbox").unwrap(), (want_f_unread, want_o_unread));
    // Verify tab listings cover all surviving records (paginate).
    let count_tab = |tab: &str| {
        let mut total = 0;
        let mut page = 0;
        loop {
            let rows = s.mail_tab("acct", "Inbox", "", page, false, false, Some(tab), &|| false).unwrap();
            let more = rows.len() > store::PAGE;
            total += rows.len().min(store::PAGE);
            if !more { break; }
            page += 1;
        }
        total
    };
    assert_eq!(count_tab("focused"), want_f_total);
    assert_eq!(count_tab("other"), want_o_total);
}

#[test]
fn large_conversation_over_100_members_computes_tab_unread_accurately() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut batch = Vec::new();
    // 135 messages in one conversation in Focused: newest 120 are read, oldest #15 (beyond 100!) is unread.
    for i in 0..135u32 {
        let ts = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap()
            + chrono::Duration::minutes(i as i64);
        let msg = json!({
            "folder": "Inbox",
            "subject": "Long thread",
            "isRead": i != 10,
            "categories": [],
            "conversationId": "big-thread",
            "inferenceClassification": "focused",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "body": {"content": format!("Reply {i}")},
            "receivedDateTime": ts.to_rfc3339()
        });
        batch.push((format!("f-{i:03}"), msg));
    }
    // 5 more messages in the same conversation in Other (all read).
    for i in 0..5u32 {
        let ts = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap()
            + chrono::Duration::minutes((140 + i) as i64);
        let msg = json!({
            "folder": "Inbox",
            "subject": "Long thread",
            "isRead": true,
            "categories": [],
            "conversationId": "big-thread",
            "inferenceClassification": "other",
            "from": {"emailAddress": {"name": "Bot", "address": "noreply@example.test"}},
            "body": {"content": format!("Bot {i}")},
            "receivedDateTime": ts.to_rfc3339()
        });
        batch.push((format!("o-{i:03}"), msg));
    }
    s.ingest_many("acct", batch).unwrap();
    assert!(s.focused_index_ready().unwrap());

    let focused_rows = s.conversations_tab("acct", "Inbox", 0, "", Some("focused"), &|| false).unwrap();
    assert_eq!(focused_rows.len(), 1);
    assert_eq!(focused_rows[0].count, 135);
    assert!(focused_rows[0].unread, "unread message past 100 newest members must still mark conversation unread");

    let other_rows = s.conversations_tab("acct", "Inbox", 0, "", Some("other"), &|| false).unwrap();
    assert_eq!(other_rows.len(), 1);
    assert_eq!(other_rows[0].count, 5);
    assert!(!other_rows[0].unread, "Other tab members are all read");

    // Marking the deep unread message read flips Focused conversation unread to false.
    s.mail_action("acct", "f-010", json!({"type":"mark read"})).unwrap();
    let focused_after = s.conversations_tab("acct", "Inbox", 0, "", Some("focused"), &|| false).unwrap();
    assert!(!focused_after[0].unread, "all 135 Focused members are now read");
}

#[test]
fn legacy_imap_migration_classifies_using_sender_heuristics_headers_and_sent_correspondence() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s.connect_account(json!({
        "email": "me@example.test",
        "provider": "imap",
        "imapHost": "imap.example.test",
        "imapPort": 993,
        "imapTls": "TLS",
        "smtpHost": "smtp.example.test",
        "smtpPort": 465,
        "smtpTls": "TLS",
        "username": "me@example.test",
        "password": "secret",
        "folders": [
            {"id":"INBOX","name":"INBOX","role":"inbox"},
            {"id":"Sent","name":"Sent","role":"sent"}
        ]
    })).unwrap();

    // Legacy Sent messages establishing prior correspondence with partner@example.test and noreply@trusted.test.
    s.ingest(&acct, "sent-1", json!({
        "folder": "Sent",
        "subject": "Re: Project",
        "isRead": true,
        "from": {"emailAddress": {"address": "me@example.test"}},
        "toRecipients": [{"emailAddress": {"address": "partner@example.test"}}],
        "ccRecipients": [{"emailAddress": {"address": "noreply@trusted.test"}}],
        "body": {"content": "Thanks"},
        "receivedDateTime": "2026-12-08T10:00:00Z"
    }), &[]).unwrap();

    let add = |id: &str, addr: &str, subject: &str, extra: Value| {
        let mut m = json!({
            "folder": "INBOX",
            "subject": subject,
            "isRead": false,
            "categories": [],
            "from": {"emailAddress": {"name": addr, "address": addr}},
            "body": {"content": "Hello"},
            "receivedDateTime": "2026-12-10T10:00:00Z"
        });
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                m[k] = v.clone();
            }
        }
        s.ingest(&acct, id, m, &[]).unwrap();
    };
    add("m-personal", "alice@example.test", "Lunch", json!({}));
    add("m-noreply", "noreply@bank.test", "Monthly statement", json!({}));
    add("m-newsletter", "newsletter@daily.test", "Daily digest", json!({}));
    add("m-trusted-noreply", "noreply@trusted.test", "Reply from trusted", json!({}));
    add("m-bulk-header", "updates@shop.test", "Sale", json!({"listUnsubscribe": true}));
    add("m-partner-bulk", "partner@example.test", "Partner update", json!({"listUnsubscribe": true}));

    // Convert into a genuine legacy profile: no inferenceClassification, no brief.tab, no correspondents, no tab index.
    s.make_legacy_focused_profile().unwrap();
    assert!(!s.focused_index_ready().unwrap());
    assert!(!s.is_correspondent(&acct, "partner@example.test").unwrap());
    assert!(s.record(&acct, "Mail", "m-noreply").unwrap()["inferenceClassification"].is_null());

    // Run migration.
    assert!(s.index_focused().unwrap());
    assert!(s.focused_index_ready().unwrap());
    assert!(s.is_correspondent(&acct, "partner@example.test").unwrap(), "correspondents seeded from legacy Sent");
    assert!(s.is_correspondent(&acct, "noreply@trusted.test").unwrap(), "CC correspondents seeded from legacy Sent");

    // Verify classification results: 3 Focused (personal, trusted-noreply, partner-bulk), 3 Other (noreply, newsletter, bulk-header).
    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (3, 3));
    let mut focused_ids: Vec<String> = s
        .mail_tab(&acct, "INBOX", "", 0, false, false, Some("focused"), &|| false)
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    focused_ids.sort();
    assert_eq!(focused_ids, vec!["m-partner-bulk", "m-personal", "m-trusted-noreply"]);

    let mut other_ids: Vec<String> = s
        .mail_tab(&acct, "INBOX", "", 0, false, false, Some("other"), &|| false)
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    other_ids.sort();
    assert_eq!(other_ids, vec!["m-bulk-header", "m-newsletter", "m-noreply"]);
    assert_eq!(s.record(&acct, "Mail", "m-noreply").unwrap()["inferenceClassification"], "other");

    // Subsequent action on a migrated-to-Other message updates tabstat cleanly (proving record & index agree).
    s.mail_action(&acct, "m-noreply", json!({"type":"mark read"})).unwrap();
    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (3, 2));
}

#[test]
fn always_move_reclassifies_in_batches_with_retryable_progress() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    for i in 0..12u32 {
        let mut m = mail(&format!("News {i}"));
        m["from"] = json!({"emailAddress": {"name": "Promo", "address": "promo@vendor.test"}});
        m["inferenceClassification"] = json!("focused");
        s.ingest("acct", &format!("p{i:02}"), m, &[]).unwrap();
    }
    assert_eq!(s.inbox_unread_counts("acct", "Inbox").unwrap(), (12, 0));

    // Corrupt a message in batch 2 (batch_size = 5 -> batch 1 is p00..p04, batch 2 is p05..p09).
    let backup_p07 = s.raw_mail_record("acct", "p07").unwrap().unwrap();
    s.corrupt_mail_record("acct", "p07").unwrap();

    // First attempt commits batch 1 (5 messages), then fails on batch 2.
    assert!(s.reclassify_sender_in_inbox_in("acct", "Inbox", "promo@vendor.test", "other", true, 5).is_err());
    assert_eq!(s.inbox_unread_counts("acct", "Inbox").unwrap(), (7, 5), "batch 1 progress persisted");
    assert_eq!(s.pending("acct").unwrap().len(), 5, "only batch 1 queued so far");

    // Repair p07 and retry: skips already-moved batch 1 and moves remaining 7 in batches of 5.
    s.restore_raw_mail_record("acct", "p07", &backup_p07).unwrap();
    let moved = s.reclassify_sender_in_inbox_in("acct", "Inbox", "promo@vendor.test", "other", true, 5).unwrap();
    assert_eq!(moved, 7, "only remaining messages moved on retry");
    assert_eq!(s.inbox_unread_counts("acct", "Inbox").unwrap(), (0, 12));
    assert_eq!(s.pending("acct").unwrap().len(), 12, "no duplicate queue entries for batch 1");
}

#[test]
fn fallback_unread_count_cancels_quickly_on_large_fixture_and_snapshot_counters_stay_consistent() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    // Large fixture: 4,000 Inbox messages.
    let batch: Vec<(String, Value)> = (0..4000u32)
        .map(|i| {
            let mut m = mail(&format!("Bulk {i}"));
            m["inferenceClassification"] = json!(if i % 2 == 0 { "focused" } else { "other" });
            (format!("m{i:04}"), m)
        })
        .collect();
    s.ingest_many("acct", batch).unwrap();

    // Verify atomic snapshot consistency for tabstat counters while concurrent moves flip tabs.
    let stop = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let s_w = &s;
        let stop_w = &stop;
        scope.spawn(move || {
            for round in 0..80u32 {
                let id = format!("m{:04}", round % 40);
                let tab = if round % 2 == 0 { "other" } else { "focused" };
                s_w.mail_action("acct", &id, json!({"type":"classify","value":tab})).unwrap();
            }
            stop_w.store(true, Ordering::Release);
        });
        while !stop.load(Ordering::Acquire) {
            let (f, o) = s.inbox_unread_counts("acct", "Inbox").unwrap();
            assert_eq!(f + o, 4000, "both tab counters read from one snapshot must always sum to 4000");
        }
    });

    // Drop focused index so fallback full-folder scan is active, then test cancellation latency.
    s.forget_focused_index().unwrap();
    assert!(!s.focused_index_ready().unwrap());
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let started = Instant::now();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(5));
        cancel_bg.store(true, Ordering::Release);
    });
    let _ = s.inbox_unread_counts_cancellable("acct", "Inbox", &|| cancel.load(Ordering::Acquire)).unwrap();
    let elapsed = started.elapsed();
    handle.join().unwrap();
    assert!(
        elapsed < std::time::Duration::from_millis(250),
        "fallback count should abort promptly on cancellation, took {elapsed:?}"
    );
}

#[test]
fn print_files_are_swept_at_startup_without_later_print_and_purged_on_account_removal() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s.connect_account(json!({
        "email":"u@x.test","provider":"imap","imapHost":"i.x.test","smtpHost":"s.x.test",
        "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"u","password":"p","folders":[]
    })).unwrap();

    // Generate two print files and backdate one past PRINT_LIFETIME.
    let expired = crate::print::write_document(tmp.path(), &acct, "<html>expired</html>").unwrap();
    let fresh = crate::print::write_document(tmp.path(), &acct, "<html>fresh</html>").unwrap();
    let bystander = fresh.parent().unwrap().join("notes.txt");
    std::fs::write(&bystander, b"keep").unwrap();
    let past = std::time::SystemTime::now() - crate::print::PRINT_LIFETIME - std::time::Duration::from_secs(120);
    std::fs::OpenOptions::new().write(true).open(&expired).unwrap().set_modified(past).unwrap();

    // Restart (Store::open) WITHOUT any later print: expired print file is swept at startup.
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert!(!expired.exists(), "expired print file must be cleaned at startup without a later print");
    assert!(fresh.exists(), "fresh print file survives startup");
    assert!(bystander.exists(), "unrelated file untouched");

    // Removing the mailbox immediately purges remaining print files so deleted mail never lingers.
    s.remove_account(&acct).unwrap();
    assert!(!fresh.exists(), "removing an account must purge generated print files");
    assert!(bystander.exists(), "unrelated file untouched by account removal");
}

#[test]
fn multi_message_transactions_do_not_deadlock_with_single_message_writers() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = s.connect_account(json!({
        "email":"me@outlook.com","provider":"outlook","homeId":"h-deadlock","folders":[]
    })).unwrap();
    // 20 messages from sender A (in one conversation for 0..10 and separate for 10..20).
    for i in 0..20u32 {
        let mut m = mail(&format!("Bulk {i}"));
        m["from"] = json!({"emailAddress":{"name":"Vendor","address":"vendor@example.test"}});
        m["conversationId"] = json!(if i < 10 { "conv-shared" } else { "conv-rest" });
        m["inferenceClassification"] = json!(if i % 2 == 0 { "focused" } else { "other" });
        s.ingest(&acct, &format!("msg-{i:02}"), m, &[]).unwrap();
    }
    let row = s.conversations(&acct, "Inbox", 0, "", &|| false).unwrap()
        .into_iter()
        .find(|r| r.count == 10)
        .unwrap();
    let gate = Barrier::new(4);
    std::thread::scope(|scope| {
        // Thread 1: multi-message reclassify batches flipping vendor@example.test between focused & other.
        scope.spawn(|| {
            gate.wait();
            for round in 0..15u32 {
                let target = if round % 2 == 0 { "other" } else { "focused" };
                s.reclassify_sender_in_inbox_in(&acct, "Inbox", "vendor@example.test", target, true, 7).unwrap();
            }
        });
        // Thread 2: multi-message conversation_action toggling read/classify.
        scope.spawn(|| {
            gate.wait();
            for round in 0..20u32 {
                let op = if round % 2 == 0 { "mark read" } else { "mark unread" };
                s.conversation_action(&acct, "Inbox", &row.conversation, &row.members, &json!({"type":op})).unwrap();
            }
        });
        // Thread 3 & 4: single-message writers locking records in reverse order while updating tabstat/sequence.
        for worker in 0..2u32 {
            let s = &s;
            let acct = &acct;
            let gate = &gate;
            scope.spawn(move || {
                gate.wait();
                for round in 0..40u32 {
                    let id = format!("msg-{:02}", 19 - ((round + worker * 5) % 20));
                    let tab = if (round + worker) % 2 == 0 { "focused" } else { "other" };
                    s.mail_action(acct, &id, json!({"type":"classify","value":tab})).unwrap();
                    let read = if round % 3 == 0 { "mark read" } else { "mark unread" };
                    s.mail_action(acct, &id, json!({"type":read})).unwrap();
                }
            });
        }
    });
    let (mut want_f, mut want_o) = (0u64, 0u64);
    for i in 0..20u32 {
        let r = s.record(&acct, "Mail", &format!("msg-{i:02}")).unwrap();
        if r["isRead"] != true {
            if r["inferenceClassification"] == "other" { want_o += 1; } else { want_f += 1; }
        }
    }
    assert_eq!(s.inbox_unread_counts(&acct, "Inbox").unwrap(), (want_f, want_o));
}

#[test]
fn conversations_tab_paging_skips_without_decrypting_skipped_member_briefs() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap();
    let mut batch = Vec::new();
    // 60 Focused conversations and 60 Other conversations.
    for i in 0..60u32 {
        let ts = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
        let mut f = mail(&format!("F-{i:02}"));
        f["conversationId"] = json!(format!("conv-f-{i:02}"));
        f["inferenceClassification"] = json!("focused");
        f["receivedDateTime"] = json!(ts);
        batch.push((format!("f-{i:02}"), f));

        let mut o = mail(&format!("O-{i:02}"));
        o["conversationId"] = json!(format!("conv-o-{i:02}"));
        o["inferenceClassification"] = json!("other");
        o["receivedDateTime"] = json!(ts);
        batch.push((format!("o-{i:02}"), o));
    }
    s.ingest_many("acct", batch).unwrap();
    assert!(s.focused_index_ready().unwrap());
    // Corrupt the briefs of the newest 50 Focused conversations (page 0: f-10..f-59).
    for i in 10..60u32 {
        s.corrupt_brief("acct", &format!("f-{i:02}")).unwrap();
    }
    // Page 1 must skip page 0 directly using tabthread without decrypting those corrupted briefs.
    let page1 = s.conversations_tab("acct", "Inbox", 1, "", Some("focused"), &|| false).unwrap();
    assert_eq!(page1.len(), 10);
    assert_eq!(page1[0].id, "f-09");
    assert_eq!(page1[9].id, "f-00");
}

#[test]
fn sync_sender_overrides_version_guard_and_unchanged_revision_stability() {
    use std::sync::mpsc;
    let overrides_state = Arc::new(Mutex::new(vec![json!({
        "id": "ov-1",
        "classifyAs": "other",
        "senderEmailAddress": {"name": "Promo", "address": "promo@shop.test"}
    })]));
    let (arrived_tx, arrived) = mpsc::channel::<()>();
    let (release_tx, release) = mpsc::channel::<()>();
    let gate = Arc::new(Mutex::new(Some((arrived_tx, release))));
    let ov_ref = overrides_state.clone();
    let (url, _log) = graph_fixture(move |method, path, _query, body, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"})),
        ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
            graph_error(404, "ErrorFolderNotFound")
        }
        ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]})),
        ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") => {
            (200, json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")}))
        }
        ("GET", p) if p.starts_with("/v1.0/cursor/") => {
            (200, json!({"value":[],"@odata.deltaLink":format!("{base}{p}")}))
        }
        ("GET", "/v1.0/me/inferenceClassification/overrides") => {
            let snapshot = ov_ref.lock().unwrap().clone();
            let taken = gate.lock().unwrap().take();
            if let Some((arrived, release)) = taken {
                arrived.send(()).unwrap();
                release.recv().unwrap();
            }
            (200, json!({"value": snapshot}))
        }
        ("POST", "/v1.0/me/inferenceClassification/overrides") => {
            let mut created = body.clone();
            created["id"] = json!("ov-new");
            ov_ref.lock().unwrap().push(created.clone());
            (201, created)
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let id = outlook_account(&s, &url);

    // Start sync; it captures the initial overrides list (without deals@shop.test) and pauses.
    let (s_bg, id_bg) = (s.clone(), id.clone());
    let bg = std::thread::spawn(move || jobs::execute(&s_bg, &id_bg, json!({"op":"sync"})).unwrap());
    arrived.recv().unwrap();

    // While sync is in flight, the user sets a new override.
    jobs::execute(&s, &id, json!({
        "op": "classification-override",
        "body": {"address":"deals@shop.test","name":"Deals","classifyAs":"focused","folder":"inbox-id"}
    })).unwrap();
    assert_eq!(s.sender_override(&id, "deals@shop.test").unwrap().as_deref(), Some("focused"));

    // Release the stale sync: version guard must prevent it from wiping deals@shop.test!
    release_tx.send(()).unwrap();
    bg.join().unwrap();
    assert_eq!(
        s.sender_override(&id, "deals@shop.test").unwrap().as_deref(),
        Some("focused"),
        "stale sync must not wipe a just-set sender override"
    );

    // A fresh sync picks up both overrides; a second unchanged sync must NOT bump store.revision.
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(s.sender_override(&id, "promo@shop.test").unwrap().as_deref(), Some("other"));
    assert_eq!(s.sender_override(&id, "deals@shop.test").unwrap().as_deref(), Some("focused"));
    let rev_before = s.revision.load(std::sync::atomic::Ordering::Acquire);
    let snap = overrides_state.lock().unwrap().clone();
    let changed = s.sync_sender_overrides(&id, &snap, Some(s.override_version(&id))).unwrap();
    assert!(!changed, "identical override list must be a no-op");
    assert_eq!(
        s.revision.load(std::sync::atomic::Ordering::Acquire),
        rev_before,
        "unchanged sync_sender_overrides must not bump revision"
    );
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    let rev_after = s.revision.load(std::sync::atomic::Ordering::Acquire);
    assert_eq!(rev_after, rev_before, "unchanged sync must not bump revision or force UI refresh");
}

#[test]
fn graph_classify_queue_uses_json_batching_up_to_20_and_honors_429_retry_after() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let outer_429_done = Arc::new(AtomicUsize::new(0));
    let inner_429_done = Arc::new(AtomicUsize::new(0));
    let batch_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
    let patched_remotes = Arc::new(Mutex::new(std::collections::HashSet::<String>::new()));

    let (bc, o429, i429, bs, pr) = (
        batch_calls.clone(),
        outer_429_done.clone(),
        inner_429_done.clone(),
        batch_sizes.clone(),
        patched_remotes.clone(),
    );
    let (base_holder, log) = {
        let holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let base_ref = holder.clone();
        let (url, log) = crate::provider::fixtures::http_with_headers(move |req| {
            let base = base_ref.lock().unwrap().clone();
            let path = req.path.split('?').next().unwrap_or("");
            let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
            let json_resp = |status: u16, headers: Vec<(String, String)>, v: Value| (status, headers, v.to_string());
            match (req.method.as_str(), path) {
                ("GET", "/v1.0/me/mailFolders/inbox") => json_resp(200, vec![], json!({"id":"inbox-id"})),
                ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                    json_resp(404, vec![], json!({"error":{"code":"ErrorFolderNotFound"}}))
                }
                ("GET", "/v1.0/me/mailFolders") => json_resp(200, vec![], json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]})),
                ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") => {
                    json_resp(200, vec![], json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")}))
                }
                ("GET", p) if p.starts_with("/v1.0/cursor/") => {
                    json_resp(200, vec![], json!({"value":[],"@odata.deltaLink":format!("{base}{p}")}))
                }
                ("GET", "/v1.0/me/inferenceClassification/overrides") => json_resp(200, vec![], json!({"value":[]})),
                ("POST", "/v1.0/me/inferenceClassification/overrides") => {
                    let mut created = body.clone();
                    created["id"] = json!("ov-bulk");
                    json_resp(201, vec![], created)
                }
                ("POST", "/v1.0/$batch") => {
                    let reqs = body["requests"].as_array().cloned().unwrap_or_default();
                    assert!(reqs.len() <= 20, "Graph $batch must never exceed 20 sub-requests");
                    bc.fetch_add(1, Ordering::SeqCst);
                    // First $batch attempt: simulate outer HTTP 429 with Retry-After: 0.
                    if o429.fetch_add(1, Ordering::SeqCst) == 0 {
                        return json_resp(
                            429,
                            vec![("Retry-After".into(), "0".into())],
                            json!({"error":{"code":"TooManyRequests"}}),
                        );
                    }
                    bs.lock().unwrap().push(reqs.len());
                    let mut responses = vec![];
                    for r in &reqs {
                        let req_id = val(r, "/id");
                        let url_part = val(r, "/url");
                        let remote = url_part.strip_prefix("/me/messages/").unwrap_or("").to_owned();
                        // On first accepted 20-item batch, throttle sub-request id "3" with 429 Retry-After: 0.
                        if req_id == "3" && i429.fetch_add(1, Ordering::SeqCst) == 0 {
                            responses.push(json!({
                                "id": req_id,
                                "status": 429,
                                "headers": {"Retry-After": "0"},
                                "body": {"error": {"code": "TooManyRequests"}}
                            }));
                        } else {
                            assert_eq!(r["body"]["inferenceClassification"], "other");
                            pr.lock().unwrap().insert(remote);
                            responses.push(json!({"id": req_id, "status": 200, "body": {}}));
                        }
                    }
                    json_resp(200, vec![], json!({"responses": responses}))
                }
                _ => json_resp(404, vec![], json!({"error":{"code":"ErrorItemNotFound"}})),
            }
        });
        *holder.lock().unwrap() = url.clone();
        (url, log)
    };

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = outlook_account(&s, &base_holder);
    for i in 0..25u32 {
        let remote = format!("rem-{i:02}");
        s.merge_remote(&id, &remote, &json!({
            "folder": "inbox-id",
            "subject": format!("Newsletter {i}"),
            "isRead": false,
            "inferenceClassification": "focused",
            "from": {"emailAddress": {"name": "Bulk", "address": "bulk@vendor.test"}},
            "body": {"content": "Deals"},
            "receivedDateTime": format!("2026-12-10T10:{i:02}:00Z")
        }), &[]).unwrap();
    }
    let res = jobs::execute(&s, &id, json!({
        "op": "classification-override",
        "body": {"address":"bulk@vendor.test","name":"Bulk","classifyAs":"other","folder":"inbox-id"}
    })).unwrap();
    assert_eq!(res["moved"], 25);
    assert_eq!(s.pending(&id).unwrap().len(), 25);

    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"sync"})).unwrap();
    assert!(s.pending(&id).unwrap().is_empty(), "all 25 queued classify PATCHes drained cleanly");
    assert_eq!(patched_remotes.lock().unwrap().len(), 25, "every message patched on Graph");
    // Sizes of accepted $batch calls: 20, 1 (retry of throttled sub-request), 5.
    assert_eq!(*batch_sizes.lock().unwrap(), vec![20, 1, 5]);
    assert!(
        !log.lock().unwrap().iter().any(|r| r.method == "PATCH" && r.path.starts_with("/v1.0/me/messages/")),
        "bulk classify must use POST /$batch, not individual PATCHes"
    );
}

#[test]
fn imap_first_sync_reads_sent_before_inbox_so_correspondents_land_in_focused() {
    let cert = crate::provider::fixtures::cert();
    let sent_msg = b"From: Me <me@example.test>\r\nTo: Partner <partner@example.test>\r\nSubject: Re: Contract\r\n\r\nThanks!";
    let inbox_partner = b"From: Partner <partner@example.test>\r\nTo: Me <me@example.test>\r\nList-Unsubscribe: <mailto:unsub@example.test>\r\nSubject: Update\r\n\r\nDetails";
    let inbox_promo = b"From: Promo <promo@shop.test>\r\nTo: Me <me@example.test>\r\nList-Unsubscribe: <mailto:unsub@shop.test>\r\nSubject: Sale\r\n\r\n50% off";

    let port = crate::provider::fixtures::serve(cert.server.clone(), false, move |mut c| {
        c.say("* OK imap");
        let mut selected = String::new();
        while let Some(data) = c.line() {
            let parts: Vec<&str> = data.trim().splitn(3, ' ').collect();
            let (tag, cmd, rest) = (
                parts[0],
                parts.get(1).copied().unwrap_or("").to_uppercase(),
                parts.get(2).copied().unwrap_or(""),
            );
            let sub = rest.split(' ').next().unwrap_or("").to_uppercase();
            match (cmd.as_str(), sub.as_str()) {
                ("CAPABILITY", _) => c.say("* CAPABILITY IMAP4rev1 STARTTLS"),
                ("STARTTLS", _) => {
                    c.say(&format!("{tag} OK begin TLS"));
                    c.secure();
                    continue;
                }
                ("LIST", _) => {
                    // Server lists INBOX before Sent, as most IMAP servers do.
                    c.say(r#"* LIST (\HasNoChildren) "/" "INBOX""#);
                    c.say(r#"* LIST (\HasNoChildren \Sent) "/" "Sent""#);
                }
                ("SELECT" | "EXAMINE", _) => {
                    selected = rest.trim_matches('"').to_owned();
                    let (n, v) = if selected == "INBOX" { (2, 10) } else { (1, 20) };
                    c.say(&format!("* {n} EXISTS"));
                    c.say(&format!("* OK [UIDVALIDITY {v}] valid"));
                    c.say(r"* OK [PERMANENTFLAGS (\Seen \Flagged)] ok");
                }
                ("UID", "SEARCH") => {
                    c.say(if selected == "INBOX" { "* SEARCH 1 2" } else { "* SEARCH 1" });
                }
                ("UID", "FETCH") => {
                    let want_body = rest.to_uppercase().contains("BODY.PEEK[]");
                    if selected == "Sent" {
                        if want_body {
                            c.say(&format!("* 1 FETCH (UID 1 FLAGS (\\Seen) INTERNALDATE \"09-Dec-2026 08:00:00 +0000\" BODY[] {{{}}}", sent_msg.len()));
                            c.send(sent_msg);
                            c.say(")");
                        } else {
                            c.say("* 1 FETCH (UID 1 FLAGS (\\Seen))");
                        }
                    } else if selected == "INBOX" {
                        if want_body {
                            c.say(&format!("* 1 FETCH (UID 1 FLAGS () INTERNALDATE \"10-Dec-2026 08:00:00 +0000\" BODY[] {{{}}}", inbox_partner.len()));
                            c.send(inbox_partner);
                            c.say(")");
                            c.say(&format!("* 2 FETCH (UID 2 FLAGS () INTERNALDATE \"10-Dec-2026 09:00:00 +0000\" BODY[] {{{}}}", inbox_promo.len()));
                            c.send(inbox_promo);
                            c.say(")");
                        } else {
                            c.say("* 1 FETCH (UID 1 FLAGS ())");
                            c.say("* 2 FETCH (UID 2 FLAGS ())");
                        }
                    }
                }
                ("LOGOUT", _) => {
                    c.say("* BYE");
                    c.say(&format!("{tag} OK bye"));
                    return;
                }
                _ => {}
            }
            c.say(&format!("{tag} OK done"));
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    // Use provider "proton" with pinned test cert on localhost (uses same imap::sync path).
    let acct = s.connect_account(json!({
        "email": "me@example.test",
        "provider": "proton",
        "imapHost": "127.0.0.1",
        "imapPort": port,
        "imapTls": "STARTTLS",
        "smtpHost": "127.0.0.1",
        "smtpPort": 1025,
        "smtpTls": "STARTTLS",
        "username": "me@example.test",
        "password": "secret",
        "certificate": cert.pem,
        "folders": []
    })).unwrap();

    jobs::execute(&s, &acct, json!({"op":"sync"})).unwrap();
    assert!(s.is_correspondent(&acct, "partner@example.test").unwrap());
    let focused_rows = s.mail_tab(&acct, "INBOX", "", 0, false, false, Some("focused"), &|| false).unwrap();
    let other_rows = s.mail_tab(&acct, "INBOX", "", 0, false, false, Some("other"), &|| false).unwrap();
    assert_eq!(focused_rows.len(), 1, "partner mail with List-Unsubscribe lands in Focused on first sync");
    assert_eq!(focused_rows[0].address, "partner@example.test");
    assert_eq!(other_rows.len(), 1, "bulk promo lands in Other");
    assert_eq!(other_rows[0].address, "promo@shop.test");
}

#[test]
fn classification_override_routes_to_local_queue_for_imap_and_proton_and_provider_for_outlook() {
    let (local_tx, local_rx) = std::sync::mpsc::sync_channel(4);
    let (prov_tx, prov_rx) = std::sync::mpsc::sync_channel(4);
    let q = crate::WorkQueues { inspect: local_tx.clone(), sign_in: local_tx.clone(), toggles: local_tx.clone(), local: local_tx, provider: prov_tx };
    let mk = || crate::Work { pending: None,
        sign_in: None,
        account: "a".into(),
        view: 1,
        form: 1,
        category_toggle: None,
        request: json!({"op":"classification-override","body":{"address":"x@y.test","classifyAs":"other"}}),
        _files: vec![],
    };
    assert!(q.submit(mk(), "outlook"));
    assert!(prov_rx.try_recv().is_ok(), "Outlook override goes to provider queue");
    assert!(local_rx.try_recv().is_err());

    for provider in ["imap", "proton", "sample", "local"] {
        assert!(q.submit(mk(), provider));
        assert!(local_rx.try_recv().is_ok(), "{provider} override must go to local queue");
        assert!(prov_rx.try_recv().is_err(), "{provider} override must not block provider queue");
    }
}

#[test]
fn focused_hmac_domain_separation_and_legacy_key_migration() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let imap = s.connect_account(json!({
        "email":"me@example.test","provider":"imap","imapHost":"i.x.test","smtpHost":"s.x.test",
        "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"me","password":"p",
        "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"},{"id":"Sent","name":"Sent","role":"sent"}]
    })).unwrap();
    let outlook = s.connect_account(json!({
        "email":"me@outlook.com","provider":"outlook","homeId":"h-hmac",
        "folders":[{"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Sent","name":"Sent","role":"sent"}]
    })).unwrap();
    // Seed two IMAP Sent messages (to friend1 and friend2) and one Outlook Sent message.
    s.ingest(&imap, "sent-1", json!({
        "folder":"Sent","subject":"Hi 1","isRead":true,
        "from":{"emailAddress":{"address":"me@example.test"}},
        "toRecipients":[{"emailAddress":{"address":"friend1@example.test"}}],
        "body":{"content":"Hi 1"},"receivedDateTime":"2026-12-10T09:00:00Z"
    }), &[]).unwrap();
    s.ingest(&imap, "sent-2", json!({
        "folder":"Sent","subject":"Hi 2","isRead":true,
        "from":{"emailAddress":{"address":"me@example.test"}},
        "toRecipients":[{"emailAddress":{"address":"friend2@example.test"}}],
        "body":{"content":"Hi 2"},"receivedDateTime":"2026-12-10T10:00:00Z"
    }), &[]).unwrap();
    s.ingest(&outlook, "sent-o", json!({
        "folder":"Sent","subject":"Hi O","isRead":true,
        "from":{"emailAddress":{"address":"me@outlook.com"}},
        "toRecipients":[{"emailAddress":{"address":"outlook-friend@example.test"}}],
        "body":{"content":"Hi O"},"receivedDateTime":"2026-12-10T09:00:00Z"
    }), &[]).unwrap();

    // Pre-existing new-domain override for conflict@shop.test ("focused") must NOT be
    // overwritten by a stale legacy override ("other") for the same address.
    s.set_sender_override(&imap, "conflict@shop.test", "Conflict", "focused", None).unwrap();
    // Simulate legacy pre-domain-separation keys alongside the existing new-domain override.
    s.write_legacy_focused_domain_keys(&imap, "promo@shop.test", "other", "friend1@example.test").unwrap();
    s.write_legacy_focused_domain_keys(&imap, "conflict@shop.test", "other", "friend2@example.test").unwrap();
    assert!(s.has_domain_key("override", &imap, b"conversation", "promo@shop.test").unwrap());
    assert!(s.has_domain_key("override", &imap, b"conversation", "conflict@shop.test").unwrap());
    assert!(s.has_domain_key("correspondent", &imap, b"conversation", "friend1@example.test").unwrap());
    drop(s);

    // Phase 1 on reopen: migrates overrides without clobbering existing new-domain keys,
    // deletes legacy correspondent keys, and atomically persists the "reseed" phase marker
    // WITHOUT running heavy correspondent seeding inside Store::open().
    let s = Store::open(tmp.path()).unwrap();
    assert!(!s.has_domain_key("override", &imap, b"conversation", "promo@shop.test").unwrap(), "legacy override key removed");
    assert!(!s.has_domain_key("override", &imap, b"conversation", "conflict@shop.test").unwrap(), "stale legacy override removed");
    assert!(s.has_domain_key("override", &imap, b"override", "promo@shop.test").unwrap(), "migrated to override domain");
    assert_eq!(s.sender_override(&imap, "promo@shop.test").unwrap().as_deref(), Some("other"));
    assert_eq!(
        s.sender_override(&imap, "conflict@shop.test").unwrap().as_deref(),
        Some("focused"),
        "existing new-domain override must not be overwritten by legacy key"
    );
    assert!(!s.has_domain_key("correspondent", &imap, b"conversation", "friend1@example.test").unwrap());
    assert!(!s.is_correspondent(&imap, "friend1@example.test").unwrap(), "seeding deferred off Store::open()");
    assert!(!s.is_correspondent(&imap, "friend2@example.test").unwrap(), "seeding deferred off Store::open()");
    assert!(s.focused_tag_reseed_pending().unwrap(), "reseed phase marker persisted atomically with deletion");

    // Crash simulation #1: termination right after deletion (zero correspondent keys exist).
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert!(s.focused_tag_reseed_pending().unwrap(), "reseed remains pending even with zero correspondent keys");

    // Crash simulation #2: termination partway through reseeding (only 1 chunk of 1 message seeded).
    let finished = s.complete_focused_tag_migration_in(1, 1).unwrap();
    assert!(!finished, "stopped partway through reseeding");
    assert!(s.focused_tag_reseed_pending().unwrap(), "phase marker stays pending until all chunks complete");
    let seeded_so_far = usize::from(s.is_correspondent(&imap, "friend1@example.test").unwrap())
        + usize::from(s.is_correspondent(&imap, "friend2@example.test").unwrap())
        + usize::from(s.is_correspondent(&outlook, "outlook-friend@example.test").unwrap());
    assert_eq!(seeded_so_far, 1, "one Sent chunk seeded before simulated crash");
    drop(s);

    // Reopen after partial reseed: Store::open must NOT delete already-reseeded keys,
    // and completing migration finishes the remaining chunks (IMAP, Proton, and Outlook).
    let s = Store::open(tmp.path()).unwrap();
    assert!(s.focused_tag_reseed_pending().unwrap());
    let still_seeded = usize::from(s.is_correspondent(&imap, "friend1@example.test").unwrap())
        + usize::from(s.is_correspondent(&imap, "friend2@example.test").unwrap())
        + usize::from(s.is_correspondent(&outlook, "outlook-friend@example.test").unwrap());
    assert_eq!(still_seeded, 1, "reopen must not delete already-reseeded correspondents");

    assert!(s.complete_focused_tag_migration().unwrap(), "migration finishes remaining chunks");
    assert!(!s.focused_tag_reseed_pending().unwrap(), "phase marker cleared to done");
    assert!(s.has_domain_key("correspondent", &imap, b"correspondent", "friend1@example.test").unwrap());
    assert!(s.has_domain_key("correspondent", &imap, b"correspondent", "friend2@example.test").unwrap());
    assert!(s.is_correspondent(&imap, "friend1@example.test").unwrap());
    assert!(s.is_correspondent(&imap, "friend2@example.test").unwrap());
    assert!(
        s.is_correspondent(&outlook, "outlook-friend@example.test").unwrap(),
        "correspondent reseeding includes legacy Outlook Sent mail for picture trust"
    );
    // Idempotent once complete.
    assert!(!s.complete_focused_tag_migration().unwrap());
}

#[test]
fn graph_batch_preserves_finalized_successes_across_throttle_and_transport_failure_and_blocks_overtaking_on_503() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Part A: Mixed 200 + 429/503 + 400 in round 1, then transport drop (status 0) on retry.
    // Finalized successes (rem-0, rem-1) MUST be acked all the way through drain -> Store::ack.
    let batch_attempt = Arc::new(AtomicUsize::new(0));
    let ba = batch_attempt.clone();
    let base_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let base_ref = base_holder.clone();
    let (url, _log) = crate::provider::fixtures::http_with_headers(move |req| {
        let base = base_ref.lock().unwrap().clone();
        let path = req.path.split('?').next().unwrap_or("");
        let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
        let json_resp = |status: u16, headers: Vec<(String, String)>, v: Value| (status, headers, v.to_string());
        match (req.method.as_str(), path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => json_resp(200, vec![], json!({"id":"inbox-id"})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                json_resp(404, vec![], json!({"error":{"code":"ErrorFolderNotFound"}}))
            }
            ("GET", "/v1.0/me/mailFolders") => json_resp(200, vec![], json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]})),
            ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") | ("GET", "/v1.0/cursor/inbox") => {
                json_resp(200, vec![], json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")}))
            }
            ("GET", "/v1.0/me/inferenceClassification/overrides") => json_resp(200, vec![], json!({"value":[]})),
            ("POST", "/v1.0/$batch") => {
                let n = ba.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let reqs = body["requests"].as_array().cloned().unwrap_or_default();
                    let responses: Vec<Value> = reqs
                        .iter()
                        .map(|r| {
                            let rid = val(r, "/id");
                            let u = val(r, "/url");
                            if u.ends_with("/rem-0") || u.ends_with("/rem-1") {
                                json!({"id": rid, "status": 200, "body": {}})
                            } else if u.ends_with("/rem-2") {
                                json!({"id": rid, "status": 429, "headers": {"Retry-After": "0"}, "body": {"error":{"code":"TooManyRequests"}}})
                            } else if u.ends_with("/rem-3") {
                                json!({"id": rid, "status": 503, "headers": {"Retry-After": "0"}, "body": {"error":{"code":"ServiceUnavailable"}}})
                            } else {
                                json!({"id": rid, "status": 400, "body": {"error":{"code":"ErrorInvalidRequest"}}})
                            }
                        })
                        .collect();
                    json_resp(200, vec![], json!({"responses": responses}))
                } else {
                    // Simulate transport drop mid-retry for [rem-2, rem-3].
                    (0, vec![], String::new())
                }
            }
            ("GET", "/v1.0/me/messages/rem-4") => json_resp(
                200,
                vec![],
                json!({
                    "id": "rem-4",
                    "parentFolderId": "inbox-id",
                    "isRead": false,
                    "flag": {"flagStatus": "notFlagged"},
                    "categories": [],
                    "inferenceClassification": "focused"
                }),
            ),
            _ => json_resp(404, vec![], json!({"error":{"code":"ErrorItemNotFound"}})),
        }
    });
    *base_holder.lock().unwrap() = url.clone();

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = outlook_account(&s, &url);
    s.set_cursor(&acct, "inbox-id", &json!(format!("{url}/v1.0/cursor/inbox"))).unwrap();
    let mut ids = vec![];
    for i in 0..5u32 {
        let remote = format!("rem-{i}");
        s.merge_remote(&acct, &remote, &json!({
            "folder": "inbox-id",
            "subject": format!("Msg {i}"),
            "isRead": false,
            "inferenceClassification": "focused",
            "from": {"emailAddress": {"address": "a@example.test"}},
            "body": {"content": "Hi"},
            "receivedDateTime": format!("2026-12-10T10:{i:02}:00Z")
        }), &[]).unwrap();
        let id = s.remote_id(&acct, &remote).unwrap().unwrap();
        s.mail_action(&acct, &id, json!({"type":"classify","value":"other"})).unwrap();
        ids.push(id);
    }
    assert_eq!(s.pending(&acct).unwrap().len(), 5);
    let err = jobs::execute(&s, &acct, json!({"op":"sync"})).unwrap_err();
    assert!(!err.to_string().is_empty());
    let left: Vec<String> = s
        .pending(&acct)
        .unwrap()
        .into_iter()
        .map(|(_, j)| val(&j, "/message"))
        .collect();
    assert!(!left.contains(&ids[0]), "rem-0 finalized success must be acked despite later transport drop");
    assert!(!left.contains(&ids[1]), "rem-1 finalized success must be acked despite later transport drop");
    assert!(left.contains(&ids[2]), "rem-2 failed on retry transport drop and must remain pending");
    assert!(left.contains(&ids[3]), "rem-3 failed on retry transport drop and must remain pending");
    assert!(!left.contains(&ids[4]), "rem-4 refused with permanent HTTP 400 is unqueued and reconciled");
    assert_eq!(left.len(), 2);
    assert_eq!(val(&s.record(&acct, "Mail", &ids[4]).unwrap(), "/inferenceClassification"), "focused");

    // Part B: Persistent HTTP 503 on batch 1 trips classify_throttled; batch 2 classify on m20
    // is skipped AND m20 is inserted into `failed`, so a subsequent `flag` on m20 cannot overtake it.
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let bc = batch_calls.clone();
    let holder2: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let base_ref2 = holder2.clone();
    let (url2, log2) = crate::provider::fixtures::http_with_headers(move |req| {
        let base = base_ref2.lock().unwrap().clone();
        let path = req.path.split('?').next().unwrap_or("");
        let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
        let json_resp = |status: u16, headers: Vec<(String, String)>, v: Value| (status, headers, v.to_string());
        match (req.method.as_str(), path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => json_resp(200, vec![], json!({"id":"inbox-id"})),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                json_resp(404, vec![], json!({"error":{"code":"ErrorFolderNotFound"}}))
            }
            ("GET", "/v1.0/me/mailFolders") => json_resp(200, vec![], json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]})),
            ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") | ("GET", "/v1.0/cursor/inbox") => {
                json_resp(200, vec![], json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/cursor/inbox")}))
            }
            ("GET", "/v1.0/me/inferenceClassification/overrides") => json_resp(200, vec![], json!({"value":[]})),
            ("POST", "/v1.0/$batch") => {
                bc.fetch_add(1, Ordering::SeqCst);
                let reqs = body["requests"].as_array().cloned().unwrap_or_default();
                let responses: Vec<Value> = reqs
                    .iter()
                    .map(|r| {
                        let rid = val(r, "/id");
                        let u = val(r, "/url");
                        if u.ends_with("/rem-19") {
                            json!({"id": rid, "status": 503, "headers": {"Retry-After": "0"}, "body": {"error":{"code":"ServiceUnavailable"}}})
                        } else {
                            json!({"id": rid, "status": 200, "body": {}})
                        }
                    })
                    .collect();
                json_resp(200, vec![], json!({"responses": responses}))
            }
            ("PATCH", _) => json_resp(200, vec![], json!({})),
            _ => json_resp(404, vec![], json!({"error":{"code":"ErrorItemNotFound"}})),
        }
    });
    *holder2.lock().unwrap() = url2.clone();

    let tmp2 = tempfile::tempdir().unwrap();
    let s2 = Store::open(tmp2.path()).unwrap();
    let acct2 = outlook_account(&s2, &url2);
    let mut ids2 = vec![];
    for i in 0..21u32 {
        let remote = format!("rem-{i:02}");
        s2.merge_remote(&acct2, &remote, &json!({
            "folder": "inbox-id",
            "subject": format!("B{i}"),
            "isRead": false,
            "inferenceClassification": "focused",
            "from": {"emailAddress": {"address": "a@example.test"}},
            "body": {"content": "Hi"},
            "receivedDateTime": format!("2026-12-10T10:{i:02}:00Z")
        }), &[]).unwrap();
        let id = s2.remote_id(&acct2, &remote).unwrap().unwrap();
        s2.mail_action(&acct2, &id, json!({"type":"classify","value":"other"})).unwrap();
        ids2.push(id);
    }
    // Queue a later `flag` op on rem-20 (the 21st message, after the first 20-item batch).
    s2.mail_action(&acct2, &ids2[20], json!({"type":"flag"})).unwrap();
    assert_eq!(s2.pending(&acct2).unwrap().len(), 22);

    let err2 = jobs::execute(&s2, &acct2, json!({"op":"sync"})).unwrap_err();
    assert!(err2.to_string().contains("HTTP 503"), "{err2}");
    // rem-00..rem-18 acked; rem-19 failed with 503; rem-20 classify was skipped AND rem-20 flag did NOT overtake it.
    let remaining_ops: Vec<(String, String)> = s2
        .pending(&acct2)
        .unwrap()
        .into_iter()
        .map(|(_, j)| (val(&j, "/message"), val(&j, "/action/type")))
        .collect();
    assert_eq!(
        remaining_ops,
        vec![
            (ids2[19].clone(), "classify".into()),
            (ids2[20].clone(), "classify".into()),
            (ids2[20].clone(), "flag".into()),
        ],
        "503 must trip classify_throttled and prevent flag on skipped message from overtaking classify"
    );
    assert!(
        !log2.lock().unwrap().iter().any(|r| r.method == "PATCH" && r.path.contains("rem-20")),
        "rem-20 flag PATCH must never be sent while rem-20 classify was skipped"
    );
}

#[test]
fn graph_req_only_retries_replay_safe_ops_and_apply_batch_caps_retry_after_sleep_budget() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // 1. Replay-safety predicate check.
    assert!(crate::provider::graph::is_replay_safe("GET", "/me/messages", None));
    assert!(crate::provider::graph::is_replay_safe("PATCH", "/me/messages/1", None));
    assert!(crate::provider::graph::is_replay_safe("DELETE", "/me/events/1", None));
    assert!(crate::provider::graph::is_replay_safe(
        "POST",
        "/$batch",
        Some(&json!({"requests":[{"id":"0","method":"PATCH","url":"/me/messages/1","body":{"inferenceClassification":"other"}}]}))
    ));
    assert!(!crate::provider::graph::is_replay_safe("POST", "/me/events", Some(&json!({"subject":"Meet"}))));
    assert!(!crate::provider::graph::is_replay_safe("POST", "/me/events/1/accept", Some(&json!({}))));
    assert!(!crate::provider::graph::is_replay_safe("POST", "/me/messages/1/move", Some(&json!({}))));
    assert!(!crate::provider::graph::is_replay_safe(
        "POST",
        "/$batch",
        Some(&json!({"requests":[{"id":"0","method":"POST","url":"/me/events","body":{}}]}))
    ));
    assert!(!crate::provider::graph::is_replay_safe("POST", "/$batch", Some(&json!({"requests":[]}))));

    // 2. Live fixture: non-idempotent POST (event create, meeting accept) must NEVER retry on 429;
    //    GET and PATCH DO retry on 429 with Retry-After: 0.
    let event_post_calls = Arc::new(AtomicUsize::new(0));
    let rsvp_post_calls = Arc::new(AtomicUsize::new(0));
    let patch_calls = Arc::new(AtomicUsize::new(0));
    let get_calls = Arc::new(AtomicUsize::new(0));
    let (ep, rp, pc, gc) = (
        event_post_calls.clone(),
        rsvp_post_calls.clone(),
        patch_calls.clone(),
        get_calls.clone(),
    );
    let (url, _log) = crate::provider::fixtures::http_with_headers(move |req| {
        let path = req.path.split('?').next().unwrap_or("");
        let json_resp = |status: u16, headers: Vec<(String, String)>, v: Value| (status, headers, v.to_string());
        match (req.method.as_str(), path) {
            ("POST", "/v1.0/me/calendars/c1/events") => {
                ep.fetch_add(1, Ordering::SeqCst);
                json_resp(429, vec![("Retry-After".into(), "0".into())], json!({"error":{"code":"TooManyRequests"}}))
            }
            ("POST", "/v1.0/me/events/e1/accept") => {
                rp.fetch_add(1, Ordering::SeqCst);
                json_resp(429, vec![("Retry-After".into(), "0".into())], json!({"error":{"code":"TooManyRequests"}}))
            }
            ("PATCH", "/v1.0/me/messages/m1") => {
                if pc.fetch_add(1, Ordering::SeqCst) == 0 {
                    json_resp(429, vec![("Retry-After".into(), "0".into())], json!({"error":{"code":"TooManyRequests"}}))
                } else {
                    json_resp(200, vec![], json!({"id":"m1"}))
                }
            }
            ("GET", "/v1.0/me/mailboxSettings") => {
                if gc.fetch_add(1, Ordering::SeqCst) == 0 {
                    json_resp(429, vec![("Retry-After".into(), "0".into())], json!({"error":{"code":"TooManyRequests"}}))
                } else {
                    json_resp(200, vec![], json!({"timeZone":"UTC","automaticRepliesSetting":{"status":"disabled"}}))
                }
            }
            _ => json_resp(404, vec![], json!({"error":{"code":"ErrorItemNotFound"}})),
        }
    });
    let env = crate::provider::Env {
        graph: format!("{url}/v1.0"),
        authority: url.clone(),
        https_only: false,
        browser: |_| Ok(()),
    };
    let g = crate::provider::graph::Graph::new("tok", &env);
    // Non-idempotent POSTs fail on the first 429 with zero retries.
    assert!(g.req("POST", "/me/calendars/c1/events", &[], Some(&json!({"subject":"Sync"}))).is_err());
    assert_eq!(event_post_calls.load(Ordering::SeqCst), 1, "event creation POST must not auto-retry");
    assert!(g.req("POST", "/me/events/e1/accept", &[], Some(&json!({"sendResponse":true}))).is_err());
    assert_eq!(rsvp_post_calls.load(Ordering::SeqCst), 1, "meeting response POST must not auto-retry");
    // Replay-safe GET & PATCH retry on 429 and succeed.
    assert!(g.req("GET", "/me/mailboxSettings", &[], None).is_ok());
    assert_eq!(get_calls.load(Ordering::SeqCst), 2, "GET should retry on 429");
    assert!(g.req("PATCH", "/me/messages/m1", &[], Some(&json!({"isRead":true}))).is_ok());
    assert_eq!(patch_calls.load(Ordering::SeqCst), 2, "PATCH should retry on 429");

    // 3. apply_batch total Retry-After sleep budget (~90s cap in production).
    assert_eq!(crate::provider::graph::MAX_BATCH_RETRY_BUDGET_SECS, 90);
    let budget_calls = Arc::new(AtomicUsize::new(0));
    let bc = budget_calls.clone();
    let (url_b, _log_b) = crate::provider::fixtures::http_with_headers(move |req| {
        let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
        let reqs = body["requests"].as_array().cloned().unwrap_or_default();
        bc.fetch_add(1, Ordering::SeqCst);
        let responses: Vec<Value> = reqs
            .iter()
            .map(|r| {
                let rid = val(r, "/id");
                let u = val(r, "/url");
                if u.ends_with("/ok-1") {
                    json!({"id": rid, "status": 200, "body": {}})
                } else {
                    // Request a 60s Retry-After (exceeds test budget of 30s).
                    json!({"id": rid, "status": 429, "headers": {"Retry-After": "60"}, "body": {"error":{"code":"TooManyRequests"}}})
                }
            })
            .collect();
        (200, vec![], json!({"responses": responses}).to_string())
    });
    let env_b = crate::provider::Env {
        graph: format!("{url_b}/v1.0"),
        authority: url_b,
        https_only: false,
        browser: |_| Ok(()),
    };
    let g_b = crate::provider::graph::Graph::new("tok", &env_b);
    let items = vec![
        ("ok-1".to_owned(), json!({"type":"classify","value":"other"})),
        ("throttled-2".to_owned(), json!({"type":"classify","value":"other"})),
    ];
    let started = Instant::now();
    let outcomes = g_b.apply_batch_with_budget(&items, std::time::Duration::from_secs(30));
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "must not sleep past budget");
    assert_eq!(budget_calls.load(Ordering::SeqCst), 1, "stopped without sleeping when Retry-After exceeded budget");
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].as_deref(), Ok("ok-1"), "finalized success kept");
    assert!(outcomes[1].as_ref().unwrap_err().contains("HTTP 429"), "{:?}", outcomes[1]);
}

#[test]
fn conversation_action_and_reclassify_on_separate_messages_in_one_conversation_never_deadlock() {
    use std::sync::atomic::Ordering;
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = s.connect_account(json!({
        "email":"me@outlook.com","provider":"outlook","homeId":"h-lockorder","folders":[]
    })).unwrap();
    // Three separate messages from three distinct senders in ONE shared conversation.
    for (id, sender, hour) in [
        ("m1", "alice@example.test", 9),
        ("m2", "bob@example.test", 10),
        ("m3", "carol@example.test", 11),
    ] {
        s.ingest(&acct, id, json!({
            "folder": "Inbox",
            "subject": "Shared thread",
            "isRead": false,
            "flagged": false,
            "categories": [],
            "conversationId": "conv-one",
            "inferenceClassification": "focused",
            "from": {"emailAddress": {"name": id, "address": sender}},
            "body": {"content": "Hello"},
            "receivedDateTime": format!("2026-12-10T{hour:02}:00:00Z")
        }), &[]).unwrap();
    }
    let row = s.conversations(&acct, "Inbox", 0, "", &|| false).unwrap().into_iter().next().unwrap();
    assert_eq!(row.count, 3);
    let tag = row.conversation.clone();

    let gate = Barrier::new(3);
    std::thread::scope(|scope| {
        // Thread 1: conversation_action targeting ONLY m1 (locks m1 -> alias -> convstat -> tabstat -> sequence).
        scope.spawn(|| {
            gate.wait();
            for r in 0..80u32 {
                let op = if r % 2 == 0 { "mark read" } else { "mark unread" };
                s.conversation_action(&acct, "Inbox", &tag, &["m1".to_owned()], &json!({"type": op})).unwrap();
            }
        });
        // Thread 2: reclassify_sender_in_inbox_in targeting ONLY m2 (locks m2 -> alias -> convstat -> tabstat -> sequence).
        scope.spawn(|| {
            gate.wait();
            for r in 0..80u32 {
                let tab = if r % 2 == 0 { "other" } else { "focused" };
                s.reclassify_sender_in_inbox_in(&acct, "Inbox", "bob@example.test", tab, true, 4).unwrap();
            }
        });
        // Thread 3: mail_action targeting ONLY m3 (locks m3 -> alias -> convstat -> tabstat -> sequence).
        scope.spawn(|| {
            gate.wait();
            for r in 0..80u32 {
                let op = if r % 2 == 0 { "flag" } else { "unflag" };
                s.mail_action(&acct, "m3", json!({"type": op})).unwrap();
            }
        });
    });

    assert_eq!(
        s.deadlocks.load(Ordering::Relaxed),
        0,
        "global lock order (record -> alias -> convstat -> tabstat -> sequence -> dirty) must prevent AB-BA deadlocks"
    );
    assert_eq!(s.conversation_counts(&acct, "Inbox", &tag).unwrap().0, 3);
    let (mut want_f, mut want_o) = (0u64, 0u64);
    for id in ["m1", "m2", "m3"] {
        let rec = s.record(&acct, "Mail", id).unwrap();
        if rec["isRead"] != true {
            if rec["inferenceClassification"] == "other" { want_o += 1; } else { want_f += 1; }
        }
    }
    assert_eq!(s.inbox_unread_counts(&acct, "Inbox").unwrap(), (want_f, want_o));
}

#[test]
fn print_conversation_job_writes_sanitized_document_for_every_member_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s.connect_account(json!({
        "email":"me@example.test","provider":"imap","imapHost":"i.x","smtpHost":"s.x",
        "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"me","password":"p",
        "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"}]
    })).unwrap();
    s.ingest(&acct, "c1", json!({
        "folder":"INBOX","subject":"Launch Plan","isRead":false,
        "from":{"emailAddress":{"name":"Alice","address":"alice@example.test"}},
        "body":{"content":"Kickoff"},
        "html":"<p>Kickoff <b>notes</b><script>bad1()</script></p>",
        "receivedDateTime":"2026-12-10T09:00:00Z",
        "internetMessageId":"<m1@x>"
    }), &[]).unwrap();
    s.ingest(&acct, "c2", json!({
        "folder":"INBOX","subject":"Re: Launch Plan","isRead":false,
        "from":{"emailAddress":{"name":"Bob","address":"bob@example.test"}},
        "body":{"content":"Looks <good> & ready"},
        "html":"",
        "receivedDateTime":"2026-12-10T10:00:00Z",
        "internetMessageId":"<m2@x>","inReplyTo":"<m1@x>","references":"<m1@x>"
    }), &[]).unwrap();
    s.ingest(&acct, "c3", json!({
        "folder":"INBOX","subject":"Re: Launch Plan","isRead":false,
        "from":{"emailAddress":{"name":"Carol","address":"carol@example.test"}},
        "body":{"content":"Ship it"},
        "html":"<p onclick=\"bad3()\">Ship it!<img src=\"https://evil.test/t.gif\"></p>",
        "receivedDateTime":"2026-12-10T11:00:00Z",
        "internetMessageId":"<m3@x>","inReplyTo":"<m2@x>","references":"<m1@x> <m2@x>"
    }), &[]).unwrap();

    let rows = s.conversations(&acct, "INBOX", 0, "", &|| false).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].members, vec!["c3", "c2", "c1"]);

    let res = jobs::execute(&s, &acct, json!({
        "op": "print-conversation",
        "conversation": rows[0].conversation,
        "messages": rows[0].members,
    })).unwrap();
    assert_eq!(res["count"], 3);
    let path = std::path::PathBuf::from(val(&res, "/path"));
    let html = std::fs::read_to_string(&path).unwrap();
    assert!(html.contains("Conversation · 3 messages"));
    assert!(html.contains("Message 1 of 3"));
    assert!(html.contains("Message 2 of 3"));
    assert!(html.contains("Message 3 of 3"));
    assert!(html.find("Kickoff").unwrap() < html.find("Looks &lt;good&gt; &amp; ready").unwrap());
    assert!(html.find("Looks &lt;good&gt; &amp; ready").unwrap() < html.find("Ship it!").unwrap());
    for banned in ["<script>", "bad1()", "bad3()", "onclick", "<img", "evil.test"] {
        assert!(!html.contains(banned), "{banned} leaked into printed conversation");
    }
}

#[test]
fn legacy_pre_062_upgrade_classifies_imap_messages_after_index_conversations() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s.connect_account(json!({
        "email":"me@example.test","provider":"imap","imapHost":"i.x","smtpHost":"s.x",
        "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"me","password":"p",
        "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"},{"id":"Sent","name":"Sent","role":"sent"}]
    })).unwrap();
    s.ingest(&acct, "sent-1", json!({
        "folder":"Sent","subject":"Re: Deal","isRead":true,
        "from":{"emailAddress":{"address":"me@example.test"}},
        "toRecipients":[{"emailAddress":{"address":"partner@example.test"}}],
        "body":{"content":"Sent"},"receivedDateTime":"2026-12-08T10:00:00Z"
    }), &[]).unwrap();
    for (id, addr, subj, extra) in [
        ("m-personal", "alice@example.test", "Lunch", json!({})),
        ("m-noreply", "noreply@bank.test", "Statement", json!({})),
        ("m-bulk", "promo@shop.test", "Sale", json!({"listUnsubscribe": true})),
        ("m-partner", "partner@example.test", "Partner news", json!({"listUnsubscribe": true})),
    ] {
        let mut m = json!({
            "folder":"INBOX","subject":subj,"isRead":false,"categories":[],
            "from":{"emailAddress":{"name":addr,"address":addr}},
            "body":{"content":"Hello"},"receivedDateTime":"2026-12-10T10:00:00Z",
            "internetMessageId":format!("<{id}@x>")
        });
        if let Some(o) = extra.as_object() {
            for (k, v) in o { m[k] = v.clone(); }
        }
        s.ingest(&acct, id, m, &[]).unwrap();
    }
    // Simulate a genuine <= 0.6.1 upgrade: neither conversation-index nor focused-index exists.
    s.forget_conversation_index().unwrap();
    s.make_legacy_focused_profile().unwrap();
    assert!(!s.conversations_ready().unwrap());
    assert!(!s.focused_index_ready().unwrap());

    // Step 1 on startup: index_conversations writes default "focused" tab entries.
    assert!(s.index_conversations().unwrap());
    assert!(s.conversations_ready().unwrap());
    assert!(!s.focused_index_ready().unwrap());

    // Step 2 on startup: index_focused MUST still classify legacy IMAP messages where
    // inferenceClassification is null, moving bulk/noreply out of default "focused" to "other".
    assert!(s.index_focused().unwrap());
    assert!(s.focused_index_ready().unwrap());
    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (2, 2));

    let mut focused_ids: Vec<String> = s
        .conversations_tab(&acct, "INBOX", 0, "", Some("focused"), &|| false)
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    focused_ids.sort();
    assert_eq!(focused_ids, vec!["m-partner", "m-personal"]);

    let mut other_ids: Vec<String> = s
        .conversations_tab(&acct, "INBOX", 0, "", Some("other"), &|| false)
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    other_ids.sort();
    assert_eq!(other_ids, vec!["m-bulk", "m-noreply"]);

    // Subsequent action updates tabstat cleanly, proving old default "focused" entries were removed.
    s.mail_action(&acct, "m-bulk", json!({"type":"mark read"})).unwrap();
    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (2, 1));
}

#[test]
fn account_removal_racing_conversation_index_leaves_no_orphan_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = s.connect_account(json!({
        "email":"conv-race@example.test","provider":"imap","imapHost":"i.x.test","smtpHost":"s.x.test",
        "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"convrace","password":"p",
        "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"}]
    })).unwrap();
    for i in 0..40u32 {
        let parent = if i % 4 == 0 { String::new() } else { format!("<m{}@x>", (i / 4) * 4) };
        s.ingest(&acct, &format!("c{i:02}"), json!({
            "folder":"INBOX","subject":format!("Thread {}", i / 4),"isRead":false,"categories":[],
            "from":{"emailAddress":{"address":"a@example.test"}},
            "body":{"content":"Hi"},"receivedDateTime":format!("2026-12-10T10:{:02}:00Z", i),
            "internetMessageId":format!("<m{i}@x>"),"inReplyTo":parent,"references":parent
        }), &[]).unwrap();
    }
    s.forget_conversation_index().unwrap();
    // Corrupt one record so index_resilient exercises the reindex path too.
    s.corrupt_mail_record(&acct, "c15").unwrap();
    assert!(!s.conversations_ready().unwrap());

    let gate = Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            gate.wait();
            let _ = s.index_conversations_in(4, usize::MAX);
        });
        scope.spawn(|| {
            gate.wait();
            for _ in 0..50 {
                match jobs::execute(&s, &acct, json!({"op":"remove-account"})) {
                    Ok(_) => return,
                    Err(e) if e.to_string().contains("Wait for this mailbox") => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(e) => panic!("unexpected remove-account error: {e}"),
                }
            }
            panic!("remove-account did not complete");
        });
    });
    assert!(s.config(&acct).is_err(), "account must be removed");
    assert_eq!(
        s.all_keys_for_account(&acct),
        0,
        "no orphan alias, reindex, or index keys may remain after account removal"
    );
}

#[test]
fn open_profile_resolves_non_canonical_path_on_worker_and_passes_resolved_root() {
    let tmp = tempfile::tempdir().unwrap();
    let raw = tmp.path().join(".").join("nonexistent-dir").join("..").join("profile");
    let expected = crate::attachments::canonical_path(&tmp.path().join("profile")).unwrap();
    let (resolved, store) = std::thread::spawn(move || {
        crate::open_profile(&raw, true).unwrap()
    })
    .join()
    .unwrap();
    assert!(resolved.is_absolute());
    assert_eq!(resolved, expected);
    assert_eq!(store.root, resolved);
    assert!(tmp.path().join("profile").is_dir());
    assert!(!tmp.path().join("nonexistent-dir").exists());
}

#[test]
fn concurrent_note_correspondents_and_positive_outlook_classify_queueing() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let gate = Barrier::new(4);
    std::thread::scope(|scope| {
        for w in 0..4u32 {
            let s = &s;
            let gate = &gate;
            scope.spawn(move || {
                let mut addrs: Vec<String> = (0..30).map(|i| format!("user{i}@example.test")).collect();
                if w % 2 == 1 {
                    addrs.reverse();
                }
                gate.wait();
                for _ in 0..10 {
                    s.note_correspondents("acct", &addrs).unwrap();
                }
            });
        }
    });
    for i in 0..30 {
        assert!(s.is_correspondent("acct", &format!("user{i}@example.test")).unwrap());
    }

    // Positive `== Some("outlook")` queueing check: only Outlook queues remote classify actions.
    let outlook = s.connect_account(json!({"provider":"outlook","homeId":"h-pos","email":"o@x.test","folders":[]})).unwrap();
    let imap = s.connect_account(json!({"provider":"imap","imapHost":"i.x","imapPort":993,"username":"u","email":"i@x.test","folders":[]})).unwrap();
    let custom = s.connect_account(json!({"provider":"custom","imapHost":"c.x","imapPort":993,"username":"c","email":"c@x.test","folders":[]})).unwrap();
    for acct in [&outlook, &imap, &custom] {
        s.ingest(acct, "m1", mail("Hello"), &[]).unwrap();
        s.mail_action(acct, "m1", json!({"type":"classify","value":"other"})).unwrap();
    }
    assert_eq!(s.pending(&outlook).unwrap().len(), 1, "Outlook queues classify");
    assert!(s.pending(&imap).unwrap().is_empty(), "IMAP does not queue classify");
    assert!(s.pending(&custom).unwrap().is_empty(), "non-Outlook providers do not queue classify");
}

#[test]
fn account_removal_racing_focused_index_leaves_no_orphan_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = s.connect_account(json!({
        "email":"race@example.test","provider":"imap","imapHost":"i.x.test","smtpHost":"s.x.test",
        "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"race","password":"p",
        "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"},{"id":"Sent","name":"Sent","role":"sent"}]
    })).unwrap();
    for i in 0..60u32 {
        let mut m = mail(&format!("Msg {i}"));
        m["folder"] = json!(if i < 5 { "Sent" } else { "INBOX" });
        if i < 5 {
            m["toRecipients"] = json!([{"emailAddress":{"address":format!("friend{i}@example.test")}}]);
        }
        s.ingest(&acct, &format!("m{i:02}"), m, &[]).unwrap();
    }
    s.make_legacy_focused_profile().unwrap();
    assert!(!s.focused_index_ready().unwrap());

    let gate = Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            gate.wait();
            let _ = s.index_focused_in(6, usize::MAX);
        });
        scope.spawn(|| {
            gate.wait();
            // Retry remove-account if LIFECYCLE write lock is transiently held by a batch.
            for _ in 0..50 {
                match jobs::execute(&s, &acct, json!({"op":"remove-account"})) {
                    Ok(_) => return,
                    Err(e) if e.to_string().contains("Wait for this mailbox") => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(e) => panic!("unexpected remove-account error: {e}"),
                }
            }
            panic!("remove-account did not complete");
        });
    });
    assert!(s.config(&acct).is_err(), "account must be removed");
    assert_eq!(
        s.focused_keys_for_account(&acct),
        0,
        "no orphan focused/correspondent/override keys may remain after account removal"
    );
}

#[test]
fn print_conversation_rejects_missing_members_and_too_many_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    s.ingest("sample", "present", mail("Hello"), &[]).unwrap();
    for (ids, expected) in [
        (vec!["present", "missing"], "could not be loaded"),
        (vec!["present"; crate::print::MAX_CONVERSATION_MESSAGES + 1], "too large"),
    ] {
        let err = jobs::execute(&s, "sample", json!({"op":"print-conversation","messages":ids})).unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
    }
}

#[test]
fn single_graph_classify_obeys_sleep_budget() {
    let (url, log) = crate::provider::fixtures::http_with_headers(|_| {
        (429, vec![("Retry-After".into(), "1".into())], json!({"error":{"code":"TooManyRequests"}}).to_string())
    });
    let env = crate::provider::Env {
        graph: format!("{url}/v1.0"), authority: url, https_only: false, browser: |_| Ok(()),
    };
    let g = crate::provider::graph::Graph::new("tok", &env);
    let action = json!({"type":"classify","value":"other"});
    assert!(g.apply_with_budget("m1", &action, std::time::Duration::ZERO).is_err());
    assert_eq!(log.lock().unwrap_or_else(|e| e.into_inner()).len(), 1);
}

#[test]
fn startup_sync_defers_until_correspondents_are_seeded_and_retries_unreadable_sent() {
    for domain_reseed in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        let acct = s.connect_account(json!({
            "email":"me@example.test","provider":"imap","imapHost":"i.x","smtpHost":"s.x",
            "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"me","password":"p",
            "folders":[{"id":"Sent","role":"sent"},{"id":"Bin","role":"trash"}]
        })).unwrap();
        for (id, folder, sender, recipient) in [
            ("sent", "Sent", "me@example.test", "noreply@trusted.test"),
            ("deleted", "Bin", "ME@example.test", "friend@example.test"),
            ("incoming", "Bin", "other@example.test", "stranger@example.test"),
        ] {
            let mut m = mail(id);
            m["folder"] = json!(folder);
            m["from"]["emailAddress"]["address"] = json!(sender);
            m["bccRecipients"] = json!([{"emailAddress":{"address":recipient}}]);
            s.ingest(&acct, id, m, &[]).unwrap();
        }
        assert!(s.is_correspondent(&acct, "noreply@trusted.test").unwrap());
        if domain_reseed {
            s.write_legacy_focused_domain_keys(&acct, "override@example.test", "other", "old@example.test").unwrap();
        } else {
            s.make_legacy_focused_profile().unwrap();
        }
        drop(s);
        let s = Store::open(tmp.path()).unwrap();
        assert!(!s.is_correspondent(&acct, "noreply@trusted.test").unwrap());
        let raw = s.raw_mail_record(&acct, "sent").unwrap().unwrap();
        s.corrupt_mail_record(&acct, "sent").unwrap();
        for (remote, sender) in [("known", "noreply@trusted.test"), ("unknown", "noreply@unknown.test")] {
            let mut m = mail(remote);
            m["from"]["emailAddress"]["address"] = json!(sender);
            s.merge_remote(&acct, remote, &m, &[]).unwrap();
        }
        assert!(s.index_focused().unwrap_err().to_string().contains("1 unreadable"));
        assert_eq!(s.focused_reindex_ids().unwrap().len(), 2);
        assert_eq!(s.focused_tag_reseed_pending().unwrap(), domain_reseed);
        s.restore_raw_mail_record(&acct, "sent", &raw).unwrap();
        drop(s);
        let s = Store::open(tmp.path()).unwrap();
        assert!(s.index_focused().unwrap());
        assert!(s.focused_reindex_ids().unwrap().is_empty());
        assert!(s.is_correspondent(&acct, "friend@example.test").unwrap());
        assert!(!s.is_correspondent(&acct, "stranger@example.test").unwrap());
        for (remote, tab) in [("known", "focused"), ("unknown", "other")] {
            let id = s.remote_id(&acct, remote).unwrap().unwrap();
            assert_eq!(crate::focused::classification_of(&s.record(&acct, "Mail", &id).unwrap()), tab);
        }
        // Completed seeds must not rescan Sent when the indexer runs again.
        s.corrupt_mail_record(&acct, "sent").unwrap();
        assert!(!s.index_focused().unwrap());
    }
}

#[test]
fn remote_picture_consent_is_local_and_per_mailbox() {
    let temp = tempfile::tempdir().unwrap();
    let account;
    {
        let s = Store::open(temp.path()).unwrap();
        account = outlook_account(&s, "http://127.0.0.1:1");
        assert!(!s.pictures_allowed(&account, "a@example.test", false).unwrap());
        assert!(s.pictures_allowed(&account, "a@example.test", true).unwrap());
    }
    let s = Store::open(temp.path()).unwrap();
    assert!(s.pictures_allowed(&account, "a@example.test", false).unwrap());
    assert!(!s.pictures_allowed("other", "a@example.test", false).unwrap());
    assert!(!s.pictures_allowed(&account, "b@example.test", false).unwrap());
    assert!(!s.pictures_allowed(&account, "", true).unwrap());
    assert!(!s.picture_permission(&account,"a@example.test",Some(false)).unwrap());
    assert!(!s.pictures_allowed(&account,"a@example.test",false).unwrap());
    assert!(s.pictures_allowed(&account,"a@example.test",true).unwrap());
    s.remove_account(&account).unwrap();
    assert!(!s.pictures_allowed(&account, "a@example.test", false).unwrap());
}

#[test]
fn rich_draft_reopens_with_inline_file_and_sanitized_quote() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let account = outlook_account(&s, "http://127.0.0.1:1");
    let mut source = mail("Original");
    source["html"] = json!("<b>Keep</b><script>drop()</script><img src='https://spy.test/open'>");
    s.ingest(&account, "original", source, &[]).unwrap();
    let file = attachments::stage("picture.png", vec![1, 2, 3]);
    let mut editor = compose::Editor::open("Answer", &Value::Null);
    editor.format("Bold", 0, 6, "").unwrap();
    editor.picture(6, &file.id);
    let mut d = json!({"to":"friend@example.test","quoted":true,"quoteSource":"original",
        "replySource":"original","attachmentPlan":[{"new":file.id}]});
    editor.save(&mut d);
    let saved = jobs::execute(&s, &account, json!({"op":"draft","body":d})).unwrap();
    let id = val(&saved, "/id");
    let mut draft = s.record(&account, "drafts", &id).unwrap();
    assert_eq!(draft["attachments"][0]["contentId"], format!("{}@bareed", file.id));
    let before = val(&draft, "/html");
    assert!(before.contains("<b>Answer</b>"));
    assert!(before.contains("<blockquote><b>Keep</b></blockquote>"));
    assert!(!before.contains("drop()") && !before.contains("spy.test"));
    for key in ["quoteText", "quoteHtml", "html", "attachments"] {
        draft.as_object_mut().unwrap().remove(key);
    }
    draft["attachmentPlan"] = json!([{"keep":file.id}]);
    jobs::execute(&s, &account, json!({"op":"draft","body":draft})).unwrap();
    let reopened = s.record(&account, "drafts", &id).unwrap();
    assert_eq!(reopened["html"], before);
    assert_eq!(reopened["body"], "Answer[Picture]\n\nFixture mail");
}

#[test]
fn toolbar_callbacks_format_saved_selection_and_navigation_resets_pictures() {
    use slint::Model;
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    let reader = reader::Reader::new(store, ui.as_weak());
    let mut w = Workspace::new(reader, vec![]).unwrap();
    w.editor = compose::Editor::open("Hello world", &Value::Null);
    STATE.with(|s| *s.borrow_mut() = Some(w));
    wire_formatting(&ui, || None);
    ui.set_form("New message".into());
    ui.set_form_attach(true);
    ui.set_editor_body("Hello world".into());
    ui.show().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1120., 850.));
    // Drive the production Desktop callbacks at the workspace boundary.
    // On FocusOut Slint reports a collapsed selection before the button
    // triggers. The toolbar must use the prior range, including after the
    // address field takes focus. A subsequent edit invalidates that range.
    ui.invoke_selection(0, 5);
    ui.invoke_selection(5, 5);
    ui.invoke_format_text("Bold".into(), 5, 5, "".into());
    ui.invoke_selection(11, 6);
    ui.invoke_selection(6, 6);
    ui.invoke_format_text("Link".into(), 6, 6, "https://example.test".into());
    let mut w = STATE.with(|s| s.borrow_mut().take().unwrap());
    let d = w.preview_draft(&ui);
    assert_eq!(d["formats"][0]["style"], "Bold", "{d} {}", ui.get_status());
    assert_eq!(d["formats"][0]["end"], 5);
    assert_eq!(d["formats"][1]["style"], "Link");
    assert_eq!(d["formats"][1]["start"], 6);
    assert_eq!(d["formats"][1]["end"], 11);
    assert_eq!(w.attaching, 0);
    w.editor.edited("changed");
    assert!(w.editor.format("Bold", 0, 0, "").is_err());
    ui.set_preview_blocks(workspace::model(vec![BodyBlock::default()]));
    ui.set_has_quote(true);
    w.attaching = 1;
    let result = pictures::guard_insert(|| panic!("codec"));
    assert_eq!(result.as_ref().err().unwrap(), "Could not insert picture.");
    w.add_picture(w.form_version, 0, result, &ui);
    assert_eq!(w.attaching, 0);
    w.close_form(&ui);
    let mut closed = json!({});
    w.editor.save(&mut closed);
    assert_eq!(closed["editorText"], "");
    assert_eq!(closed["formats"], json!([]));
    assert!(!ui.get_has_quote());
    assert_eq!(ui.get_preview_blocks().row_count(),0);
    ui.set_body_blocks(workspace::model(vec![BodyBlock::default()]));
    ui.set_blocked_pictures(true);
    w.navigate("Settings", &ui).unwrap();
    assert_eq!(ui.get_body_blocks().row_count(), 0);
    assert!(!ui.get_blocked_pictures());
    ui.hide().unwrap();
}

#[test]
fn graph_inline_only_forward_preview_cache_remove_quote_and_retry() {
    let (url, log) = graph_fixture(|method, path, _, _, _| match (method, path) {
        ("GET", "/v1.0/me/messages/msg/attachments") => (
            200,
            json!({"value":[
            {"@odata.type":"#microsoft.graph.fileAttachment","id":"p","name":"pic.gif","size":34,"isInline":true}]}),
        ),
        ("GET", "/v1.0/me/messages/msg/attachments/p") => (
            200,
            json!({"name":"pic.gif","contentType":"image/gif","isInline":true,
            "contentId":"hero","contentBytes":"R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=="}),
        ),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let a = outlook_account(&s, &url);
    let mut m = mail("inline");
    m["remote"] = json!("msg");
    m["hasAttachments"] = json!(false);
    m["pictureHtml"] = json!("<b>Look</b><img src=\"cid:hero\">");
    let mut legacy = m.clone();
    legacy["attachments"] = json!([
        {"fileId":"doc","name":"doc.txt","contentType":"text/plain","contentBytes":"YQ=="},
        {"fileId":"legacy","name":"pic.gif","contentType":"image/gif","contentBytes":"R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=="}
    ]);
    s.ingest(&a, "orig", m, &[]).unwrap();
    let mut d = json!({"editorText":"Here","quoted":true,"quoteSource":"orig","forwardSource":"orig","attachmentPlan":[]});
    let blocks = compose::preview(&s, &a, d.clone(), vec![]).unwrap();
    assert!(blocks.iter().any(pictures::Block::has_picture));
    let saved = jobs::execute(&s, &a, json!({"op":"draft","body":d})).unwrap();
    let mut stored = s.record(&a, "drafts", &val(&saved, "/id")).unwrap();
    assert_eq!(stored["attachments"][0]["contentId"], "hero");
    assert_eq!(log.lock().unwrap().len(), 2);
    s.ingest(&a, "legacy", legacy, &[]).unwrap();
    let forward = json!({"editorText":"Hi","quoted":true,"forwardSource":"legacy",
        "attachmentPlan":[{"keep":"doc"},{"keep":"legacy"}]});
    let saved_legacy = jobs::execute(&s, &a, json!({"op":"draft","body":forward})).unwrap();
    let recovered = s.record(&a,"drafts",&val(&saved_legacy,"/id")).unwrap();
    let files = recovered["attachments"].as_array().unwrap();
    assert_eq!(files.len(),2);
    assert_eq!(files[0]["fileId"],"doc");
    assert_eq!(files[1]["fileId"],"legacy");
    assert_eq!(pictures::inline_id(&files[1]),Some("hero"));
    assert!(files[1]["fetchedInline"].is_null(), "the form chose to keep it, not the fetch");
    // A retry after the user removed the picture keeps it removed.
    let removed = jobs::execute(&s, &a, json!({"op":"draft","body":{"id":saved_legacy["id"],
        "revision":saved_legacy["revision"],"retrySaved":true,"editorText":"Hi","quoted":true,
        "forwardSource":"legacy","attachmentPlan":[{"keep":"doc"}]}})).unwrap();
    let removed = s.record(&a,"drafts",&val(&removed,"/id")).unwrap();
    let names: Vec<_> = removed["attachments"].as_array().unwrap().iter().map(|f| val(f, "/fileId")).collect();
    assert_eq!(names, ["doc"]);
    d["quoted"] = json!(false);
    let clean = jobs::execute(&s, &a, json!({"op":"draft","body":d})).unwrap();
    assert_eq!(
        s.record(&a, "drafts", &val(&clean, "/id")).unwrap()["attachments"],
        json!([])
    );
    s.remove(&a, "Mail", "orig").unwrap();
    stored.as_object_mut().unwrap().remove("quoteHtml");
    assert!(compose::preview(&s, &a, stored.clone(), vec![])
        .unwrap()
        .iter()
        .any(pictures::Block::has_picture));
    let mut retry = json!({"id":saved["id"],"revision":saved["revision"],"retrySaved":true,
        "editorText":"retry","quoted":true,"attachmentPlan":[]});
    let retry_saved = jobs::execute(&s, &a, json!({"op":"draft","body":retry})).unwrap();
    retry = s.record(&a, "drafts", &val(&retry_saved, "/id")).unwrap();
    assert_eq!(retry["attachments"][0]["contentId"], "hero");
    assert!(val(&retry, "/html").contains("cid:hero"));
    stored["quoted"] = json!(false);
    compose::finish(&mut stored).unwrap();
    assert_eq!(stored["attachments"], json!([]));
}

#[test]
fn untouched_legacy_html_survives_a_subject_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let a = outlook_account(&s, "http://127.0.0.1:1");
    let saved = jobs::execute(
        &s,
        &a,
        json!({"op":"draft","body":{"html":"<b>Hi</b>","body":"Hi"}}),
    )
    .unwrap();
    let mut d =
        json!({"id":saved["id"],"revision":saved["revision"],"subject":"Edited","body":"Hi"});
    let mut e = compose::Editor::open("Hi", &d);
    e.save(&mut d);
    jobs::execute(&s, &a, json!({"op":"draft","body":d})).unwrap();
    assert_eq!(
        s.record(&a, "drafts", &val(&saved, "/id")).unwrap()["html"],
        "<b>Hi</b>"
    );
    e.edited("New");
    e.save(&mut d);
    compose::finish(&mut d).unwrap();
    assert_eq!(d["html"], "New");
}

#[test]
fn scheduled_inline_picture_lands_in_sent() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    let d = jobs::run_at(&s, "sample", json!({"op":"send","body":{"sendAt":1800000100,"to":"a@b.test","subject":"LaterPic",
        "editorText":"Hi[Picture]","formats":[{"start":2,"end":11,"style":"Picture","value":"p1"}],
        "attachments":[{"fileId":"p1","name":"pic.png","contentType":"image/png","contentBytes":"AQID"}]}}), now).unwrap();
    assert_eq!(d["scheduled"], true, "{d}");
    let stored = s.record("sample", "drafts", d["id"].as_str().unwrap()).unwrap();
    assert_eq!(stored["attachments"][0]["contentId"], "p1@bareed");
    assert!(stored["html"].as_str().unwrap().contains("cid:p1@bareed"));
    reminders::Clock::mail_due(&s, "sample", now).unwrap();
    assert!(s.record("sample", "drafts", d["id"].as_str().unwrap()).is_ok(), "not sent before the time");
    reminders::Clock::mail_due(&s, "sample", now + chrono::Duration::seconds(150)).unwrap();
    assert!(s.record("sample", "drafts", d["id"].as_str().unwrap()).is_err(), "draft gone once sent");
    let sent = s.mail("sample", "Sent", "LaterPic", 0, false, false, &|| false).unwrap();
    assert_eq!(sent.len(), 1);
    let m = s.record("sample", "Mail", &sent[0].id).unwrap();
    assert!(m["pictureHtml"].as_str().unwrap().contains("cid:p1@bareed"), "{m}");
    assert_eq!(m["attachments"][0]["contentId"], "p1@bareed");
    assert_eq!(m["attachments"][0]["isInline"], true);
    assert_eq!(m["html"], m["pictureHtml"]);
    assert_eq!(m["body"]["content"], "Hi[Picture]");
}

#[test]
fn junk_filtering_focused_inbox_tabs_migrations_and_classify_reconciliation_work_together() {
    use crate::focused::{FOCUSED, OTHER};
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = junk_account(&s);
    // 1. Blocked-sender filtering and Block sender moves out of Inbox keep
    //    tablist/tabstat accurate, and Inbox reclassification never resurrects
    //    messages filtered to Junk.
    s.set_junk_senders(
        &id,
        &crate::junk::Senders {
            blocked: vec!["auto-blocked@bad.test".into()],
            safe: vec![],
        },
    )
    .unwrap();
    let junk = s.junk_folder(&id).unwrap();
    assert_eq!(junk.as_deref(), Some("Spam"));

    // Incoming blocked message goes directly to Spam: Inbox Focused/Other stay 0.
    let mut blocked_msg = from("auto-blocked@bad.test", "Filtered on arrival");
    blocked_msg["inferenceClassification"] = json!(FOCUSED);
    s.merge_incoming(&id, "r-blocked", &blocked_msg, &[], junk.as_deref()).unwrap();
    assert_eq!(folder_of(&s, &id, "r-blocked"), "Spam");
    assert_eq!(s.inbox_unread_counts(&id, "INBOX").unwrap(), (0, 0));

    // Two normal Inbox messages: one Focused, one Other (from same sender to block next).
    let mut focused_msg = from("noisy@later.test", "Later blocked focused");
    focused_msg["inferenceClassification"] = json!(FOCUSED);
    let mut other_msg = from("noisy@later.test", "Later blocked other");
    other_msg["inferenceClassification"] = json!(OTHER);
    s.merge_incoming(&id, "r-f", &focused_msg, &[], junk.as_deref()).unwrap();
    s.merge_incoming(&id, "r-o", &other_msg, &[], junk.as_deref()).unwrap();
    assert_eq!(s.inbox_unread_counts(&id, "INBOX").unwrap(), (1, 1));

    // Block sender moves both out of Inbox -> Inbox Focused/Other counts drop to 0!
    jobs::execute(
        &s,
        &id,
        json!({"op":"sender","body":{"address":"noisy@later.test","list":"blocked","folder":"INBOX","messages":[]}}),
    )
    .unwrap();
    assert_eq!(folder_of(&s, &id, "r-f"), "Spam");
    assert_eq!(folder_of(&s, &id, "r-o"), "Spam");
    assert_eq!(s.inbox_unread_counts(&id, "INBOX").unwrap(), (0, 0));
    assert!(s.mail_tab(&id, "INBOX", "", 0, false, false, Some(FOCUSED), &|| false).unwrap().is_empty());
    assert!(s.mail_tab(&id, "INBOX", "", 0, false, false, Some(OTHER), &|| false).unwrap().is_empty());

    // Reclassifying either sender in Inbox must NOT resurrect messages already in Junk!
    assert_eq!(s.reclassify_sender_in_inbox(&id, "INBOX", "auto-blocked@bad.test", OTHER, false).unwrap(), 0);
    assert_eq!(s.reclassify_sender_in_inbox(&id, "INBOX", "noisy@later.test", FOCUSED, false).unwrap(), 0);
    assert_eq!(folder_of(&s, &id, "r-blocked"), "Spam");
    assert_eq!(folder_of(&s, &id, "r-f"), "Spam");
    assert_eq!(folder_of(&s, &id, "r-o"), "Spam");

    // 2. Junk migration and Focused HMAC migration coexist crash-safely on the
    //    same profile without interfering with each other's markers or compaction.
    let now = chrono::Utc::now().timestamp();
    let mut leg = from("spam@legacy.test", "Legacy junk");
    leg["internetMessageId"] = json!("<leg-coexist@x.test>");
    s.write_legacy_junk_filtered(&id, &leg, now).unwrap();
    s.write_legacy_focused_domain_keys(&id, "friend@x.test", FOCUSED, "corr@x.test").unwrap();
    drop(s);

    let s = Store::open(tmp.path()).unwrap();
    assert!(s.junk_compacted, "junk migration compacted cleanly");
    assert_eq!(s.junk_filtered_migration_marker().unwrap().as_deref(), Some("1"));
    assert!(s.focused_tag_reseed_pending().unwrap(), "focused reseed marker preserved across junk compaction");
    assert!(s.complete_focused_tag_migration().unwrap());
    assert!(!s.focused_tag_reseed_pending().unwrap());
    assert_eq!(s.junk_filtered_keys(&id).unwrap().len(), 2);

    // 3. Queue coalescing and reconciliation handle `classify` jobs cleanly.
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    let (url, log) = crate::provider::fixtures::http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("PATCH", "/v1.0/me/messages/m-cls") => (403, json!({"error":{"code":"ErrorAccessDenied"}}).to_string()),
            ("GET", "/v1.0/me/messages/m-cls") => (
                200,
                json!({
                    "id":"m-cls",
                    "parentFolderId":"inbox-id",
                    "isRead":false,
                    "flag":{"flagStatus":"notFlagged"},
                    "categories":[],
                    "inferenceClassification":"focused"
                })
                .to_string(),
            ),
            ("GET", "/v1.0/delta-inbox") => {
                let u = base_for_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta-inbox")}).to_string())
            }
            _ => (200, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let ms = s
        .connect_account(json!({
            "provider":"outlook","email":"cls@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.set_cursor(&ms, "inbox-id", &json!(format!("{url}/v1.0/delta-inbox"))).unwrap();
    let mut cm = mail("Classify reconcile");
    cm["folder"] = json!("inbox-id");
    cm["inferenceClassification"] = json!(FOCUSED);
    s.merge_remote(&ms, "m-cls", &cm, &[]).unwrap();
    let cid = s.remote_id(&ms, "m-cls").unwrap().unwrap();
    // Queue two classify toggles (other -> focused -> other); coalescing drops
    // the superseded ones so only one PATCH is sent, which Graph refuses (403)
    // and targeted locate reconciles back to "focused"!
    s.mail_action(&ms, &cid, json!({"type":"classify","value":OTHER})).unwrap();
    s.mail_action(&ms, &cid, json!({"type":"classify","value":FOCUSED})).unwrap();
    s.mail_action(&ms, &cid, json!({"type":"classify","value":OTHER})).unwrap();
    assert_eq!(s.queue_count(&ms, &cid).unwrap(), 3);
    let err = jobs::execute(&s, &ms, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");
    let patches = log.lock().unwrap().iter().filter(|r| r.method == "PATCH" && r.path.contains("/me/messages/m-cls")).count();
    assert_eq!(patches, 1, "superseded classify jobs coalesced into 1 PATCH");
    assert!(s.rechecks(&ms).unwrap().is_empty(), "refused classify reconciled via locate");
    assert_eq!(val(&s.record(&ms, "Mail", &cid).unwrap(), "/inferenceClassification"), FOCUSED);
    assert_eq!(s.inbox_unread_counts(&ms, "inbox-id").unwrap(), (1, 0));

    // Removing accounts leaves zero keys across every family (union of junk + focused + pictures).
    s.remove_account(&id).unwrap();
    s.remove_account(&ms).unwrap();
    assert_eq!(s.all_keys_for_account(&id), 0);
    assert_eq!(s.all_keys_for_account(&ms), 0);
}

#[test]
fn refused_and_discarded_classify_require_classification_on_lookup_and_delta() {
    use crate::focused::{FOCUSED, OTHER};
    use crate::provider::fixtures::http;
    use std::sync::{Arc, Mutex, OnceLock};

    let mode = Arc::new(Mutex::new("omit"));
    let mode_http = mode.clone();
    let malformed_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let malformed_http = malformed_hits.clone();
    let base = Arc::new(OnceLock::<String>::new());
    let base_http = base.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/drafts") => (200, json!({"id":"drafts-id","displayName":"Drafts"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/sentitems") => (200, json!({"id":"sent-id","displayName":"Sent Items"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({"value":[
                    {"id":"inbox-id","displayName":"Inbox","childFolderCount":0},
                    {"id":"drafts-id","displayName":"Drafts","childFolderCount":0},
                    {"id":"sent-id","displayName":"Sent Items","childFolderCount":0}
                ]})
                .to_string(),
            ),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("PATCH", "/v1.0/me/messages/m1")
            | ("PATCH", "/v1.0/me/messages/m2")
            | ("PATCH", "/v1.0/me/messages/d1")
            | ("PATCH", "/v1.0/me/messages/s1") => (403, json!({"error":{"code":"ErrorAccessDenied"}}).to_string()),
            ("GET", "/v1.0/me/messages/m1") => match *mode_http.lock().unwrap() {
                "omit" => (
                    200,
                    json!({"id":"m1","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[]}).to_string(),
                ),
                "malformed" => {
                    malformed_http.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    (
                        200,
                        json!({"id":"m1","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":99}).to_string(),
                    )
                }
                "null" => (
                    200,
                    json!({"id":"m1","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":null}).to_string(),
                ),
                _ => (
                    200,
                    json!({"id":"m1","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":"focused"}).to_string(),
                ),
            },
            ("GET", "/v1.0/me/messages/m2") => match *mode_http.lock().unwrap() {
                "omit" => (
                    200,
                    json!({"id":"m2","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[]}).to_string(),
                ),
                _ => (
                    200,
                    json!({"id":"m2","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":"focused"}).to_string(),
                ),
            },
            // Graph omits inferenceClassification on Drafts and Sent: must NOT wedge them.
            ("GET", "/v1.0/me/messages/d1") => (
                200,
                json!({"id":"d1","parentFolderId":"drafts-id","isRead":true,"flag":{"flagStatus":"notFlagged"},"categories":[]}).to_string(),
            ),
            ("GET", "/v1.0/me/messages/s1") => (
                200,
                json!({"id":"s1","parentFolderId":"sent-id","isRead":true,"flag":{"flagStatus":"notFlagged"},"categories":[]}).to_string(),
            ),
            ("GET", p) if p.starts_with("/v1.0/delta-") => {
                let u = base_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}{p}")}).to_string())
            }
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
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"drafts-id","name":"Drafts","role":"drafts"},
                {"id":"sent-id","name":"Sent Items","role":"sent"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    for (f, p) in [("inbox-id", "/v1.0/delta-inbox"), ("drafts-id", "/v1.0/delta-drafts"), ("sent-id", "/v1.0/delta-sent")] {
        s.set_cursor(&id, f, &json!(format!("{url}{p}"))).unwrap();
    }

    let mut m1 = mail("Unread focused");
    m1["folder"] = json!("inbox-id");
    m1["isRead"] = json!(false);
    m1["flagged"] = json!(false);
    m1["categories"] = json!([]);
    m1["inferenceClassification"] = json!(FOCUSED);
    s.merge_remote(&id, "m1", &m1, &[]).unwrap();
    let mid1 = s.remote_id(&id, "m1").unwrap().unwrap();
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (1, 0));

    // User moves m1 from Focused to Other; Graph refuses PATCH (403) and lookup omits inferenceClassification.
    s.mail_action(&id, &mid1, json!({"type":"classify","value":OTHER})).unwrap();
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (0, 1));

    let t = |secs: i64| chrono::DateTime::from_timestamp(secs, 0).unwrap();
    let err = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_000)).unwrap_err().to_string();
    assert!(err.contains("refused") || err.contains("incomplete"), "{err}");
    assert_eq!(s.rechecks(&id).unwrap(), vec![mid1.clone()], "omitted classification must not clear recheck");
    assert_eq!(s.recheck_note(&id, &mid1).unwrap()["classify"], true);
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (0, 1));

    // Direct Store::settle with explicit null (unnormalized) or omitted field must also reject.
    assert!(
        s.settle(
            &id,
            &mid1,
            &json!({"remote":"m1","folder":"inbox-id","isRead":false,"flagged":false,"categories":[],"inferenceClassification":null})
        )
        .is_err()
    );
    assert_eq!(s.rechecks(&id).unwrap(), vec![mid1.clone()]);

    // Malformed non-string from Graph -> advance past backoff so lookup actually runs and answers `unsure`.
    *mode.lock().unwrap() = "malformed";
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_400)).unwrap();
    assert_eq!(done["unplaced"], 1);
    assert_eq!(
        malformed_hits.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "malformed lookup must actually run after backoff expires"
    );
    assert_eq!(s.rechecks(&id).unwrap(), vec![mid1.clone()]);
    let malformed_note = s.recheck_note(&id, &mid1).unwrap();
    assert_eq!(malformed_note["attempts"], 2);
    assert!(
        val(&malformed_note, "/why").contains("invalid inbox classification"),
        "expected malformed classification reason: {malformed_note}"
    );

    // Partial delta omitting inferenceClassification (even with folder/isRead/flagged/categories) must NOT clear recheck.
    s.merge_remote(
        &id,
        "m1",
        &json!({"id":"m1","folder":"inbox-id","isRead":false,"flagged":false,"categories":[]}),
        &[],
    )
    .unwrap();
    assert_eq!(s.rechecks(&id).unwrap(), vec![mid1.clone()], "partial delta without classification must keep recheck");
    assert_eq!(val(&s.record(&id, "Mail", &mid1).unwrap(), "/inferenceClassification"), OTHER);

    // Lookup returning explicit null normalizes to "focused" in locate -> settles back to Focused with exact tabstat deltas!
    assert!(s.retry_placement(&id, &mid1).unwrap());
    *mode.lock().unwrap() = "null";
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(1_000)).unwrap();
    assert_eq!(done["unplaced"], 0);
    assert!(s.rechecks(&id).unwrap().is_empty(), "explicit null normalized to focused settles cleanly");
    assert_eq!(val(&s.record(&id, "Mail", &mid1).unwrap(), "/inferenceClassification"), FOCUSED);
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (1, 0));
    assert_eq!(s.mail_tab(&id, "inbox-id", "", 0, false, false, Some(FOCUSED), &|| false).unwrap().len(), 1);
    assert_eq!(s.mail_tab(&id, "inbox-id", "", 0, false, false, Some(OTHER), &|| false).unwrap().len(), 0);

    // Discarded classify: partial delta must NOT clear recheck; complete lookup settles with exact tabstat deltas.
    let mut m2 = mail("Discarded classify");
    m2["folder"] = json!("inbox-id");
    m2["isRead"] = json!(false);
    m2["flagged"] = json!(false);
    m2["categories"] = json!([]);
    m2["inferenceClassification"] = json!(FOCUSED);
    s.merge_remote(&id, "m2", &m2, &[]).unwrap();
    let mid2 = s.remote_id(&id, "m2").unwrap().unwrap();
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (2, 0));

    s.mail_action(&id, &mid2, json!({"type":"classify","value":OTHER})).unwrap();
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (1, 1));
    *mode.lock().unwrap() = "omit";
    let _ = jobs::run_at(&s, &id, json!({"op":"sync"}), t(2_000));
    assert_eq!(s.discard_unplaced(&id, &mid2).unwrap(), Some(0));
    let note2 = s.recheck_note(&id, &mid2).unwrap();
    assert_eq!(note2["discarded"], true);
    assert_eq!(note2["classify"], true);

    // Partial delta omitting inferenceClassification must NOT clear discarded classify recheck.
    s.merge_remote(
        &id,
        "m2",
        &json!({"id":"m2","folder":"inbox-id","isRead":false,"flagged":false,"categories":[]}),
        &[],
    )
    .unwrap();
    assert_eq!(s.rechecks(&id).unwrap(), vec![mid2.clone()]);

    // Complete lookup settles discarded classify back to Focused with exact tabstat counts.
    *mode.lock().unwrap() = "complete";
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t(2_000)).unwrap();
    assert_eq!(done["unplaced"], 0);
    assert!(s.rechecks(&id).unwrap().is_empty());
    assert_eq!(val(&s.record(&id, "Mail", &mid2).unwrap(), "/inferenceClassification"), FOCUSED);
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (2, 0));

    // Drafts and Sent where Graph omits inferenceClassification must settle cleanly (never wedge).
    for (remote, folder) in [("d1", "drafts-id"), ("s1", "sent-id")] {
        let mut msg = mail(remote);
        msg["folder"] = json!(folder);
        msg["isRead"] = json!(true);
        msg["flagged"] = json!(false);
        msg["categories"] = json!([]);
        s.merge_remote(&id, remote, &msg, &[]).unwrap();
        let mid = s.remote_id(&id, remote).unwrap().unwrap();
        s.mail_action(&id, &mid, json!({"type":"flag"})).unwrap();
    }
    let err = jobs::run_at(&s, &id, json!({"op":"sync"}), t(3_000)).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");
    assert!(s.rechecks(&id).unwrap().is_empty(), "Drafts and Sent must settle without inferenceClassification");
}

#[test]
fn outer_batch_400_and_403_keep_all_20_queued_classifies() {
    use crate::focused::{FOCUSED, OTHER};
    use crate::provider::fixtures::http;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    };

    let mode = Arc::new(Mutex::new("400"));
    let mode_http = mode.clone();
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let batch_http = batch_calls.clone();
    let patch_calls = Arc::new(AtomicUsize::new(0));
    let patch_http = patch_calls.clone();
    let base = Arc::new(OnceLock::<String>::new());
    let base_http = base.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("POST", "/v1.0/$batch") => {
                batch_http.fetch_add(1, Ordering::Relaxed);
                match *mode_http.lock().unwrap() {
                    "400" => (400, json!({"error":{"code":"BadRequest","message":"Malformed outer batch"}}).to_string()),
                    "403" => (403, json!({"error":{"code":"ErrorAccessDenied","message":"Outer forbidden"}}).to_string()),
                    "403-throttled" => (403, json!({"error":{"code":"ApplicationThrottled","message":"Slow down"}}).to_string()),
                    _ => {
                        let body: Value = serde_json::from_str(&r.body).unwrap();
                        let responses: Vec<Value> = body["requests"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|req| {
                                let rid = val(req, "/id");
                                if val(req, "/url").ends_with("/m-00") {
                                    json!({"id":rid,"status":403,"body":{"error":{"code":"ErrorAccessDenied"}}})
                                } else {
                                    json!({"id":rid,"status":200,"body":{}})
                                }
                            })
                            .collect();
                        (200, json!({"responses":responses}).to_string())
                    }
                }
            }
            ("PATCH", "/v1.0/me/messages/m-20") => {
                patch_http.fetch_add(1, Ordering::Relaxed);
                match *mode_http.lock().unwrap() {
                    "400" => (400, json!({"error":{"code":"BadRequest","message":"Malformed"}}).to_string()),
                    "403" => (403, json!({"error":{"code":"ErrorAccessDenied","message":"Forbidden"}}).to_string()),
                    "403-throttled" => (403, json!({"error":{"code":"ApplicationThrottled","message":"Slow down"}}).to_string()),
                    _ => (200, json!({"id":"m-20"}).to_string()),
                }
            }
            ("GET", "/v1.0/me/messages/m-00") => (
                200,
                json!({
                    "id":"m-00","parentFolderId":"inbox-id","isRead":false,
                    "flag":{"flagStatus":"notFlagged"},"categories":[],
                    "inferenceClassification":"focused"
                })
                .to_string(),
            ),
            ("GET", "/v1.0/delta-inbox") => {
                let u = base_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta-inbox")}).to_string())
            }
            _ => (200, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"batch@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.set_cursor(&id, "inbox-id", &json!(format!("{url}/v1.0/delta-inbox"))).unwrap();

    // Queue 21 classifies (20 in first $batch + 1 overflow item).
    for i in 0..21 {
        let remote = format!("m-{i:02}");
        let mut msg = mail(&format!("Item {i}"));
        msg["folder"] = json!("inbox-id");
        msg["inferenceClassification"] = json!(FOCUSED);
        s.merge_remote(&id, &remote, &msg, &[]).unwrap();
        let mid = s.remote_id(&id, &remote).unwrap().unwrap();
        s.mail_action(&id, &mid, json!({"type":"classify","value":OTHER})).unwrap();
    }
    assert_eq!(s.pending(&id).unwrap().len(), 21);

    // Outer throttled HTTP 403 on first $batch stops the rest of the classify pass:
    // ONLY ONE $batch request and ZERO single PATCH requests are sent; all 21 stay queued.
    *mode.lock().unwrap() = "403-throttled";
    batch_calls.store(0, Ordering::Relaxed);
    patch_calls.store(0, Ordering::Relaxed);
    let err = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("ApplicationThrottled"), "{err}");
    assert_eq!(batch_calls.load(Ordering::Relaxed), 1, "403-throttled must stop after one $batch");
    assert_eq!(patch_calls.load(Ordering::Relaxed), 0, "403-throttled must not send 21st item");
    assert_eq!(s.pending(&id).unwrap().len(), 21, "outer throttled 403 must keep all 21 queued");
    assert!(s.rechecks(&id).unwrap().is_empty());

    // Outer HTTP 400 on first $batch must NOT turn batch items into Refused: all 20 batch items stay queued.
    *mode.lock().unwrap() = "400";
    let err = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("HTTP 400") || err.contains("refused"), "{err}");
    assert!(s.pending(&id).unwrap().len() >= 20, "outer 400 must keep all 20 batch items queued");
    // Re-queue m-20 if the single-item PATCH path refused it on 400.
    let m20 = s.remote_id(&id, "m-20").unwrap().unwrap();
    if !s.rechecks(&id).unwrap().is_empty() {
        s.settle(&id, &m20, &json!({"remote":"m-20","folder":"inbox-id","isRead":false,"flagged":false,"categories":[],"inferenceClassification":"focused"})).unwrap();
        s.mail_action(&id, &m20, json!({"type":"classify","value":OTHER})).unwrap();
    }
    assert_eq!(s.pending(&id).unwrap().len(), 21);

    // Outer HTTP 403 on first $batch must NOT turn batch items into Refused: all 20 batch items stay queued.
    *mode.lock().unwrap() = "403";
    let err = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("HTTP 403") || err.contains("refused"), "{err}");
    assert!(s.pending(&id).unwrap().len() >= 20, "outer 403 must keep all 20 batch items queued");
    if !s.rechecks(&id).unwrap().is_empty() {
        s.settle(&id, &m20, &json!({"remote":"m-20","folder":"inbox-id","isRead":false,"flagged":false,"categories":[],"inferenceClassification":"focused"})).unwrap();
        s.mail_action(&id, &m20, json!({"type":"classify","value":OTHER})).unwrap();
    }
    assert_eq!(s.pending(&id).unwrap().len(), 21);

    // Per-subrequest 403 inside 200 $batch still refuses only m-00 while acking the other 20.
    *mode.lock().unwrap() = "200-partial";
    let err = jobs::execute(&s, &id, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");
    assert!(s.pending(&id).unwrap().is_empty(), "20 acked and 1 per-item refused");
    assert!(s.rechecks(&id).unwrap().is_empty(), "refused m-00 reconciled via locate");
    let m00 = s.remote_id(&id, "m-00").unwrap().unwrap();
    assert_eq!(val(&s.record(&id, "Mail", &m00).unwrap(), "/inferenceClassification"), FOCUSED);
    let m01 = s.remote_id(&id, "m-01").unwrap().unwrap();
    assert_eq!(val(&s.record(&id, "Mail", &m01).unwrap(), "/inferenceClassification"), OTHER);
    assert_eq!(val(&s.record(&id, "Mail", &m20).unwrap(), "/inferenceClassification"), OTHER);
}

#[test]
fn imap_timed_reconciliation_duplicate_message_ids_never_bind_queued_junk_move() {
    use crate::provider::fixtures::{ImapState, INVOICE, INVOICE_DATE};

    // Case A: Two identical copies sharing Message-ID across folders -> uncertain (retry),
    // queued Junk move must NEVER bind to or move either copy.
    let server = std::sync::Arc::new(std::sync::Mutex::new(ImapState {
        snoozed_folder: true,
        relocate: true,
        ..Default::default()
    }));
    let (_tmp, store, acct, invoice) = fixture_account(&server);
    store
        .mail_action(
            &acct,
            &invoice,
            json!({"type":"snooze","value":"@snoozed","inbox":"INBOX","at":1_800_000_100i64}),
        )
        .unwrap();
    store
        .mail_action(&acct, &invoice, crate::junk::move_to("Junk", None))
        .unwrap();
    {
        let mut st = server.lock().unwrap();
        st.deleted = true;
        st.extra.push(("Archive".into(), 14, INVOICE.to_vec(), INVOICE_DATE.into()));
        st.extra.push(("Folders/Snoozed".into(), 15, INVOICE.to_vec(), INVOICE_DATE.into()));
    }
    let err = jobs::execute(&store, &acct, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err.contains("more than one copy"), "{err}");
    assert!(server.lock().unwrap().moves.is_empty(), "must NEVER move a duplicate copy to Junk");
    assert_eq!(store.queued_actions(&acct, &invoice).unwrap().len(), 2, "both actions stay queued");

    // Case B: Original gone from INBOX; an unrelated impostor in Archive shares the same Message-ID ->
    // locate_timed must treat the mismatch as uncertain (retry), NEVER rebinding the Junk move to it.
    let server2 = std::sync::Arc::new(std::sync::Mutex::new(ImapState {
        snoozed_folder: true,
        relocate: true,
        ..Default::default()
    }));
    let (_tmp2, store2, acct2, invoice2) = fixture_account(&server2);
    store2
        .mail_action(
            &acct2,
            &invoice2,
            json!({"type":"snooze","value":"@snoozed","inbox":"INBOX","at":1_800_000_100i64}),
        )
        .unwrap();
    store2
        .mail_action(&acct2, &invoice2, crate::junk::move_to("Junk", None))
        .unwrap();
    {
        let mut st = server2.lock().unwrap();
        st.deleted = true;
        let impostor = b"From: Someone Else <impostor@example.test>\r\nSubject: Unrelated\r\nMessage-ID: <invoice-07@example.test>\r\n\r\nNot the invoice";
        st.extra.push(("Archive".into(), 22, impostor.to_vec(), INVOICE_DATE.into()));
    }
    let err2 = jobs::execute(&store2, &acct2, json!({"op":"sync"})).unwrap_err().to_string();
    assert!(err2.contains("none is it"), "{err2}");
    assert!(server2.lock().unwrap().moves.is_empty(), "must NEVER bind Junk move to impostor");
    assert_eq!(store2.queued_actions(&acct2, &invoice2).unwrap().len(), 2);
}

#[test]
fn lost_snooze_ack_on_graph_and_imap_keeps_wake_and_wake_at_on_retry() {
    use crate::provider::fixtures::{http, ImapState};
    use std::sync::{Arc, Mutex};

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;

    // Part A: Microsoft Graph lost snooze acknowledgement.
    let folder = Arc::new(Mutex::new("inbox-id".to_owned()));
    let folder_http = folder.clone();
    let drop_first_move = Arc::new(Mutex::new(true));
    let drop_http = drop_first_move.clone();
    let is_read = Arc::new(Mutex::new(true));
    let read_http = is_read.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/messages/m1") => (
                200,
                json!({
                    "id":"m1",
                    "parentFolderId":*folder_http.lock().unwrap(),
                    "isRead":*read_http.lock().unwrap()
                })
                .to_string(),
            ),
            ("POST", "/v1.0/me/mailFolders/inbox-id/messages/m1/move") => {
                // Server completes the move Inbox -> Snoozed, but first response is lost.
                *folder_http.lock().unwrap() = "snoozed-id".into();
                let mut drop_ack = drop_http.lock().unwrap();
                if *drop_ack {
                    *drop_ack = false;
                    (500, json!({"error":{"code":"ErrorInternalServerError"}}).to_string())
                } else {
                    (200, json!({"id":"m1","parentFolderId":"snoozed-id"}).to_string())
                }
            }
            ("POST", "/v1.0/me/mailFolders/snoozed-id/messages/m1/move") => {
                *folder_http.lock().unwrap() = "inbox-id".into();
                (200, json!({"id":"m1","parentFolderId":"inbox-id"}).to_string())
            }
            ("PATCH", "/v1.0/me/mailFolders/inbox-id/messages/m1") => {
                *read_http.lock().unwrap() = false;
                (200, json!({"id":"m1"}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let ms = s
        .connect_account(json!({
            "provider":"outlook","email":"snooze@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"snoozed-id","name":"Snoozed","role":"custom"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.merge_remote(&ms, "m1", &json!({"folder":"inbox-id","subject":"Nap","isRead":true}), &[])
        .unwrap();
    let mid = s.remote_id(&ms, "m1").unwrap().unwrap();
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at}), now).unwrap();

    // First flush: server moved m1 to snoozed-id, but ack was lost -> retryable failure.
    assert!(jobs::flush_moves_at(&s, &ms, now.timestamp()).is_err());
    assert_eq!(*folder.lock().unwrap(), "snoozed-id");
    assert_eq!(s.pending(&ms).unwrap().len(), 1);

    // Retry flush: lookup finds m1 already in snoozed-id (destination) -> must ACK and keep wake + wakeAt!
    jobs::flush_moves_at(&s, &ms, now.timestamp() + 40).unwrap();
    assert!(s.pending(&ms).unwrap().is_empty(), "lost snooze ack reconciled cleanly as done");
    let rec = s.record(&ms, "Mail", &mid).unwrap();
    assert_eq!(val(&rec, "/folder"), "snoozed-id");
    assert_eq!(rec["wakeAt"], wake_at, "wakeAt preserved after lost snooze ack");
    assert_eq!(s.due(&ms, "wake", i64::MAX).unwrap().len(), 1, "wake timer preserved");

    // When wake_at arrives, the message wakes back to Inbox and becomes unread.
    reminders::Clock::mail_due(&s, &ms, now + chrono::Duration::seconds(101)).unwrap();
    assert_eq!(*folder.lock().unwrap(), "inbox-id");
    assert!(!*is_read.lock().unwrap());
    assert_eq!(val(&s.record(&ms, "Mail", &mid).unwrap(), "/folder"), "inbox-id");

    // Part B: IMAP lost snooze acknowledgement.
    let imap_server = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        seen: true,
        relocate: true,
        drop_after_move: true,
        ..Default::default()
    }));
    let (_tmp2, store2, imap_acct, inv_id) = fixture_account(&imap_server);
    jobs::run_at(&store2, &imap_acct, json!({"op":"snooze","id":inv_id,"at":wake_at}), now).unwrap();

    // First flush: IMAP moves INVOICE to Folders/Snoozed then drops connection (lost ack).
    assert!(jobs::flush_moves_at(&store2, &imap_acct, now.timestamp()).is_err());
    assert_eq!(imap_server.lock().unwrap().elsewhere.as_deref(), Some("Folders/Snoozed"));
    assert_eq!(store2.pending(&imap_acct).unwrap().len(), 1);

    // Retry flush: locate_timed finds unique INVOICE already in Folders/Snoozed -> ACKs and keeps wake + wakeAt!
    jobs::flush_moves_at(&store2, &imap_acct, now.timestamp() + 40).unwrap();
    assert!(store2.pending(&imap_acct).unwrap().is_empty(), "IMAP lost snooze ack reconciled as done");
    let imap_rec = store2.record(&imap_acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&imap_rec, "/folder"), "Folders/Snoozed");
    assert_eq!(val(&imap_rec, "/remote"), r#"["Folders/Snoozed",99,12]"#);
    assert_eq!(imap_rec["wakeAt"], wake_at, "IMAP wakeAt preserved after lost snooze ack");
    assert_eq!(store2.due(&imap_acct, "wake", i64::MAX).unwrap().len(), 1, "IMAP wake timer preserved");

    // Wake timer fires cleanly from Folders/Snoozed UID 12 back to INBOX.
    reminders::Clock::mail_due(&store2, &imap_acct, now + chrono::Duration::seconds(101)).unwrap();
    assert_eq!(imap_server.lock().unwrap().moved_to.as_deref(), Some("INBOX"));
    assert!(!imap_server.lock().unwrap().seen);
    assert_eq!(val(&store2.record(&imap_acct, "Mail", &inv_id).unwrap(), "/folder"), "INBOX");
}

#[test]
fn settle_duplicate_reconciliation_defers_tabstat_without_deadlock() {
    use crate::focused::{FOCUSED, OTHER};
    use std::sync::Arc;

    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let id = s
        .connect_account(json!({
            "provider":"imap","email":"dup@example.test","host":"127.0.0.1","port":143,
            "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"},{"id":"Archive","name":"Archive","role":"archive"}]
        }))
        .unwrap();

    // Create 10 pairs of duplicate messages (covering both other < survivor and other > survivor)
    // and settle them while another thread concurrently updates tabstat via reclassify_sender_in_inbox.
    let mut survivors = vec![];
    for i in 0..10 {
        let mut a = mail(&format!("Dup {i}"));
        a["folder"] = json!("INBOX");
        a["isRead"] = json!(false);
        a["from"] = json!({"emailAddress":{"name":"Peer","address":"peer@example.test"}});
        a["inferenceClassification"] = json!(FOCUSED);
        let mut b = a.clone();
        b["inferenceClassification"] = json!(OTHER);
        let r_old = format!(r#"["INBOX",42,{}]"#, 100 + i);
        let r_new = format!(r#"["INBOX",42,{}]"#, 200 + i);
        // Alternate creation order so half have other < survivor and half have other > survivor.
        if i % 2 == 0 {
            s.merge_remote(&id, &r_new, &b, &[]).unwrap();
            s.merge_remote(&id, &r_old, &a, &[]).unwrap();
        } else {
            s.merge_remote(&id, &r_old, &a, &[]).unwrap();
            s.merge_remote(&id, &r_new, &b, &[]).unwrap();
        }
        let sid = s.remote_id(&id, &r_old).unwrap().unwrap();
        s.recheck(&id, &sid).unwrap();
        survivors.push((sid, r_new));
    }
    assert_eq!(s.inbox_unread_counts(&id, "INBOX").unwrap(), (10, 10));

    let s2 = s.clone();
    let id2 = id.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let writer = std::thread::spawn(move || {
        let mut to_other = true;
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            let tab = if to_other { OTHER } else { FOCUSED };
            s2.reclassify_sender_in_inbox(&id2, "INBOX", "peer@example.test", tab, false)
                .unwrap();
            to_other = !to_other;
        }
    });

    for (sid, r_new) in &survivors {
        assert!(
            s.settle(&id, sid, &json!({"remote":r_new,"folder":"INBOX","isRead":false}))
                .unwrap()
        );
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writer.join().unwrap();

    // Every duplicate retired: exactly 10 surviving unread messages total across Focused + Other.
    let (focused, other) = s.inbox_unread_counts(&id, "INBOX").unwrap();
    assert_eq!(focused + other, 10, "exact tabstat counts after duplicate reconciliation: ({focused}, {other})");
    assert_eq!(s.deadlocks.load(std::sync::atomic::Ordering::Relaxed), 0, "no RocksDB lock-order deadlocks");
}

#[test]
fn backoff_discarded_counts_only_unsure_answers_toward_resurfacing() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"bo@outlook.com","homeId":"u.t",
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}]
        }))
        .unwrap();
    let mut m = mail("Backoff");
    m["folder"] = json!("inbox-id");
    s.merge_remote(&id, "m1", &m, &[]).unwrap();
    let mid = s.remote_id(&id, "m1").unwrap().unwrap();
    s.recheck(&id, &mid).unwrap();
    s.unplaced(&id, &mid, "Initial", 1_000).unwrap();
    assert_eq!(s.discard_unplaced(&id, &mid).unwrap(), Some(0));

    // Three transient failures (resurface=false) back off without counting toward resurfacing.
    for (i, ts) in [(1, 2_000), (2, 3_000), (3, 5_000)] {
        let note = s.backoff_discarded(&id, &mid, "HTTP 500", ts, false).unwrap().unwrap();
        assert_eq!(note["discarded"], true, "transient #{i} keeps discarded");
        assert_eq!(note["attempts"], i);
        assert!(note.get("unsureAttempts").is_none());
        assert_eq!(s.unplaced_count(&id).unwrap(), 0);
    }

    // First unsure answer (resurface=true) sets unsureAttempts=1 and MUST NOT resurface yet.
    let note = s.backoff_discarded(&id, &mid, "HTTP 403", 10_000, true).unwrap().unwrap();
    assert_eq!(note["discarded"], true, "first unsure after transient failures stays discarded");
    assert_eq!(note["unsureAttempts"], 1);
    assert_eq!(s.unplaced_count(&id).unwrap(), 0);

    // Second unsure answer resurfaces as unplaced.
    let note = s.backoff_discarded(&id, &mid, "HTTP 403", 20_000, true).unwrap().unwrap();
    assert!(note.get("discarded").is_none(), "second unsure resurfaces: {note}");
    assert!(note.get("unsureAttempts").is_none());
    assert_eq!(s.unplaced_count(&id).unwrap(), 1);
}

#[test]
fn graph_delta_malformed_inference_classification_preserves_other_and_tabstat() {
    use crate::focused::{FOCUSED, OTHER};
    use crate::provider::fixtures::http;
    use std::sync::{Arc, OnceLock};

    let base = Arc::new(OnceLock::<String>::new());
    let base_http = base.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("GET", "/v1.0/me/messages/m2") => (
                200,
                json!({"id":"m2","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":99}).to_string(),
            ),
            ("GET", "/v1.0/delta-inbox") => {
                let u = base_http.get().unwrap();
                (
                    200,
                    json!({
                        "value":[
                            {"id":"m1","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":99},
                            {"id":"m2","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[],"inferenceClassification":"bogus-tab"}
                        ],
                        "@odata.deltaLink":format!("{u}/v1.0/delta-inbox")
                    })
                    .to_string(),
                )
            }
            _ => (200, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"mal@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.set_cursor(&id, "inbox-id", &json!(format!("{url}/v1.0/delta-inbox"))).unwrap();

    for remote in ["m1", "m2"] {
        let mut msg = mail(&format!("Other {remote}"));
        msg["folder"] = json!("inbox-id");
        msg["isRead"] = json!(false);
        msg["flagged"] = json!(false);
        msg["categories"] = json!([]);
        msg["inferenceClassification"] = json!(OTHER);
        s.merge_remote(&id, remote, &msg, &[]).unwrap();
    }
    let mid1 = s.remote_id(&id, "m1").unwrap().unwrap();
    let mid2 = s.remote_id(&id, "m2").unwrap().unwrap();
    s.recheck(&id, &mid2).unwrap();
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (0, 2));
    assert_eq!(s.tab_counts(&id, "inbox-id", FOCUSED).unwrap(), (0, 0));
    assert_eq!(s.tab_counts(&id, "inbox-id", OTHER).unwrap(), (2, 2));

    let t = chrono::DateTime::from_timestamp(1_000, 0).unwrap();
    let done = jobs::run_at(&s, &id, json!({"op":"sync"}), t).unwrap();
    assert_eq!(done["unplaced"], 1, "m2 lookup with 99 must stay unplaced");
    assert_eq!(val(&s.record(&id, "Mail", &mid1).unwrap(), "/inferenceClassification"), OTHER);
    assert_eq!(val(&s.record(&id, "Mail", &mid2).unwrap(), "/inferenceClassification"), OTHER);
    assert_eq!(s.rechecks(&id).unwrap(), vec![mid2.clone()], "malformed delta must not clear recheck");
    assert_eq!(s.inbox_unread_counts(&id, "inbox-id").unwrap(), (0, 2));
    assert_eq!(s.tab_counts(&id, "inbox-id", FOCUSED).unwrap(), (0, 0));
    assert_eq!(s.tab_counts(&id, "inbox-id", OTHER).unwrap(), (2, 2));

    // Direct merge_remote with malformed inferenceClassification also leaves Other untouched.
    s.merge_remote(&id, "m1", &json!({"id":"m1","folder":"inbox-id","inferenceClassification":99}), &[])
        .unwrap();
    assert_eq!(val(&s.record(&id, "Mail", &mid1).unwrap(), "/inferenceClassification"), OTHER);
    assert_eq!(s.tab_counts(&id, "inbox-id", FOCUSED).unwrap(), (0, 0));
    assert_eq!(s.tab_counts(&id, "inbox-id", OTHER).unwrap(), (2, 2));
}

#[test]
fn manual_move_to_destination_before_snooze_or_wake_send_is_not_treated_as_lost_ack() {
    use crate::provider::fixtures::{http, ImapState};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;

    // --- Part A: Microsoft Graph ---
    let folder = Arc::new(Mutex::new("inbox-id".to_owned()));
    let folder_http = folder.clone();
    let is_read = Arc::new(Mutex::new(true));
    let read_http = is_read.clone();
    let patch_count = Arc::new(AtomicUsize::new(0));
    let patch_http = patch_count.clone();
    let move_count = Arc::new(AtomicUsize::new(0));
    let move_http = move_count.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/messages/m1") => (
                200,
                json!({
                    "id":"m1",
                    "parentFolderId":*folder_http.lock().unwrap(),
                    "isRead":*read_http.lock().unwrap()
                })
                .to_string(),
            ),
            ("POST", "/v1.0/me/mailFolders/inbox-id/messages/m1/move") => {
                move_http.fetch_add(1, Ordering::Relaxed);
                *folder_http.lock().unwrap() = "snoozed-id".into();
                (200, json!({"id":"m1","parentFolderId":"snoozed-id"}).to_string())
            }
            ("POST", "/v1.0/me/mailFolders/snoozed-id/messages/m1/move") => {
                move_http.fetch_add(1, Ordering::Relaxed);
                *folder_http.lock().unwrap() = "inbox-id".into();
                (200, json!({"id":"m1","parentFolderId":"inbox-id"}).to_string())
            }
            ("PATCH", "/v1.0/me/mailFolders/inbox-id/messages/m1") => {
                patch_http.fetch_add(1, Ordering::Relaxed);
                *read_http.lock().unwrap() = false;
                (200, json!({"id":"m1"}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let ms = s
        .connect_account(json!({
            "provider":"outlook","email":"manual@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"snoozed-id","name":"Snoozed","role":"custom"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.merge_remote(&ms, "m1", &json!({"folder":"inbox-id","subject":"Nap","isRead":true}), &[])
        .unwrap();
    let mid = s.remote_id(&ms, "m1").unwrap().unwrap();

    // Case A1 (Graph): Snooze cleanly, then user manually moves read snoozed message back to Inbox
    // on the server before wake fires (no sync in between).
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at}), now).unwrap();
    jobs::flush_moves_at(&s, &ms, now.timestamp()).unwrap();
    assert_eq!(*folder.lock().unwrap(), "snoozed-id");
    assert_eq!(move_count.load(Ordering::Relaxed), 1);

    // External manual move back to Inbox (still read).
    *folder.lock().unwrap() = "inbox-id".into();
    *is_read.lock().unwrap() = true;
    reminders::Clock::mail_due(&s, &ms, now + chrono::Duration::seconds(101)).unwrap();
    assert_eq!(
        patch_count.load(Ordering::Relaxed),
        0,
        "Graph wake must NOT mark a manually-returned Inbox message unread"
    );
    assert!(*is_read.lock().unwrap(), "server message must stay read");
    assert!(s.pending(&ms).unwrap().is_empty());
    let rec = s.record(&ms, "Mail", &mid).unwrap();
    assert_eq!(val(&rec, "/folder"), "inbox-id");
    assert_eq!(rec["isRead"], true);
    assert!(rec.get("wokeAt").is_none());

    // Case A2 (Graph): User manually moves Inbox message into Snoozed on server before local snooze is sent.
    *folder.lock().unwrap() = "snoozed-id".into();
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at + 500}), now + chrono::Duration::seconds(200))
        .unwrap();
    jobs::flush_moves_at(&s, &ms, now.timestamp() + 200).unwrap();
    assert!(s.pending(&ms).unwrap().is_empty());
    assert!(
        s.due(&ms, "wake", i64::MAX).unwrap().is_empty(),
        "manual move into Snoozed must cancel wake timer instead of being treated as a lost ack"
    );
    let rec2 = s.record(&ms, "Mail", &mid).unwrap();
    assert_eq!(val(&rec2, "/folder"), "snoozed-id");
    assert!(rec2.get("wakeAt").is_none());

    // --- Part B: IMAP ---
    // Case B1 (IMAP): Snooze cleanly, then user manually moves read snoozed message back to INBOX
    // before wake fires (no sync in between).
    let imap_server = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        seen: true,
        relocate: true,
        ..Default::default()
    }));
    let (_tmp2, store2, imap_acct, inv_id) = fixture_account(&imap_server);
    jobs::run_at(&store2, &imap_acct, json!({"op":"snooze","id":inv_id,"at":wake_at}), now).unwrap();
    jobs::flush_moves_at(&store2, &imap_acct, now.timestamp()).unwrap();
    assert_eq!(imap_server.lock().unwrap().elsewhere.as_deref(), Some("Folders/Snoozed"));

    // External manual move back to INBOX while still read (\Seen); UID 12 is gone from Folders/Snoozed.
    {
        let mut st = imap_server.lock().unwrap();
        st.elsewhere = None;
        st.gone = true;
        st.seen = true;
    }
    reminders::Clock::mail_due(&store2, &imap_acct, now + chrono::Duration::seconds(101)).unwrap();
    assert!(
        imap_server.lock().unwrap().seen,
        "IMAP wake must NOT mark a manually-returned INBOX message unread"
    );
    assert!(store2.pending(&imap_acct).unwrap().is_empty());
    let irec = store2.record(&imap_acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&irec, "/folder"), "INBOX");
    assert_eq!(irec["isRead"], true);
    assert!(irec.get("wokeAt").is_none());

    // Case B2 (IMAP): User manually moves INBOX message into Folders/Snoozed before snooze is sent.
    {
        let mut st = imap_server.lock().unwrap();
        st.elsewhere = Some("Folders/Snoozed".into());
        st.gone = false;
    }
    jobs::run_at(
        &store2,
        &imap_acct,
        json!({"op":"snooze","id":inv_id,"at":wake_at + 500}),
        now + chrono::Duration::seconds(200),
    )
    .unwrap();
    jobs::flush_moves_at(&store2, &imap_acct, now.timestamp() + 200).unwrap();
    assert!(store2.pending(&imap_acct).unwrap().is_empty());
    assert!(
        store2.due(&imap_acct, "wake", i64::MAX).unwrap().is_empty(),
        "IMAP manual move into Snoozed must cancel wake timer instead of being treated as a lost ack"
    );
    let irec2 = store2.record(&imap_acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&irec2, "/folder"), "Folders/Snoozed");
    assert!(irec2.get("wakeAt").is_none());
}

#[test]
fn imap_lost_snooze_and_wake_acks_across_sync_keep_single_record_and_exact_counts() {
    use crate::focused::{FOCUSED, OTHER};
    use crate::provider::fixtures::ImapState;
    use std::sync::{Arc, Mutex};

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;
    let imap_server = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        seen: true,
        relocate: true,
        drop_after_move: true,
        ..Default::default()
    }));
    let (_tmp, store, acct, inv_id) = fixture_account(&imap_server);

    let tab_totals = |folder: &str| {
        let f = store.tab_counts(&acct, folder, FOCUSED).unwrap();
        let o = store.tab_counts(&acct, folder, OTHER).unwrap();
        (f.0 + o.0, f.1 + o.1)
    };

    // --- Part 1: Lost IMAP snooze ack + intervening jobs::sync ---
    jobs::run_at(&store, &acct, json!({"op":"snooze","id":inv_id,"at":wake_at}), now).unwrap();

    // First jobs::sync: drain attempts UID MOVE (server moves to Folders/Snoozed UID 12 then drops),
    // and sync imports Folders/Snoozed UID 12 as a second local record id2!
    let err = jobs::run_at(&store, &acct, json!({"op":"sync"}), now).unwrap_err().to_string();
    assert!(!err.is_empty());
    let snoozed_remote = r#"["Folders/Snoozed",99,12]"#;
    let id2 = store.remote_id(&acct, snoozed_remote).unwrap().expect("sync imported destination UID");
    assert_ne!(id2, inv_id, "intervening sync must have created duplicate before retry");
    assert_eq!(store.mail_ids(&acct).unwrap().len(), 2);

    // Second jobs::sync: retry's locate_timed returns snoozed_remote with attempted=true ->
    // ack_with_folder retires id2 via forget_with and rebinds snoozed_remote to inv_id.
    jobs::run_at(&store, &acct, json!({"op":"sync"}), now + chrono::Duration::seconds(40)).unwrap();
    assert!(store.pending(&acct).unwrap().is_empty());
    assert_eq!(store.mail_ids(&acct).unwrap(), vec![inv_id.clone()], "only a single record must remain");
    assert!(store.record(&acct, "Mail", &id2).is_err(), "duplicate id2 must be retired");
    assert_eq!(store.remote_id(&acct, snoozed_remote).unwrap(), Some(inv_id.clone()));
    let rec = store.record(&acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&rec, "/folder"), "Folders/Snoozed");
    assert_eq!(rec["wakeAt"], wake_at);
    assert_eq!(store.due(&acct, "wake", i64::MAX).unwrap().len(), 1);
    assert_eq!(tab_totals("INBOX"), (0, 0));
    assert_eq!(tab_totals("Folders/Snoozed"), (1, 0));
    let conv_tag = store.thread_tags(&acct, "Folders/Snoozed", &inv_id)[0].clone();
    assert_eq!(store.conversation_counts(&acct, "INBOX", &conv_tag).unwrap(), (0, 0));
    assert_eq!(store.conversation_counts(&acct, "Folders/Snoozed", &conv_tag).unwrap(), (1, 0));

    // --- Part 2: Lost IMAP wake ack + intervening jobs::sync ---
    imap_server.lock().unwrap().drop_after_move = true;
    store
        .mail_action(
            &acct,
            &inv_id,
            json!({"type":"wake","inbox":"INBOX","at":wake_at,"now":wake_at + 1}),
        )
        .unwrap();

    // First jobs::sync: drain attempts wake UID MOVE to INBOX (server moves back to INBOX UID 7 then drops),
    // and sync imports INBOX UID 7 as a second local record id3!
    let wake_now = now + chrono::Duration::seconds(101);
    let err2 = jobs::run_at(&store, &acct, json!({"op":"sync"}), wake_now).unwrap_err().to_string();
    assert!(!err2.is_empty());
    // Mark UID 12 gone from Folders/Snoozed so retry genuinely runs locate_timed instead of re-moving.
    imap_server.lock().unwrap().gone = true;
    let moves_before_wake_retry = imap_server.lock().unwrap().moves.len();
    let inbox_remote = r#"["INBOX",42,7]"#;
    let id3 = store.remote_id(&acct, inbox_remote).unwrap().expect("sync imported woken INBOX UID");
    assert_ne!(id3, inv_id, "intervening sync must have created duplicate before wake retry");
    assert_eq!(store.mail_ids(&acct).unwrap().len(), 2);

    // Second jobs::sync: wake move acks via locate_timed and retires id3, then queued mark-unread replays against INBOX UID 7!
    jobs::run_at(&store, &acct, json!({"op":"sync"}), wake_now + chrono::Duration::seconds(40)).unwrap();
    assert_eq!(
        imap_server.lock().unwrap().moves.len(),
        moves_before_wake_retry,
        "lost wake ack must recover via locate_timed without issuing a second MOVE"
    );
    assert!(store.pending(&acct).unwrap().is_empty());
    assert_eq!(store.mail_ids(&acct).unwrap(), vec![inv_id.clone()], "only a single record must remain after wake");
    assert!(store.record(&acct, "Mail", &id3).is_err(), "duplicate id3 must be retired");
    assert_eq!(store.remote_id(&acct, inbox_remote).unwrap(), Some(inv_id.clone()));
    assert!(!imap_server.lock().unwrap().seen, "woken message marked unread on server");
    let rec2 = store.record(&acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&rec2, "/folder"), "INBOX");
    assert_eq!(rec2["isRead"], false);
    assert_eq!(tab_totals("INBOX"), (1, 1));
    assert_eq!(tab_totals("Folders/Snoozed"), (0, 0));
    let conv_tag2 = store.thread_tags(&acct, "INBOX", &inv_id)[0].clone();
    assert_eq!(store.conversation_counts(&acct, "INBOX", &conv_tag2).unwrap(), (1, 1));
    assert_eq!(store.conversation_counts(&acct, "Folders/Snoozed", &conv_tag2).unwrap(), (0, 0));
}

#[test]
fn outlook_drafts_refused_flag_with_queued_move_to_inbox_replays_move() {
    use crate::provider::fixtures::http;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, OnceLock,
    };

    let move_hits = Arc::new(AtomicUsize::new(0));
    let move_http = move_hits.clone();
    let base = Arc::new(OnceLock::<String>::new());
    let base_http = base.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/drafts") => (200, json!({"id":"drafts-id","displayName":"Drafts"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({"value":[
                    {"id":"inbox-id","displayName":"Inbox","childFolderCount":0},
                    {"id":"drafts-id","displayName":"Drafts","childFolderCount":0}
                ]})
                .to_string(),
            ),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("PATCH", "/v1.0/me/messages/d1") => (403, json!({"error":{"code":"ErrorAccessDenied"}}).to_string()),
            // Graph omits inferenceClassification on Drafts messages.
            ("GET", "/v1.0/me/messages/d1") => (
                200,
                json!({
                    "id":"d1",
                    "parentFolderId":"drafts-id",
                    "isRead":true,
                    "flag":{"flagStatus":"notFlagged"},
                    "categories":[]
                })
                .to_string(),
            ),
            ("POST", "/v1.0/me/messages/d1/move") => {
                move_http.fetch_add(1, Ordering::Relaxed);
                (200, json!({"id":"d1-in-inbox","parentFolderId":"inbox-id"}).to_string())
            }
            ("GET", p) if p.starts_with("/v1.0/delta-") => {
                let u = base_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}{p}")}).to_string())
            }
            _ => (200, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({
            "provider":"outlook","email":"drafts@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"drafts-id","name":"Drafts","role":"drafts"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    for (f, p) in [("inbox-id", "/v1.0/delta-inbox"), ("drafts-id", "/v1.0/delta-drafts")] {
        s.set_cursor(&id, f, &json!(format!("{url}{p}"))).unwrap();
    }

    let mut d1 = mail("Draft move");
    d1["folder"] = json!("drafts-id");
    d1["isRead"] = json!(true);
    d1["flagged"] = json!(false);
    d1["categories"] = json!([]);
    s.merge_remote(&id, "d1", &d1, &[]).unwrap();
    let did = s.remote_id(&id, "d1").unwrap().unwrap();

    // Queue flag (refused by Graph) followed by move to Inbox.
    s.mail_action(&id, &did, json!({"type":"flag"})).unwrap();
    s.mail_action(&id, &did, json!({"type":"move","value":"inbox-id"})).unwrap();

    let t = chrono::DateTime::from_timestamp(1_000, 0).unwrap();
    let err = jobs::run_at(&s, &id, json!({"op":"sync"}), t).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");
    assert_eq!(move_hits.load(Ordering::Relaxed), 1, "queued move to Inbox must replay after settle");
    assert!(s.pending(&id).unwrap().is_empty(), "queued move must be acked");
    assert!(s.rechecks(&id).unwrap().is_empty(), "Drafts message must not wedge in recheck");
    let rec = s.record(&id, "Mail", &did).unwrap();
    assert_eq!(val(&rec, "/folder"), "inbox-id");
    assert_eq!(val(&rec, "/remote"), "d1-in-inbox");
    assert_eq!(rec["flagged"], false);
}

#[test]
fn settle_rechecks_sorted_lock_order_when_remote_owner_changes_mid_race() {
    use crate::focused::{FOCUSED, OTHER};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = s
        .connect_account(json!({
            "provider":"imap","email":"race@example.test","host":"127.0.0.1","port":143,
            "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"}]
        }))
        .unwrap();

    // Survivor has an ID that sorts AFTER "a-smaller" so any newly created owner "a-smaller"
    // must be pre-locked before survivor.
    let mut surv = mail("Survivor");
    surv["folder"] = json!("INBOX");
    surv["remote"] = json!("r-old");
    surv["isRead"] = json!(false);
    surv["inferenceClassification"] = json!(FOCUSED);
    s.ingest(&acct, "z-survivor", surv, &[]).unwrap();
    s.recheck(&acct, "z-survivor").unwrap();

    // When settle runs the first time, `r-new` has no owner yet (unlocked hint = None).
    // Inside `settle_hook` (after `record(Mail, z-survivor)` is locked, before `rk` lookup),
    // merge a new record (UUIDv4 always sorts strictly before "z-survivor") owning `r-new`
    // and verify settle retries cleanly in sorted lock order without deadlock and retires it.
    let fired = Arc::new(AtomicBool::new(false));
    let fired_hook = fired.clone();
    let created_other = Arc::new(std::sync::Mutex::new(None::<String>));
    let created_hook = created_other.clone();
    let s_hook = s.clone();
    let acct_hook = acct.clone();
    *s.settle_hook.lock().unwrap() = Some(Box::new(move || {
        if !fired_hook.swap(true, Ordering::SeqCst) {
            let mut other = mail("Smaller");
            other["folder"] = json!("INBOX");
            other["isRead"] = json!(false);
            other["inferenceClassification"] = json!(OTHER);
            s_hook.merge_remote(&acct_hook, "r-new", &other, &[]).unwrap();
            let oid = s_hook.remote_id(&acct_hook, "r-new").unwrap().unwrap();
            assert!(oid.as_str() < "z-survivor", "expected UUID < z-survivor, got {oid}");
            *created_hook.lock().unwrap() = Some(oid);
        }
    }));

    assert!(
        s.settle(&acct, "z-survivor", &json!({"remote":"r-new","folder":"INBOX","isRead":false}))
            .unwrap()
    );
    *s.settle_hook.lock().unwrap() = None;
    assert!(fired.load(Ordering::SeqCst));
    let oid = created_other.lock().unwrap().clone().unwrap();
    assert!(s.record(&acct, "Mail", &oid).is_err(), "smaller duplicate must be retired");
    assert_eq!(s.remote_id(&acct, "r-new").unwrap(), Some("z-survivor".into()));
    assert_eq!(s.inbox_unread_counts(&acct, "INBOX").unwrap(), (1, 0));
    assert_eq!(s.deadlocks.load(Ordering::Relaxed), 0);
}

#[test]
fn settle_local_storage_error_does_not_count_as_unsure_for_discarded_backoff() {
    use crate::provider::fixtures::http;
    use std::sync::{Arc, OnceLock};

    let base = Arc::new(OnceLock::<String>::new());
    let base_http = base.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (200, json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages/delta") => {
                (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
            }
            ("GET", "/v1.0/me/messages/m1-old") => (
                200,
                json!({
                    "id":"m1-dup","parentFolderId":"inbox-id","isRead":false,
                    "flag":{"flagStatus":"notFlagged"},"categories":[],
                    "inferenceClassification":"focused"
                })
                .to_string(),
            ),
            ("GET", "/v1.0/delta-inbox") => {
                let u = base_http.get().unwrap();
                (200, json!({"value":[],"@odata.deltaLink":format!("{u}/v1.0/delta-inbox")}).to_string())
            }
            _ => (200, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s
        .connect_account(json!({
            "provider":"outlook","email":"localerr@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    s.set_cursor(&acct, "inbox-id", &json!(format!("{url}/v1.0/delta-inbox"))).unwrap();

    // Direct settle errors: incomplete server answer IS IncompleteAnswer; corrupt record is NOT.
    let mut m1 = mail("Local err");
    m1["folder"] = json!("inbox-id");
    m1["isRead"] = json!(false);
    m1["flagged"] = json!(false);
    m1["categories"] = json!([]);
    m1["inferenceClassification"] = json!("focused");
    s.merge_remote(&acct, "m1-old", &m1, &[]).unwrap();
    let mid = s.remote_id(&acct, "m1-old").unwrap().unwrap();
    s.recheck(&acct, &mid).unwrap();
    let inc_err = s.settle(&acct, &mid, &json!({})).unwrap_err();
    assert!(
        inc_err.downcast_ref::<crate::store::IncompleteAnswer>().is_some(),
        "missing remote/folder must be IncompleteAnswer"
    );

    // Put m1-old into discarded recheck, and create a corrupt duplicate record under `m1-dup`
    // so `settle` encounters a local storage/unpack error (not an unsure server answer).
    s.unplaced(&acct, &mid, "Initial", 1_000).unwrap();
    assert_eq!(s.discard_unplaced(&acct, &mid).unwrap(), Some(0));

    let mut other = mail("Corrupt dup");
    other["folder"] = json!("inbox-id");
    other["isRead"] = json!(false);
    other["flagged"] = json!(false);
    other["categories"] = json!([]);
    other["inferenceClassification"] = json!("focused");
    s.merge_remote(&acct, "m1-dup", &other, &[]).unwrap();
    let other_id = s.remote_id(&acct, "m1-dup").unwrap().unwrap();
    s.corrupt_mail_record(&acct, &other_id).unwrap();

    // Run sync past backoff three times: local unpack error during settle must NOT increment
    // unsureAttempts and must NOT resurface the discarded message!
    let t = |secs: i64| chrono::DateTime::from_timestamp(secs, 0).unwrap();
    for ts in [2_000, 10_000, 50_000] {
        let err = jobs::run_at(&s, &acct, json!({"op":"sync"}), t(ts)).unwrap_err().to_string();
        assert!(!err.is_empty());
        let note = s.recheck_note(&acct, &mid).unwrap();
        assert_eq!(note["discarded"], true, "local settle error at {ts} must not resurface discarded: {note}");
        assert!(
            note.get("unsureAttempts").is_none(),
            "local settle error must not count as unsure server answer: {note}"
        );
        assert_eq!(s.unplaced_count(&acct).unwrap(), 0);
    }
}

#[test]
fn only_a_setup_still_holding_its_request_closes_bareed() {
    let tmp = tempfile::tempdir().unwrap();
    let request = tmp.path().join(".bareed-quit");
    assert!(!crate::setup_waiting(&request), "no request yet");
    let open = || std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&request).unwrap();
    // Bareed's own probes (two threads, or two copies) never look like setup.
    let probe = open();
    probe.lock_shared().unwrap();
    assert!(!crate::setup_waiting(&request));
    drop(probe);
    let first = open();
    first.lock().unwrap();
    assert!(crate::setup_waiting(&request));
    // A second setup cannot take the request while the first holds it, and
    // takes it over once the first is cancelled.
    let second = open();
    assert!(matches!(second.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
    drop(first);
    second.try_lock().unwrap();
    assert!(crate::setup_waiting(&request));
    // Every setup gone (cancelled, killed or done): the leftover file is ignored.
    drop(second);
    assert!(request.exists());
    assert!(!crate::setup_waiting(&request));
}
#[test]
fn failed_preflight_does_not_mark_timed_move_attempted_on_graph_and_imap() {
    use crate::provider::fixtures::{http, ImapState};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    };

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;

    // --- Part A: Microsoft Graph preflight GET failure (503) ---
    let folder = Arc::new(Mutex::new("inbox-id".to_owned()));
    let folder_http = folder.clone();
    let is_read = Arc::new(Mutex::new(true));
    let read_http = is_read.clone();
    let fail_get = Arc::new(AtomicBool::new(false));
    let fail_get_http = fail_get.clone();
    let patch_count = Arc::new(AtomicUsize::new(0));
    let patch_http = patch_count.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/messages/m1") => {
                if fail_get_http.load(Ordering::SeqCst) {
                    return (503, json!({"error":{"code":"ServiceUnavailable"}}).to_string());
                }
                (
                    200,
                    json!({
                        "id": "m1",
                        "parentFolderId": *folder_http.lock().unwrap(),
                        "isRead": *read_http.lock().unwrap()
                    })
                    .to_string(),
                )
            }
            ("POST", "/v1.0/me/mailFolders/inbox-id/messages/m1/move") => {
                *folder_http.lock().unwrap() = "snoozed-id".into();
                (200, json!({"id":"m1","parentFolderId":"snoozed-id"}).to_string())
            }
            ("POST", "/v1.0/me/mailFolders/snoozed-id/messages/m1/move") => {
                *folder_http.lock().unwrap() = "inbox-id".into();
                (200, json!({"id":"m1","parentFolderId":"inbox-id"}).to_string())
            }
            ("PATCH", "/v1.0/me/mailFolders/inbox-id/messages/m1") => {
                patch_http.fetch_add(1, Ordering::Relaxed);
                *read_http.lock().unwrap() = false;
                (200, json!({"id":"m1"}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let ms = s
        .connect_account(json!({
            "provider":"outlook","email":"preflight@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"snoozed-id","name":"Snoozed","role":"custom"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    let ms_cfg = s.config(&ms).unwrap();
    s.merge_remote(&ms, "m1", &json!({"folder":"inbox-id","subject":"Nap","isRead":true}), &[])
        .unwrap();
    let mid = s.remote_id(&ms, "m1").unwrap().unwrap();

    // Case A1 (Graph wake): snooze cleanly, fail wake preflight GET with 503,
    // then user manually returns read message to Inbox -> must NOT mark unread.
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at}), now).unwrap();
    jobs::flush_moves_at(&s, &ms, now.timestamp()).unwrap();
    assert_eq!(*folder.lock().unwrap(), "snoozed-id");

    fail_get.store(true, Ordering::SeqCst);
    s.mail_action(&ms, &mid, json!({"type":"wake","inbox":"inbox-id","at":wake_at,"now":wake_at + 1}))
        .unwrap();
    assert!(jobs::drain(&s, &ms, &ms_cfg).is_err(), "503 preflight GET must fail");
    let pending = s.pending(&ms).unwrap();
    assert_eq!(pending.len(), 2);
    assert_ne!(
        pending[0].1["attempted"], true,
        "failed Graph preflight GET must NOT persist attempted=true"
    );

    // User manually returns read message to Inbox while wake is still pending.
    *folder.lock().unwrap() = "inbox-id".into();
    *is_read.lock().unwrap() = true;
    fail_get.store(false, Ordering::SeqCst);
    jobs::drain(&s, &ms, &ms_cfg).unwrap();
    assert_eq!(patch_count.load(Ordering::Relaxed), 0, "must NOT mark unread after preflight failure + manual move");
    assert!(*is_read.lock().unwrap());
    assert!(s.pending(&ms).unwrap().is_empty());
    let rec = s.record(&ms, "Mail", &mid).unwrap();
    assert_eq!(val(&rec, "/folder"), "inbox-id");
    assert_eq!(rec["isRead"], true);
    assert!(rec.get("wokeAt").is_none());

    // Case A2 (Graph snooze): fail snooze preflight GET with 503, then user manually moves
    // into Snoozed -> snooze & wake timer must cancel cleanly.
    fail_get.store(true, Ordering::SeqCst);
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at + 500}), now + chrono::Duration::seconds(200))
        .unwrap();
    assert!(jobs::drain(&s, &ms, &ms_cfg).is_err());
    let snooze_pending = s.pending(&ms).unwrap();
    assert_eq!(snooze_pending.len(), 1);
    assert_ne!(snooze_pending[0].1["attempted"], true);

    *folder.lock().unwrap() = "snoozed-id".into();
    fail_get.store(false, Ordering::SeqCst);
    jobs::drain(&s, &ms, &ms_cfg).unwrap();
    assert!(s.pending(&ms).unwrap().is_empty());
    assert!(s.due(&ms, "wake", i64::MAX).unwrap().is_empty(), "Graph snooze wake timer must cancel cleanly");
    let rec2 = s.record(&ms, "Mail", &mid).unwrap();
    assert_eq!(val(&rec2, "/folder"), "snoozed-id");
    assert!(rec2.get("wakeAt").is_none());

    // --- Part B: IMAP preflight SELECT failure (NO [INUSE]) ---
    let imap_server = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        seen: true,
        relocate: true,
        ..Default::default()
    }));
    let (_tmp2, store2, imap_acct, inv_id) = fixture_account(&imap_server);
    let imap_cfg = store2.config(&imap_acct).unwrap();

    // Case B1 (IMAP wake): snooze cleanly, fail wake SELECT with NO [INUSE],
    // then user manually returns read message to INBOX -> must NOT mark unread.
    jobs::run_at(&store2, &imap_acct, json!({"op":"snooze","id":inv_id,"at":wake_at}), now).unwrap();
    jobs::flush_moves_at(&store2, &imap_acct, now.timestamp()).unwrap();
    assert_eq!(imap_server.lock().unwrap().elsewhere.as_deref(), Some("Folders/Snoozed"));

    imap_server.lock().unwrap().select_error = Some("NO [INUSE] Mailbox busy");
    store2
        .mail_action(
            &imap_acct,
            &inv_id,
            json!({"type":"wake","inbox":"INBOX","at":wake_at,"now":wake_at + 1}),
        )
        .unwrap();
    assert!(jobs::drain(&store2, &imap_acct, &imap_cfg).is_err(), "SELECT NO [INUSE] must fail");
    let ipending = store2.pending(&imap_acct).unwrap();
    assert_eq!(ipending.len(), 2);
    assert_ne!(
        ipending[0].1["attempted"], true,
        "failed IMAP SELECT must NOT persist attempted=true"
    );

    {
        let mut st = imap_server.lock().unwrap();
        st.select_error = None;
        st.elsewhere = None;
        st.gone = true;
        st.seen = true;
    }
    jobs::drain(&store2, &imap_acct, &imap_cfg).unwrap();
    assert!(imap_server.lock().unwrap().seen, "IMAP wake must NOT mark unread after failed SELECT + manual move");
    assert!(store2.pending(&imap_acct).unwrap().is_empty());
    let irec = store2.record(&imap_acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&irec, "/folder"), "INBOX");
    assert_eq!(irec["isRead"], true);
    assert!(irec.get("wokeAt").is_none());

    // Case B2 (IMAP snooze): fail snooze SELECT with NO [INUSE], then user manually moves
    // into Folders/Snoozed -> snooze & wake timer must cancel cleanly.
    imap_server.lock().unwrap().select_error = Some("NO [INUSE] Mailbox busy");
    jobs::run_at(
        &store2,
        &imap_acct,
        json!({"op":"snooze","id":inv_id,"at":wake_at + 500}),
        now + chrono::Duration::seconds(200),
    )
    .unwrap();
    assert!(jobs::drain(&store2, &imap_acct, &imap_cfg).is_err());
    let isnooze = store2.pending(&imap_acct).unwrap();
    assert_eq!(isnooze.len(), 1);
    assert_ne!(isnooze[0].1["attempted"], true);

    {
        let mut st = imap_server.lock().unwrap();
        st.select_error = None;
        st.elsewhere = Some("Folders/Snoozed".into());
        st.gone = false;
    }
    jobs::drain(&store2, &imap_acct, &imap_cfg).unwrap();
    assert!(store2.pending(&imap_acct).unwrap().is_empty());
    assert!(
        store2.due(&imap_acct, "wake", i64::MAX).unwrap().is_empty(),
        "IMAP snooze wake timer must cancel cleanly"
    );
    let irec2 = store2.record(&imap_acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&irec2, "/folder"), "Folders/Snoozed");
    assert!(irec2.get("wakeAt").is_none());
}

#[test]
fn ack_with_folder_retires_clean_duplicate_in_both_orders_and_cleans_remote() {
    use crate::focused::{FOCUSED, OTHER};

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s
        .connect_account(json!({
            "provider":"imap","email":"ackdup@example.test","host":"127.0.0.1","port":143,
            "folders":[
                {"id":"INBOX","name":"INBOX","role":"inbox"},
                {"id":"Archive","name":"Archive","role":"archive"}
            ]
        }))
        .unwrap();

    // Case 1: other < id (clean duplicate sorts before survivor)
    let mut dup1 = mail("Dup smaller");
    dup1["folder"] = json!("Archive");
    dup1["remote"] = json!("r-new-1");
    dup1["isRead"] = json!(false);
    dup1["inferenceClassification"] = json!(OTHER);
    s.ingest(&acct, "a-dup", dup1, &[]).unwrap();
    s.bind_remote(&acct, "r-new-1", "a-dup").unwrap();

    let mut surv1 = mail("Surv larger");
    surv1["folder"] = json!("INBOX");
    surv1["remote"] = json!("r-old-1");
    surv1["isRead"] = json!(false);
    surv1["inferenceClassification"] = json!(FOCUSED);
    s.ingest(&acct, "z-surv", surv1, &[]).unwrap();
    s.bind_remote(&acct, "r-old-1", "z-surv").unwrap();
    s.mail_action(&acct, "z-surv", json!({"type":"move","value":"Archive"})).unwrap();
    let k1 = s.pending(&acct).unwrap().pop().unwrap().0;

    assert!(s.ack_with_folder(&acct, "z-surv", &k1, "r-new-1", None).unwrap());
    assert!(s.record(&acct, "Mail", "a-dup").is_err(), "smaller clean duplicate must be retired");
    assert_eq!(s.remote_id(&acct, "r-new-1").unwrap(), Some("z-surv".into()));
    assert_eq!(s.remote_id(&acct, "r-old-1").unwrap(), None, "stale prev_remote must be deleted");
    assert_eq!(s.tab_counts(&acct, "Archive", FOCUSED).unwrap(), (1, 1));
    assert_eq!(s.tab_counts(&acct, "Archive", OTHER).unwrap(), (0, 0));

    // Case 2: other > id (clean duplicate sorts after survivor)
    let mut dup2 = mail("Dup larger");
    dup2["folder"] = json!("INBOX");
    dup2["remote"] = json!("r-new-2");
    dup2["isRead"] = json!(false);
    dup2["inferenceClassification"] = json!(OTHER);
    s.ingest(&acct, "z-dup", dup2, &[]).unwrap();
    s.bind_remote(&acct, "r-new-2", "z-dup").unwrap();

    let mut surv2 = mail("Surv smaller");
    surv2["folder"] = json!("Archive");
    surv2["remote"] = json!("r-old-2");
    surv2["isRead"] = json!(false);
    surv2["inferenceClassification"] = json!(FOCUSED);
    s.ingest(&acct, "a-surv", surv2, &[]).unwrap();
    s.bind_remote(&acct, "r-old-2", "a-surv").unwrap();
    s.mail_action(&acct, "a-surv", json!({"type":"move","value":"INBOX"})).unwrap();
    let k2 = s.pending(&acct).unwrap().pop().unwrap().0;

    assert!(s.ack_with_folder(&acct, "a-surv", &k2, "r-new-2", None).unwrap());
    assert!(s.record(&acct, "Mail", "z-dup").is_err(), "larger clean duplicate must be retired");
    assert_eq!(s.remote_id(&acct, "r-new-2").unwrap(), Some("a-surv".into()));
    assert_eq!(s.remote_id(&acct, "r-old-2").unwrap(), None);
    assert_eq!(s.tab_counts(&acct, "INBOX", FOCUSED).unwrap(), (1, 1));
    assert_eq!(s.tab_counts(&acct, "INBOX", OTHER).unwrap(), (0, 0));

    // Case 3: remote key already points to id -> stale prev_remote is still cleaned up
    // in both ack_with_folder and settle; empty remote cleans prev_remote and does NOT
    // write remote/<account>/"".
    s.bind_remote(&acct, "r-already-ack", "a-surv").unwrap();
    s.mail_action(&acct, "a-surv", json!({"type":"flag"})).unwrap();
    let k3a = s.pending(&acct).unwrap().pop().unwrap().0;
    assert!(s.ack_with_folder(&acct, "a-surv", &k3a, "r-already-ack", None).unwrap());
    assert_eq!(s.remote_id(&acct, "r-already-ack").unwrap(), Some("a-surv".into()));
    assert_eq!(s.remote_id(&acct, "r-new-2").unwrap(), None, "ack must delete stale prev_remote when rk already points to id");

    s.bind_remote(&acct, "r-already-settle", "a-surv").unwrap();
    s.recheck(&acct, "a-surv").unwrap();
    assert!(s
        .settle(&acct, "a-surv", &json!({"remote":"r-already-settle","folder":"INBOX","isRead":false}))
        .unwrap());
    assert_eq!(s.remote_id(&acct, "r-already-settle").unwrap(), Some("a-surv".into()));
    assert_eq!(s.remote_id(&acct, "r-already-ack").unwrap(), None, "settle must delete stale prev_remote when rk already points to id");

    s.mail_action(&acct, "a-surv", json!({"type":"unflag"})).unwrap();
    let k3b = s.pending(&acct).unwrap().pop().unwrap().0;
    assert!(s.ack_with_folder(&acct, "a-surv", &k3b, "", None).unwrap());
    assert_eq!(s.remote_id(&acct, "r-already-settle").unwrap(), None);
    assert_eq!(s.remote_id(&acct, "").unwrap(), None, "must not write empty remote key");
    assert_eq!(s.deadlocks.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn ack_with_folder_mid_race_owner_flip_retries_in_sorted_lock_order() {
    use crate::focused::{FOCUSED, OTHER};
    use std::sync::{Arc, Barrier, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = s
        .connect_account(json!({
            "provider":"imap","email":"ackrace@example.test","host":"127.0.0.1","port":143,
            "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"}]
        }))
        .unwrap();

    let mut surv = mail("Survivor");
    surv["folder"] = json!("INBOX");
    surv["remote"] = json!("r-old");
    surv["isRead"] = json!(false);
    surv["inferenceClassification"] = json!(FOCUSED);
    s.ingest(&acct, "z-survivor", surv, &[]).unwrap();
    s.mail_action(&acct, "z-survivor", json!({"type":"flag"})).unwrap();
    let k = s.pending(&acct).unwrap().pop().unwrap().0;

    let attempts = Arc::new(Mutex::new(Vec::<usize>::new()));
    let attempts_hook = attempts.clone();
    let created_other = Arc::new(Mutex::new(None::<String>));
    let created_hook = created_other.clone();
    let other_thread = Arc::new(Mutex::new(None::<std::thread::JoinHandle<()>>));
    let other_thread_hook = other_thread.clone();
    let s_hook = s.clone();
    let acct_hook = acct.clone();

    *s.ack_hook.lock().unwrap() = Some(Box::new(move |attempt| {
        attempts_hook.lock().unwrap().push(attempt);
        if attempt == 0 {
            // Merge a new clean duplicate (UUIDv4 < "z-survivor") owning "r-new"
            // after attempt 0 already locked "z-survivor" without pre-locking `other`.
            let mut other = mail("Smaller dup");
            other["folder"] = json!("INBOX");
            other["isRead"] = json!(false);
            other["inferenceClassification"] = json!(OTHER);
            s_hook.merge_remote(&acct_hook, "r-new", &other, &[]).unwrap();
            let oid = s_hook.remote_id(&acct_hook, "r-new").unwrap().unwrap();
            assert!(oid.as_str() < "z-survivor", "expected UUID < z-survivor, got {oid}");
            *created_hook.lock().unwrap() = Some(oid.clone());

            // Coordinate a competing thread that touches `z-survivor` while `ack_with_folder`
            // drops attempt 0 and retries attempt 1 in sorted `(other, z-survivor)` order.
            let ready = Arc::new(Barrier::new(2));
            let ready_bg = ready.clone();
            let s_bg = s_hook.clone();
            let acct_bg = acct_hook.clone();
            let handle = std::thread::spawn(move || {
                ready_bg.wait();
                // Wait for attempt 0 to release `z-survivor`, verifying sorted retry completes without deadlock.
                let _ = s_bg.mail_action(&acct_bg, "z-survivor", json!({"type":"mark read"}));
            });
            ready.wait();
            *other_thread_hook.lock().unwrap() = Some(handle);
        }
    }));

    assert!(s.ack_with_folder(&acct, "z-survivor", &k, "r-new", None).unwrap());
    *s.ack_hook.lock().unwrap() = None;
    if let Some(h) = other_thread.lock().unwrap().take() {
        h.join().unwrap();
    }
    assert_eq!(
        *attempts.lock().unwrap(),
        vec![0, 1],
        "mid-race owner flip to < id must abort attempt 0 and succeed on sorted retry attempt 1"
    );
    let oid = created_other.lock().unwrap().clone().unwrap();
    assert!(s.record(&acct, "Mail", &oid).is_err(), "smaller duplicate must be retired");
    assert_eq!(s.remote_id(&acct, "r-new").unwrap(), Some("z-survivor".into()));
    assert_eq!(s.remote_id(&acct, "r-old").unwrap(), None);
    assert_eq!(s.deadlocks.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn ack_with_folder_dirty_duplicate_defers_without_overtake_and_recovers_after_drain() {
    use crate::provider::fixtures::ImapState;
    use std::sync::{Arc, Mutex};

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;
    let imap_server = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        seen: true,
        relocate: true,
        drop_after_move: true,
        allow_keywords: true,
        ..Default::default()
    }));
    let (_tmp, store, acct, inv_id) = fixture_account(&imap_server);
    let cfg = store.config(&acct).unwrap();

    // Populate 64 extra UIDs in Folders/Snoozed (63 in chunk 1 + UID 999 in chunk 2)
    // and disconnect when chunk 2 fetches UID 999, so sync imports UID 12 (id2) in
    // chunk 1 and disconnects BEFORE emitting {"end": "Folders/Snoozed"} — thus prune
    // never runs and rechecks stays empty!
    {
        let mut st = imap_server.lock().unwrap();
        st.extra.push((
            "Folders/Snoozed".into(),
            1,
            b"From: Extra <extra@example.test>\r\nSubject: Trigger\r\nMessage-ID: <trigger@example.test>\r\n\r\nTrigger"
                .to_vec(),
            crate::provider::fixtures::INVOICE_DATE.into(),
        ));
        for n in 0..63u32 {
            let body = format!(
                "From: Extra <extra@example.test>\r\nSubject: Pad {n}\r\nMessage-ID: <pad-{n}@example.test>\r\n\r\nPad"
            );
            st.extra.push((
                "Folders/Snoozed".into(),
                2 + n,
                body.into_bytes(),
                crate::provider::fixtures::INVOICE_DATE.into(),
            ));
        }
        st.next_move_uid = Some(200);
        st.disconnect_on_fetch_uid = Some(1);
    }

    // Queue snooze move on inv_id.
    jobs::run_at(&store, &acct, json!({"op":"snooze","id":inv_id,"at":wake_at}), now).unwrap();

    // Sync 1: drain moves to Folders/Snoozed UID 200 then drops (checkpoint already marked
    // attempted=true). Sync imports Folders/Snoozed UID 200 as id2 in newest-first window 1,
    // then disconnects on window 2 (UID 1) before {"end": "Folders/Snoozed"} -> prune never runs!
    let err = jobs::run_at(&store, &acct, json!({"op":"sync"}), now).unwrap_err().to_string();
    assert!(!err.is_empty());
    assert!(
        store.rechecks(&acct).unwrap().is_empty(),
        "disconnect before end-of-folder must skip prune so ack_with_folder handles retirement"
    );
    let snoozed_remote = r#"["Folders/Snoozed",99,200]"#;
    let id2 = store.remote_id(&acct, snoozed_remote).unwrap().expect("sync imported destination UID");
    assert_ne!(id2, inv_id);
    let count_before_drain = store.mail_ids(&acct).unwrap().len();

    // Clear disconnect_on_fetch_uid; queue a later action on inv_id (seq 2) BEFORE queuing an action on id2 (seq 3).
    imap_server.lock().unwrap().disconnect_on_fetch_uid = None;
    store.mail_action(&acct, &inv_id, json!({"type":"mark unread"})).unwrap();
    store.mail_action(&acct, &id2, json!({"type":"flag"})).unwrap();
    assert_eq!(store.pending(&acct).unwrap().len(), 3);

    // Part A: Put id2 in backed-off unplaced state so id2 itself produces NO error during drain.
    // Unresolved ack_with_folder deferral MUST still surface as a retryable error (never Ok(())),
    // and inv_id's later mark-unread must NOT overtake!
    store.recheck(&acct, &id2).unwrap();
    store.unplaced(&acct, &id2, "Backed off", chrono::Utc::now().timestamp() + 10_000).unwrap();
    let defer_err = jobs::drain(&store, &acct, &cfg).unwrap_err().to_string();
    assert!(
        defer_err.contains("another copy"),
        "unresolved ack_with_folder deferral must fail drain cleanly, got: {defer_err}"
    );
    assert_eq!(store.pending(&acct).unwrap().len(), 3, "deferred move and follow-up must stay queued");
    assert!(imap_server.lock().unwrap().seen, "follow-up mark-unread must NOT overtake deferred move");

    // Part B: Release id2's recheck via settle, then drain:
    // inv_id's snooze move defers on dirty id2, inv_id's later mark-unread does NOT overtake,
    // id2's flag drains (making id2 clean), deferred ack retries in the same pass and retires id2,
    // then inv_id's follow-up mark-unread replays cleanly!
    store
        .settle(
            &acct,
            &id2,
            &json!({"remote": snoozed_remote, "folder": "Folders/Snoozed", "isRead": true}),
        )
        .unwrap();
    jobs::drain(&store, &acct, &cfg).unwrap();
    assert!(store.pending(&acct).unwrap().is_empty());
    assert!(store.rechecks(&acct).unwrap().is_empty());
    assert_eq!(store.mail_ids(&acct).unwrap().len(), count_before_drain - 1);
    assert!(store.record(&acct, "Mail", &id2).is_err(), "duplicate id2 must be retired via ack_with_folder");
    assert_eq!(store.remote_id(&acct, snoozed_remote).unwrap(), Some(inv_id.clone()));
    assert!(!imap_server.lock().unwrap().seen, "follow-up mark-unread replayed after deferred move resolved");
    let rec = store.record(&acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&rec, "/folder"), "Folders/Snoozed");
    assert_eq!(rec["isRead"], false);
}

#[test]
fn settle_guards_queued_uncategorize_and_applies_active_category_rename() {
    use crate::store::Scope;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    // Part A: flag refused + uncategorize queued -> reconcile returns pre-removal categories,
    // settle preserves empty local categories, uncategorize replays and acks with no delta,
    // leaving local categories empty and the label index gone.
    let uncat_patches = Arc::new(AtomicUsize::new(0));
    let uncat_http = uncat_patches.clone();
    let (url, _) = graph_fixture(move |method, path, _, body, _| {
        match (method, path) {
            ("PATCH", "/v1.0/me/messages/m1") if body.get("flag").is_some() => {
                graph_error(403, "ErrorAccessDenied")
            }
            ("PATCH", "/v1.0/me/messages/m1") if body.get("categories").is_some() => {
                assert_eq!(body["categories"], json!([]));
                uncat_http.fetch_add(1, Ordering::Relaxed);
                (200, json!({"id":"m1","categories":[]}))
            }
            ("GET", "/v1.0/me/messages/m1") => (
                200,
                json!({
                    "id":"m1",
                    "parentFolderId":"Inbox",
                    "isRead":false,
                    "flag":{"flagStatus":"notFlagged"},
                    "categories":["Work"],
                    "inferenceClassification":"focused"
                }),
            ),
            _ => graph_error(404, "ErrorItemNotFound"),
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    let config = s.config(&a).unwrap();
    s.merge_remote(&a, "m1", &json!({"folder":"Inbox","categories":["Work"],"subject":"Q1"}), &[])
        .unwrap();
    let mid = s.remote_id(&a, "m1").unwrap().unwrap();
    assert_eq!(
        s.search_mail(&a, &Scope::Label("Work".into()), &crate::search::parse("").unwrap(), 0, &|| false)
            .unwrap()
            .len(),
        1
    );

    s.mail_action(&a, &mid, json!({"type":"flag"})).unwrap();
    s.mail_action(&a, &mid, json!({"type":"uncategorize","value":"Work"})).unwrap();
    let err = jobs::drain(&s, &a, &config).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");
    assert_eq!(uncat_patches.load(Ordering::Relaxed), 1, "uncategorize must replay after settle");
    assert!(s.pending(&a).unwrap().is_empty());
    assert!(s.rechecks(&a).unwrap().is_empty());
    assert_eq!(
        s.record(&a, "Mail", &mid).unwrap()["categories"],
        json!([]),
        "settle must not overwrite local categories while uncategorize is queued"
    );
    assert!(
        s.search_mail(&a, &Scope::Label("Work".into()), &crate::search::parse("").unwrap(), 0, &|| false)
            .unwrap()
            .is_empty(),
        "label index for Work must be gone"
    );

    // Part B: settle normalizes categories via names_of and applies active_rename / rename_synced_item.
    s.save_category_rename_migration(&a, &active_old_to_new_rename()).unwrap();
    s.merge_remote(&a, "m2", &json!({"folder":"Inbox","categories":[],"subject":"Rename"}), &[])
        .unwrap();
    let mid2 = s.remote_id(&a, "m2").unwrap().unwrap();
    s.recheck(&a, &mid2).unwrap();
    assert!(s
        .settle(
            &a,
            &mid2,
            &json!({
                "remote":"m2",
                "folder":"Inbox",
                "isRead":true,
                "flagged":false,
                "categories":["  Old  ", "old", ""],
                "inferenceClassification":"focused"
            }),
        )
        .unwrap());
    assert_eq!(s.record(&a, "Mail", &mid2).unwrap()["categories"], json!(["New"]));
    assert!(
        s.search_mail(&a, &Scope::Label("Old".into()), &crate::search::parse("").unwrap(), 0, &|| false)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.search_mail(&a, &Scope::Label("New".into()), &crate::search::parse("").unwrap(), 0, &|| false)
            .unwrap()
            .len(),
        1
    );
    let actions: Vec<_> = s.pending(&a).unwrap().into_iter().map(|(_, e)| e["action"].clone()).collect();
    assert_eq!(
        actions,
        vec![
            json!({"type":"uncategorize","value":"Old"}),
            json!({"type":"categorize","value":"New"}),
        ]
    );
}

#[test]
fn duplicate_retirement_transfers_local_only_categories_in_ack_and_settle() {
    use crate::store::Scope;

    let long_cat = "VeryLongLocalOnlyCategoryNameExceedingImapKeywordLimit0123456789ABCDEF";
    assert!(
        crate::provider::mime::category_flag_checked(long_cat).is_none(),
        "test category must exceed IMAP keyword limit"
    );

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s
        .connect_account(json!({
            "provider":"imap","email":"localcat@example.test","host":"127.0.0.1","port":143,
            "folders":[
                {"id":"INBOX","name":"INBOX","role":"inbox"},
                {"id":"Archive","name":"Archive","role":"archive"}
            ]
        }))
        .unwrap();
    // Mark Archive as local-only keywords as well to verify cursor-based local categories too.
    s.set_cursor(&acct, "Archive", &json!({"validity":99,"keywords":false})).unwrap();

    // Part A: ack_with_folder transfers retired duplicate's local-only categories to survivor.
    let mut dup1 = mail("Dup ack");
    dup1["folder"] = json!("Archive");
    dup1["remote"] = json!("r-ack-new");
    dup1["categories"] = json!(["FolderLocal"]);
    s.ingest(&acct, "a-dup1", dup1, &[]).unwrap();
    s.bind_remote(&acct, "r-ack-new", "a-dup1").unwrap();
    // Applying long_cat on IMAP creates NO dirty marker (stored locally only).
    s.mail_action(&acct, "a-dup1", json!({"type":"categorize","value":long_cat})).unwrap();
    assert!(s.pending(&acct).unwrap().is_empty(), "local-only IMAP category must not queue/dirty dup1");

    let mut surv1 = mail("Surv ack");
    surv1["folder"] = json!("INBOX");
    surv1["remote"] = json!("r-ack-old");
    surv1["categories"] = json!([]);
    s.ingest(&acct, "z-surv1", surv1, &[]).unwrap();
    s.bind_remote(&acct, "r-ack-old", "z-surv1").unwrap();
    s.mail_action(&acct, "z-surv1", json!({"type":"move","value":"Archive"})).unwrap();
    let k1 = s.pending(&acct).unwrap().pop().unwrap().0;

    assert!(s.ack_with_folder(&acct, "z-surv1", &k1, "r-ack-new", None).unwrap());
    assert!(s.record(&acct, "Mail", "a-dup1").is_err());
    let cats1 = crate::categories::names_of(&s.record(&acct, "Mail", "z-surv1").unwrap());
    assert!(cats1.iter().any(|c| c == long_cat), "ack_with_folder must preserve long local-only category: {cats1:?}");
    assert!(cats1.iter().any(|c| c == "FolderLocal"), "ack_with_folder must preserve folder-local category: {cats1:?}");
    assert_eq!(
        s.search_mail(&acct, &Scope::Label(long_cat.into()), &crate::search::parse("").unwrap(), 0, &|| false)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        vec!["z-surv1".to_owned()]
    );

    // Part B: settle transfers retired duplicate's local-only categories to survivor.
    let mut dup2 = mail("Dup settle");
    dup2["folder"] = json!("INBOX");
    dup2["remote"] = json!("r-settle-new");
    dup2["categories"] = json!([]);
    s.ingest(&acct, "a-dup2", dup2, &[]).unwrap();
    s.bind_remote(&acct, "r-settle-new", "a-dup2").unwrap();
    s.mail_action(&acct, "a-dup2", json!({"type":"categorize","value":long_cat})).unwrap();
    assert!(s.pending(&acct).unwrap().is_empty());

    let mut surv2 = mail("Surv settle");
    surv2["folder"] = json!("INBOX");
    surv2["remote"] = json!("r-settle-old");
    surv2["categories"] = json!([]);
    s.ingest(&acct, "z-surv2", surv2, &[]).unwrap();
    s.bind_remote(&acct, "r-settle-old", "z-surv2").unwrap();
    s.recheck(&acct, "z-surv2").unwrap();

    assert!(s
        .settle(
            &acct,
            "z-surv2",
            &json!({"remote":"r-settle-new","folder":"INBOX","isRead":true,"flagged":false,"categories":[]}),
        )
        .unwrap());
    assert!(s.record(&acct, "Mail", "a-dup2").is_err());
    let cats2 = crate::categories::names_of(&s.record(&acct, "Mail", "z-surv2").unwrap());
    assert!(cats2.iter().any(|c| c == long_cat), "settle must preserve long local-only category: {cats2:?}");
    let label_ids: Vec<_> = s
        .search_mail(&acct, &Scope::Label(long_cat.into()), &crate::search::parse("").unwrap(), 0, &|| false)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert!(label_ids.contains(&"z-surv2".to_owned()));
}

#[test]
fn literal_snoozed_category_not_treated_as_timed_in_source_gone_and_coalesce_move() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s
        .connect_account(json!({
            "provider":"outlook","email":"catsnooze@outlook.com","homeId":"u.t",
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"archive-id","name":"Archive","role":"archive"},
                {"id":"junk-id","name":"Junk","role":"junk"}
            ]
        }))
        .unwrap();

    // Case 1: coalesce_move must NOT treat `categorize "@snoozed"` as a timed barrier.
    let mut m1 = mail("Coalesce");
    m1["folder"] = json!("inbox-id");
    m1["remote"] = json!("r1");
    s.ingest(&acct, "m1", m1, &[]).unwrap();
    s.mail_action(&acct, "m1", json!({"type":"move","value":"junk-id"})).unwrap();
    s.mail_action(&acct, "m1", json!({"type":"categorize","value":"@snoozed"})).unwrap();
    s.mail_action(&acct, "m1", json!({"type":"move","value":"archive-id"})).unwrap();
    let pending1 = s.pending(&acct).unwrap();
    assert_eq!(pending1.len(), 3);
    assert!(
        s.coalesce_move(&acct, "m1", &pending1[0].0).unwrap(),
        "categorize @snoozed must not block coalescing earlier move with later move"
    );
    assert_eq!(s.pending(&acct).unwrap().len(), 2);

    // Case 2: source_gone must preserve `categorize "@snoozed"` as a plain action, not drop it as timed.
    let mut m2 = mail("SourceGone");
    m2["folder"] = json!("inbox-id");
    m2["remote"] = json!("r2");
    s.ingest(&acct, "m2", m2, &[]).unwrap();
    s.mail_action(&acct, "m2", json!({"type":"snooze","value":"@snoozed","inbox":"inbox-id","at":1_800_000_100i64}))
        .unwrap();
    s.mail_action(&acct, "m2", json!({"type":"categorize","value":"@snoozed"})).unwrap();
    let pending2 = s.pending(&acct).unwrap();
    let snooze_key = pending2
        .iter()
        .find(|(_, j)| j["message"] == "m2" && j["action"]["type"] == "move")
        .unwrap()
        .0
        .clone();
    assert!(!s.source_gone(&acct, "m2", &snooze_key, &json!({"gone":true,"remote":"r2","folder":"archive-id","isRead":true})).unwrap());
    let left_m2: Vec<_> = s
        .pending(&acct)
        .unwrap()
        .into_iter()
        .filter(|(_, j)| j["message"] == "m2")
        .map(|(_, j)| j["action"].clone())
        .collect();
    assert_eq!(
        left_m2,
        vec![json!({"type":"categorize","value":"@snoozed"})],
        "source_gone must keep literal categorize @snoozed as a plain action"
    );
}

#[test]
fn deferred_ack_revalidates_when_duplicate_moves_to_new_uid_before_retry() {
    use crate::provider::fixtures::ImapState;
    use std::sync::{Arc, Mutex};

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;
    let imap_server = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        seen: true,
        relocate: true,
        drop_after_move: true,
        allow_keywords: true,
        ..Default::default()
    }));
    let (_tmp, store, acct, inv_id) = fixture_account(&imap_server);
    let cfg = store.config(&acct).unwrap();

    // Populate 64 extra UIDs in Folders/Snoozed and disconnect on oldest UID 1 so
    // Sync 1 imports newest UID 200 (duplicate B) in window 1 before end-of-folder prune runs.
    {
        let mut st = imap_server.lock().unwrap();
        st.extra.push((
            "Folders/Snoozed".into(),
            1,
            b"From: Extra <extra@example.test>\r\nSubject: Trigger\r\nMessage-ID: <trigger@example.test>\r\n\r\nTrigger"
                .to_vec(),
            crate::provider::fixtures::INVOICE_DATE.into(),
        ));
        for n in 0..63u32 {
            let body = format!(
                "From: Extra <extra@example.test>\r\nSubject: Pad {n}\r\nMessage-ID: <pad-{n}@example.test>\r\n\r\nPad"
            );
            st.extra.push((
                "Folders/Snoozed".into(),
                2 + n,
                body.into_bytes(),
                crate::provider::fixtures::INVOICE_DATE.into(),
            ));
        }
        st.next_move_uid = Some(200);
        st.disconnect_on_fetch_uid = Some(1);
    }

    jobs::run_at(&store, &acct, json!({"op":"snooze","id":inv_id,"at":wake_at}), now).unwrap();
    assert!(jobs::run_at(&store, &acct, json!({"op":"sync"}), now).is_err());
    assert!(store.rechecks(&acct).unwrap().is_empty());

    let snoozed_remote = r#"["Folders/Snoozed",99,200]"#;
    let archive_remote = r#"["Archive",99,20]"#;
    let dup_b = store.remote_id(&acct, snoozed_remote).unwrap().expect("duplicate B imported at UID 200");
    assert_ne!(dup_b, inv_id);
    let count_before = store.mail_ids(&acct).unwrap().len();

    {
        let mut st = imap_server.lock().unwrap();
        st.disconnect_on_fetch_uid = None;
        st.next_move_uid = Some(20);
    }
    // Move dirty duplicate B to Archive (UID 20) while survivor A only has the
    // timed snooze move queued (which resolves to UID 12 and defers on dirty B).
    store.mail_action(&acct, &dup_b, json!({"type":"move","value":"Archive"})).unwrap();

    // Drain: A's timed move resolves to UID 12 (defers on dirty B), B moves to
    // Archive UID 20 freeing UID 12; deferred retry must revalidate placement
    // instead of binding stale UID 12, leaving a single record bound to Archive UID 20.
    jobs::drain(&store, &acct, &cfg).unwrap();

    assert!(store.pending(&acct).unwrap().is_empty());
    assert!(store.rechecks(&acct).unwrap().is_empty());
    assert_eq!(
        store.mail_ids(&acct).unwrap().len(),
        count_before - 1,
        "only one record must survive after duplicate retirement"
    );
    assert!(store.record(&acct, "Mail", &dup_b).is_err(), "duplicate B must be retired");
    assert_eq!(
        store.remote_id(&acct, archive_remote).unwrap(),
        Some(inv_id.clone()),
        "survivor must be bound to Archive UID 20"
    );
    assert_eq!(
        store.remote_id(&acct, snoozed_remote).unwrap(),
        None,
        "stale UID 12 must not remain bound"
    );
    let rec = store.record(&acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&rec, "/folder"), "Archive");
    assert_eq!(val(&rec, "/remote"), archive_remote);
    assert!(rec.get("wakeAt").is_none());

    // A later change on the surviving record targets Archive UID 20 directly.
    store.mail_action(&acct, &inv_id, json!({"type":"mark unread"})).unwrap();
    jobs::drain(&store, &acct, &cfg).unwrap();
    assert!(!imap_server.lock().unwrap().seen, "later mark-unread must target Archive UID 20");
}

#[test]
fn refused_uncategorize_followed_by_queued_categorize_reconciles_without_drift() {
    use crate::store::Scope;
    use std::sync::{Arc, Mutex};

    let server_cats = Arc::new(Mutex::new(vec!["Work".to_owned()]));
    let server_cats_http = server_cats.clone();
    let (url, _) = graph_fixture(move |method, path, _, body, _| match (method, path) {
        ("GET", "/v1.0/me/messages/m1") => {
            let cats = server_cats_http.lock().unwrap().clone();
            (
                200,
                json!({
                    "id": "m1",
                    "parentFolderId": "Inbox",
                    "isRead": false,
                    "flag": {"flagStatus": "notFlagged"},
                    "categories": cats,
                    "inferenceClassification": "focused"
                }),
            )
        }
        ("PATCH", "/v1.0/me/messages/m1") if body.get("categories").is_some() => {
            let next = crate::categories::names_of(&body);
            if !next.iter().any(|c| crate::categories::same_name(c, "Work")) {
                return graph_error(403, "ErrorAccessDenied");
            }
            *server_cats_http.lock().unwrap() = next.clone();
            (200, json!({"id": "m1", "categories": next}))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });

    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    let config = s.config(&a).unwrap();
    s.merge_remote(&a, "m1", &json!({"folder":"Inbox","categories":["Work"],"subject":"Cats"}), &[])
        .unwrap();
    let mid = s.remote_id(&a, "m1").unwrap().unwrap();

    // Queue uncategorize(Work) then categorize(Personal); Graph refuses removing Work (403).
    s.mail_action(&a, &mid, json!({"type":"uncategorize","value":"Work"})).unwrap();
    s.mail_action(&a, &mid, json!({"type":"categorize","value":"Personal"})).unwrap();

    // Drain end to end with NO correcting delta sync.
    let err = jobs::drain(&s, &a, &config).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");
    assert!(s.pending(&a).unwrap().is_empty());
    assert!(s.rechecks(&a).unwrap().is_empty());

    assert_eq!(*server_cats.lock().unwrap(), vec!["Work".to_owned(), "Personal".to_owned()]);
    assert_eq!(
        s.record(&a, "Mail", &mid).unwrap()["categories"],
        json!(["Work", "Personal"]),
        "local categories must match server state without a correcting delta"
    );
    for label in ["Work", "Personal"] {
        let hits: Vec<_> = s
            .search_mail(&a, &Scope::Label(label.into()), &crate::search::parse("").unwrap(), 0, &|| false)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(hits, vec![mid.clone()], "label index must contain {label}");
    }

    // Local-only categories on IMAP are preserved when settle rebuilds from server + queued ops.
    let long_cat = "VeryLongLocalOnlyCategoryNameExceedingImapKeywordLimit0123456789ABCDEF";
    let imap_acct = s
        .connect_account(json!({
            "provider":"imap","email":"catlocal@example.test","host":"127.0.0.1","port":143,
            "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"}]
        }))
        .unwrap();
    let mut m_local = mail("Local cat");
    m_local["folder"] = json!("INBOX");
    m_local["remote"] = json!("r-local");
    m_local["categories"] = json!(["Work"]);
    s.ingest(&imap_acct, "m-local", m_local, &[]).unwrap();
    s.bind_remote(&imap_acct, "r-local", "m-local").unwrap();
    s.mail_action(&imap_acct, "m-local", json!({"type":"categorize","value":long_cat})).unwrap();
    s.mail_action(&imap_acct, "m-local", json!({"type":"categorize","value":"Personal"})).unwrap();
    s.recheck(&imap_acct, "m-local").unwrap();
    assert!(s
        .settle(
            &imap_acct,
            "m-local",
            &json!({"remote":"r-local","folder":"INBOX","isRead":false,"flagged":false,"categories":["Work"]}),
        )
        .unwrap());
    let rebuilt = crate::categories::names_of(&s.record(&imap_acct, "Mail", "m-local").unwrap());
    assert_eq!(rebuilt, vec!["Work", long_cat, "Personal"]);
}

#[test]
fn definitively_refused_timed_move_clears_attempted_checkpoint_on_graph_and_imap() {
    use crate::provider::fixtures::{http, ImapState};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;

    // --- Part A: Microsoft Graph 403 refusal on MOVE clears checkpoint; 503 keeps it ---
    let folder = Arc::new(Mutex::new("inbox-id".to_owned()));
    let folder_http = folder.clone();
    let is_read = Arc::new(Mutex::new(true));
    let read_http = is_read.clone();
    // 0 = normal, 403 = refuse wake move without executing, 503 = move server-side then fail ambiguously
    let move_mode = Arc::new(AtomicUsize::new(0));
    let move_mode_http = move_mode.clone();
    let patch_count = Arc::new(AtomicUsize::new(0));
    let patch_http = patch_count.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/messages/m1") => (
                200,
                json!({
                    "id": "m1",
                    "parentFolderId": *folder_http.lock().unwrap(),
                    "isRead": *read_http.lock().unwrap()
                })
                .to_string(),
            ),
            ("POST", "/v1.0/me/mailFolders/inbox-id/messages/m1/move") => {
                *folder_http.lock().unwrap() = "snoozed-id".into();
                (200, json!({"id":"m1","parentFolderId":"snoozed-id"}).to_string())
            }
            ("POST", "/v1.0/me/mailFolders/snoozed-id/messages/m1/move") => {
                match move_mode_http.load(Ordering::SeqCst) {
                    403 => (403, json!({"error":{"code":"ErrorAccessDenied"}}).to_string()),
                    503 => {
                        *folder_http.lock().unwrap() = "inbox-id".into();
                        (503, json!({"error":{"code":"ServiceUnavailable"}}).to_string())
                    }
                    _ => {
                        *folder_http.lock().unwrap() = "inbox-id".into();
                        (200, json!({"id":"m1","parentFolderId":"inbox-id"}).to_string())
                    }
                }
            }
            ("PATCH", "/v1.0/me/mailFolders/inbox-id/messages/m1") => {
                patch_http.fetch_add(1, Ordering::Relaxed);
                *read_http.lock().unwrap() = false;
                (200, json!({"id":"m1"}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let ms = s
        .connect_account(json!({
            "provider":"outlook","email":"refusemove@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"snoozed-id","name":"Snoozed","role":"custom"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    let ms_cfg = s.config(&ms).unwrap();
    s.merge_remote(&ms, "m1", &json!({"folder":"inbox-id","subject":"Wake","isRead":true}), &[])
        .unwrap();
    let mid = s.remote_id(&ms, "m1").unwrap().unwrap();

    // Snooze cleanly.
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at}), now).unwrap();
    jobs::flush_moves_at(&s, &ms, now.timestamp()).unwrap();
    assert_eq!(*folder.lock().unwrap(), "snoozed-id");

    // Wake: preflight passes -> checkpoint persists -> Graph refuses MOVE with 403 -> checkpoint MUST clear.
    move_mode.store(403, Ordering::SeqCst);
    s.mail_action(&ms, &mid, json!({"type":"wake","inbox":"inbox-id","at":wake_at,"now":wake_at + 1}))
        .unwrap();
    assert!(jobs::drain(&s, &ms, &ms_cfg).is_err(), "403 MOVE must fail");
    let pending = s.pending(&ms).unwrap();
    assert_eq!(pending.len(), 2);
    assert_ne!(
        pending[0].1["attempted"], true,
        "definitive Graph 403 refusal on MOVE must clear attempted checkpoint"
    );

    // User manually returns the read message to Inbox -> retry must NOT treat as lost ack or mark unread.
    *folder.lock().unwrap() = "inbox-id".into();
    *is_read.lock().unwrap() = true;
    move_mode.store(0, Ordering::SeqCst);
    jobs::drain(&s, &ms, &ms_cfg).unwrap();
    assert_eq!(patch_count.load(Ordering::Relaxed), 0, "must NOT mark unread after 403 MOVE + manual return");
    assert!(*is_read.lock().unwrap());
    assert!(s.pending(&ms).unwrap().is_empty());
    let rec = s.record(&ms, "Mail", &mid).unwrap();
    assert_eq!(val(&rec, "/folder"), "inbox-id");
    assert_eq!(rec["isRead"], true);
    assert!(rec.get("wokeAt").is_none());

    // Ambiguous Graph 503 on MOVE must KEEP the checkpoint so lost-ack recovery still works.
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at + 500}), now + chrono::Duration::seconds(200))
        .unwrap();
    jobs::flush_moves_at(&s, &ms, now.timestamp() + 200).unwrap();
    assert_eq!(*folder.lock().unwrap(), "snoozed-id");
    move_mode.store(503, Ordering::SeqCst);
    s.mail_action(&ms, &mid, json!({"type":"wake","inbox":"inbox-id","at":wake_at + 500,"now":wake_at + 501}))
        .unwrap();
    assert!(jobs::drain(&s, &ms, &ms_cfg).is_err(), "503 MOVE must fail");
    let pending503 = s.pending(&ms).unwrap();
    assert_eq!(pending503.len(), 2);
    assert_eq!(
        pending503[0].1["attempted"], true,
        "ambiguous Graph 503 on MOVE must keep attempted checkpoint"
    );
    move_mode.store(0, Ordering::SeqCst);
    jobs::drain(&s, &ms, &ms_cfg).unwrap();
    assert_eq!(patch_count.load(Ordering::Relaxed), 1, "lost-ack recovery must run mark unread after ambiguous 503");
    assert!(!*is_read.lock().unwrap());

    // --- Part B: IMAP NO answer to UID MOVE clears checkpoint ---
    let imap_server = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        seen: true,
        relocate: true,
        ..Default::default()
    }));
    let (_tmp2, store2, imap_acct, inv_id) = fixture_account(&imap_server);
    let imap_cfg = store2.config(&imap_acct).unwrap();

    jobs::run_at(&store2, &imap_acct, json!({"op":"snooze","id":inv_id,"at":wake_at}), now).unwrap();
    jobs::flush_moves_at(&store2, &imap_acct, now.timestamp()).unwrap();
    assert_eq!(imap_server.lock().unwrap().elsewhere.as_deref(), Some("Folders/Snoozed"));

    // Preflight SELECT + FETCH pass -> checkpoint persists -> UID MOVE answers NO -> checkpoint MUST clear.
    imap_server.lock().unwrap().move_replies.push_back("NO [NOPERM] Move refused".into());
    store2
        .mail_action(
            &imap_acct,
            &inv_id,
            json!({"type":"wake","inbox":"INBOX","at":wake_at,"now":wake_at + 1}),
        )
        .unwrap();
    assert!(jobs::drain(&store2, &imap_acct, &imap_cfg).is_err(), "IMAP NO to UID MOVE must fail");
    let ipending = store2.pending(&imap_acct).unwrap();
    assert_eq!(ipending.len(), 2);
    assert_ne!(
        ipending[0].1["attempted"], true,
        "definitive IMAP NO on UID MOVE must clear attempted checkpoint"
    );

    // User manually returns read message to INBOX -> retry must NOT mark unread.
    {
        let mut st = imap_server.lock().unwrap();
        st.elsewhere = None;
        st.gone = true;
        st.seen = true;
    }
    jobs::drain(&store2, &imap_acct, &imap_cfg).unwrap();
    assert!(imap_server.lock().unwrap().seen, "IMAP wake must NOT mark unread after NO on UID MOVE + manual return");
    assert!(store2.pending(&imap_acct).unwrap().is_empty());
    let irec = store2.record(&imap_acct, "Mail", &inv_id).unwrap();
    assert_eq!(val(&irec, "/folder"), "INBOX");
    assert_eq!(irec["isRead"], true);
    assert!(irec.get("wokeAt").is_none());
}

#[test]
fn ack_with_folder_fences_local_category_transfer_against_active_rename() {
    use crate::store::{CategoryRenameMigration, Scope};

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s
        .connect_account(json!({
            "provider":"imap","email":"ackrename@example.test","host":"127.0.0.1","port":143,
            "folders":[
                {"id":"INBOX","name":"INBOX","role":"inbox"},
                {"id":"Archive","name":"Archive","role":"archive"}
            ]
        }))
        .unwrap();
    // Archive stores categories locally only (`keywords: false`) so retiring a
    // duplicate in Archive transfers `"Old"` onto the survivor via ack_with_folder.
    s.set_cursor(&acct, "Archive", &json!({"validity":99,"keywords":false})).unwrap();
    let created = s.create_category(&acct, "Old", "preset0", None).unwrap();

    // Anchor message (2026-12-10) will be migrated in batch 1, advancing the cursor
    // past survivor's label-index position (2026-12-11 sorts BEFORE 2026-12-10).
    let mut anchor = mail("Anchor");
    anchor["folder"] = json!("INBOX");
    anchor["remote"] = json!("r-anchor");
    anchor["receivedDateTime"] = json!("2026-12-10T10:00:00Z");
    anchor["categories"] = json!(["Old"]);
    s.ingest(&acct, "m-anchor", anchor, &[]).unwrap();

    // Clean duplicate in Archive (2026-12-09 sorts AFTER the batch-1 cursor) still has "Old".
    let mut dup = mail("Dup behind rename");
    dup["folder"] = json!("Archive");
    dup["remote"] = json!("r-new");
    dup["receivedDateTime"] = json!("2026-12-09T10:00:00Z");
    dup["categories"] = json!(["Old"]);
    s.ingest(&acct, "a-dup", dup, &[]).unwrap();
    s.bind_remote(&acct, "r-new", "a-dup").unwrap();

    // Survivor (2026-12-11 sorts BEFORE the batch-1 cursor) moves into Archive.
    let mut surv = mail("Survivor");
    surv["folder"] = json!("INBOX");
    surv["remote"] = json!("r-old");
    surv["receivedDateTime"] = json!("2026-12-11T10:00:00Z");
    surv["categories"] = json!([]);
    s.ingest(&acct, "z-surv", surv, &[]).unwrap();
    s.bind_remote(&acct, "r-old", "z-surv").unwrap();
    s.mail_action(&acct, "z-surv", json!({"type":"move","value":"Archive"})).unwrap();
    let k = s.pending(&acct).unwrap().pop().unwrap().0;

    // Start rename Old -> New and advance exactly 1 batch (migrates m-anchor only).
    let mut migration = CategoryRenameMigration {
        old_id: created.id,
        old_name: "Old".into(),
        new_name: "New".into(),
        color: "preset0".into(),
        new_id: None,
        delete_attempted: false,
        restoring: false,
        remote_attempted: false,
        remote_created: false,
        remote_deleted: false,
        master_updated: false,
        messages_done: false,
        events_done: false,
        affected_messages: 0,
        cursor: None,
    };
    s.apply_rename_master_step(&acct, &mut migration).unwrap();
    assert!(!s.apply_rename_batches(&acct, &mut migration, 1, 1).unwrap());
    assert!(migration.cursor.is_some(), "batch 1 must leave an active cursor");

    // Retire a-dup via ack_with_folder while the rename is paused behind z-surv's sort key.
    assert!(s.ack_with_folder(&acct, "z-surv", &k, "r-new", None).unwrap());
    assert!(s.record(&acct, "Mail", "a-dup").is_err(), "duplicate must be retired");

    // Finish the remaining rename batches.
    assert!(s.apply_rename_batches(&acct, &mut migration, 1, usize::MAX).unwrap());

    // Survivor must end with "New", zero stale "Old" label index entries, and
    // dirty count must match the remaining queued ops (including rename ops).
    assert_eq!(
        s.record(&acct, "Mail", "z-surv").unwrap()["categories"],
        json!(["New"]),
        "survivor must end with the renamed category"
    );
    assert!(
        s.search_mail(&acct, &Scope::Label("Old".into()), &crate::search::parse("").unwrap(), 0, &|| false)
            .unwrap()
            .is_empty(),
        "no stale label index entry for Old may remain"
    );
    let new_hits: Vec<_> = s
        .search_mail(&acct, &Scope::Label("New".into()), &crate::search::parse("").unwrap(), 0, &|| false)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert!(new_hits.contains(&"z-surv".to_owned()), "survivor must be indexed under New: {new_hits:?}");
    let queued = s.queued_actions(&acct, "z-surv").unwrap();
    assert_eq!(queued.len(), 2, "rename_synced_item must queue uncategorize(Old) + categorize(New): {queued:?}");
    assert_eq!(
        s.queue_count(&acct, "z-surv").unwrap(),
        queued.len() as u64,
        "dirty count must be recomputed after flush_batch_ctx"
    );
}

#[test]
fn stalled_provider_worker_hits_ipc_deadline_and_restarts_cleanly() {
    use crate::provider::fixtures::http;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };

    let stall = Arc::new(AtomicBool::new(true));
    let stall_http = stall.clone();
    let patch_calls = Arc::new(AtomicUsize::new(0));
    let patch_http = patch_calls.clone();
    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("PATCH", "/v1.0/me/messages/m1") => {
                patch_http.fetch_add(1, Ordering::SeqCst);
                if stall_http.load(Ordering::SeqCst) {
                    // Stall well past the test IPC deadline (300ms) so Transport::read times out.
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                }
                (200, json!({"id":"m1"}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s
        .connect_account(json!({
            "provider":"outlook","email":"stall@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url,"ipcTimeoutMs":300}
        }))
        .unwrap();
    let mut cfg = s.config(&acct).unwrap();
    s.merge_remote(&acct, "m1", &json!({"folder":"inbox-id","subject":"Stall","isRead":false}), &[])
        .unwrap();
    let mid = s.remote_id(&acct, "m1").unwrap().unwrap();
    s.mail_action(&acct, &mid, json!({"type":"flag"})).unwrap();

    // First drain: worker stalls -> IPC read hits deadline promptly, fails as
    // retryable, keeps the change queued, and drops the stalled worker.
    let started = std::time::Instant::now();
    let err = jobs::drain(&s, &acct, &cfg).unwrap_err().to_string();
    assert!(
        err.contains("too long"),
        "expected IPC deadline timeout error, got: {err}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_millis(1200),
        "IPC deadline must return promptly without waiting for stalled worker: {:?}",
        started.elapsed()
    );
    assert_eq!(s.pending(&acct).unwrap().len(), 1, "stalled op must stay queued for retry");

    // Second drain: server responds normally -> fresh worker starts and drains cleanly.
    stall.store(false, Ordering::SeqCst);
    cfg["testEnv"]["ipcTimeoutMs"] = json!(5000);
    jobs::drain(&s, &acct, &cfg).unwrap();
    assert!(s.pending(&acct).unwrap().is_empty());
    assert!(patch_calls.load(Ordering::SeqCst) >= 2, "restarted worker must replay the queued op");
}

#[test]
fn concurrent_merge_remove_ack_and_settle_share_unified_lock_order_without_deadlock() {
    use std::sync::{Arc, Barrier};

    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = s
        .connect_account(json!({
            "provider":"imap","email":"lockorder@example.test","host":"127.0.0.1","port":143,
            "folders":[
                {"id":"INBOX","name":"INBOX","role":"inbox"},
                {"id":"Archive","name":"Archive","role":"archive"}
            ]
        }))
        .unwrap();

    // Seed messages that will concurrently undergo merge_remote, remove_remote,
    // ack_with_folder (rebind), and settle on overlapping remote keys.
    let mut ids = vec![];
    for i in 0..16u32 {
        let remote = format!("r-{i}");
        s.merge_remote(
            &acct,
            &remote,
            &json!({
                "folder": "INBOX",
                "subject": format!("Msg {i}"),
                "isRead": false,
                "from": {"emailAddress": {"address": "a@example.test"}},
                "receivedDateTime": format!("2026-12-10T10:{i:02}:00Z"),
            }),
            &[],
        )
        .unwrap();
        let id = s.remote_id(&acct, &remote).unwrap().unwrap();
        ids.push((id, remote));
    }

    let barrier = Arc::new(Barrier::new(4));
    let merges_ok = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let removes_ok = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let acks_applied = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let acks_skipped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let settles_applied = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let settles_skipped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut handles = vec![];

    // Thread 1: repeatedly merges updates onto the same remotes.
    {
        let s = s.clone();
        let acct = acct.clone();
        let barrier = barrier.clone();
        let ids = ids.clone();
        let merges_ok = merges_ok.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for round in 0..8 {
                for (i, (_, remote)) in ids.iter().enumerate() {
                    match s.merge_remote(
                        &acct,
                        remote,
                        &json!({
                            "folder": "INBOX",
                            "subject": format!("Msg {i} r{round}"),
                            "isRead": round % 2 == 0,
                            "flagged": false,
                            "categories": [],
                        }),
                        &[],
                    ) {
                        Ok(()) => {
                            merges_ok.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        Err(e)
                            if e.to_string()
                                == "Message remote ownership changed repeatedly during sync." => {}
                        Err(e) => panic!("unexpected merge_remote failure: {e}"),
                    }
                }
            }
        }));
    }

    // Thread 2: repeatedly runs remove_remote on even remotes.
    {
        let s = s.clone();
        let acct = acct.clone();
        let barrier = barrier.clone();
        let ids = ids.clone();
        let removes_ok = removes_ok.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for _ in 0..8 {
                for (i, (_, remote)) in ids.iter().enumerate() {
                    if i % 2 == 0 {
                        match s.remove_remote(&acct, "INBOX", remote) {
                            Ok(()) => {
                                removes_ok.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            }
                            Err(e)
                                if e.to_string()
                                    == "Message remote ownership changed repeatedly during removal." => {}
                            Err(e) => panic!("unexpected remove_remote failure: {e}"),
                        }
                    }
                }
            }
        }));
    }

    // Thread 3: queues and acks remote rebinds via ack_with_folder.
    {
        let s = s.clone();
        let acct = acct.clone();
        let barrier = barrier.clone();
        let ids = ids.clone();
        let acks_applied = acks_applied.clone();
        let acks_skipped = acks_skipped.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for round in 0..8 {
                for (i, (id, remote)) in ids.iter().enumerate() {
                    match s.mail_action(&acct, id, json!({"type":"flag"})) {
                        Ok(()) => {
                            let pending = s.pending(&acct).expect("pending scan must succeed");
                            if let Some((k, _)) = pending.into_iter().find(|(_, j)| j["message"] == *id) {
                                let next_remote = if round % 2 == 0 {
                                    format!("r-rebound-{i}-{round}")
                                } else {
                                    remote.clone()
                                };
                                match s.ack_with_folder(&acct, id, &k, &next_remote, None) {
                                    Ok(true) => {
                                        acks_applied.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    Ok(false) => {
                                        acks_skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    Err(e)
                                        if e.to_string()
                                            == "Message remote ownership changed repeatedly during acknowledgement." => {}
                                    Err(e) => panic!("unexpected ack_with_folder failure: {e}"),
                                }
                            }
                        }
                        Err(e) if e.to_string() == "Message not found" => {}
                        Err(e) => panic!("unexpected mail_action failure: {e}"),
                    }
                }
            }
        }));
    }

    // Thread 4: marks recheck and settles messages onto the overlapping remotes.
    {
        let s = s.clone();
        let acct = acct.clone();
        let barrier = barrier.clone();
        let ids = ids.clone();
        let settles_applied = settles_applied.clone();
        let settles_skipped = settles_skipped.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for round in 0..8 {
                for (id, remote) in &ids {
                    s.recheck(&acct, id).expect("recheck must succeed");
                    match s.settle(
                        &acct,
                        id,
                        &json!({
                            "remote": remote,
                            "folder": "INBOX",
                            "isRead": round % 2 == 1,
                            "flagged": false,
                            "categories": [],
                        }),
                    ) {
                        Ok(true) => {
                            settles_applied.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        Ok(false) => {
                            settles_skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        Err(e) => panic!("unexpected settle failure: {e}"),
                    }
                }
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }
    assert!(merges_ok.load(std::sync::atomic::Ordering::Relaxed) > 0, "merges must make progress");
    assert!(removes_ok.load(std::sync::atomic::Ordering::Relaxed) > 0, "removes must make progress");
    let acks_done = acks_applied.load(std::sync::atomic::Ordering::Relaxed);
    let _acks_noop = acks_skipped.load(std::sync::atomic::Ordering::Relaxed);
    assert!(acks_done > 0, "acks must actually apply (Ok(true)), not just return Ok(false)");
    let settles_done = settles_applied.load(std::sync::atomic::Ordering::Relaxed);
    let _settles_noop = settles_skipped.load(std::sync::atomic::Ordering::Relaxed);
    assert!(settles_done > 0, "settles must actually apply (Ok(true)), not just return Ok(false)");
    assert_eq!(
        s.deadlocks.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "unified record(Mail) -> remote lock order must produce zero RocksDB deadlocks"
    );
}

#[test]
fn imap_move_partial_success_and_ambiguous_no_keep_attempted_checkpoint() {
    use crate::provider::fixtures::ImapState;
    use std::sync::{Arc, Mutex};

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;

    // Case A (RFC 6851 §3.3 partial success): UID MOVE relocates the message, emits
    // untagged COPYUID, and then returns tagged NO (even with [NOPERM]).
    // Checkpoint MUST survive so the next drain recovers via locate_timed, marks unread,
    // and never issues a duplicate UID MOVE.
    let imap_server = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        seen: true,
        relocate: true,
        ..Default::default()
    }));
    let (_tmp, store, acct, inv_id) = fixture_account(&imap_server);
    let cfg = store.config(&acct).unwrap();

    jobs::run_at(&store, &acct, json!({"op":"snooze","id":inv_id,"at":wake_at}), now).unwrap();
    jobs::flush_moves_at(&store, &acct, now.timestamp()).unwrap();
    assert_eq!(imap_server.lock().unwrap().elsewhere.as_deref(), Some("Folders/Snoozed"));
    assert_eq!(imap_server.lock().unwrap().moves.len(), 1);

    {
        let mut st = imap_server.lock().unwrap();
        st.move_partial.push_back((true, vec![])); // relocates + emits * OK [COPYUID 42 12 7] moved
        st.move_replies.push_back("NO [NOPERM] Partial move failure".into());
    }
    store
        .mail_action(
            &acct,
            &inv_id,
            json!({"type":"wake","inbox":"INBOX","at":wake_at,"now":wake_at + 1}),
        )
        .unwrap();
    assert!(jobs::drain(&store, &acct, &cfg).is_err(), "partial-success NO must return error");
    let pending = store.pending(&acct).unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(
        pending[0].1["attempted"], true,
        "COPYUID before tagged NO is execution evidence and must keep attempted checkpoint"
    );
    assert_eq!(imap_server.lock().unwrap().moves.len(), 2);

    // Next drain recovers the lost ack without issuing a duplicate UID MOVE and marks unread.
    jobs::drain(&store, &acct, &cfg).unwrap();
    assert_eq!(
        imap_server.lock().unwrap().moves.len(),
        2,
        "lost-ack recovery must NOT issue a duplicate UID MOVE"
    );
    assert!(
        !imap_server.lock().unwrap().seen,
        "lost-ack recovery after COPYUID+NO must complete wake and mark unread"
    );
    assert!(store.pending(&acct).unwrap().is_empty());

    // Case B: Plain NO, ambiguous/non-refusal codes (SERVERBUG, CLIENTBUG, OVERQUOTA,
    // READ-ONLY, TOOBIG, UNAVAILABLE, INUSE), EXPUNGE+NO[NOPERM], and
    // VANISHED <uid>+NO[NOPERM] all keep the attempted checkpoint.
    // Only BAD and RFC-defined non-execution codes (TRYCREATE, NONEXISTENT, NOPERM,
    // CANNOT) without execution evidence for our UID clear it.
    let cases: &[(&str, Vec<String>, bool)] = &[
        ("NO Temporary failure", vec![], true),
        ("NO [SERVERBUG] Internal error", vec![], true),
        ("NO [CLIENTBUG] Client problem", vec![], true),
        ("NO [OVERQUOTA] Over quota", vec![], true),
        ("NO [READ-ONLY] Mailbox read-only", vec![], true),
        ("NO [TOOBIG] Message too big", vec![], true),
        ("NO [UNAVAILABLE] Try later", vec![], true),
        ("NO [INUSE] Mailbox in use", vec![], true),
        ("NO [NOPERM] Denied after expunge", vec!["* 1 EXPUNGE".into()], true),
        ("NO [NOPERM] Denied after vanished self", vec!["* VANISHED 10:15".into()], true),
        ("BAD Invalid arguments", vec![], false),
        ("NO [TRYCREATE] No such mailbox", vec![], false),
        ("NO [NONEXISTENT] Mailbox does not exist", vec![], false),
        ("NO [CANNOT] Move violates server invariant", vec![], false),
        ("NO [NOPERM] Denied with unrelated vanished", vec!["* VANISHED 99".into()], false),
    ];
    for (idx, (reply, untagged, expect_kept)) in cases.iter().enumerate() {
        let srv = Arc::new(Mutex::new(ImapState {
            snoozed_folder: true,
            seen: true,
            relocate: true,
            ..Default::default()
        }));
        let (_t, st_db, ac, mid) = fixture_account(&srv);
        let c = st_db.config(&ac).unwrap();
        let t0 = now + chrono::Duration::seconds(idx as i64 * 10);
        let w = wake_at + idx as i64 * 10;
        jobs::run_at(&st_db, &ac, json!({"op":"snooze","id":mid,"at":w}), t0).unwrap();
        jobs::flush_moves_at(&st_db, &ac, t0.timestamp()).unwrap();
        {
            let mut st = srv.lock().unwrap();
            st.move_partial.push_back((false, untagged.clone()));
            st.move_replies.push_back((*reply).to_owned());
        }
        st_db
            .mail_action(&ac, &mid, json!({"type":"wake","inbox":"INBOX","at":w,"now":w + 1}))
            .unwrap();
        assert!(jobs::drain(&st_db, &ac, &c).is_err(), "case {reply} must fail");
        let p = st_db.pending(&ac).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(
            p[0].1["attempted"] == true,
            *expect_kept,
            "case `{reply}` with untagged {untagged:?}: attempted kept={}",
            p[0].1["attempted"]
        );
    }
}

fn folder_fixture(s: &Store, a: &str) {
    s.save_config(a,&json!({"id":a,"provider":if a=="sample"{"sample"}else{"imap"},"folders":[
 {"id":"Inbox","name":"Same","role":"inbox"},{"id":"Inbox/Sub","name":"Same","role":""},
 {"id":"Trash","name":"Deleted Items","role":"trash","verified":true},{"id":"foo","name":"Spam","role":"spam"},
 {"id":"Labels/X","name":"Labels/X","role":"label"}]})).unwrap();
}
fn folder_body(s: &Store, a: &str, folder: &str) -> Value {
    let v = s.folder_snapshot(a).unwrap();
    json!({"incarnation":v["incarnation"],"revision":v["revision"],"folder":format!("provider:{folder}"),"offline":true})
}
fn folder_op(s: &Store, a: &str, op: &str, b: &Value) -> Value {
    jobs::execute(s, a, json!({"op":op,"body":b})).unwrap()
}
#[test]
fn folder_layout_roundtrip_and_revision_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    for a in ["a", "b"] {
        folder_fixture(&s, a);
    }
    let stale = folder_body(&s, "a", "Inbox");
    let edit = |id: &str, section: &str, action: &str| {
        let mut b = folder_body(&s, "a", id);
        b["action"] = json!(action);
        b["section"] = json!(section);
        folder_op(&s, "a", "folder-layout", &b)["layout"].clone()
    };
    edit("Inbox", "folders", "pin");
    edit("Inbox", "folders", "pin");
    let l = edit("Inbox/Sub", "folders", "pin");
    assert_eq!(l["favorites"], json!(["provider:Inbox", "provider:Inbox/Sub"]));
    assert_eq!(
        edit("Inbox", "favorites", "down")["favoriteOrder"][0],
        "provider:Inbox/Sub"
    );
    assert!(edit("Inbox", "favorites", "reset")["favoriteOrder"].is_null());
    edit("Inbox", "favorites", "unpin");
    assert_eq!(edit("Inbox", "folders", "pin")["favorites"][1], "provider:Inbox");
    assert_eq!(edit("Inbox", "folders", "down")["folderOrder"][0], "local:@star");
    assert!(edit("Inbox", "folders", "up")["folderOrder"].is_null());
    edit("Inbox", "folders", "down");
    assert!(edit("Inbox", "folders", "reset")["folderOrder"].is_null());
    assert!(jobs::execute(&s, "a", json!({"op":"folder-layout","body":stale})).is_err());
    assert_eq!(
        s.folder_snapshot("b").unwrap()["layout"]["favorites"],
        json!([])
    );
    let config = s.config("a").unwrap();
    edit("Trash", "folders", "pin");
    s.change_folders(
        "a",
        Some(&json!([{"id":"Inbox/Sub"},{"id":"Trash","role":"trash"}])),
        None,
    )
    .unwrap();
    assert_eq!(
        edit("Inbox/Sub", "favorites", "down")["favoriteOrder"],
        json!(["provider:Trash", "provider:Inbox/Sub"])
    );
    assert!(edit("Inbox/Sub", "favorites", "up")["favoriteOrder"].is_null());
    s.change_folders("a", Some(&json!([])), None).unwrap();
    assert_eq!(
        s.folder_snapshot("a").unwrap()["layout"]["favorites"],
        json!([])
    );
    s.change_folders("a", Some(&config["folders"]), None)
        .unwrap();
    assert_eq!(
        s.folder_snapshot("a").unwrap()["layout"]["favorites"][1],
        "provider:Inbox"
    );
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(
        s.folder_snapshot("a").unwrap()["layout"]["favorites"][1],
        "provider:Inbox"
    );
    s.remove_account("a").unwrap();
    assert_eq!(s.all_keys_for_account("a"), 0);
    folder_fixture(&s, "a");
    assert_ne!(
        s.folder_snapshot("a").unwrap()["incarnation"],
        stale["incarnation"]
    );
}
#[test]
fn folder_frozen_sample_skips_new_edits_and_preserves_children() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    folder_fixture(&s, "sample");
    let a = "sample";
    s.ingest_many(
        a,
        (0..140)
            .map(|i| {
                let mut m = mail("Thread");
                m["inferenceClassification"] = json!(if i % 2 == 0 { "focused" } else { "other" });
                (format!("{i:03}"), m)
            })
            .collect(),
    )
    .unwrap();
    let mut child = mail("Child");
    child["folder"] = json!("Inbox/Sub");
    s.ingest(a, "sub", child, &[]).unwrap();
    let mut j = folder_op(&s, a, "folder-check", &folder_body(&s, a, "Inbox"));
    assert_eq!(j["phase"], "confirm");
    assert_eq!(j["total"], 140);
    assert_eq!(j["mode"], "move");
    s.ingest(a, "new", mail("Arrival"), &[]).unwrap();
    for action in ["mark read", "mark unread"] {
        s.mail_action(a, "000", json!({"type":action})).unwrap();
    }
    j = folder_op(&s, a, "folder-confirm", &j);
    while j["more"] == true {
        let prev = j["committed"].as_u64().unwrap();
        j = folder_op(&s, a, "folder-step", &j);
        assert!(j["committed"].as_u64().unwrap() - prev <= 64);
    }
    assert_eq!(j["skipped"], 1);
    assert_eq!(j["acknowledged"], 139);
    for id in ["new", "000"] {
        assert_eq!(s.record(a, "Mail", id).unwrap()["folder"], "Inbox");
    }
    assert_eq!(s.record(a, "Mail", "sub").unwrap()["folder"], "Inbox/Sub");
    let mut read = folder_op(&s, a, "folder-mark-read", &folder_body(&s, a, "Inbox"));
    assert_eq!(read["total"], 2);
    read = folder_op(&s, a, "folder-step", &read);
    assert_eq!(read["phase"], "complete");
    assert_eq!(s.inbox_unread_counts(a, "Inbox").unwrap(), (0, 0));
    let mut purge = folder_op(&s, a, "folder-check", &folder_body(&s, a, "Trash"));
    assert_eq!(purge["mode"], "purge");
    purge = folder_op(&s, a, "folder-confirm", &purge);
    while purge["more"] == true {
        purge = folder_op(&s, a, "folder-step", &purge);
    }
    assert!(s.record_if_present(a, "Mail", "001").unwrap().is_none());
    assert!(s.pending(a).unwrap().is_empty());
    assert!(!s.has_keys("folder-target", a));
}
fn folder_rights_fixture(s: &Store, a: &str) {
    for id in ["Inbox", "Trash", "foo", "Labels/X"] {
        s.folder_coverage(
            a,
            id,
            &json!({"validity":42,"writable":true,"purge":true,"read":true,"move":true}),
        )
        .unwrap();
    }
}
#[test]
fn imap_archive_defers_undo_until_destination_folder_job_settles() {
    use crate::provider::imap::remote_key;
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "imap";
    folder_fixture(&s, a);
    folder_rights_fixture(&s, a);
    let source = remote_key("Inbox", 42, 7);
    let target = remote_key("foo", 42, 12);
    let mut m = mail("Thread");
    s.merge_remote(a, &source, &m, &[]).unwrap();
    m["folder"] = json!("foo");
    s.merge_remote(a, &target, &m, &[]).unwrap();
    let id = s.remote_id(a, &source).unwrap().unwrap();
    let dest = s.remote_id(a, &target).unwrap().unwrap();
    s.mail_action(a, &id, json!({"type":"move","value":"foo","archiveAll":true,"inbox":"Inbox"})).unwrap();
    s.mail_action(a, &id, json!({"type":"move","value":"Inbox"})).unwrap();
    let j = folder_op(&s, a, "folder-check", &folder_body(&s, a, "foo"));
    let j = folder_op(&s, a, "folder-confirm", &j);
    assert_eq!(s.folder_command(a, &j, "folder-step").unwrap()["queued"], 1);
    let before = s.pending(a).unwrap();
    assert_eq!(before.len(), 3);
    assert_eq!(before[2].1["action"]["type"], "move");
    s.ack(a, &id, &before[0].0, &target).unwrap();
    let pending = s.pending(a).unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0], before[2]);
    assert!(pending[1].0 > pending[0].0);
    assert_eq!(pending[1].1["message"], dest);
    assert_eq!(pending[1].1["action"], before[1].1["action"]);
    assert_eq!(s.record(a, "Mail", &dest).unwrap()["folder"], "Inbox");
    assert!(s.begin_delivery(a, &pending[0].1, 100).unwrap().is_some());
    let moved = remote_key("Trash", 42, 123);
    s.settle_folder(a, &pending[0].0, &pending[0].1, &json!({"remote":moved})).unwrap();
    assert_eq!(s.record(a, "Mail", &dest).unwrap()["remote"], moved);
    s.ack(a, &dest, &pending[1].0, &source).unwrap();
    for family in ["dirty", "pending", "pending-message"] {
        assert!(!s.has_keys(family, a));
    }
}

#[test]
fn folder_recovery_exact_receipts_and_purge_protection() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "imap";
    folder_fixture(&s, a);
    let b = folder_body(&s, a, "Trash");
    assert!(jobs::execute(&s, a, json!({"op":"folder-check","body":b})).is_err());
    folder_rights_fixture(&s, a);
    let caps = &s.folder_snapshot(a).unwrap()["capabilities"];
    assert_eq!(caps["provider:foo"]["mode"], "move");
    assert_eq!(caps["provider:Labels/X"]["empty"], false);
    let mut m = mail("purge");
    m["folder"] = json!("Trash");
    let remote = crate::provider::imap::remote_key("Trash", 42, 7);
    s.merge_remote(a, &remote, &m, &[]).unwrap();
    let id = s.remote_id(a, &remote).unwrap().unwrap();
    let abandoned = folder_op(&s, a, "folder-check", &b);
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert!(s.folder_command(a, &abandoned, "folder-confirm").is_err());
    let j = folder_op(&s, a, "folder-check", &b);
    let j = folder_op(&s, a, "folder-confirm", &j);
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(s.folder_snapshot(a).unwrap()["activities"][0]["job"], j["job"]);
    let j = s.folder_command(a, &j, "folder-step").unwrap();
    assert_eq!(j["queued"], 1);
    assert!(s.mail_action(a, &id, json!({"type":"mark read"})).is_err());
    s.prune(a, "Trash", &Default::default()).unwrap();
    let (k, p) = s.pending(a).unwrap().pop().unwrap();
    assert_eq!(s.begin_delivery(a, &p, 100).unwrap().unwrap()["verify"], false);
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(s.begin_delivery(a, &p, 200).unwrap().unwrap()["verify"], true);
    let ok = json!({"gone":true});
    s.settle_folder(a, &k, &p, &ok).unwrap();
    s.delay_folder(a, &p, 100, &json!({"error":"late timeout"}))
        .unwrap();
    s.settle_folder(a, &k, &p, &ok).unwrap();
    assert!(s.remote_id(a, &remote).unwrap().is_none());
    assert!(!s.has_keys("dirty", a));
    assert!(!s.has_keys("pending", a));
    assert_eq!(s.take_folder_events()[0]["phase"], "complete");
    s.remove_account(a).unwrap();
    assert_eq!(s.all_keys_for_account(a), 0);
}
#[test]
#[ignore = "large temporary folder stress"]
fn folder_hundred_thousand_stop_after_two_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "sample";
    folder_fixture(&s, a);
    for n in 0..100 {
        s.ingest_many(
            a,
            (0..1000)
                .map(|i| {
                    let mut m = mail(&format!("Topic {i}"));
                    m["inferenceClassification"] = json!(if i % 2 == 0 { "focused" } else { "other" });
                    (format!("{n:03}-{i:04}"), m)
                })
                .collect(),
        )
        .unwrap();
    }
    let mut j = folder_op(&s, a, "folder-mark-read", &folder_body(&s, a, "Inbox"));
    assert_eq!(j["total"], 100000);
    for _ in 0..2 {
        j = folder_op(&s, a, "folder-step", &j);
    }
    assert_eq!(j["committed"], 128);
    j["action"] = json!("stop");
    assert_eq!(folder_op(&s, a, "folder-control", &j)["phase"], "stopped");
    let counts = s.inbox_unread_counts(a, "Inbox").unwrap();
    assert_eq!(counts.0 + counts.1, 99872);
    assert_eq!(s.deadlocks.load(std::sync::atomic::Ordering::Relaxed), 0);
}
#[test]
fn folder_pause_while_first_chunk_is_in_flight_holds_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "imap";
    folder_fixture(&s, a);
    folder_rights_fixture(&s, a);
    for n in 1..=70 {
        let remote = crate::provider::imap::remote_key("Inbox", 42, n);
        s.merge_remote(a, &remote, &mail(&format!("Topic {n}")), &[]).unwrap();
    }
    let mut j = folder_op(&s, a, "folder-mark-read", &folder_body(&s, a, "Inbox"));
    assert_eq!(j["total"], 70);
    j = folder_op(&s, a, "folder-step", &j);
    assert_eq!(j["committed"], 64);
    let pending = s.pending(a).unwrap();
    assert!(!pending.is_empty());
    for (_, p) in &pending {
        assert!(s.begin_delivery(a, p, 100).unwrap().is_some());
    }
    j["action"] = json!("pause");
    assert_eq!(folder_op(&s, a, "folder-control", &j)["phase"], "paused");
    for (k, p) in &pending {
        s.settle_folder(a, k, p, &json!({"remote":p["action"]["remote"]})).unwrap();
    }
    let job = &s.folder_snapshot(a).unwrap()["activities"][0];
    assert_eq!(job["phase"], "paused", "the unapplied chunk stays paused");
    assert_eq!(job["committed"], 64);
}
#[test]
fn folder_queue_partial_retry_does_not_replay_successes() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (url, log) = graph_fixture(move |method, path, _, body, _| {
        if method == "POST" && path == "/v1.0/$batch" {
            let initial = first.swap(false, std::sync::atomic::Ordering::Relaxed);
            let mut results = vec![];
            for item in body["requests"].as_array().unwrap() {
                let id = val(item, "/url").rsplit('/').next().unwrap().to_owned();
                if initial && id == "slow" {
                    results.push(json!({"id":item["id"],"status":429,"headers":{"retry-after":"29"}}));
                } else if initial && id == "missing" {
                    continue;
                } else if initial && id == "conflict" {
                    results.push(json!({"id":item["id"],"status":403}));
                } else {
                    results.push(json!({"id":item["id"],"status":200,"body":{"id":id,"isRead":true}}))
                }
            }
            results.reverse();
            return (200, json!({"responses":results}));
        }
        if method == "GET" && path.starts_with("/v1.0/me/messages/") {
            let id = path.rsplit('/').next().unwrap();
            return (
                200,
                json!({"id":id,"parentFolderId":"Inbox","isRead":id=="missing"}),
            );
        }
        graph_error(404, "unexpected")
    });
    let a = outlook_account(&s, &url);
    s.change_folders(
        &a,
        Some(&json!([{"id":"Inbox","role":"inbox","name":"Inbox"}])),
        None,
    )
    .unwrap();
    s.folder_coverage(&a, "Inbox", &json!({"read":true})).unwrap();
    for id in ["fast", "slow", "missing", "conflict"] {
        s.merge_remote(&a, id, &mail(id), &[]).unwrap();
    }
    let j = folder_op(&s, &a, "folder-mark-read", &folder_body(&s, &a, "Inbox"));
    let mut j = s.folder_command(&a, &j, "folder-step").unwrap();
    assert_eq!(j["queued"], 4);
    j["action"] = json!("pause");
    s.folder_command(&a, &j, "folder-control").unwrap();
    let config = s.config(&a).unwrap();
    jobs::drain_at(&s, &a, &config, 100).unwrap();
    assert!(writes(&log).is_empty());
    j["action"] = json!("resume");
    s.folder_command(&a, &j, "folder-control").unwrap();
    assert!(jobs::drain_at(&s, &a, &config, 100).is_err());
    assert_eq!(s.pending(&a).unwrap().len(), 2);
    jobs::drain_at(&s, &a, &config, 101).unwrap();
    assert_eq!(writes(&log).len(), 1);
    jobs::drain_at(&s, &a, &config, 130).unwrap();
    assert!(s.pending(&a).unwrap().is_empty());
    assert!(!s.has_keys("dirty", &a));
    let writes = writes(&log);
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[1].2["requests"].as_array().unwrap().len(), 1);
    assert!(val(&writes[1].2, "/requests/0/url").ends_with("/slow"));
    let review = &s.folder_snapshot(&a).unwrap()["activities"][0];
    assert_eq!(review["failed"], 1);
    assert_eq!(review["acknowledged"], 3);
    let id = s.remote_id(&a, "conflict").unwrap().unwrap();
    assert_eq!(s.record(&a, "Mail", &id).unwrap()["isRead"], false);
}
#[test]
fn folder_changed_role_and_validity_require_fresh_review() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "test";
    folder_fixture(&s, a);
    folder_rights_fixture(&s, a);
    let key = crate::provider::imap::remote_key("Inbox", 42, 1);
    s.merge_remote(a, &key, &mail("existing"), &[]).unwrap();
    let mut j = folder_op(&s, a, "folder-check", &folder_body(&s, a, "Inbox"));
    assert_eq!(j["mode"], "move");
    s.folder_coverage(a, "Trash", &json!({"writable":true,"validity":43}))
        .unwrap();
    assert!(s.folder_command(a, &j, "folder-confirm").is_err());
    folder_rights_fixture(&s, a);
    let mut c = s.config(a).unwrap();
    c["folders"][0]["role"] = json!("junk");
    c["folders"][0]["verified"] = json!(true);
    s.change_folders(a, Some(&c["folders"]), None).unwrap();
    assert!(s.folder_command(a, &j, "folder-confirm").is_err());
    j["action"] = json!("cancel");
    assert_eq!(folder_op(&s, a, "folder-control", &j)["phase"], "cancelled");
    assert!(s.pending(a).unwrap().is_empty());
    assert!(s.remote_id(a, &key).unwrap().is_some());
    assert!(!s.has_keys("folder-target", a));
}
#[test]
fn folder_stop_keeps_committed_intents_and_later_edits_dirty() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "test";
    folder_fixture(&s, a);
    folder_rights_fixture(&s, a);
    for i in 1..=66 {
        let remote = crate::provider::imap::remote_key("Inbox", 42, i);
        s.merge_remote(a, &remote, &mail("thread"), &[]).unwrap();
    }
    let j = folder_op(&s, a, "folder-mark-read", &folder_body(&s, a, "Inbox"));
    let mut j = s.folder_command(a, &j, "folder-step").unwrap();
    assert_eq!(j["queued"], 64);
    j["action"] = json!("stop");
    let stopped = s.folder_command(a, &j, "folder-control").unwrap();
    assert_eq!(stopped["stopped"], true);
    let pending = s.pending(a).unwrap();
    assert_eq!(pending.len(), 64);
    let id = val(&pending[0].1, "/message");
    s.mail_action(a, &id, json!({"type":"mark unread"})).unwrap();
    for (index, (k, p)) in pending.iter().enumerate() {
        assert_eq!(p["sequence"], index + 1);
        s.settle_folder(a, k, p, &json!({"remote":p["action"]["remote"]}))
            .unwrap();
    }
    assert_eq!(s.pending(a).unwrap().len(), 1);
    assert!(s.has_keys("dirty", a));
    assert_eq!(s.record(a, "Mail", &id).unwrap()["isRead"], false);
    assert_eq!(s.take_folder_events()[0]["phase"], "stopped");
    s.remove_account(a).unwrap();
    assert_eq!(s.all_keys_for_account(a), 0);
}
#[test]
fn folder_keep_server_requires_confirmation_and_never_resends() {
    let (url, log) = graph_fixture(|method, path, _, _, _| {
        if method == "GET" && path == "/v1.0/me/messages/m" {
            return (200, json!({"id":"m","isRead":false,"parentFolderId":"Inbox"}));
        }
        graph_error(500, "No writes expected")
    });
    let d = tempfile::tempdir().unwrap();
    let s = Store::open(d.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.change_folders(
        &a,
        Some(&json!([{"id":"Inbox","name":"Inbox","role":"inbox"}])),
        None,
    )
    .unwrap();
    s.folder_coverage(&a, "Inbox", &json!({"read":true})).unwrap();
    s.merge_remote(&a, "m", &mail("one"), &[]).unwrap();
    let j = folder_op(&s, &a, "folder-mark-read", &folder_body(&s, &a, "Inbox"));
    let mut j = s.folder_command(&a, &j, "folder-step").unwrap();
    j["action"] = json!("pause");
    let mut j = s.folder_command(&a, &j, "folder-control").unwrap();
    j["action"] = json!("keep-server");
    assert!(s.folder_command(&a, &j, "folder-control").is_err());
    j["confirmed"] = json!(true);
    let settled = folder_op(&s, &a, "folder-control", &j);
    assert_eq!(settled["queued"], 0);
    assert_eq!(settled["failed"], 1);
    assert!(s.pending(&a).unwrap().is_empty());
    assert!(writes(&log).is_empty());
    let id = s.remote_id(&a, "m").unwrap().unwrap();
    assert_eq!(s.record(&a, "Mail", &id).unwrap()["isRead"], false);
}

fn queued_reads(s: &Store, a: &str, n: u64) -> Value {
    folder_fixture(s, a);
    folder_rights_fixture(s, a);
    for i in 1..=n {
        s.merge_remote(
            a,
            &crate::provider::imap::remote_key("Inbox", 42, i),
            &mail("thread"),
            &[],
        )
        .unwrap();
    }
    let j = folder_op(s, a, "folder-mark-read", &folder_body(s, a, "Inbox"));
    folder_op(s, a, "folder-step", &j)
}
#[test]
fn folder_online_check_establishes_coverage_before_validation() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "test";
    folder_fixture(&s, a);
    s.merge_remote(
        a,
        &crate::provider::imap::remote_key("Inbox", 42, 7),
        &mail("one"),
        &[],
    )
    .unwrap();
    let mut b = folder_body(&s, a, "Inbox");
    b["offline"] = json!(false);
    let j = s
        .start_folder(a, &b, false, || {
            folder_rights_fixture(&s, a);
            false
        })
        .unwrap();
    assert_eq!(j["phase"], "confirm");
    assert_eq!(j["validity"], 42);
    assert_eq!(j["destinationValidity"], 42);
}
#[test]
fn folder_discard_rejects_stale_envelope_and_removes_all_dependent_edits() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "test";
    let mut j = queued_reads(&s, a, 2);
    let pending = s.pending(a).unwrap();
    let refs: Vec<_> = pending.iter().map(|(_, p)| p).collect();
    let items = s.eligible_folder(a, &refs, 100).unwrap();
    assert_eq!(items.len(), 2);
    let id = val(refs[0], "/message");
    s.mail_action(a, &id, json!({"type":"mark unread"}))
        .unwrap();
    s.mail_action(a, &id, json!({"type":"flag"})).unwrap();
    j["action"] = json!("pause");
    j = s.folder_command(a, &j, "folder-control").unwrap();
    j["action"] = json!("keep-server");
    j["confirmed"] = json!(true);
    s.folder_command(a, &j, "folder-control").unwrap();
    let items = s
        .dispatch_folder(a, &refs, 101, |bulk| {
            assert!(bulk.iter().all(|v| v["keepServer"] == true));
            Ok(())
        })
        .unwrap();
    assert_eq!(items.len(), 2);
    assert!(items
        .iter()
        .all(|i| i["keepServer"] == true && i["verify"] == true));
    for (k, p) in &pending {
        s.settle_folder(
            a,
            k,
            p,
            &json!({"discardMissing":true,"gone":true,"ok":true}),
        )
        .unwrap();
    }
    assert!(s.record_if_present(a, "Mail", &id).unwrap().is_none());
    for family in [
        "pending",
        "pending-message",
        "dirty",
        "folder-job",
        "folder-target",
    ] {
        assert!(!s.has_keys(family, a), "{family}");
    }
    assert!(!s.has_pending_moves(a).unwrap());
}
#[test]
fn folder_confirmed_obsolete_imap_discard_waits_for_sync_claim() {
    for action in ["cancel", "dismiss"] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let a = "test";
        let mut j = queued_reads(&s, a, 2);
        j["action"] = json!(action);
        assert!(s.folder_command(a, &j, "folder-control").is_err());
        if action == "cancel" {
            s.folder_coverage(a, "Inbox", &json!({"validity":43,"read":true}))
                .unwrap();
        } else {
            s.change_folders(a, Some(&json!([{"id":"Trash","role":"trash"}])), None)
                .unwrap();
        }
        j["confirmed"] = json!(true);
        assert!(s.folder_command(a, &j, "folder-control").is_err());
        j["action"] = json!("pause");
        j = s.folder_command(a, &j, "folder-control").unwrap();
        j["action"] = json!(action);
        assert!(s.folder_command(a, &j, "folder-control").is_err());
        j["confirmed"] = json!(true);
        if action == "dismiss" {
            assert!(s.folder_command(a, &j, "folder-control").is_err());
            s.prune_layout(a).unwrap();
        }
        let mut stale = j.clone();
        stale["revision"] = json!(0);
        assert!(s.folder_command(a, &stale, "folder-control").is_err());
        let claim = jobs::AccountSync::claim(&s, a).unwrap();
        let event = folder_op(&s, a, "folder-control", &j);
        assert_eq!(event["queued"], 2);
        drop(claim);
        jobs::flush_moves_at(&s, a, 100).unwrap();
        let event = s.take_folder_events().pop().unwrap();
        assert_eq!(event["queued"], 0);
        assert!(!s.has_pending_moves(a).unwrap());
        assert!(!s.has_keys("folder-job", a));
    }
}
#[test]
fn folder_controls_survive_concurrent_apply_and_settle() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "test";
    let mut j = queued_reads(&s, a, 130);
    j["action"] = json!("stop");
    std::thread::scope(|scope| {
        let step = scope.spawn(|| s.folder_command(a, &j, "folder-step").unwrap());
        let stopped = s.folder_command(a, &j, "folder-control").unwrap();
        assert_eq!(stopped["stopped"], true);
        step.join().unwrap();
    });
    let pending = s.pending(a).unwrap();
    j["action"] = json!("pause");
    std::thread::scope(|scope| {
        let settle = scope.spawn(|| {
            s.settle_folder(
                a,
                &pending[0].0,
                &pending[0].1,
                &json!({"remote":pending[0].1["action"]["remote"]}),
            )
            .unwrap()
        });
        s.folder_command(a, &j, "folder-control").unwrap();
        settle.join().unwrap();
    });
    let j = &s.folder_snapshot(a).unwrap()["activities"][0];
    assert_eq!(j["paused"], true);
    assert_eq!(j["acknowledged"], 1);
    assert_eq!(j["stopped"], true);
}
#[test]
fn folder_graph_forbidden_halts_following_move_and_purge_batches() {
    for source in ["bin", "Inbox"] {
        let (url, log) = graph_fixture(|method, path, _, body, _| match (method, path) {
            ("GET", "/v1.0/me/mailFolders/deleteditems") => (200, json!({"id":"bin"})),
            ("GET", "/v1.0/me") => (200, json!({"id":"me"})),
            ("POST", "/v1.0/$batch") => {
                let rows: Vec<_> = body["requests"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| json!({"id":r["id"],"status":403}))
                    .collect();
                (200, json!({"responses":rows}))
            }
            _ => graph_error(500, "unexpected"),
        });
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let a = outlook_account(&s, &url);
        let folders = json!([
            {"id":"Inbox","name":"Inbox","role":"inbox"},
            {"id":"bin","name":"Trash","role":"trash","verified":true}
        ]);
        s.change_folders(&a, Some(&folders), None).unwrap();
        s.folder_coverage(&a, "bin", &json!({"purge":true}))
            .unwrap();
        s.folder_coverage(&a, "Inbox", &json!({"move":true}))
            .unwrap();
        for i in 0..25 {
            let mut m = mail("one");
            m["folder"] = json!(source);
            s.merge_remote(&a, &i.to_string(), &m, &[]).unwrap();
        }
        let j = folder_op(&s, &a, "folder-check", &folder_body(&s, &a, source));
        let j = folder_op(&s, &a, "folder-confirm", &j);
        let j = folder_op(&s, &a, "folder-step", &j);
        assert_eq!(j["queued"], 25);
        assert!(writes(&log).is_empty());
        assert!(jobs::drain_at(&s, &a, &s.config(&a).unwrap(), 100).is_err());
        assert_eq!(writes(&log).len(), 1);
        assert_eq!(
            s.folder_snapshot(&a).unwrap()["activities"][0]["paused"],
            true
        );
        assert_eq!(s.pending(&a).unwrap().len(), 25);
    }
}
#[test]
fn folder_move_and_purge_clear_wakes_and_update_conversation_counts() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "sample";
    folder_fixture(&s, a);
    for id in ["x", "y", "z"] {
        let mut m = mail("Trip");
        m["conversationId"] = json!("trip");
        s.ingest(a, id, m, &[]).unwrap();
        s.mail_action(a,id,json!({"type":"snooze","inbox":"Inbox","value":if id=="z"{"Trash"}else{"Inbox/Sub"},"at":1234})).unwrap();
        assert!(s.record_if_present(a, "wake", id).unwrap().is_some());
    }
    for folder in ["Inbox/Sub", "Trash"] {
        let j = folder_op(&s, a, "folder-check", &folder_body(&s, a, folder));
        let j = folder_op(&s, a, "folder-confirm", &j);
        let j = folder_op(&s, a, "folder-step", &j);
        assert_eq!(j["phase"], "complete");
        assert!(rows_of(&s, a, folder).is_empty());
        if folder == "Inbox/Sub" {
            assert_eq!(
                rows_of(&s, a, "Trash").iter().map(|r| r.1).sum::<usize>(),
                3
            );
            assert!(s.record_if_present(a, "wake", "x").unwrap().is_none());
        }
    }
    assert!(s.record_if_present(a, "wake", "z").unwrap().is_none());
}

#[test]
fn folder_retry_clears_target_delay_without_resending_settled_items() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "test";
    let mut j = queued_reads(&s, a, 2);
    let pending = s.pending(a).unwrap();
    let (k, first) = &pending[0];
    let second = &pending[1].1;
    s.settle_folder(a, k, first, &json!({"remote":first["action"]["remote"]}))
        .unwrap();
    s.delay_folder(a, second, 100, &json!({"status":429,"retryAfter":3600}))
        .unwrap();
    assert!(s.begin_delivery(a, second, 101).unwrap().is_none());
    j["action"] = json!("retry");
    s.folder_command(a, &j, "folder-control").unwrap();
    let items = s
        .dispatch_folder(a, &[first, second], 101, |_| Ok(()))
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["sequence"], second["sequence"]);
}

#[test]
fn folder_graph_deleted_source_reconciles_dirty_external_move() {
    let (url, log) = graph_fixture(|method, path, _, _, _| match (method, path) {
        ("GET", "/v1.0/me/messages/m") => (
            200,
            json!({"id":"m","parentFolderId":"Inbox","isRead":false}),
        ),
        _ => graph_error(500, "Unexpected write"),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    let inbox = json!({"id":"Inbox","role":"inbox","name":"Inbox"});
    s.change_folders(
        &a,
        Some(&json!([inbox,{"id":"old","name":"Old","role":""}])),
        None,
    )
    .unwrap();
    s.folder_coverage(&a, "old", &json!({"read":true})).unwrap();
    let mut m = mail("thread");
    m["folder"] = json!("old");
    s.merge_remote(&a, "m", &m, &[]).unwrap();
    let id = s.remote_id(&a, "m").unwrap().unwrap();
    let j = folder_op(&s, &a, "folder-mark-read", &folder_body(&s, &a, "old"));
    let mut j = folder_op(&s, &a, "folder-step", &j);
    s.change_folders(&a, Some(&json!([inbox])), None).unwrap();
    s.merge_remote(&a, "m", &mail("thread"), &[]).unwrap();
    assert_eq!(s.record(&a, "Mail", &id).unwrap()["folder"], "old");
    j["action"] = json!("pause");
    j = folder_op(&s, &a, "folder-control", &j);
    j["confirmed"] = json!(true);
    for action in ["cancel", "dismiss"] {
        j["action"] = json!(action);
        assert!(s.folder_command(&a, &j, "folder-control").is_err());
    }
    j["action"] = json!("keep-server");
    assert_eq!(folder_op(&s, &a, "folder-control", &j)["queued"], 0);
    let m = s.record(&a, "Mail", &id).unwrap();
    assert_eq!(m["folder"], "Inbox");
    assert_eq!(m["isRead"], false);
    assert!(writes(&log).is_empty());
    assert!(!s.has_keys("dirty", &a));
}
#[test]
fn folder_imap_move_reconnect_controls_and_partial_copyuid() {
    use crate::provider::fixtures;
    for n in [1, 2, 65] {
        let cert = fixtures::cert();
        let state = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState {
            bulk_trash: true,
            ..Default::default()
        }));
        let port = fixtures::imap(cert.server.clone(), state.clone());
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let a = "test";
        let mut config = json!({"id":a,"provider":"proton","email":"me@proton.me","username":"me","password":"pw",
            "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS","certificate":cert.pem,
            "smtpHost":"127.0.0.1","smtpPort":1025,"smtpTls":"STARTTLS",
            "folders":[{"id":"INBOX","name":"Inbox","role":"inbox"},{"id":"Papierkorb","name":"Trash","role":"trash","verified":true}]});
        s.save_config(a, &config).unwrap();
        s.folder_coverage(a, "INBOX", &json!({"validity":42,"move":true}))
            .unwrap();
        s.folder_coverage(a, "Papierkorb", &json!({"validity":99,"writable":true}))
            .unwrap();
        for uid in 7..7 + n {
            let mut m = mail("thread");
            m["folder"] = json!("INBOX");
            s.merge_remote(
                a,
                &crate::provider::imap::remote_key("INBOX", 42, uid),
                &m,
                &[],
            )
            .unwrap();
        }
        let j = folder_op(&s, a, "folder-check", &folder_body(&s, a, "INBOX"));
        let j = folder_op(&s, a, "folder-confirm", &j);
        let mut j = folder_op(&s, a, "folder-step", &j);
        let pending = s.pending(a).unwrap();
        let refs: Vec<_> = pending.iter().map(|(_, p)| p).collect();
        if n == 1 {
            config["testOffline"] = json!(true);
            assert!(jobs::drain_at(&s, a, &config, 100).is_err());
            config["testOffline"] = json!(false);
            assert!(s.eligible_folder(a, &refs, 100).unwrap().is_empty());
            assert_eq!(
                s.eligible_folder(a, &refs, 120).unwrap()[0]["verify"],
                false
            );
        }
        if n == 65 {
            assert_eq!(s.eligible_folder(a, &refs, 120).unwrap().len(), 64);
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        j = folder_op(&s, a, "folder-step", &j);
                        j["action"] = json!("pause");
                        j = s.folder_command(a, &j, "folder-control").unwrap();
                    })
                    .join()
                    .unwrap()
            });
            assert!(s
                .dispatch_folder(a, &refs, 120, |_| panic!("paused"))
                .unwrap()
                .is_empty());
            j["action"] = json!("resume");
            j = s.folder_command(a, &j, "folder-control").unwrap();
            j["action"] = json!("stop");
            s.folder_command(a, &j, "folder-control").unwrap();
            s.dispatch_folder(a, &refs, 120, |items| {
                assert!(items.iter().all(|i| i["verify"] == false));
                Ok(())
            })
            .unwrap();
            continue;
        }
        let result = jobs::drain_at(&s, a, &config, 120);
        if n == 1 {
            result.unwrap()
        } else {
            assert!(result.is_err());
        }
        assert_eq!(s.pending(a).unwrap().len(), n as usize - 1);
        assert!(s
            .remote_id(a, &crate::provider::imap::remote_key("Papierkorb", 99, 12))
            .unwrap()
            .is_some());
        assert_eq!(
            state
                .lock()
                .unwrap()
                .commands
                .iter()
                .filter(|x| x.starts_with("UID MOVE"))
                .count(),
            1
        );
    }
}

#[test]
fn graph_move_404_folder_not_found_followed_by_lookup_503_clears_attempted_checkpoint() {
    use crate::provider::fixtures::http;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;

    let folder = Arc::new(Mutex::new("inbox-id".to_owned()));
    let folder_http = folder.clone();
    let is_read = Arc::new(Mutex::new(true));
    let read_http = is_read.clone();
    // 0 = normal, 1 = MOVE 404 ErrorFolderNotFound + next GET 503, 2 = MOVE 404 ErrorItemNotFound + next GET 503
    let mode = Arc::new(AtomicUsize::new(0));
    let mode_http = mode.clone();
    let fail_next_lookup = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_lookup_http = fail_next_lookup.clone();
    let patch_count = Arc::new(AtomicUsize::new(0));
    let patch_http = patch_count.clone();

    let (url, _) = http(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/messages/m1") => {
                if fail_lookup_http.swap(false, Ordering::SeqCst) {
                    return (503, json!({"error":{"code":"ServiceUnavailable"}}).to_string());
                }
                (
                    200,
                    json!({
                        "id": "m1",
                        "parentFolderId": *folder_http.lock().unwrap(),
                        "isRead": *read_http.lock().unwrap()
                    })
                    .to_string(),
                )
            }
            ("POST", "/v1.0/me/mailFolders/inbox-id/messages/m1/move") => {
                *folder_http.lock().unwrap() = "snoozed-id".into();
                (200, json!({"id":"m1","parentFolderId":"snoozed-id"}).to_string())
            }
            ("POST", "/v1.0/me/mailFolders/snoozed-id/messages/m1/move") => {
                match mode_http.load(Ordering::SeqCst) {
                    1 => {
                        fail_lookup_http.store(true, Ordering::SeqCst);
                        (404, json!({"error":{"code":"ErrorFolderNotFound"}}).to_string())
                    }
                    2 => {
                        fail_lookup_http.store(true, Ordering::SeqCst);
                        (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string())
                    }
                    _ => {
                        *folder_http.lock().unwrap() = "inbox-id".into();
                        (200, json!({"id":"m1","parentFolderId":"inbox-id"}).to_string())
                    }
                }
            }
            ("PATCH", "/v1.0/me/mailFolders/inbox-id/messages/m1") => {
                patch_http.fetch_add(1, Ordering::Relaxed);
                *read_http.lock().unwrap() = false;
                (200, json!({"id":"m1"}).to_string())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let ms = s
        .connect_account(json!({
            "provider":"outlook","email":"folder404@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"snoozed-id","name":"Snoozed","role":"custom"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    let cfg = s.config(&ms).unwrap();
    s.merge_remote(&ms, "m1", &json!({"folder":"inbox-id","subject":"Wake","isRead":true}), &[])
        .unwrap();
    let mid = s.remote_id(&ms, "m1").unwrap().unwrap();

    // Snooze cleanly.
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at}), now).unwrap();
    jobs::flush_moves_at(&s, &ms, now.timestamp()).unwrap();
    assert_eq!(*folder.lock().unwrap(), "snoozed-id");

    // Wake: MOVE returns 404 ErrorFolderNotFound; a follow-up lookup would return 503.
    // ErrorFolderNotFound is definitive from the MOVE response itself and must return
    // MoveNotExecuted immediately without issuing any follow-up lookup.
    mode.store(1, Ordering::SeqCst);
    s.mail_action(&ms, &mid, json!({"type":"wake","inbox":"inbox-id","at":wake_at,"now":wake_at + 1}))
        .unwrap();
    let err = jobs::drain(&s, &ms, &cfg).unwrap_err().to_string();
    assert!(
        err.contains("ErrorFolderNotFound"),
        "ErrorFolderNotFound must be returned directly without lookup, got: {err}"
    );
    assert!(
        fail_next_lookup.swap(false, Ordering::SeqCst),
        "definitive 404 ErrorFolderNotFound must NOT issue a follow-up GET lookup"
    );
    let pending = s.pending(&ms).unwrap();
    assert_eq!(pending.len(), 2);
    assert_ne!(
        pending[0].1["attempted"], true,
        "404 ErrorFolderNotFound must clear attempted checkpoint immediately"
    );

    // User manually returns the read message to Inbox -> next drain must NOT mistake it
    // for a successful wake or mark it unread.
    *folder.lock().unwrap() = "inbox-id".into();
    *is_read.lock().unwrap() = true;
    mode.store(0, Ordering::SeqCst);
    jobs::drain(&s, &ms, &cfg).unwrap();
    assert_eq!(
        patch_count.load(Ordering::Relaxed),
        0,
        "must NOT mark unread after MOVE 404 ErrorFolderNotFound + manual return"
    );
    assert!(*is_read.lock().unwrap());
    assert!(s.pending(&ms).unwrap().is_empty());
    let rec = s.record(&ms, "Mail", &mid).unwrap();
    assert_eq!(val(&rec, "/folder"), "inbox-id");
    assert_eq!(rec["isRead"], true);
    assert!(rec.get("wokeAt").is_none());

    // Contrast: MOVE 404 ErrorItemNotFound followed by lookup 503 is ambiguous -> keeps checkpoint.
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at + 500}), now + chrono::Duration::seconds(200))
        .unwrap();
    jobs::flush_moves_at(&s, &ms, now.timestamp() + 200).unwrap();
    assert_eq!(*folder.lock().unwrap(), "snoozed-id");
    mode.store(2, Ordering::SeqCst);
    s.mail_action(&ms, &mid, json!({"type":"wake","inbox":"inbox-id","at":wake_at + 500,"now":wake_at + 501}))
        .unwrap();
    let err2 = jobs::drain(&s, &ms, &cfg).unwrap_err().to_string();
    assert!(err2.contains("503"), "ambiguous 404 ErrorItemNotFound + lookup 503 should propagate 503: {err2}");
    let pending2 = s.pending(&ms).unwrap();
    assert_eq!(pending2.len(), 2);
    assert_eq!(
        pending2[0].1["attempted"], true,
        "ambiguous 404 ErrorItemNotFound followed by lookup 503 must keep attempted checkpoint"
    );
}

#[test]
fn graph_move_404_folder_not_found_skips_follow_up_lookup_when_gets_return_429_retry_after_60() {
    use crate::provider::fixtures::http_with_headers;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    };

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let wake_at = 1_800_000_100_i64;

    let folder = Arc::new(Mutex::new("inbox-id".to_owned()));
    let folder_http = folder.clone();
    let is_read = Arc::new(Mutex::new(true));
    let read_http = is_read.clone();
    let fail_move_404 = Arc::new(AtomicBool::new(false));
    let fail_move_http = fail_move_404.clone();
    let throttle_gets = Arc::new(AtomicBool::new(false));
    let throttle_gets_http = throttle_gets.clone();
    let throttled_get_count = Arc::new(AtomicUsize::new(0));
    let throttled_get_http = throttled_get_count.clone();
    let patch_count = Arc::new(AtomicUsize::new(0));
    let patch_http = patch_count.clone();

    let (url, _) = http_with_headers(move |r| {
        let path_only = r.path.split('?').next().unwrap_or(&r.path);
        match (r.method.as_str(), path_only) {
            ("GET", "/v1.0/me/messages/m1") => {
                if throttle_gets_http.load(Ordering::SeqCst) {
                    throttled_get_http.fetch_add(1, Ordering::SeqCst);
                    return (
                        429,
                        vec![("Retry-After".into(), "60".into())],
                        json!({"error":{"code":"TooManyRequests"}}).to_string(),
                    );
                }
                (
                    200,
                    vec![],
                    json!({
                        "id": "m1",
                        "parentFolderId": *folder_http.lock().unwrap(),
                        "isRead": *read_http.lock().unwrap()
                    })
                    .to_string(),
                )
            }
            ("POST", "/v1.0/me/mailFolders/inbox-id/messages/m1/move") => {
                *folder_http.lock().unwrap() = "snoozed-id".into();
                (200, vec![], json!({"id":"m1","parentFolderId":"snoozed-id"}).to_string())
            }
            ("POST", "/v1.0/me/mailFolders/snoozed-id/messages/m1/move") => {
                if fail_move_http.load(Ordering::SeqCst) {
                    // Any follow-up GET lookup after MOVE would hit 429 Retry-After: 60
                    // repeatedly and exceed the 180 s IPC deadline.
                    throttle_gets_http.store(true, Ordering::SeqCst);
                    return (
                        404,
                        vec![],
                        json!({"error":{"code":"ErrorFolderNotFound"}}).to_string(),
                    );
                }
                *folder_http.lock().unwrap() = "inbox-id".into();
                (200, vec![], json!({"id":"m1","parentFolderId":"inbox-id"}).to_string())
            }
            ("PATCH", "/v1.0/me/mailFolders/inbox-id/messages/m1") => {
                patch_http.fetch_add(1, Ordering::Relaxed);
                *read_http.lock().unwrap() = false;
                (200, vec![], json!({"id":"m1"}).to_string())
            }
            _ => (404, vec![], json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let ms = s
        .connect_account(json!({
            "provider":"outlook","email":"folder404-429@outlook.com","homeId":"u.t",
            "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[
                {"id":"inbox-id","name":"Inbox","role":"inbox"},
                {"id":"snoozed-id","name":"Snoozed","role":"custom"}
            ],
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}
        }))
        .unwrap();
    let cfg = s.config(&ms).unwrap();
    s.merge_remote(&ms, "m1", &json!({"folder":"inbox-id","subject":"Wake","isRead":true}), &[])
        .unwrap();
    let mid = s.remote_id(&ms, "m1").unwrap().unwrap();

    // Snooze cleanly.
    jobs::run_at(&s, &ms, json!({"op":"snooze","id":mid,"at":wake_at}), now).unwrap();
    jobs::flush_moves_at(&s, &ms, now.timestamp()).unwrap();
    assert_eq!(*folder.lock().unwrap(), "snoozed-id");

    // Wake: MOVE returns 404 ErrorFolderNotFound, and any subsequent GET would return
    // 429 Retry-After: 60 repeatedly. Graph must return MoveNotExecuted immediately
    // without issuing a follow-up GET, clearing `attempted` before any IPC timeout.
    fail_move_404.store(true, Ordering::SeqCst);
    s.mail_action(&ms, &mid, json!({"type":"wake","inbox":"inbox-id","at":wake_at,"now":wake_at + 1}))
        .unwrap();
    let started = std::time::Instant::now();
    let err = jobs::drain(&s, &ms, &cfg).unwrap_err().to_string();
    let elapsed = started.elapsed();
    assert!(
        err.contains("ErrorFolderNotFound"),
        "expected ErrorFolderNotFound refusal directly, got: {err}"
    );
    assert_eq!(
        throttled_get_count.load(Ordering::SeqCst),
        0,
        "definitive 404 ErrorFolderNotFound must not issue any follow-up GET lookup"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "must return immediately instead of sleeping on 429 Retry-After: 60 (took {elapsed:?})"
    );
    let pending = s.pending(&ms).unwrap();
    assert_eq!(pending.len(), 2);
    assert_ne!(
        pending[0].1["attempted"], true,
        "404 ErrorFolderNotFound must clear attempted checkpoint immediately"
    );

    // User manually returns the read message to Inbox -> next drain must NOT mistake it
    // for a completed wake or mark it unread.
    throttle_gets.store(false, Ordering::SeqCst);
    fail_move_404.store(false, Ordering::SeqCst);
    *folder.lock().unwrap() = "inbox-id".into();
    *is_read.lock().unwrap() = true;
    jobs::drain(&s, &ms, &cfg).unwrap();
    assert_eq!(
        patch_count.load(Ordering::Relaxed),
        0,
        "manual move to Inbox after MOVE 404 ErrorFolderNotFound must NOT mark message unread"
    );
    assert!(*is_read.lock().unwrap());
    assert!(s.pending(&ms).unwrap().is_empty());
    let rec = s.record(&ms, "Mail", &mid).unwrap();
    assert_eq!(val(&rec, "/folder"), "inbox-id");
    assert_eq!(rec["isRead"], true);
    assert!(rec.get("wokeAt").is_none());
}

#[test]
fn ack_and_settle_prelock_larger_duplicate_in_sorted_order_without_deadlock() {
    use crate::focused::{FOCUSED, OTHER};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Barrier, Mutex,
    };

    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let acct = s
        .connect_account(json!({
            "provider":"imap","email":"largerdup@example.test","host":"127.0.0.1","port":143,
            "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"}]
        }))
        .unwrap();

    // Case A: survivor A ("a-survivor") < duplicate B ("z-dup"); ack_with_folder races
    // merge_remote("r-dup") at a deterministic barrier where Thread 1 holds A and
    // Thread 2 holds B right before both request `remote/<acct>/r-dup`.
    let mut surv_a = mail("Survivor A");
    surv_a["folder"] = json!("INBOX");
    surv_a["remote"] = json!("r-old-a");
    surv_a["isRead"] = json!(false);
    surv_a["inferenceClassification"] = json!(FOCUSED);
    s.ingest(&acct, "a-survivor", surv_a, &[]).unwrap();
    s.mail_action(&acct, "a-survivor", json!({"type":"flag"})).unwrap();
    let k_a = s.pending(&acct).unwrap().pop().unwrap().0;

    let attempts = Arc::new(Mutex::new(Vec::<usize>::new()));
    let attempts_hook = attempts.clone();
    let bg_handle = Arc::new(Mutex::new(None::<std::thread::JoinHandle<()>>));
    let bg_hook = bg_handle.clone();
    let s_hook = s.clone();
    let acct_hook = acct.clone();
    *s.ack_hook.lock().unwrap() = Some(Box::new(move |attempt| {
        attempts_hook.lock().unwrap().push(attempt);
        if attempt == 0 {
            let mut dup_b = mail("Larger Dup B");
            dup_b["folder"] = json!("INBOX");
            dup_b["remote"] = json!("r-dup-a");
            dup_b["isRead"] = json!(false);
            dup_b["inferenceClassification"] = json!(OTHER);
            s_hook.ingest(&acct_hook, "z-dup", dup_b, &[]).unwrap();
            s_hook.bind_remote(&acct_hook, "r-dup-a", "z-dup").unwrap();

            let gate = Arc::new(Barrier::new(2));
            let gate_bg = gate.clone();
            *s_hook.remote_hook.lock().unwrap() = Some(Box::new(move || {
                gate_bg.wait();
            }));
            let s_bg = s_hook.clone();
            let acct_bg = acct_hook.clone();
            let h = std::thread::spawn(move || {
                s_bg.merge_remote(
                    &acct_bg,
                    "r-dup-a",
                    &json!({"folder":"INBOX","subject":"Updated B","isRead":false,"flagged":false,"categories":[]}),
                    &[],
                )
                .expect("concurrent merge_remote on larger duplicate must succeed");
            });
            // Barrier releases only once Thread 2 holds `record(Mail, z-dup)` and
            // Thread 1 holds `record(Mail, a-survivor)`, both about to lock `r-dup-a`.
            gate.wait();
            *bg_hook.lock().unwrap() = Some(h);
        }
    }));

    assert!(s.ack_with_folder(&acct, "a-survivor", &k_a, "r-dup-a", None).unwrap());
    *s.ack_hook.lock().unwrap() = None;
    bg_handle.lock().unwrap().take().unwrap().join().unwrap();
    assert_eq!(
        *attempts.lock().unwrap(),
        vec![0, 1],
        "ack must abort attempt 0 on un-prelocked larger duplicate B and retry in sorted (A, B) order"
    );
    assert!(s.record(&acct, "Mail", "z-dup").is_err(), "larger duplicate B must be retired");
    assert_eq!(s.remote_id(&acct, "r-dup-a").unwrap(), Some("a-survivor".into()));
    assert_eq!(s.deadlocks.load(Ordering::Relaxed), 0, "ack vs merge_remote must produce zero deadlocks");

    // Case B: survivor A2 ("a-survivor-2") < duplicate B2 ("z-dup-2"); settle races
    // remove_remote("r-dup-b") at a deterministic barrier.
    let mut surv_b = mail("Survivor B");
    surv_b["folder"] = json!("INBOX");
    surv_b["remote"] = json!("r-old-b");
    surv_b["isRead"] = json!(false);
    surv_b["inferenceClassification"] = json!(FOCUSED);
    s.ingest(&acct, "a-survivor-2", surv_b, &[]).unwrap();
    s.recheck(&acct, "a-survivor-2").unwrap();

    let fired = Arc::new(AtomicBool::new(false));
    let fired_hook = fired.clone();
    let bg2 = Arc::new(Mutex::new(None::<std::thread::JoinHandle<()>>));
    let bg2_hook = bg2.clone();
    let s_hook2 = s.clone();
    let acct_hook2 = acct.clone();
    *s.settle_hook.lock().unwrap() = Some(Box::new(move || {
        if !fired_hook.swap(true, Ordering::SeqCst) {
            let mut dup_b2 = mail("Larger Dup B2");
            dup_b2["folder"] = json!("INBOX");
            dup_b2["remote"] = json!("r-dup-b");
            dup_b2["isRead"] = json!(false);
            dup_b2["inferenceClassification"] = json!(OTHER);
            s_hook2.ingest(&acct_hook2, "z-dup-2", dup_b2, &[]).unwrap();
            s_hook2.bind_remote(&acct_hook2, "r-dup-b", "z-dup-2").unwrap();

            let gate = Arc::new(Barrier::new(2));
            let gate_bg = gate.clone();
            *s_hook2.remote_hook.lock().unwrap() = Some(Box::new(move || {
                gate_bg.wait();
            }));
            let s_bg = s_hook2.clone();
            let acct_bg = acct_hook2.clone();
            let h = std::thread::spawn(move || {
                s_bg.remove_remote(&acct_bg, "INBOX", "r-dup-b")
                    .expect("concurrent remove_remote on larger duplicate must succeed");
            });
            gate.wait();
            *bg2_hook.lock().unwrap() = Some(h);
        }
    }));

    assert!(s
        .settle(
            &acct,
            "a-survivor-2",
            &json!({"remote":"r-dup-b","folder":"INBOX","isRead":false,"flagged":false,"categories":[]}),
        )
        .unwrap());
    *s.settle_hook.lock().unwrap() = None;
    bg2.lock().unwrap().take().unwrap().join().unwrap();
    assert!(fired.load(Ordering::SeqCst));
    assert!(s.record(&acct, "Mail", "z-dup-2").is_err(), "larger duplicate B2 must be gone");
    assert_eq!(s.remote_id(&acct, "r-dup-b").unwrap(), Some("a-survivor-2".into()));
    assert_eq!(s.deadlocks.load(Ordering::Relaxed), 0, "settle vs remove_remote must produce zero deadlocks");

    // Case C: Steady-state pre-lock where larger duplicate B3 ALREADY owns "r-dup-c"
    // before ack_with_folder and merge_remote race from a start barrier.
    let mut surv_c = mail("Survivor C");
    surv_c["folder"] = json!("INBOX");
    surv_c["remote"] = json!("r-old-c");
    s.ingest(&acct, "a-survivor-3", surv_c, &[]).unwrap();
    let mut dup_c = mail("Larger Dup C");
    dup_c["folder"] = json!("INBOX");
    dup_c["remote"] = json!("r-dup-c");
    s.ingest(&acct, "z-dup-3", dup_c, &[]).unwrap();
    s.bind_remote(&acct, "r-dup-c", "z-dup-3").unwrap();
    s.mail_action(&acct, "a-survivor-3", json!({"type":"flag"})).unwrap();
    let k_c = s.pending(&acct).unwrap().pop().unwrap().0;

    let start = Arc::new(Barrier::new(2));
    let start_bg = start.clone();
    let s_bg3 = s.clone();
    let acct_bg3 = acct.clone();
    let h3 = std::thread::spawn(move || {
        start_bg.wait();
        s_bg3
            .merge_remote(
                &acct_bg3,
                "r-dup-c",
                &json!({"folder":"INBOX","subject":"Updated C","isRead":false,"flagged":false,"categories":[]}),
                &[],
            )
            .expect("steady-state merge_remote must succeed");
    });
    start.wait();
    assert!(s.ack_with_folder(&acct, "a-survivor-3", &k_c, "r-dup-c", None).unwrap());
    h3.join().unwrap();
    assert!(s.record(&acct, "Mail", "z-dup-3").is_err(), "larger duplicate B3 must be retired");
    assert_eq!(s.remote_id(&acct, "r-dup-c").unwrap(), Some("a-survivor-3".into()));
    assert_eq!(s.deadlocks.load(Ordering::Relaxed), 0, "steady-state larger duplicate must produce zero deadlocks");
}

#[test]
fn uncertain_send_stalled_past_ipc_deadline_submits_exactly_once_across_timer_passes() {
    use crate::provider::fixtures;
    use std::sync::{Arc, Mutex};

    let cert = fixtures::cert();
    let smtp_state = Arc::new(Mutex::new(fixtures::SmtpState {
        // Accept DATA payload, then stall well past the 500ms test IPC deadline.
        stall_after_data: Some(std::time::Duration::from_millis(1600)),
        ..Default::default()
    }));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp_state.clone());

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s
        .connect_account(json!({
            "provider":"proton","email":"uncertainsend@example.test","username":"x","password":"fixture",
            "imapHost":"127.0.0.1","imapPort":1,"smtpHost":"127.0.0.1","smtpPort":smtp_port,
            "smtpTls":"STARTTLS","imapTls":"STARTTLS","certificate":cert.pem,"folders":[],
            "testEnv":{"ipcTimeoutMs":500}
        }))
        .unwrap();

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let send_at = now.timestamp() + 60;
    let scheduled = jobs::run_at(
        &s,
        &acct,
        json!({
            "op":"send",
            "body":{
                "to":"friend@example.test",
                "subject":"Once only",
                "body":"Never duplicate",
                "sendAt":send_at
            }
        }),
        now,
    )
    .unwrap();
    assert_eq!(scheduled["scheduled"], true);
    let draft_id = val(&scheduled, "/id");

    // Due timer fires: provider submits over SMTP DATA, then stalls past IPC deadline.
    let due_time = chrono::DateTime::from_timestamp(send_at + 1, 0).unwrap();
    let started = std::time::Instant::now();
    let tick1 = reminders::Clock::mail_due(&s, &acct, due_time).unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_millis(1400),
        "IPC deadline must return before stalled SMTP reply: {:?}",
        started.elapsed()
    );
    let notice = tick1["notice"].as_str().unwrap_or("");
    assert!(
        notice.contains("may have been sent") && notice.contains("too long"),
        "expected uncertain timeout notice, got: {notice}"
    );

    // Wait for the stalled SMTP worker thread to finish its sleep and verify submission count.
    std::thread::sleep(std::time::Duration::from_millis(1300));
    assert_eq!(
        smtp_state.lock().unwrap().submissions,
        1,
        "provider must have submitted the message once before IPC timeout"
    );

    // Draft is preserved with uncertain deliveryNote and NO remaining outbox timer.
    let draft = s.record(&acct, "drafts", &draft_id).unwrap();
    assert!(
        val(&draft, "/deliveryNote").contains("May have been sent"),
        "expected uncertain deliveryNote on draft: {draft}"
    );
    assert!(draft.get("sendAt").is_none(), "uncertain send must clear sendAt");
    assert!(
        s.due(&acct, "outbox", i64::MAX).unwrap().is_empty(),
        "uncertain send must clear outbox timer"
    );

    // Later timer passes must NEVER retry the uncertain submission.
    for offset in [120, 600, 3600] {
        let later = due_time + chrono::Duration::seconds(offset);
        let tick = reminders::Clock::mail_due(&s, &acct, later).unwrap();
        assert!(tick["notice"].is_null(), "later timer pass must not re-attempt uncertain send: {tick}");
    }
    assert_eq!(
        smtp_state.lock().unwrap().submissions,
        1,
        "uncertain send must never be retried on later timer passes"
    );
}

#[test]
fn folder_recover_pre_index_queue_with_dependent_edits() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = "test";
    let mut j = queued_reads(&s, a, 1);
    let id = val(&s.pending(a).unwrap()[0].1, "/message");
    s.mail_action(a, &id, json!({"type":"mark unread"}))
        .unwrap();
    s.mail_action(a, &id, json!({"type":"flag"})).unwrap();
    s.forget_pending_index(a).unwrap();
    assert!(!s.has_keys("pending-message", a));
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert!(s.has_keys("pending-message", a));
    s.folder_coverage(a, "Inbox", &json!({"validity":43}))
        .unwrap();
    j["action"] = json!("pause");
    j = folder_op(&s, a, "folder-control", &j);
    j["action"] = json!("keep-server");
    j["confirmed"] = json!(true);
    let final_event = folder_op(&s, a, "folder-control", &j);
    s.take_folder_events();
    assert_eq!(s.latest_folder(&final_event).unwrap()["phase"], "stopped");
    for family in ["dirty", "pending", "pending-message"] {
        assert!(!s.has_keys(family, a));
    }
}
#[test]
fn folder_graph_four_batch_budget_continues_next_drain() {
    let (url, log) = graph_fixture(|method, path, _, body, _| {
        if (method, path) == ("POST", "/v1.0/$batch") {
            let responses:Vec<_>=body["requests"].as_array().unwrap().iter().map(|r|{
                let id=val(r,"/url");
                json!({"id":r["id"],"status":200,"body":{"isRead":true,"id":id.rsplit('/').next().unwrap()}})
            }).collect();
            return (200, json!({"responses":responses}));
        }
        graph_error(500, "unexpected")
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.change_folders(
        &a,
        Some(&json!([{"id":"Inbox","name":"Inbox","role":"inbox"}])),
        None,
    )
    .unwrap();
    s.folder_coverage(&a, "Inbox", &json!({"read":true}))
        .unwrap();
    for i in 0..90 {
        s.merge_remote(&a, &i.to_string(), &mail("one"), &[])
            .unwrap();
    }
    let mut j = folder_op(&s, &a, "folder-mark-read", &folder_body(&s, &a, "Inbox"));
    while j["more"] == true {
        j = folder_op(&s, &a, "folder-step", &j);
    }
    assert_eq!(j["queued"], 90);
    let config = s.config(&a).unwrap();
    jobs::drain_at(&s, &a, &config, 100).unwrap();
    assert_eq!(writes(&log).len(), 4);
    assert_eq!(s.pending(&a).unwrap().len(), 26);
    jobs::drain_at(&s, &a, &config, 101).unwrap();
    assert_eq!(writes(&log).len(), 6);
    assert!(!s.has_pending_moves(&a).unwrap());
}
#[test]
fn folder_graph_expired_delta_clears_coverage_until_full_sync() {
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let gate = fail.clone();
    let (url, _) = graph_fixture(move |method, path, _, _, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox"})),
        ("GET", "/v1.0/me/mailFolders") => (
            200,
            json!({"value":[{"id":"inbox","displayName":"Inbox","childFolderCount":0}]}),
        ),
        ("GET", "/v1.0/expired") => graph_error(410, "SyncStateNotFound"),
        ("GET", "/v1.0/me/mailFolders/inbox/messages/delta")
            if gate.load(std::sync::atomic::Ordering::Relaxed) =>
        {
            graph_error(403, "ErrorAccessDenied")
        }
        ("GET", "/v1.0/me/mailFolders/inbox/messages/delta") => (
            200,
            json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/next")}),
        ),
        ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":[]})),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.change_folders(
        &a,
        Some(&json!([{"id":"inbox","role":"inbox","name":"Inbox"}])),
        None,
    )
    .unwrap();
    s.set_cursor(&a, "inbox", &json!(format!("{url}/v1.0/expired")))
        .unwrap();
    s.folder_coverage(&a, "inbox", &json!({"read":true}))
        .unwrap();
    let covered =
        || s.folder_snapshot(&a).unwrap()["capabilities"]["provider:inbox"]["covered"] == true;
    assert!(covered());
    let _ = jobs::execute(&s, &a, json!({"op":"sync"}));
    assert!(!covered());
    fail.store(false, std::sync::atomic::Ordering::Relaxed);
    jobs::execute(&s, &a, json!({"op":"sync"})).unwrap();
    assert!(covered());
}

#[test]
fn junk_move_and_folder_batch_concurrent_reconciliation_no_deadlock_and_consistent_state() {
    use std::sync::{atomic::Ordering, Arc, Barrier};

    // Part 1: Concurrent junk moves vs folder batch stepping + sync writes on the
    // same messages must produce zero RocksDB deadlocks and consistent final state.
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(dir.path()).unwrap());
    let a = "acct-conc";
    s.save_config(
        a,
        &json!({
            "id": a,
            "provider": "imap",
            "folders": [
                {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                {"id": "Trash", "name": "Trash", "role": "trash", "verified": true},
                {"id": "Junk", "name": "Junk", "role": "junk", "verified": true}
            ]
        }),
    )
    .unwrap();
    s.folder_coverage(a, "INBOX", &json!({"validity": 42, "writable": true, "read": true, "move": true}))
        .unwrap();
    s.folder_coverage(a, "Trash", &json!({"validity": 99, "writable": true, "read": true, "move": true}))
        .unwrap();
    let mut ids = vec![];
    for i in 0..24 {
        let remote = crate::provider::imap::remote_key("INBOX", 42, 100 + i as u64);
        let mut m = mail(&format!("Promo {i}"));
        m["folder"] = json!("INBOX");
        m["remote"] = json!(remote);
        s.merge_remote(a, &remote, &m, &[]).unwrap();
        ids.push(s.remote_id(a, &remote).unwrap().unwrap());
    }
    let mut job = folder_op(&s, a, "folder-check", &folder_body(&s, a, "INBOX"));
    assert_eq!(job["phase"], "confirm");
    job = folder_op(&s, a, "folder-confirm", &job);
    assert_eq!(job["phase"], "applying");

    let gate = Arc::new(Barrier::new(3));
    let s_folder = s.clone();
    let gate_folder = gate.clone();
    let mut job_thread = job.clone();
    let t_folder = std::thread::spawn(move || {
        gate_folder.wait();
        while job_thread["more"] == true {
            job_thread = folder_op(&s_folder, a, "folder-step", &job_thread);
        }
        job_thread
    });

    let s_junk = s.clone();
    let gate_junk = gate.clone();
    let ids_junk = ids.clone();
    let t_junk = std::thread::spawn(move || {
        gate_junk.wait();
        for id in ids_junk {
            match s_junk.mail_action(a, &id, crate::junk::move_to("Junk", None)) {
                Ok(()) => {}
                // Legitimate if concurrent remove_remote deleted the clean message first.
                Err(e) if e.to_string() == "Message not found" => {}
                Err(e) => panic!("unexpected mail_action error: {e}"),
            }
        }
    });

    let s_sync = s.clone();
    let gate_sync = gate.clone();
    let t_sync = std::thread::spawn(move || {
        gate_sync.wait();
        for i in 0..24 {
            let remote = crate::provider::imap::remote_key("INBOX", 42, 100 + i as u64);
            if i % 2 == 0 {
                let _ = s_sync.remove_remote(a, "INBOX", &remote);
            } else {
                let mut patch = mail(&format!("Updated {i}"));
                patch["folder"] = json!("INBOX");
                patch["isRead"] = json!(true);
                let _ = s_sync.merge_remote(a, &remote, &patch, &[]);
            }
        }
    });

    let final_job = t_folder.join().unwrap();
    t_junk.join().unwrap();
    t_sync.join().unwrap();

    assert_eq!(
        s.deadlocks.load(Ordering::Relaxed),
        0,
        "concurrent folder batch, junk moves, and sync writes must produce zero deadlocks"
    );
    assert_eq!(
        final_job["committed"].as_u64().unwrap() + final_job["skipped"].as_u64().unwrap(),
        24
    );
    let mut folder_queued_count = 0_u64;
    for id in &ids {
        let actions = s.queued_actions(a, id).unwrap();
        assert_eq!(s.queue_count(a, id).unwrap() as usize, actions.len());
        match s.mail_record(a, id).unwrap() {
            None => {
                // Deleted cleanly by remove_remote before either writer ran.
                assert!(actions.is_empty());
            }
            Some(rec) => {
                assert_eq!(rec["folder"], "Junk", "surviving message must end in Junk locally");
                assert_eq!(actions.last().unwrap()["value"], "Junk");
                if actions.iter().any(|act| act["job"].is_string()) {
                    folder_queued_count += 1;
                    // Sync remove_remote must NOT mark `recheck` while a folder-job entry is queued.
                    assert!(
                        !s.rechecks(a).unwrap().contains(id),
                        "message with active folder job must not be marked recheck"
                    );
                }
            }
        }
    }
    assert_eq!(final_job["queued"].as_u64().unwrap(), folder_queued_count);

    // Part 2a: End-to-end delivery on Graph when a folder batch move to Trash is
    // queued first, then a junk move is queued on the same message -> both settle
    // cleanly in sequence and the message lands in Junk on the server and locally.
    let moves = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let moves_http = moves.clone();
    let (url, _) = graph_fixture(move |method, path, _, body, _| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/deleteditems") => (200, json!({"id": "trash-id"})),
        ("POST", "/v1.0/$batch") => {
            let responses: Vec<_> = body["requests"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    moves_http.lock().unwrap().push((val(r, "/url"), val(r, "/body/destinationId")));
                    json!({
                        "id": r["id"],
                        "status": 201,
                        "body": {"id": "msg-in-trash", "parentFolderId": "trash-id"}
                    })
                })
                .collect();
            (200, json!({"responses": responses}))
        }
        ("GET", "/v1.0/me/messages/msg-in-trash") => {
            (200, json!({"id": "msg-in-trash", "parentFolderId": "trash-id"}))
        }
        ("POST", "/v1.0/me/messages/msg-in-trash/move") => {
            let dest = val(&body, "/destinationId");
            moves_http.lock().unwrap().push((path.to_owned(), dest.clone()));
            (201, json!({"id": "msg-in-junk", "parentFolderId": dest}))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let dir2 = tempfile::tempdir().unwrap();
    let s2 = Store::open(dir2.path()).unwrap();
    let g_acct = outlook_account(&s2, &url);
    s2.change_folders(
        &g_acct,
        Some(&json!([
            {"id": "inbox-id", "name": "Inbox", "role": "inbox"},
            {"id": "trash-id", "name": "Deleted Items", "role": "trash", "verified": true},
            {"id": "junk-id", "name": "Junk Email", "role": "junk", "verified": true}
        ])),
        None,
    )
    .unwrap();
    for f in ["inbox-id", "trash-id"] {
        s2.folder_coverage(&g_acct, f, &json!({"read": true, "move": true, "writable": true}))
            .unwrap();
    }
    let mut g_msg = mail("Folder then Junk");
    g_msg["folder"] = json!("inbox-id");
    s2.merge_remote(&g_acct, "msg-in-inbox", &g_msg, &[]).unwrap();
    let g_id = s2.remote_id(&g_acct, "msg-in-inbox").unwrap().unwrap();

    let mut gj = folder_op(&s2, &g_acct, "folder-check", &folder_body(&s2, &g_acct, "inbox-id"));
    gj = folder_op(&s2, &g_acct, "folder-confirm", &gj);
    while gj["more"] == true {
        gj = folder_op(&s2, &g_acct, "folder-step", &gj);
    }
    // User marks it Junk after folder batch queued its move to Trash.
    s2.mail_action(&g_acct, &g_id, crate::junk::move_to("junk-id", None))
        .unwrap();
    assert_eq!(s2.queue_count(&g_acct, &g_id).unwrap(), 2);

    // Sync deletion while folder job is queued must NOT mark recheck or drop the message.
    s2.remove_remote(&g_acct, "inbox-id", "msg-in-inbox").unwrap();
    assert!(s2.rechecks(&g_acct).unwrap().is_empty());

    let cfg = s2.config(&g_acct).unwrap();
    jobs::drain_at(&s2, &g_acct, &cfg, 500).unwrap();

    let final_rec = s2.record(&g_acct, "Mail", &g_id).unwrap();
    assert_eq!(final_rec["folder"], "junk-id");
    assert_eq!(final_rec["remote"], "msg-in-junk");
    assert_eq!(s2.queue_count(&g_acct, &g_id).unwrap(), 0);
    for fam in ["pending", "pending-message", "dirty", "folder-job", "folder-target"] {
        assert!(!s2.has_keys(fam, &g_acct), "{fam} should be empty");
    }
    let log = moves.lock().unwrap();
    assert_eq!(log.len(), 2, "folder batch move then junk move: {log:?}");
    assert_eq!(log[0].1, "deleteditems");
    assert_eq!(log[1], ("/v1.0/me/messages/msg-in-trash/move".into(), "junk-id".into()));

    // Part 2b: IMAP folder batch move definitively refused (`NO [NOPERM]` with no
    // COPYUID/EXPUNGE/VANISHED evidence) settles as refused while preserving a
    // queued junk move, which then executes against the original Inbox UID in the
    // very same drain pass!
    let cert = crate::provider::fixtures::cert();
    let imap_state = Arc::new(Mutex::new(crate::provider::fixtures::ImapState {
        bulk_trash: true,
        // First UID MOVE (folder batch -> Papierkorb) is definitively refused;
        // second UID MOVE (queued junk move -> Junk) succeeds!
        move_replies: std::collections::VecDeque::from(["NO [NOPERM] Trash move denied".into()]),
        listed: vec![r#"(\HasNoChildren \Junk) "/" "Junk""#.into()],
        ..Default::default()
    }));
    let port = crate::provider::fixtures::imap(cert.server.clone(), imap_state.clone());
    let dir3 = tempfile::tempdir().unwrap();
    let s3 = Store::open(dir3.path()).unwrap();
    let i_acct = s3
        .connect_account(json!({
            "email": "imap-reconcile@x.test",
            "provider": "imap",
            "imapHost": "127.0.0.1",
            "imapPort": port,
            "imapTls": "STARTTLS",
            "smtpHost": "127.0.0.1",
            "smtpPort": 25,
            "smtpTls": "STARTTLS",
            "username": "u",
            "password": "p",
            "certificate": cert.pem,
            "testPinnedTls": true,
            "folders": [
                {"id": "INBOX", "name": "INBOX", "role": "inbox"},
                {"id": "Papierkorb", "name": "Papierkorb", "role": "trash", "verified": true},
                {"id": "Junk", "name": "Junk", "role": "junk", "verified": true}
            ]
        }))
        .unwrap();
    s3.folder_coverage(&i_acct, "INBOX", &json!({"validity": 42, "writable": true, "read": true, "move": true}))
        .unwrap();
    s3.folder_coverage(&i_acct, "Papierkorb", &json!({"validity": 99, "writable": true, "read": true, "move": true}))
        .unwrap();
    let orig_remote = crate::provider::imap::remote_key("INBOX", 42, 7);
    let mut i_msg = mail("Refused folder move then Junk");
    i_msg["folder"] = json!("INBOX");
    s3.merge_remote(&i_acct, &orig_remote, &i_msg, &[]).unwrap();
    let i_id = s3.remote_id(&i_acct, &orig_remote).unwrap().unwrap();

    let mut ij = folder_op(&s3, &i_acct, "folder-check", &folder_body(&s3, &i_acct, "INBOX"));
    ij = folder_op(&s3, &i_acct, "folder-confirm", &ij);
    while ij["more"] == true {
        ij = folder_op(&s3, &i_acct, "folder-step", &ij);
    }
    s3.mail_action(&i_acct, &i_id, crate::junk::move_to("Junk", None))
        .unwrap();
    assert_eq!(s3.queue_count(&i_acct, &i_id).unwrap(), 2);

    let cfg3 = s3.config(&i_acct).unwrap();
    jobs::drain_at(&s3, &i_acct, &cfg3, 600).unwrap();
    let final_imap_rec = s3.record(&i_acct, "Mail", &i_id).unwrap();
    assert_eq!(final_imap_rec["folder"], "Junk");
    assert_eq!(s3.queue_count(&i_acct, &i_id).unwrap(), 0);
    for fam in ["pending", "pending-message", "dirty"] {
        assert!(!s3.has_keys(fam, &i_acct), "{fam} should be empty");
    }
    let imap_moves = imap_state.lock().unwrap().moves.clone();
    assert_eq!(imap_moves, vec!["Papierkorb".to_owned(), "Junk".to_owned()]);
}

#[test]
fn legacy_v1_queue_index_migration_rebuilds_pending_message_and_preserves_dirty() {
    let dir = tempfile::tempdir().unwrap();
    let a = "acct-v1";
    let id = {
        let s = Store::open(dir.path()).unwrap();
        s.save_config(
            a,
            &json!({
                "id": a,
                "provider": "imap",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }),
        )
        .unwrap();
        let remote = crate::provider::imap::remote_key("INBOX", 11, 1);
        let mut m = mail("Two edits on v1 profile");
        m["folder"] = json!("INBOX");
        m["remote"] = json!(remote);
        s.merge_remote(a, &remote, &m, &[]).unwrap();
        let id = s.remote_id(a, &remote).unwrap().unwrap();
        s.mail_action(a, &id, json!({"type":"mark read"})).unwrap();
        s.mail_action(a, &id, json!({"type":"flag"})).unwrap();
        assert_eq!(s.queue_count(a, &id).unwrap(), 2);

        // Simulate a profile written by commit 9b73709: old marker "1",
        // old `queued` index intact, and no `pending-message` keys.
        s.downgrade_queue_index_to_v1().unwrap();
        assert_eq!(s.queue_index_marker().unwrap().as_deref(), Some(&b"1"[..]));
        assert!(s.has_keys("queued", a));
        assert!(!s.has_keys("pending-message", a));
        id
    };

    // Reopening upgrades v1 -> v2, rebuilds `pending-message`, and cleans up `queued`.
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(s.queue_index_marker().unwrap().as_deref(), Some(&b"2"[..]));
    assert!(s.has_keys("pending-message", a));
    assert!(!s.has_keys("queued", a));
    assert_eq!(s.queued_actions(a, &id).unwrap().len(), 2);

    // Acking the first edit must NOT clear `dirty` while the second edit is still pending.
    let pending = s.pending_after(a, None).unwrap();
    assert_eq!(pending.len(), 2);
    let remote = val(&s.record(a, "Mail", &id).unwrap(), "/remote");
    assert_eq!(
        s.ack_with_folder_outcome(a, &id, &pending[0].0, &remote, None, None).unwrap(),
        crate::store::AckOutcome::Applied
    );
    assert_eq!(s.queue_count(a, &id).unwrap(), 1, "dirty must stay 1 while second edit waits");
    assert!(s.has_keys("dirty", a));
    assert_eq!(s.queued_actions(a, &id).unwrap().len(), 1);

    // Acking the second edit clears `dirty`, `pending`, and `pending-message`.
    assert_eq!(
        s.ack_with_folder_outcome(a, &id, &pending[1].0, &remote, None, None).unwrap(),
        crate::store::AckOutcome::Applied
    );
    assert_eq!(s.queue_count(a, &id).unwrap(), 0);
    for fam in ["dirty", "pending", "pending-message", "queued"] {
        assert!(!s.has_keys(fam, a), "{fam} should be empty");
    }
}

#[test]
fn interrupted_v1_queue_index_migration_resumes_cleanly_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let a = "acct-v1-partial";
    let id = {
        let s = Store::open(dir.path()).unwrap();
        s.save_config(
            a,
            &json!({
                "id": a,
                "provider": "imap",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }),
        )
        .unwrap();
        let remote = crate::provider::imap::remote_key("INBOX", 12, 1);
        let mut m = mail("Partial migration test");
        m["folder"] = json!("INBOX");
        m["remote"] = json!(remote);
        s.merge_remote(a, &remote, &m, &[]).unwrap();
        let id = s.remote_id(a, &remote).unwrap().unwrap();
        s.mail_action(a, &id, json!({"type":"mark read"})).unwrap();
        s.mail_action(a, &id, json!({"type":"flag"})).unwrap();
        let pending = s.pending_after(a, None).unwrap();
        assert_eq!(pending.len(), 2);

        // Simulate a crash partway through v1 -> v2 migration:
        // marker is still "1", legacy `queued` still exists, and only the first
        // `pending-message` entry was written before interruption.
        s.downgrade_queue_index_to_v1().unwrap();
        s.put_pending_message_entry(a, &id, &pending[0].0).unwrap();
        assert_eq!(s.queued_actions(a, &id).unwrap().len(), 1);
        id
    };

    // Reopen reruns migration idempotently, backfills the second entry, cleans `queued`,
    // and advances the marker to "2".
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(s.queue_index_marker().unwrap().as_deref(), Some(&b"2"[..]));
    assert!(!s.has_keys("queued", a));
    assert_eq!(s.queued_actions(a, &id).unwrap().len(), 2);

    let pending = s.pending_after(a, None).unwrap();
    let remote = val(&s.record(a, "Mail", &id).unwrap(), "/remote");
    assert_eq!(
        s.ack_with_folder_outcome(a, &id, &pending[0].0, &remote, None, None).unwrap(),
        crate::store::AckOutcome::Applied
    );
    assert_eq!(s.queue_count(a, &id).unwrap(), 1);
    assert_eq!(
        s.ack_with_folder_outcome(a, &id, &pending[1].0, &remote, None, None).unwrap(),
        crate::store::AckOutcome::Applied
    );
    assert_eq!(s.queue_count(a, &id).unwrap(), 0);
}

#[test]
fn folder_job_skips_recheck_message_so_reconciliation_can_settle_deletion() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let locate_gone = Arc::new(AtomicBool::new(false));
    let locate_gone_http = locate_gone.clone();
    let r1_gets = Arc::new(AtomicUsize::new(0));
    let r1_gets_http = r1_gets.clone();
    let (url, _) = graph_fixture(move |method, path, _, body, _| match (method, path) {
        ("POST", "/v1.0/me/messages/r1/move") => graph_error(403, "ErrorAccessDenied"),
        ("GET", "/v1.0/me/messages/r1") => {
            if locate_gone_http.load(Ordering::Relaxed) {
                graph_error(404, "ErrorItemNotFound")
            } else if r1_gets_http.fetch_add(1, Ordering::SeqCst) == 0 {
                // Preflight GET before POST /move sees r1 still in Junk.
                (200, json!({"id": "r1", "parentFolderId": "junk-id"}))
            } else {
                // Follow-up reconciliation GET fails transiently so `recheck` stays.
                graph_error(503, "ErrorServerBusy")
            }
        }
        ("GET", "/v1.0/me/mailFolders/deleteditems") => (200, json!({"id": "trash-id"})),
        ("POST", "/v1.0/$batch") => {
            let responses: Vec<_> = body["requests"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    json!({
                        "id": r["id"],
                        "status": 201,
                        "body": {"id": "r2-in-trash", "parentFolderId": "trash-id"}
                    })
                })
                .collect();
            (200, json!({"responses": responses}))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });

    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.change_folders(
        &a,
        Some(&json!([
            {"id": "inbox-id", "name": "Inbox", "role": "inbox"},
            {"id": "trash-id", "name": "Deleted Items", "role": "trash", "verified": true},
            {"id": "junk-id", "name": "Junk Email", "role": "junk", "verified": true}
        ])),
        None,
    )
    .unwrap();
    for f in ["inbox-id", "trash-id", "junk-id"] {
        s.folder_coverage(&a, f, &json!({"read": true, "move": true, "writable": true}))
            .unwrap();
    }

    let mut m1 = mail("Refused move message");
    m1["folder"] = json!("junk-id");
    s.merge_remote(&a, "r1", &m1, &[]).unwrap();
    let id1 = s.remote_id(&a, "r1").unwrap().unwrap();

    let mut m2 = mail("Clean sibling in Inbox");
    m2["folder"] = json!("inbox-id");
    s.merge_remote(&a, "r2", &m2, &[]).unwrap();
    let id2 = s.remote_id(&a, "r2").unwrap().unwrap();

    // 1. Move m1 from Junk to Inbox; Graph refuses the move and follow-up locate returns 503.
    // This leaves m1 in inbox-id carrying `recheck` with NO `dirty` count.
    s.mail_action(&a, &id1, json!({"type":"move","value":"inbox-id"})).unwrap();
    let cfg = s.config(&a).unwrap();
    let _ = jobs::drain_at(&s, &a, &cfg, 100);
    assert_eq!(s.record(&a, "Mail", &id1).unwrap()["folder"], "inbox-id");
    assert_eq!(s.queue_count(&a, &id1).unwrap(), 0, "refused move cleared dirty");
    assert!(s.rechecks(&a).unwrap().contains(&id1), "m1 carries recheck");

    // 2. Run an offline folder operation on Inbox (move to Trash).
    // m1 must be skipped under the record lock because it carries `recheck`;
    // clean sibling m2 is committed normally.
    let mut job = folder_op(&s, &a, "folder-check", &folder_body(&s, &a, "inbox-id"));
    assert_eq!(job["phase"], "confirm");
    job = folder_op(&s, &a, "folder-confirm", &job);
    while job["more"] == true {
        job = folder_op(&s, &a, "folder-step", &job);
    }
    assert_eq!(job["skipped"], 1, "m1 with recheck must be skipped by folder apply");
    assert_eq!(job["committed"], 1, "clean m2 is committed");
    assert_eq!(job["queued"], 1);
    assert_eq!(s.queue_count(&a, &id1).unwrap(), 0, "no folder job queued on recheck message");
    assert_eq!(s.queue_count(&a, &id2).unwrap(), 1);

    // 3. Server now confirms m1 was deleted (404 ErrorItemNotFound).
    // Reconciliation settles m1's deletion cleanly without being blocked by any folder job,
    // and m2's folder job settles to Trash in the same drain.
    locate_gone.store(true, Ordering::Relaxed);
    let _ = jobs::drain_at(&s, &a, &cfg, 10_000);
    assert!(s.mail_record(&a, &id1).unwrap().is_none(), "deleted m1 settled cleanly");
    assert_eq!(s.record(&a, "Mail", &id2).unwrap()["folder"], "trash-id");
    for fam in ["recheck", "pending", "pending-message", "dirty", "folder-job", "folder-target"] {
        assert!(!s.has_keys(fam, &a), "{fam} should be empty after reconciliation and drain");
    }
}

#[test]
fn folder_job_skips_recheck_message_and_reconciliation_places_survivor() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let locate_ready = Arc::new(AtomicBool::new(false));
    let locate_ready_http = locate_ready.clone();
    let r1_gets = Arc::new(AtomicUsize::new(0));
    let r1_gets_http = r1_gets.clone();
    let (url, _) = graph_fixture(move |method, path, _, _, _| match (method, path) {
        ("POST", "/v1.0/me/messages/r1/move") => graph_error(403, "ErrorAccessDenied"),
        ("GET", "/v1.0/me/messages/r1") => {
            if locate_ready_http.load(Ordering::Relaxed) {
                (
                    200,
                    json!({
                        "id": "r1",
                        "parentFolderId": "archive-id",
                        "isRead": true,
                        "flag": {"flagStatus": "flagged"},
                        "categories": ["Important"],
                        "inferenceClassification": "focused"
                    }),
                )
            } else if r1_gets_http.fetch_add(1, Ordering::SeqCst) == 0 {
                (200, json!({"id": "r1", "parentFolderId": "junk-id"}))
            } else {
                graph_error(503, "ErrorServerBusy")
            }
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });

    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.change_folders(
        &a,
        Some(&json!([
            {"id": "inbox-id", "name": "Inbox", "role": "inbox"},
            {"id": "trash-id", "name": "Deleted Items", "role": "trash", "verified": true},
            {"id": "junk-id", "name": "Junk Email", "role": "junk", "verified": true},
            {"id": "archive-id", "name": "Archive", "role": "archive"}
        ])),
        None,
    )
    .unwrap();
    for f in ["inbox-id", "trash-id", "junk-id"] {
        s.folder_coverage(&a, f, &json!({"read": true, "move": true, "writable": true}))
            .unwrap();
    }

    let mut m1 = mail("Surviving refused message");
    m1["folder"] = json!("junk-id");
    m1["isRead"] = json!(false);
    s.merge_remote(&a, "r1", &m1, &[]).unwrap();
    let id1 = s.remote_id(&a, "r1").unwrap().unwrap();

    // 1. Refused move + 503 lookup leaves m1 in inbox-id with `recheck` and `dirty == 0`.
    s.mail_action(&a, &id1, json!({"type":"move","value":"inbox-id"})).unwrap();
    let cfg = s.config(&a).unwrap();
    let _ = jobs::drain_at(&s, &a, &cfg, 100);
    assert_eq!(s.queue_count(&a, &id1).unwrap(), 0);
    assert!(s.rechecks(&a).unwrap().contains(&id1));

    // 2. Offline folder job on inbox-id skips m1 and completes without queuing it.
    let mut job = folder_op(&s, &a, "folder-check", &folder_body(&s, &a, "inbox-id"));
    assert_eq!(job["phase"], "confirm");
    job = folder_op(&s, &a, "folder-confirm", &job);
    while job["more"] == true {
        job = folder_op(&s, &a, "folder-step", &job);
    }
    assert_eq!(job["skipped"], 1);
    assert_eq!(job["committed"], 0);
    assert_eq!(job["queued"], 0);
    assert_eq!(job["phase"], "complete");

    // 3. Reconciliation succeeds later: m1 survives and is placed in archive-id with server flags.
    locate_ready.store(true, Ordering::Relaxed);
    jobs::drain_at(&s, &a, &cfg, 10_000).unwrap();
    let settled = s.record(&a, "Mail", &id1).unwrap();
    assert_eq!(settled["folder"], "archive-id");
    assert_eq!(settled["isRead"], true);
    assert_eq!(settled["flagged"], true);
    assert_eq!(settled["categories"], json!(["Important"]));
    for fam in ["recheck", "pending", "pending-message", "dirty", "folder-job", "folder-target"] {
        assert!(!s.has_keys(fam, &a), "{fam} should be empty");
    }
}

mod toolbar {
    use slint::ComponentHandle;
    use std::time::Duration;
    slint::slint! {
        #[edition = "1.19"]
        // The copy of Maktab-Kit that build.rs keeps for this macro.
        #[library_path(maktab_kit) = "target/maktab-kit-ui"]
        import { ToolbarToggle, IconAction, InfoBar, Tips } from "src/ui/widgets.slint";
        export component Probe inherits Window {
            in property <bool> active;
            in property <string> action;
            out property <bool> checked: toggle.accessible-checked;
            out property <bool> checkable: toggle.accessible-checkable;
            out property <string> label: toggle.accessible-label;
            out property <string> tip: Tips.message;
            out property <image> glyph: refresh.icon;
            public function focus-toggle() { toggle.focus(); }
            toggle := ToolbarToggle { x: 0px; y: 0px; command: root.action; selected: root.active; }
            refresh := IconAction { x: 40px; y: 0px; command: "Refresh"; }
            named := ToolbarToggle { x: 80px; y: 0px; command: "Focused"; name: "Focused Inbox"; hint: "Turn off Focused Inbox"; selected: true; }
            out property <string> named-label: named.accessible-label;
        }
        export component InfoBarProbe inherits Window {
            in property <bool> rtl;
            in property <string> warning: @tr("Pictures were blocked to protect your privacy");
            // What the bar says and calls its first action in its other state.
            in property <string> warning-other;
            in property <string> a1-other;
            in property <length> bar-w: 640px;
            in property <string> sender: "alice@example.test";
            in property <string> a2-text: @tr("Always allow sender");
            in property <string> a1-text: @tr("Download pictures");
            in property <string> a1-hint: @tr("Download pictures for this message");
            in property <string> a2-hint: @tr("Always allow pictures from {}", root.sender);
            in property <bool> wrap;
            in property <bool> stack;
            out property <bool> stacked: bar.stacked;
            out property <bool> split: bar.split-rows;
            out property <length> a1-y: bar.action1-y;
            out property <length> a2-y: bar.action2-y;
            out property <length> msg-h: bar.message-height;
            in-out property <int> hits1;
            in-out property <int> hits2;
            // Takes the keys away from the bar.
            public function unfocus() { away.focus(); }
            away := FocusScope { x: 0px; y: 0px; width: 0px; height: 0px; }
            out property <length> bar-h: bar.bar-height;
            out property <length> icon-x: bar.icon-x;
            out property <length> icon-w: bar.icon-width;
            out property <length> msg-x: bar.message-x;
            out property <length> msg-w: bar.message-width;
            out property <length> a1-x: bar.action1-x;
            out property <length> a1-w: bar.action1-width;
            out property <length> a2-x: bar.action2-x;
            out property <length> a2-w: bar.action2-width;
            out property <string> bar-label: bar.accessible-label;
            out property <string> a1-label: bar.action1-label;
            out property <string> a2-label: bar.action2-label;
            out property <string> tip: Tips.message;
            bar := InfoBar {
                x: 0px;
                y: 0px;
                width: root.bar-w;
                rtl: root.rtl;
                wrap: root.wrap;
                stack: root.stack;
                action1 => { root.hits1 += 1; }
                action2 => { root.hits2 += 1; }
                message: root.warning;
                message-other: root.warning-other;
                action1-other: root.a1-other;
                action1-text: root.a1-text;
                action1-hint: root.a1-hint;
                action2-text: root.a2-text;
                action2-hint: root.a2-hint;
            }
        }
    }

    #[test]
    fn toolbar_icons_and_shortcuts() {
        use crate::{Desktop, Toolbar};
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        let toolbar = ui.global::<Toolbar>();
        for name in [
            "New folder", "Categorize", "Archive", "More", "Accept", "Tentative", "Decline",
            "Add account", "Sender name", "Signature", "Automatic replies", "Remove account", "Edit", "Retry", "Toggle",
            "Run on folder", "Edit time", "Cancel & edit", "Send now", "Cancel send", "Complete",
            "Threads", "List", "Filter", "Focused", "All mail", "Junk", "Not junk", "Block sender",
            "Junk email", "Junk email options…", "Junk email options", "Bold", "Italic",
            "Underline", "Bullets", "Numbers", "Small", "Large", "Clear", "Link", "Insert picture",
            "Paste picture",
        ] {
            let tool = toolbar.invoke_lookup(name.into());
            assert!(tool.icon.size().width > 0 && !tool.hint.trim().is_empty(), "{name}");
        }
        for (name, windows, mac) in [
            ("Compose", "Ctrl+N", "Cmd+N"),
            ("New", "Ctrl+N", "Cmd+N"),
            ("New event", "Ctrl+N", "Cmd+N"),
            ("Refresh", "F5", "Cmd+K"),
            ("Reply", "Ctrl+R", "Cmd+R"),
            ("Reply all", "Ctrl+Shift+R", "Cmd+Shift+R"),
            ("Forward", "Ctrl+F", "Cmd+J"),
            ("Print", "Ctrl+P", "Cmd+P"),
            ("Move", "Ctrl+Shift+V", "Cmd+Shift+M"),
            ("Toggle star", "Insert", "Cmd+Shift+G"),
            ("Mark read", "Ctrl+Q", "Cmd+T"),
            ("Mark unread", "Ctrl+U", "Cmd+Shift+T"),
            ("Trash", "Del", "Del"),
            ("Delete", "Del", "Del"),
            ("Previous period", "PgUp", "PgUp"),
            ("Next period", "PgDn", "PgDn"),
            ("Today", "T", "T"),
        ] {
            for (is_mac, key) in [(false, windows), (true, mac)] {
                toolbar.set_mac(is_mac);
                let tool = toolbar.invoke_lookup(name.into());
                assert!(tool.icon.size().width > 0, "{name}");
                assert!(tool.hint.ends_with(&format!(" ({key})")), "{name}: {}", tool.hint);
            }
        }
    }

    #[test]
    fn toolbar_toggle_accessibility_and_delayed_hints() {
        use i_slint_backend_testing::mock_elapsed_time;
        use slint::{platform::WindowEvent, LogicalPosition};
        i_slint_backend_testing::init_no_event_loop();
        let ui = Probe::new().unwrap();
        ui.window().set_size(slint::LogicalSize::new(100., 40.));
        ui.show().unwrap();
        assert!(ui.get_glyph().size().width > 0);
        assert_eq!(ui.get_named_label(), "Focused Inbox");
        for name in ["Threads", "Filter", "Focused"] {
            ui.set_action(name.into());
            assert_eq!(ui.get_label(), name);
            assert!(ui.get_checkable());
            for active in [true, false] {
                ui.set_active(active);
                assert_eq!(ui.get_checked(), active);
            }
        }
        let tick = |ms| mock_elapsed_time(Duration::from_millis(ms));
        ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(55., 12.) });
        tick(1);
        tick(400);
        assert_eq!(ui.get_tip(), "");
        tick(120);
        assert_eq!(ui.get_tip(), "Refresh (F5)");
        ui.window().dispatch_event(WindowEvent::PointerExited);
        tick(1);
        assert_eq!(ui.get_tip(), "");
        ui.invoke_focus_toggle();
        tick(1);
        tick(510);
        assert_eq!(ui.get_tip(), "Focused");
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
        assert_eq!(ui.get_tip(), "");
    }

    fn link_warning() -> InfoBarProbe {
        use crate::pictures::{self, BlockReason, Decision, PolicyInput};
        i_slint_backend_testing::init_no_event_loop();
        let ui = InfoBarProbe::new().unwrap();
        let desktop = crate::Desktop::new().unwrap();
        let policy = PolicyInput {
            sender: "x@airline-example.test".into(),
            trusted_auth_host: "mx.test".into(),
            auth_headers: vec![pictures::AuthHeader {
                kind: pictures::AuthHeaderKind::Auth,
                value: "mx.test; dkim=pass header.d=airline-example.test".into(),
                above_boundary: true,
            }],
            html: r#"<a href="https://click.tracker-example.test/abc">airline-example.test</a>
                <a href="https://click.tracker-example.test/def">payments-example.test</a>"#.into(),
            ..Default::default()
        };
        let (decision, link) = pictures::decide_pictures_with_link(&policy, |_, _| false);
        let Decision::Block(reason) = decision else { panic!("expected link warning") };
        assert_eq!(reason, BlockReason::LinkDomainMismatch);
        pictures::set_picture_reason(&desktop, Some(reason), link);
        assert_eq!(desktop.get_picture_block_reason(), "suspicious");
        ui.set_warning(desktop.get_suspicious_picture_message());
        ui.set_wrap(true);
        ui.set_a2_text("".into());
        ui
    }

    #[test]
    fn suspicious_reasons_wrap() {
        let ui = link_warning();
        ui.set_bar_w(260.);
        for rtl in [false, true] {
            ui.set_rtl(rtl);
            let h = ui.get_bar_h();
            assert!(h > 30., "expected wrapped warning, got {h}px");
            if rtl {
                assert!(ui.get_a1_x() + ui.get_a1_w() <= ui.get_msg_x());
            } else {
                assert!(ui.get_msg_x() + ui.get_msg_w() <= ui.get_a1_x());
            }
        }
    }

    #[test]
    fn suspicious_reasons_hosts() {
        let ui = link_warning();
        let label = ui.get_bar_label();
        assert!(label.contains("payments-example.test") && label.contains("click.tracker-example.test"), "{label}");
        assert!(label.contains(&crate::bidi::safe_address("payments-example.test")));
        assert!(label.contains(&crate::bidi::safe_address("click.tracker-example.test")));
        assert!(!label.contains('…') && !label.contains("..."));
    }

    #[test]
    fn suspicious_reasons_clear_previous_hosts() {
        use crate::pictures::{self, BlockReason, PolicyInput};
        i_slint_backend_testing::init_no_event_loop();
        let desktop = crate::Desktop::new().unwrap();
        let policy = PolicyInput {
            html: r#"<a href="https://evil.test">bank-example.test</a>"#.into(),
            ..Default::default()
        };
        let (_, link) = pictures::decide_pictures_with_link(&policy, |_, _| false);
        pictures::set_picture_reason(&desktop, Some(BlockReason::LinkDomainMismatch), link);
        assert!(desktop.get_suspicious_picture_message().contains("bank-example.test"));
        for (reason, text) in [
            (BlockReason::AuthFailure, "failed authentication"),
            (BlockReason::DisplayNameImpersonation, "different email address"),
            (BlockReason::ProviderSpamFlag, "marked this message as spam"),
        ] {
            pictures::set_picture_reason(&desktop, Some(reason), None);
            assert_eq!(desktop.get_picture_block_reason(), "suspicious");
            assert!(desktop.get_suspicious_picture_message().contains(text));
            assert!(desktop.get_picture_warning().shown.is_empty());
            assert!(desktop.get_picture_warning().target.is_empty());
        }
    }

    #[test]
    fn suspicious_reasons_name_the_unrelated_organization() {
        use crate::pictures::{self, AuthHeader, AuthHeaderKind, BlockReason, Decision, PathHints, PolicyInput};
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        i_slint_backend_testing::init_no_event_loop();
        let desktop = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&desktop);
        // Named by its own stamp, or shown only by stamps too many to keep.
        for (orgs, more_orgs, text) in [
            (vec!["relay-example.onmicrosoft.com".to_owned()], false, "relayed this message as if it came from"),
            (vec![], true, "relayed this message through Microsoft 365"),
        ] {
            let named = !orgs.is_empty();
            let policy = PolicyInput {
                sender: "noreply@harbor-example.test".into(),
                trusted_auth_host: "mx.test".into(),
                auth_headers: vec![AuthHeader {
                    kind: AuthHeaderKind::Auth,
                    value: "mx.test; spf=pass smtp.mailfrom=harbor-example.test; dmarc=pass header.from=harbor-example.test".into(),
                    above_boundary: true,
                }],
                path_hints: PathHints {
                    orgs,
                    more_orgs,
                    hybrid: true,
                    sfp_1501: true,
                    ..Default::default()
                },
                ..Default::default()
            };
            let verdict = pictures::judge_pictures(&policy, |_, _| false);
            let Decision::Block(reason) = verdict.decision else { panic!("expected a warning") };
            assert_eq!(reason, BlockReason::ForeignTenant);
            pictures::set_picture_reason(&desktop, Some(reason), verdict.detail);
            assert_eq!(desktop.get_picture_block_reason(), "suspicious");
            let message = desktop.get_suspicious_picture_message();
            assert!(message.contains(text), "{message}");
            assert_eq!(
                message.contains(&crate::bidi::safe_address("relay-example.onmicrosoft.com")),
                named,
                "{message}"
            );
            assert!(message.contains(&crate::bidi::safe_address("harbor-example.test")), "{message}");
        }
        // Without a relay marker the same finding is a note, not a warning.
        let policy = PolicyInput {
            sender: "noreply@harbor-example.test".into(),
            trusted_auth_host: "mx.test".into(),
            auth_headers: vec![AuthHeader {
                kind: AuthHeaderKind::Auth,
                value: "mx.test; spf=pass smtp.mailfrom=harbor-example.test; dmarc=pass header.from=harbor-example.test".into(),
                above_boundary: true,
            }],
            path_hints: PathHints {
                orgs: vec!["parent-example.test".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let verdict = pictures::judge_pictures(&policy, |_, _| false);
        assert_eq!(verdict.decision, Decision::Allow);
        assert!(verdict.detail.is_none());
        pictures::set_picture_reason(&desktop, None, verdict.detail);
        pictures::set_authorship_note(&desktop, &verdict.authorship, &policy.sender);
        assert_eq!(desktop.get_picture_block_reason(), "");
        let note = desktop.get_authorship_message();
        assert!(
            note.starts_with("We checked how this message arrived, but couldn't confirm it came from ")
                && note.contains("It arrived through the Microsoft 365 organization"),
            "{note}"
        );
        assert!(note.contains(&crate::bidi::safe_address("parent-example.test")), "{note}");
        assert!(note.contains(&crate::bidi::safe_address("harbor-example.test")), "{note}");
    }

    #[test]
    fn path_only_mail_shows_a_neutral_note_and_never_a_verified_one() {
        use crate::pictures::{self, Authorship};
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        i_slint_backend_testing::init_no_event_loop();
        let desktop = crate::Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&desktop);
        let sender = "noreply@harbor-example.test";
        let domain = crate::bidi::safe_address("harbor-example.test");
        pictures::set_authorship_note(&desktop, &Authorship::PathOnly { relay: "outlook.com".into() }, sender);
        let note = desktop.get_authorship_message();
        assert_eq!(
            note,
            format!(
                "This message came through {}'s mail servers, but we couldn't confirm {domain} sent it.",
                crate::bidi::safe_address("outlook.com")
            )
        );
        for unnamed in [
            Authorship::PathOnly { relay: String::new() },
            Authorship::ForeignTenant { org: String::new(), relayed: false },
        ] {
            pictures::set_authorship_note(&desktop, &unnamed, sender);
            let note = desktop.get_authorship_message();
            assert_eq!(
                note,
                format!("We checked how this message arrived, but couldn't confirm it came from {domain}."),
                "{unnamed:?}"
            );
        }
        for quiet in [
            Authorship::Signed("harbor-example.test".into()),
            Authorship::ForeignTenant { org: "relay-example.onmicrosoft.com".into(), relayed: true },
            Authorship::Failed,
            Authorship::Unknown,
        ] {
            pictures::set_authorship_note(&desktop, &quiet, sender);
            assert_eq!(desktop.get_authorship_message(), "", "{quiet:?}");
        }
    }

    /// The bar at widths set by the test, a little over and a little under
    /// each of the two widths where its arrangement changes. The keys reach
    /// both actions and take them, however they are arranged.
    #[test]
    fn sixteenth_05_a_bar_puts_its_actions_under_its_words_exactly_where_they_stop_fitting_beside() {
        use slint::platform::{Key, WindowEvent};
        i_slint_backend_testing::init_no_event_loop();
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let rtl = lang == crate::i18n::Lang::Ar;
            let ui = InfoBarProbe::new().unwrap();
            ui.window().set_size(slint::LogicalSize::new(900., 300.));
            ui.show().unwrap();
            ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
            ui.set_rtl(rtl);
            ui.set_stack(true);
            // The words of the app in this language, as far as the probe is given them.
            ui.set_warning(crate::i18n::tr("This sender is blocked. Pictures were blocked to help protect your privacy.").into());
            ui.set_a2_text(crate::i18n::tr("Always allow sender").into());
            ui.set_a1_text(crate::i18n::tr("Download pictures").into());
            if rtl {
                let shown = [crate::i18n::tr("Download pictures"), crate::i18n::tr("Always allow sender")];
                assert!(shown.iter().all(|text| !text.is_ascii()), "the buttons are not translated: {shown:?}");
            }
            let hints = [crate::i18n::tr("Download pictures for this message").to_owned(), crate::i18n::tr1("Always allow pictures from {}", &"alice@example.test")];
            ui.set_a1_hint(hints[0].as_str().into());
            ui.set_a2_hint(hints[1].as_str().into());
            if rtl {
                assert!(!ui.get_bar_label().is_ascii(), "the words are not translated: {:?}", ui.get_bar_label());
                assert!(hints.iter().all(|h| !h.starts_with("Download") && !h.starts_with("Always")) && hints[1].contains("alice@example.test"), "the hints are not translated: {hints:?}");
            }
            // How wide each action is where there is room for everything.
            ui.set_bar_w(900.);
            let (n1, n2) = (ui.get_a1_w(), ui.get_a2_w());
            assert!(!ui.get_stacked() && n1 > 40. && n2 > 40., "{n1} and {n2}");
            // Under this the words have less than 150 beside the actions; under that the actions do not fit one row.
            let (under, apart) = (n1 + n2 + 199., n1 + n2 + 20.);
            assert!(apart + 10. < under);
            for (width, stacked, split) in [(under + 3., false, false), (under - 3., true, false), (apart + 3., true, false), (apart - 3., true, true)] {
                ui.set_bar_w(width);
                let what = format!("{width} wide, right to left {rtl}");
                assert_eq!((ui.get_stacked(), ui.get_split()), (stacked, split), "{what}");
                let (a1, a2) = ((ui.get_a1_x(), ui.get_a1_y(), ui.get_a1_w()), (ui.get_a2_x(), ui.get_a2_y(), ui.get_a2_w()));
                let (msg_x, msg_w, msg_h, bar_h) = (ui.get_msg_x(), ui.get_msg_w(), ui.get_msg_h(), ui.get_bar_h());
                // Neither action is cut short, and both are whole on the bar.
                assert!((a1.2 - n1).abs() < 0.5 && (a2.2 - n2).abs() < 0.5, "{what}: the actions are {} and {} wide, of {n1} and {n2}", a1.2, a2.2);
                for a in [a1, a2] {
                    assert!(a.0 >= 7.5 && a.0 + a.2 <= width - 7.5 && a.1 >= 0. && a.1 + 22. <= bar_h + 0.5, "{what}: an action is at {a:?} on a bar {width} by {bar_h}");
                }
                if !stacked {
                    // Beside the words, on one line with each other.
                    assert!((a1.1 - a2.1).abs() < 0.5 && (bar_h - msg_h).abs() < 0.5, "{what}");
                    assert!(msg_w >= 149.5, "{what}: the words have {msg_w}");
                    if rtl {
                        assert!(msg_x >= a1.0 + a1.2 + 7.5 && a2.0 + a2.2 <= a1.0, "{what}: {msg_x}, {a1:?}, {a2:?}");
                    } else {
                        assert!(msg_x + msg_w <= a1.0 - 7.5 && a1.0 + a1.2 <= a2.0, "{what}: {msg_x} + {msg_w}, {a1:?}, {a2:?}");
                    }
                } else {
                    // Under the words, which have the bar's whole width beside the icon.
                    assert!(a1.1 >= msg_h - 0.5 && a2.1 >= msg_h - 0.5, "{what}: the actions are at {} and {} under words {msg_h} high", a1.1, a2.1);
                    assert!(msg_w >= width - 38., "{what}: the words have {msg_w}");
                    let (icon, icon_w) = (ui.get_icon_x(), ui.get_icon_w());
                    assert!(if rtl { icon >= msg_x + msg_w } else { icon + icon_w <= msg_x }, "{what}: the icon at {icon} is not beside the words");
                    let rows = if split { 2. } else { 1. };
                    assert!((bar_h - msg_h - 26. * rows).abs() < 0.5, "{what}: the bar is {bar_h} high for words {msg_h} high and {rows} rows");
                    if split {
                        // A row each, the first over the second, both at the far edge.
                        assert!((a2.1 - a1.1 - 26.).abs() < 0.5, "{what}: {a1:?} and {a2:?}");
                        for a in [a1, a2] {
                            let edge = if rtl { a.0 - 8. } else { width - 8. - a.0 - a.2 };
                            assert!(edge.abs() < 0.5, "{what}: an action is {edge} from the far edge");
                        }
                    } else {
                        assert!((a1.1 - a2.1).abs() < 0.5, "{what}");
                        assert!(if rtl { a2.0 + a2.2 <= a1.0 - 3. } else { a1.0 + a1.2 <= a2.0 - 3. }, "{what}: {a1:?} and {a2:?}");
                    }
                }
                // Each button tells a screen reader what it does, in this language. The probe is
                // compiled without its tree of elements, so nothing can be looked up in it: a
                // button is known by what the bar says of it, and where each stands, the first
                // before the second as they are read, is held by the places checked above. The
                // order a screen reader goes through them is checked where there is a tree to
                // look in: on the bar of the window itself, in `fourteenth_09` and `fifteenth_04`.
                assert_eq!([ui.get_a1_label().to_string(), ui.get_a2_label().to_string()], hints, "{what}");
                // Tab goes to the first action and then the second, Shift+Tab back, and Enter and Space take them.
                let (h1, h2) = (ui.get_hits1(), ui.get_hits2());
                let key = |text: slint::SharedString| {
                    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
                };
                // The keys start outside the bar.
                ui.invoke_unfocus();
                key(Key::Tab.into());
                key(Key::Return.into());
                assert_eq!((ui.get_hits1(), ui.get_hits2()), (h1 + 1, h2), "{what}: Tab and Enter");
                key(Key::Tab.into());
                key(" ".into());
                assert_eq!((ui.get_hits1(), ui.get_hits2()), (h1 + 1, h2 + 1), "{what}: Tab again and Space");
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
                key(Key::Backtab.into());
                ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
                key(Key::Return.into());
                assert_eq!((ui.get_hits1(), ui.get_hits2()), (h1 + 2, h2 + 1), "{what}: Shift+Tab and Enter");
            }
            ui.hide().unwrap();
        }
    }

    /// The bar about colours has two states: other words and another name
    /// for its button. It keeps room for the longer of each, so it is one
    /// size in both, on either side of the width where its button goes
    /// under its words and on that width itself. The width is reckoned
    /// from how wide each caption is found to be, alone. The keys stay on
    /// the button while the bar turns from one state to the other.
    #[test]
    fn twenty_first_08_the_bar_about_colours_is_one_size_in_both_states_and_keeps_the_keys() {
        use slint::platform::{Key, WindowEvent};
        i_slint_backend_testing::init_no_event_loop();
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let rtl = lang == crate::i18n::Lang::Ar;
            let ui = InfoBarProbe::new().unwrap();
            ui.window().set_size(slint::LogicalSize::new(900., 300.));
            ui.show().unwrap();
            ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
            ui.set_rtl(rtl);
            ui.set_stack(true);
            ui.set_a2_text("".into());
            ui.set_a2_hint("".into());
            let states = [
                (crate::i18n::tr("Colors were adapted to the dark theme."), crate::i18n::tr("Show original colors"), crate::i18n::tr("Show this message in the colors its sender chose")),
                (crate::i18n::tr("This message is shown in its original colors."), crate::i18n::tr("Adapt colors"), crate::i18n::tr("Adapt the colors of this message to the dark theme")),
            ];
            if rtl {
                assert!(states.iter().all(|s| !s.0.is_ascii() && !s.1.is_ascii() && !s.2.is_ascii()), "the bar is not translated: {states:?}");
            }
            // One state of the bar, with or without room kept for the other.
            let show = |state: usize, kept: bool| {
                let (says, button, hint) = states[state];
                let (other_says, other_button, _) = states[1 - state];
                ui.set_warning(says.into());
                ui.set_a1_text(button.into());
                ui.set_a1_hint(hint.into());
                ui.set_warning_other(if kept { other_says } else { "" }.into());
                ui.set_a1_other(if kept { other_button } else { "" }.into());
            };
            // How wide each caption is alone, where there is room for everything.
            ui.set_bar_w(900.);
            show(0, false);
            let first = ui.get_a1_w();
            show(1, false);
            let second = ui.get_a1_w();
            assert!(first > 40. && second > 40. && (first - second).abs() > 2., "right to left {rtl}: the captions are {first} and {second} wide, and the test tests nothing");
            let wider = first.max(second);
            // Beside the button the words have what is left of the bar after its padding
            // (8 each side), its icon (14 and 7), and 8 before the button: under 150 of
            // that, the button goes under the words.
            let boundary = wider + 8. + 8. + 14. + 7. + 8. + 150.;
            // Without room kept, a bar between the two captions' own boundaries is another shape in each state.
            ui.set_bar_w(first.min(second) + 195. + (first - second).abs() / 2.);
            show(0, false);
            let one = ui.get_stacked();
            show(1, false);
            assert_ne!(one, ui.get_stacked(), "right to left {rtl}: both states have one shape without room kept, and the test tests nothing");
            for width in [900., boundary + 0.5, boundary, boundary - 0.5, boundary - 40.] {
                ui.set_bar_w(width);
                let what = format!("{width} wide where the button goes under at {boundary}, right to left {rtl}");
                let mut seen = Vec::new();
                for state in [0, 1, 0] {
                    show(state, true);
                    assert_eq!(ui.get_a1_label(), states[state].2, "{what}");
                    assert_eq!(ui.get_bar_label(), states[state].0, "{what}");
                    seen.push((ui.get_stacked(), ui.get_a1_w(), ui.get_a1_x(), ui.get_a1_y(), ui.get_bar_h(), ui.get_msg_x(), ui.get_msg_w()));
                }
                assert_eq!(seen[0], seen[1], "{what}: the bar is another size in its other state");
                assert_eq!(seen[0], seen[2], "{what}");
                assert_eq!(seen[0].0, width < boundary, "{what}: the button is under the words");
                assert!((seen[0].1 - wider).abs() < 0.5, "{what}: the button is {} wide, and the wider caption needs {wider}", seen[0].1);
            }
            // The keys: Tab reaches the button and Enter takes it. The bar turns to its other
            // state, and the keys are still on the button: Space takes it. It turns back and
            // its button goes beside its words in a wider bar: Enter takes it still.
            let key = |text: slint::SharedString| {
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            };
            let taken = ui.get_hits1();
            ui.set_bar_w(boundary - 0.5);
            show(0, true);
            ui.invoke_unfocus();
            key(Key::Tab.into());
            key(Key::Return.into());
            assert_eq!(ui.get_hits1(), taken + 1, "right to left {rtl}: Tab and Enter");
            show(1, true);
            key(" ".into());
            assert_eq!(ui.get_hits1(), taken + 2, "right to left {rtl}: the keys left the button when the bar turned");
            show(0, true);
            ui.set_bar_w(boundary + 40.);
            key(Key::Return.into());
            assert_eq!(ui.get_hits1(), taken + 3, "right to left {rtl}: the keys left the button when it went beside the words");
            assert_eq!(ui.get_hits2(), 0, "right to left {rtl}");
            ui.hide().unwrap();
        }
    }

    #[test]
    fn picture_infobar_headless_geometry_ltr_and_rtl() {
        use i_slint_backend_testing::mock_elapsed_time;
        use slint::{platform::WindowEvent, LogicalPosition};
        i_slint_backend_testing::init_no_event_loop();
        let ui = InfoBarProbe::new().unwrap();
        ui.window().set_size(slint::LogicalSize::new(640., 40.));
        ui.show().unwrap();

        // LTR: single thin row (28..=32px), leading icon on left, compact actions on trailing right.
        ui.set_rtl(false);
        let h = ui.get_bar_h();
        assert!((28.0..=32.0).contains(&h), "bar height should be 28-32px, got {h}");
        assert_eq!(ui.get_bar_label(), "Pictures were blocked to protect your privacy");
        assert_eq!(ui.get_a1_label(), "Download pictures for this message");
        assert_eq!(ui.get_a2_label(), "Always allow pictures from alice@example.test");

        let (ltr_icon_x, icon_w) = (ui.get_icon_x(), ui.get_icon_w());
        let (ltr_msg_x, ltr_msg_w) = (ui.get_msg_x(), ui.get_msg_w());
        let (ltr_a1_x, a1_w) = (ui.get_a1_x(), ui.get_a1_w());
        let (ltr_a2_x, a2_w) = (ui.get_a2_x(), ui.get_a2_w());
        assert!(ltr_icon_x < ltr_msg_x, "icon leads message in LTR");
        assert!(ltr_msg_w > 120.0, "message has room in LTR: {ltr_msg_w}");
        assert!(ltr_msg_x + ltr_msg_w <= ltr_a1_x, "message does not overlap action1 in LTR");
        assert!(ltr_a1_x > 300.0, "actions sit on the trailing (right) side in LTR: {ltr_a1_x}");
        assert!(ltr_a1_x + a1_w <= ltr_a2_x, "action1 precedes action2 in LTR");
        assert!(ltr_a2_x + a2_w <= 640.0, "action2 stays inside bar width");
        assert!(a1_w < 200.0 && a2_w < 260.0, "actions stay compact (not full-width)");

        // Hover tooltip on action1 works with delayed hint.
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(ltr_a1_x + a1_w / 2.0, 15.0),
        });
        mock_elapsed_time(Duration::from_millis(520));
        assert_eq!(ui.get_tip(), "Download pictures for this message");
        ui.window().dispatch_event(WindowEvent::PointerExited);
        mock_elapsed_time(Duration::from_millis(10));
        assert_eq!(ui.get_tip(), "");

        // RTL: mirrored across the 640px bar — icon on right, actions on trailing (left) side.
        ui.set_rtl(true);
        assert_eq!(ui.get_bar_h(), h, "RTL stays one single row");
        let rtl_icon_x = ui.get_icon_x();
        let (rtl_msg_x, rtl_msg_w) = (ui.get_msg_x(), ui.get_msg_w());
        let rtl_a1_x = ui.get_a1_x();
        let rtl_a2_x = ui.get_a2_x();
        assert!(rtl_a2_x < rtl_a1_x, "action2 sits at outermost trailing (left) edge in RTL");
        assert!(rtl_a1_x + a1_w <= rtl_msg_x, "actions precede message on left in RTL");
        assert!(rtl_msg_x + rtl_msg_w <= rtl_icon_x, "message precedes icon in RTL");
        assert!(rtl_icon_x > 600.0, "icon sits on leading (right) edge in RTL: {rtl_icon_x}");
        assert!(
            ((ltr_icon_x + icon_w) - (640.0 - rtl_icon_x)).abs() < 1.0,
            "icon mirrors symmetrically: ltr={ltr_icon_x} rtl={rtl_icon_x}"
        );
        assert!(
            ((ltr_a2_x + a2_w) - (640.0 - rtl_a2_x)).abs() < 1.0,
            "trailing action mirrors symmetrically: ltr={ltr_a2_x} rtl={rtl_a2_x}"
        );

        // Narrow reading-pane width (as at 870px min window): actions shrink to fit without overlapping.
        ui.set_bar_w(260.0);
        ui.set_rtl(false);
        let (n_icon_x, n_icon_w) = (ui.get_icon_x(), ui.get_icon_w());
        let (n_msg_x, n_msg_w) = (ui.get_msg_x(), ui.get_msg_w());
        let (n_a1_x, n_a1_w) = (ui.get_a1_x(), ui.get_a1_w());
        let (n_a2_x, n_a2_w) = (ui.get_a2_x(), ui.get_a2_w());
        assert!(n_icon_x + n_icon_w <= n_msg_x, "narrow LTR: icon does not overlap message");
        assert!(n_msg_w >= 50.0, "narrow LTR: message still keeps readable space: {n_msg_w}");
        assert!(n_msg_x + n_msg_w <= n_a1_x, "narrow LTR: message does not overlap action1");
        assert!(n_a1_x + n_a1_w <= n_a2_x, "narrow LTR: action1 does not overlap action2");
        assert!(n_a2_x + n_a2_w <= 260.0, "narrow LTR: action2 stays inside bar width");

        ui.set_rtl(true);
        let rn_icon_x = ui.get_icon_x();
        let (rn_msg_x, rn_msg_w) = (ui.get_msg_x(), ui.get_msg_w());
        let (rn_a1_x, rn_a1_w) = (ui.get_a1_x(), ui.get_a1_w());
        let (rn_a2_x, rn_a2_w) = (ui.get_a2_x(), ui.get_a2_w());
        assert!(rn_a2_x + rn_a2_w <= rn_a1_x, "narrow RTL: action2 does not overlap action1");
        assert!(rn_a1_x + rn_a1_w <= rn_msg_x, "narrow RTL: action1 does not overlap message");
        assert!(rn_msg_x + rn_msg_w <= rn_icon_x, "narrow RTL: message does not overlap icon");

        // Hidden action2 is not instantiated (width 0, empty accessible label).
        ui.set_rtl(false);
        ui.set_bar_w(640.0);
        ui.set_a2_text("".into());
        assert_eq!(ui.get_a2_w(), 0.0);
        assert_eq!(ui.get_a2_label(), "");
    }
}

#[test]
fn large_sync_reopened_graph_snapshot_prunes_only_unseen_mail() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let starts = Arc::new(AtomicUsize::new(0));
    let calls = starts.clone();
    let attempts = AtomicUsize::new(0);
    let (release, gate) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    let (url, _) = graph_fixture(move |method, path, _, _, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox"})),
        ("GET", "/v1.0/me/mailFolders") => (200,
            json!({"value":[{"id":"inbox","displayName":"Inbox","childFolderCount":0}]})),
        ("GET", "/v1.0/me/mailFolders/inbox/messages/delta") => {
            calls.fetch_add(1, Ordering::Relaxed);
            (200, json!({"value":[{"id":"newest","subject":"Newest"}],
                "@odata.nextLink":format!("{base}/v1.0/older")}))
        }
        ("GET", "/v1.0/older") if attempts.fetch_add(1, Ordering::Relaxed)==0 => {
            gate.lock().unwrap().recv_timeout(std::time::Duration::from_secs(20)).unwrap();
            graph_error(403,"ErrorAccessDenied")
        }
        ("GET", "/v1.0/older") => (200, json!({"value":[{"id":"oldest","subject":"Oldest"}],
            "@odata.deltaLink":format!("{base}/v1.0/complete")})),
        ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":[]})),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.merge_remote(&a,"stale",&json!({"folder":"inbox","subject":"Stale"}),&[]).unwrap();
    std::thread::scope(|scope| {
        let sync = scope.spawn(|| jobs::execute(&s,&a,json!({"op":"sync"})).is_err());
        let start = Instant::now();
        while s.sync_progress.lock().unwrap().get(&a) != Some(&("inbox".to_owned(),1)) {
            assert!(start.elapsed().as_secs() < 15 && !sync.is_finished());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(s.remote_id(&a,"newest").unwrap().is_some());
        release.send(()).unwrap();
        assert!(sync.join().unwrap());
    });
    assert!(!s.sync_progress.lock().unwrap().contains_key(&a));
    assert!(s.remote_id(&a,"newest").unwrap().is_some());
    assert!(s.remote_id(&a,"stale").unwrap().is_some());
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(s.cursors(&a).unwrap()["inbox"]["count"],1);
    // Graph's immutable ID survives MOVE, but this snapshot predates it.
    s.merge_remote(&a, "moved", &json!({"folder":"archive","subject":"Moved"}), &[]).unwrap();
    let moved = s.remote_id(&a, "moved").unwrap().unwrap();
    s.mail_action(&a, &moved, json!({"type":"move","value":"inbox"})).unwrap();
    let pending = s.pending(&a).unwrap();
    s.ack(&a, &moved, &pending[0].0, "moved").unwrap();
    assert!(s.pending(&a).unwrap().is_empty());
    jobs::execute(&s,&a,json!({"op":"sync"})).unwrap();
    assert_eq!(starts.load(Ordering::Relaxed),1);
    assert_eq!(s.remote_id(&a, "moved").unwrap(), Some(moved));
    assert!(s.remote_id(&a,"newest").unwrap().is_some());
    assert!(s.remote_id(&a,"oldest").unwrap().is_some());
    assert!(s.remote_id(&a,"stale").unwrap().is_none());
    assert_eq!(s.cursors(&a).unwrap()["inbox"],format!("{url}/v1.0/complete"));
}

#[test]
fn large_sync_graph_expired_continuation_is_invalidated_before_first_page_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let entries = AtomicUsize::new(0);
    let continuations = AtomicUsize::new(0);
    let (url, _) = graph_fixture(move |method, path, _, _, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox"})),
        ("GET", "/v1.0/me/mailFolders") => (200,
            json!({"value":[{"id":"inbox","displayName":"Inbox","childFolderCount":0}]})),
        ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":[]})),
        ("GET", "/v1.0/me/mailFolders/inbox/messages/delta") => {
            match entries.fetch_add(1, Ordering::Relaxed) {
                0 => (200, json!({"value":[{"id":"first","subject":"Original"}],
                    "@odata.nextLink":format!("{base}/v1.0/page2")})),
                1 => graph_error(403, "ErrorAccessDenied"),
                _ => (200, json!({"value":[{"id":"first","subject":"Replayed"}],
                    "@odata.nextLink":format!("{base}/v1.0/page2")})),
            }
        }
        ("GET", "/v1.0/page2") => match continuations.fetch_add(1, Ordering::Relaxed) {
            0 => graph_error(403, "ErrorAccessDenied"),
            1 => graph_error(410, "resyncRequired"),
            _ => (200, json!({"value":[{"id":"last","subject":"Last"}],
                "@odata.deltaLink":format!("{base}/v1.0/done")})),
        },
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    assert!(jobs::execute(&s, &a, json!({"op":"sync"})).is_err());
    assert_eq!(s.cursors(&a).unwrap()["inbox"]["next"], format!("{url}/v1.0/page2"));
    assert!(jobs::execute(&s, &a, json!({"op":"sync"})).is_err());
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert!(s.cursors(&a).unwrap()["inbox"].is_null());
    jobs::execute(&s, &a, json!({"op":"sync"})).unwrap();
    let id = s.remote_id(&a, "first").unwrap().unwrap();
    assert_eq!(s.record(&a, "Mail", &id).unwrap()["subject"], "Replayed");
    assert!(s.remote_id(&a, "last").unwrap().is_some());
    assert_eq!(s.cursors(&a).unwrap()["inbox"], format!("{url}/v1.0/done"));
}

// Interrupt after a real Graph page, then reconcile a message into Inbox
// that the saved continuation cannot report. A stale control proves pruning ran.
fn resume_after_relocation(relocate: impl FnOnce(&Store, &str, &str)) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let interrupt = AtomicBool::new(true);
    let (url, _) = graph_fixture(move |method, path, _, _, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"Inbox"})),
        ("GET", "/v1.0/me/mailFolders") => (200,
            json!({"value":[{"id":"Inbox","displayName":"Inbox","childFolderCount":0}]})),
        ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":[]})),
        ("GET", "/v1.0/me/mailFolders/Inbox/messages/delta") => (200,
            json!({"value":[{"id":"first","subject":"First"}],"@odata.nextLink":format!("{base}/v1.0/older")})),
        ("GET", "/v1.0/older") if interrupt.swap(false, Ordering::Relaxed) =>
            graph_error(403, "ErrorAccessDenied"),
        ("GET", "/v1.0/older") => (200,
            json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/complete")})),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.merge_remote(&a, "stale", &mail("Stale"), &[]).unwrap();
    assert!(jobs::execute(&s, &a, json!({"op":"sync"})).is_err());
    assert_eq!(s.cursors(&a).unwrap()["Inbox"]["full"], true);
    s.change_folders(&a, Some(&json!([
        {"id":"Inbox","role":"inbox","name":"Inbox"},{"id":"old","role":"","name":"Old"}
    ])), None).unwrap();
    let mut m = mail("Relocated");
    m["folder"] = json!("old");
    s.merge_remote(&a, "m", &m, &[]).unwrap();
    let id = s.remote_id(&a, "m").unwrap().unwrap();
    relocate(&s, &a, &id);
    assert!(!s.has_keys("dirty", &a));
    assert!(s.pending(&a).unwrap().is_empty());
    assert_eq!(s.record(&a, "Mail", &id).unwrap()["folder"], "Inbox");
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(s.cursors(&a).unwrap()["Inbox"]["next"], format!("{url}/v1.0/older"));
    jobs::execute(&s, &a, json!({"op":"sync"})).unwrap();
    assert_eq!(s.remote_id(&a, "m").unwrap(), Some(id));
    assert!(s.remote_id(&a, "first").unwrap().is_some());
    assert!(s.remote_id(&a, "stale").unwrap().is_none());
    assert_eq!(s.cursors(&a).unwrap()["Inbox"], format!("{url}/v1.0/complete"));
}

#[test]
fn large_sync_source_gone_relocation_survives_resumed_prune() {
    resume_after_relocation(|s, a, id| {
        s.mail_action(a, id, json!({"type":"snooze","inbox":"old","value":"later","at":4102444800_i64})).unwrap();
        let (k, _) = s.pending(a).unwrap().pop().unwrap();
        s.source_gone(a, id, &k, &json!({"remote":"m","folder":"Inbox","isRead":false})).unwrap();
    });
}

#[test]
fn large_sync_refused_folder_relocation_survives_resumed_prune() {
    resume_after_relocation(|s, a, _| {
        s.folder_coverage(a, "old", &json!({"read":true})).unwrap();
        let job = folder_op(s, a, "folder-mark-read", &folder_body(s, a, "old"));
        folder_op(s, a, "folder-step", &job);
        let (k, p) = s.pending(a).unwrap().pop().unwrap();
        s.begin_delivery(a, &p, 100).unwrap().unwrap();
        s.settle_folder(a, &k, &p, &json!({"refused":true,"folder":"Inbox","isRead":false})).unwrap();
    });
}

#[test]
fn large_sync_graph_410_drops_prior_moves_and_keeps_mid_scan_receipts() {
    let (started, page) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    let (url, _) = graph_fixture(move |method, path, _, _, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"Inbox"})),
        ("GET", "/v1.0/me/mailFolders") => (200,
            json!({"value":[{"id":"Inbox","displayName":"Inbox","childFolderCount":0}]})),
        ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value":[]})),
        ("GET", "/v1.0/expired") => graph_error(410, "resyncRequired"),
        ("GET", "/v1.0/me/mailFolders/Inbox/messages/delta") => (200,
            json!({"value":[{"id":"first","subject":"First"}],"@odata.nextLink":format!("{base}/v1.0/older")})),
        ("GET", "/v1.0/older") => {
            started.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(std::time::Duration::from_secs(30)).unwrap();
            (200, json!({"value":[],"@odata.deltaLink":format!("{base}/v1.0/complete")}))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = outlook_account(&s, &url);
    s.set_cursor(&a, "Inbox", &json!({"next":format!("{url}/v1.0/expired"),"full":true})).unwrap();
    let acknowledge = |remote: &str| {
        s.merge_remote(&a, remote, &json!({"folder":"archive","subject":remote}), &[]).unwrap();
        let id = s.remote_id(&a, remote).unwrap().unwrap();
        s.mail_action(&a, &id, json!({"type":"move","value":"Inbox"})).unwrap();
        let (k, _) = s.pending(&a).unwrap().pop().unwrap();
        s.ack(&a, &id, &k, remote).unwrap();
        assert!(!s.has_keys("dirty", &a));
    };
    acknowledge("deleted-before-rebuild");
    std::thread::scope(|scope| {
        let sync = scope.spawn(|| jobs::execute(&s, &a, json!({"op":"sync"})).map_err(|e| e.to_string()));
        page.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        // The provider can request page two before the parent commits page one.
        let start = Instant::now();
        while s.cursors(&a).unwrap()["Inbox"]["next"] != format!("{url}/v1.0/older") {
            assert!(start.elapsed().as_secs() < 20 && !sync.is_finished());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        acknowledge("moved-during-rebuild");
        release.send(()).unwrap();
        sync.join().unwrap().unwrap();
    });
    assert!(s.remote_id(&a, "deleted-before-rebuild").unwrap().is_none());
    assert!(s.remote_id(&a, "moved-during-rebuild").unwrap().is_some());
    assert_eq!(s.cursors(&a).unwrap()["Inbox"], format!("{url}/v1.0/complete"));
}

#[test]
fn capture_picture_screenshots() {
    let Some(prefix) = std::env::var_os("BAREED_CAPTURE_PICTURES") else {
        return;
    };
    let prefix = prefix.to_string_lossy().into_owned();
    use slint::platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, WindowAdapter,
    };
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    struct Headless(std::rc::Rc<MinimalSoftwareWindow>);
    impl Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<std::rc::Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless(win.clone())));
    let ui = Desktop::new().unwrap();
    let (w, h) = (1180u32, 740u32);
    win.set_size(slint::PhysicalSize::new(w, h));
    ui.set_has_account(true);
    ui.set_mode("Mail".into());
    ui.set_heading("Inbox".into());
    ui.set_account_name("alex@contoso.com".into());
    ui.set_account_provider("Outlook".into());
    ui.set_account_names(workspace::strings(&["alex@contoso.com"]));
    ui.set_folders(workspace::model(vec![
        Nav { id: "INBOX".into(), name: "Inbox".into(), icon_index: 0, unread: 0 },
        Nav { id: "Sent".into(), name: "Sent Items".into(), icon_index: 2, unread: 0 },
        Nav { id: "@draft".into(), name: "Drafts".into(), icon_index: 3, unread: 0 },
        Nav { id: "Archive".into(), name: "Archive".into(), icon_index: 4, unread: 0 },
        Nav { id: "Junk".into(), name: "Junk Email".into(), icon_index: 5, unread: 0 },
    ]));
    ui.set_rows(workspace::model(vec![
        Row {
            title: "Action required: verify your account".into(),
            subtitle: "Security Alert".into(),
            meta: "10:24".into(),
            unread: true,
            preview: "Please confirm your recent sign-in from an unrecognized device...".into(),
            count: 1,
            child: false,
            expanded: false,
            chips: workspace::model(vec![]),
            initials: "SA".into(),
            avatar_hue: 0,
            ..Default::default()
        },
        Row {
            title: "Q4 Design Review notes".into(),
            subtitle: "Priya Patel".into(),
            meta: "09:15".into(),
            unread: false,
            preview: "Attached the finalized mockups and feedback from yesterday...".into(),
            count: 2,
            child: false,
            expanded: false,
            chips: workspace::model(vec![]),
            initials: "PP".into(),
            avatar_hue: 1,
            ..Default::default()
        },
    ]));
    ui.set_picked(0);
    ui.set_tools(workspace::strings(&[
        "Reply", "Reply all", "Forward", "Categorize", "Archive", "Trash", "More",
    ]));
    ui.set_subject("Action required: verify your account".into());
    ui.set_sender("Security Alert".into());
    ui.set_info("alerts@untrusted-sender.test   ·   Dec 14, 2026 · 10:24".into());
    ui.set_body(
        "Hello,\n\nWe detected a sign-in attempt on your account. Remote images in this message were blocked until you confirm you trust this sender.\n\nReview the details carefully before downloading images or clicking links.".into(),
    );
    ui.set_focus_open(true);
    ui.set_blocked_pictures(true);
    ui.set_known_sender(true);
    ui.set_picture_sender("alerts@untrusted-sender.test".into());
    ui.show().unwrap();

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/design/pictures");
    std::fs::create_dir_all(&dir).unwrap();
    let capture = |name: &str, dark: bool, rtl: bool| {
        ui.set_dark(dark);
        ui.set_rtl(rtl);
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        win.draw_if_needed(|renderer| {
            renderer.render(&mut buf, w as usize);
        });
        let rgba: Vec<u8> = buf
            .iter()
            .flat_map(|p| [p.red, p.green, p.blue, p.alpha])
            .collect();
        let path = dir.join(format!("{prefix}-{name}.png"));
        image::save_buffer(&path, &rgba, w, h, image::ColorType::Rgba8).unwrap();
    };
    ui.set_junk_message(false);
    ui.set_picture_block_reason("privacy".into());
    capture("light", false, false);
    capture("dark", true, false);
    capture("rtl-light", false, true);

    ui.set_junk_message(false);
    ui.set_picture_block_reason("suspicious".into());
    capture("suspicious-light", false, false);
    capture("suspicious-dark", true, false);

    ui.set_junk_message(true);
    ui.set_picture_block_reason("junk".into());
    capture("junk-light", false, false);
    capture("junk-dark", true, false);
}

#[test]
fn graph_sync_requests_bounded_policy_headers_and_bumps_schema() {
    let seen_delta_select = Arc::new(std::sync::Mutex::new(String::new()));
    let seen_delta = seen_delta_select.clone();
    let seen_policy_query = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_policy = seen_policy_query.clone();
    let (url, _) = graph_fixture(move |method, path, query, _, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id": "inbox"})),
        ("GET", "/v1.0/me/mailFolders") => (
            200,
            json!({"value": [{"id": "inbox", "displayName": "Inbox", "childFolderCount": 0}]}),
        ),
        ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value": []})),
        ("GET", "/v1.0/me/mailFolders/inbox/messages/delta") => {
            *seen_delta.lock().unwrap() = query.to_owned();
            (
                200,
                json!({
                    "value": [
                        {
                            "id": "m-dmarc",
                            "subject": "Spoofed wire",
                            "from": {"emailAddress": {"name": "CFO", "address": "cfo@bank.test"}},
                            "body": {"contentType": "html", "content": "<p>Pay now<img src=\"https://track.evil.test/px.png\"></p>"},
                            "receivedDateTime": "2026-12-14T10:00:00Z",
                            "isRead": false
                        },
                        {
                            "id": "m-fallback",
                            "subject": "Fallback headers",
                            "from": {"emailAddress": {"name": "Vendor", "address": "v@vendor.test"}},
                            "body": {"contentType": "html", "content": "<p>Hi<img src=\"https://cdn.vendor.test/px.png\"></p>"},
                            "receivedDateTime": "2026-12-14T10:01:00Z",
                            "isRead": false
                        },
                        {
                            "id": "m-empty",
                            "subject": "Empty headers initially",
                            "from": {"emailAddress": {"name": "Contact", "address": "contact@vendor.test"}},
                            "body": {"contentType": "html", "content": "<p>Hi<img src=\"https://cdn.vendor.test/px2.png\"></p>"},
                            "receivedDateTime": "2026-12-14T10:02:00Z",
                            "isRead": false
                        }
                    ],
                    "@odata.deltaLink": format!("{base}/v1.0/complete")
                }),
            )
        }
        ("GET", "/v1.0/me/messages/m-dmarc") => {
            seen_policy.lock().unwrap().push(query.to_owned());
            (
                200,
                json!({
                    "id": "m-dmarc",
                    "singleValueExtendedProperties": [
                        {
                            "id": "String 0x007D",
                            "value": "Authentication-Results: spf=pass (sender IP is 198.51.100.9) smtp.mailfrom=bank.test; dkim=pass; dmarc=fail action=oreject header.from=bank.test; compauth=fail reason=001\r\nReceived: from evil.relay.test ([198.51.100.9]) by edge.protection.outlook.com\r\nX-MS-Exchange-Organization-SCL: -1\r\nX-Custom-Bloat: drop-me\r\n"
                        },
                        {
                            "id": "Integer 0x4076",
                            "value": "9"
                        }
                    ]
                }),
            )
        }
        ("GET", "/v1.0/me/messages/m-fallback") => {
            seen_policy.lock().unwrap().push(query.to_owned());
            if query.contains("singleValueExtendedProperties") {
                return graph_error(400, "ErrorInvalidRequest");
            }
            (
                200,
                json!({
                    "id": "m-fallback",
                    "internetMessageHeaders": [
                        {"name": "Authentication-Results", "value": "spf=pass (sender IP is 209.85.221.42) smtp.mailfrom=vendor.test; dkim=pass; dmarc=pass action=none header.from=vendor.test; compauth=pass reason=100"}
                    ]
                }),
            )
        }
        ("GET", "/v1.0/me/messages/m-empty") => {
            seen_policy.lock().unwrap().push(query.to_owned());
            (200, json!({"id": "m-empty", "internetMessageHeaders": []}))
        }
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(provider::graph::SYNC_SCHEMA_VERSION, 2, "unchanged SYNC_FIELDS keeps schema version 2");
    let a = outlook_account(&s, &url);
    jobs::execute(&s, &a, json!({"op": "sync"})).unwrap();
    assert!(
        !seen_delta_select.lock().unwrap().contains("internetMessageHeaders"),
        "Graph /messages/delta $select must NOT include internetMessageHeaders"
    );

    let id = s.remote_id(&a, "m-dmarc").unwrap().unwrap();
    // Before async on-demand policy-headers enrichment completes (e.g. offline),
    // missing evidence allows by default (positive-evidence-only policy).
    let mut job = None;
    reader::read(
        &s,
        reader::Query::Detail {
            account: a.clone(),
            kind: "Mail".into(),
            id: id.clone(),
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
    // Before on-demand policy-headers fetch completes, missing evidence allows by default
    // (positive-evidence-only policy; background fetch tightens without flicker if FAIL arrives).
    let offline_job = job.unwrap();
    assert!(!offline_job.policy.has_policy_evidence);
    assert_eq!(
        pictures::decide_pictures(&offline_job.policy, |_, _| false),
        pictures::Decision::Allow
    );

    // On-demand Graph policy-headers fetches String 0x007D + Integer 0x4076 and caches bounded evidence.
    let epoch = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let fetched = jobs::policy_headers(&s, &a, &id, (&epoch, 1)).unwrap();
    assert!(fetched.get("internetMessageHeaders").is_none(), "raw headers must not be stored");
    assert_eq!(fetched["policyEvidenceVersion"], pictures::POLICY_EVIDENCE_VERSION);
    assert_eq!(fetched["exchangeScl"], 9, "MAPI Integer 0x4076 overrides attacker SCL -1");
    assert_eq!(fetched["authHeaders"].as_array().unwrap().len(), 1);
    assert!(
        seen_policy_query
            .lock()
            .unwrap()
            .iter()
            .any(|q| q.contains("0x007D") && q.contains("0x4076")),
        "on-demand fetch must request String 0x007D and Integer 0x4076"
    );

    // Reader now builds PolicyInput that blocks remote pictures due to AuthFailure/SCL 9.
    let mut job = None;
    reader::read(
        &s,
        reader::Query::Detail {
            account: a.clone(),
            kind: "Mail".into(),
            id,
            index: 0,
            part: 0,
            consent: None,
            selection: 1,
            thread: String::new(),
        },
        2,
        &mut job,
        || false,
    )
    .unwrap();
    let job = job.unwrap();
    assert!(job.policy.has_policy_evidence);
    assert_eq!(job.policy.provider, pictures::ReceivingProvider::Microsoft);
    assert_eq!(
        pictures::decide_pictures(&job.policy, |_, _| true),
        pictures::Decision::Block(pictures::BlockReason::AuthFailure)
    );

    // Empty Graph response caches negative evidence (`policyEvidenceVersion` set,
    // empty `authHeaders`, null spam/SCL flags) so reopening does not re-fetch every time.
    let id_empty = s.remote_id(&a, "m-empty").unwrap().unwrap();
    let empty_calls_before = seen_policy_query.lock().unwrap().len();
    let empty_fetched = jobs::policy_headers(&s, &a, &id_empty, (&epoch, 1)).unwrap();
    assert_eq!(
        empty_fetched["policyEvidenceVersion"],
        pictures::POLICY_EVIDENCE_VERSION
    );
    assert_eq!(empty_fetched["authHeaders"], json!([]));
    assert!(empty_fetched["spamFlag"].is_null());
    assert!(empty_fetched["exchangeScl"].is_null());
    let empty_rec = s.record(&a, "Mail", &id_empty).unwrap();
    assert_eq!(
        empty_rec["policyEvidenceVersion"],
        pictures::POLICY_EVIDENCE_VERSION,
        "empty Graph response must persist negative evidence so reopen does not re-fetch"
    );
    // Subsequent call sees cached policyEvidenceVersion and does not hit Graph again.
    let empty_again = jobs::policy_headers(&s, &a, &id_empty, (&epoch, 1)).unwrap();
    assert_eq!(
        empty_again["policyEvidenceVersion"],
        pictures::POLICY_EVIDENCE_VERSION
    );
    assert_eq!(
        seen_policy_query.lock().unwrap().len(),
        empty_calls_before + 1,
        "cached negative policy evidence must prevent repeat Graph fetches"
    );

    // Fallback when $expand=singleValueExtendedProperties returns HTTP 400 -> internetMessageHeaders succeeds.
    let id_fb = s.remote_id(&a, "m-fallback").unwrap().unwrap();
    let fb = jobs::policy_headers(&s, &a, &id_fb, (&epoch, 1)).unwrap();
    assert_eq!(fb["policyEvidenceVersion"], pictures::POLICY_EVIDENCE_VERSION);
    let mut fb_job = None;
    reader::read(
        &s,
        reader::Query::Detail {
            account: a,
            kind: "Mail".into(),
            id: id_fb,
            index: 0,
            part: 0,
            consent: None,
            selection: 1,
            thread: String::new(),
        },
        3,
        &mut fb_job,
        || false,
    )
    .unwrap();
    assert_eq!(
        pictures::decide_pictures(&fb_job.unwrap().policy, |_, _| false),
        pictures::Decision::Allow
    );
}

#[test]
fn proton_body_cache_preserves_policy_headers_and_allows_when_legacy() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = s
        .connect_account(json!({
            "provider": "proton-native",
            "homeId": "proton-test",
            "email": "me@proton.me",
            "folders": [{"id": "0", "name": "Inbox", "role": "inbox"}, {"id": "4", "name": "Spam", "role": "junk"}]
        }))
        .unwrap();
    s.merge_remote(
        &a,
        "p1",
        &json!({
            "remote": "p1",
            "folder": "0",
            "subject": "Legacy cached",
            "from": {"emailAddress": {"name": "Sender", "address": "s@example.test"}},
            "protonBody": true,
            "body": {"contentType": "text", "content": "Hello"},
            "html": "<p>Hello</p>",
            "pictureHtml": "<img src=\"https://cdn.example.test/p.png\">"
        }),
        &[],
    )
    .unwrap();
    let id = s.remote_id(&a, "p1").unwrap().unwrap();
    // Legacy cached Proton body lacks policyEvidenceVersion -> reader marks has_policy_evidence=false
    // and allows pictures by default until positive fail evidence arrives.
    let mut job = None;
    reader::read(
        &s,
        reader::Query::Detail {
            account: a.clone(),
            kind: "Mail".into(),
            id: id.clone(),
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
    let job = job.unwrap();
    assert!(!job.policy.has_policy_evidence);
    assert_eq!(
        pictures::decide_pictures(&job.policy, |_, _| false),
        pictures::Decision::Allow,
        "missing evidence allows by default until positive fail evidence arrives"
    );

    // cache_proton_body preserves authHeaders, spamFlag, exchangeScl, and policyEvidenceVersion.
    let mut patch = json!({
        "body": {"contentType": "text", "content": "Fresh"},
        "html": "<p>Fresh</p>",
        "pictureHtml": "<img src=\"https://cdn.example.test/p.png\">",
        "protonSignature": "Signature verified"
    });
    pictures::apply_policy_headers(
        &mut patch,
        [
            ("Authentication-Results", "mailin01.protonmail.ch; spf=fail; dkim=pass; dmarc=fail"),
            ("X-Spam-Flag", "YES"),
            ("X-MS-Exchange-Organization-SCL", "7"),
        ],
    );
    let updated = s.cache_proton_body(&a, &id, "p1", &patch).unwrap();
    assert_eq!(updated["policyEvidenceVersion"], pictures::POLICY_EVIDENCE_VERSION);
    assert_eq!(updated["spamFlag"], "YES");
    assert_eq!(updated["exchangeScl"], 7);
    assert_eq!(updated["authHeaders"].as_array().unwrap().len(), 1);
    let stored = s.record(&a, "Mail", &id).unwrap();
    assert_eq!(stored["policyEvidenceVersion"], pictures::POLICY_EVIDENCE_VERSION);
    assert_eq!(stored["spamFlag"], "YES");
    assert_eq!(stored["exchangeScl"], 7);

    // Proton draft update clears stale cached policy evidence alongside body fields.
    s.merge_remote(
        &a,
        "p-draft",
        &json!({
            "remote": "p-draft",
            "folder": "0",
            "isDraft": true,
            "protonBody": true,
            "body": {"contentType": "text", "content": "Old draft"},
            "authHeaders": [{"kind": "auth", "value": "mailin01.protonmail.ch; spf=pass"}],
            "spamFlag": "YES",
            "exchangeScl": 8,
            "policyEvidenceVersion": pictures::POLICY_EVIDENCE_VERSION
        }),
        &[],
    )
    .unwrap();
    let draft_id = s.remote_id(&a, "p-draft").unwrap().unwrap();
    s.merge_remote(
        &a,
        "p-draft",
        &json!({
            "remote": "p-draft",
            "folder": "0",
            "isDraft": true,
            "protonBody": true
        }),
        &[],
    )
    .unwrap();
    let refreshed_draft = s.record(&a, "Mail", &draft_id).unwrap();
    assert!(refreshed_draft.get("authHeaders").is_none());
    assert!(refreshed_draft.get("spamFlag").is_none());
    assert!(refreshed_draft.get("exchangeScl").is_none());
    assert!(refreshed_draft.get("policyEvidenceVersion").is_none());
}

#[test]
fn reader_allows_when_folder_role_is_unresolved_unless_junk_marked() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = s
        .connect_account(json!({
            "provider": "outlook",
            "homeId": "opaque-test",
            "email": "me@outlook.com",
            "folders": [{"id": "known-inbox", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    let mut msg = json!({
        "folder": "AQMkOpaqueFolderNotInMetadata",
        "from": {"emailAddress": {"name": "Alice", "address": "alice@example.com"}},
        "html": "<p>Hi</p>",
        "pictureHtml": "<img src=\"https://cdn.example.com/a.png\">",
        "body": {"contentType": "text", "content": "Hi"}
    });
    pictures::apply_policy_headers(
        &mut msg,
        [("Authentication-Results", "mail.protection.outlook.com; spf=pass; dkim=pass; dmarc=pass")],
    );
    s.ingest(&a, "m-opaque", msg, &[]).unwrap();
    let mut job = None;
    reader::read(
        &s,
        reader::Query::Detail {
            account: a.clone(),
            kind: "Mail".into(),
            id: "m-opaque".into(),
            index: 0,
            part: 0,
            consent: None,
            selection: 1,
            thread: String::new(),
        },
        7,
        &mut job,
        || false,
    )
    .unwrap();
    let job = job.unwrap();
    assert_eq!(job.policy.folder_role, "", "unresolved folder defaults to empty role");
    assert_eq!(
        pictures::decide_pictures(&job.policy, |_, _| false),
        pictures::Decision::Allow,
        "unresolved folder without positive junk evidence must allow pictures"
    );

    // Unresolved folder with positive junk evidence (isJunk / junk label) still blocks.
    s.ingest(
        &a,
        "m-opaque-junk",
        json!({
            "folder": "AQMkOpaqueJunkIdNotInFolders",
            "isJunk": true,
            "from": {"emailAddress": {"name": "Spam", "address": "spam@evil.test"}},
            "html": "<p>Hi</p>",
            "pictureHtml": "<img src=\"https://evil.test/a.png\">",
            "body": {"contentType": "text", "content": "Hi"}
        }),
        &[],
    )
    .unwrap();
    let mut junk_job = None;
    reader::read(
        &s,
        reader::Query::Detail {
            account: a,
            kind: "Mail".into(),
            id: "m-opaque-junk".into(),
            index: 0,
            part: 0,
            consent: None,
            selection: 2,
            thread: String::new(),
        },
        8,
        &mut junk_job,
        || false,
    )
    .unwrap();
    assert_eq!(
        pictures::decide_pictures(&junk_job.unwrap().policy, |_, _| true),
        pictures::Decision::Block(pictures::BlockReason::Junk)
    );
}

#[test]
fn imap_versioned_policy_backfill_and_explicit_flag_and_gmail_label_clears() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = s
        .connect_account(json!({
            "provider": "imap",
            "google": true,
            "imapHost": "imap.gmail.com",
            "email": "me@gmail.com",
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    // Legacy profile had picture-sync=1 (before policyEvidenceVersion). Version 2 must still need sync.
    assert!(s.needs_picture_sync(&a).unwrap());
    s.pictures_synced(&a).unwrap();
    assert!(!s.needs_picture_sync(&a).unwrap());

    // Simulate Gmail message initially flagged $Junk + \Junk, then updated via metadata heads with both removed.
    s.merge_remote(
        &a,
        "r1",
        &json!({
            "folder": "INBOX",
            "isJunk": true,
            "gmailLabels": ["\\Inbox", "\\Junk"],
            "pictureHtml": "<img src=\"https://cdn.example.com/a.png\">"
        }),
        &[],
    )
    .unwrap();
    let id = s.remote_id(&a, "r1").unwrap().unwrap();
    assert_eq!(s.record(&a, "Mail", &id).unwrap()["isJunk"], true);

    // Both Spam and \Spam (as well as $Junk / \Junk / Junk) mark isJunk=true in mime::flags.
    for kw in ["Spam", "\\Spam", "$Spam", "$Junk", "\\Junk", "Junk"] {
        let flagged = provider::mime::flags(&[kw.into()]);
        assert_eq!(flagged["isJunk"], true, "mime::flags must mark {kw} as junk");
    }
    // Explicit false and empty gmailLabels from metadata heads overwrite stale junk flags.
    let mut cleared = provider::mime::flags(&["\\Seen".into()]);
    assert_eq!(cleared["isJunk"], false);
    cleared["folder"] = json!("INBOX");
    cleared["gmailLabels"] = json!([]);
    s.merge_remote(&a, "r1", &cleared, &[]).unwrap();
    let after = s.record(&a, "Mail", &id).unwrap();
    assert_eq!(after["isJunk"], false);
    assert_eq!(after["gmailLabels"], json!([]));
}

#[test]
fn reader_cancel_pictures_and_workspace_block_sender_and_not_junk_actions() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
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
    let reader = reader::Reader::manual();
    let g1 = reader.request(reader::Query::Detail {
        account: account.clone(),
        kind: "Mail".into(),
        id: "m1".into(),
        index: 0,
        part: 0,
        consent: None,
        selection: 1,
        thread: String::new(),
    });
    assert!(reader.take(reader::Lane::Detail).is_some());
    let g2 = reader.request(reader::Query::Detail {
        account: account.clone(),
        kind: "Mail".into(),
        id: "m2".into(),
        index: 0,
        part: 0,
        consent: None,
        selection: 2,
        thread: String::new(),
    });
    let pic_before = reader.picture_generation();
    reader.cancel_pictures();
    assert!(
        reader.picture_generation() > pic_before,
        "tightening privacy must advance picture cancellation epoch ({g1})"
    );
    let taken = reader.take(reader::Lane::Detail);
    assert!(
        taken.is_some_and(|(gen, _)| gen == g2),
        "tightening privacy must NOT strand a pending Lane::Detail request"
    );

    // Verify Workspace handles Not junk (moves to Inbox with notJunk: true) and Junk UI state.
    let accs = store.accounts().unwrap();
    let mut w = Workspace::new(reader::Reader::manual(), accs).unwrap();
    w.present(
        vec![store::Entry {
            id: "j1".into(),
            title: "Spam offer".into(),
            subtitle: "spam@evil.test".into(),
            folder: "Junk".into(),
            ..Default::default()
        }],
        store.accounts().unwrap(),
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    w.detail_arrived(
        u64::MAX,
        0,
        json!({
            "id": "j1",
            "folder": "Junk",
            "subject": "Spam offer",
            "from": {"emailAddress": {"name": "Spam", "address": "spam@evil.test"}},
            "body": {"content": "Click here"},
            "isJunk": true
        }),
        &ui,
    )
    .unwrap();
    assert!(ui.get_junk_message());
    assert!(ui.get_ribbon_junk(), "ribbon must also show Not junk for hard-junk-labelled messages");
    assert_eq!(ui.get_picture_block_reason(), "junk");
    let req = w.command("Not junk", &ui).unwrap().unwrap();
    assert_eq!(req["op"], "mail");
    assert_eq!(req["id"], "j1");
    assert_eq!(req["body"]["type"], "move");
    assert_eq!(req["body"]["value"], "INBOX");
    assert_eq!(req["body"]["report"], "notJunk");

    // Block sender, Unblock sender (plain unblock), and Never block sender (safe list)
    // all go through main's junk_command ("op": "sender").
    let block_req = w.command("Block sender", &ui).unwrap().unwrap();
    assert_eq!(block_req["op"], "sender");
    assert_eq!(block_req["body"]["address"], "spam@evil.test");
    assert_eq!(block_req["body"]["list"], "blocked");
    let unblock_req = w.command("Unblock sender", &ui).unwrap().unwrap();
    assert_eq!(unblock_req["op"], "sender");
    assert_eq!(unblock_req["body"]["address"], "spam@evil.test");
    assert_eq!(unblock_req["body"]["list"], "unblock");
    let safe_req = w.command("Never block sender", &ui).unwrap().unwrap();
    assert_eq!(safe_req["op"], "sender");
    assert_eq!(safe_req["body"]["address"], "spam@evil.test");
    assert_eq!(safe_req["body"]["list"], "safe");

    // Unified source of truth: blocking via jobs::execute("sender") updates junk-senders,
    // revokes prior explicit picture allow, and blocks remote images via BlockedSender;
    // "Unblock sender" performs a plain unblock without adding to the safe list;
    // "Never block sender" ("safe") trusts for pictures under ask_before_downloading,
    // but NEVER overrides Junk.
    store.pictures_allowed(&account, "spam@evil.test", true).unwrap();
    jobs::execute(&store, &account, block_req).unwrap();
    assert!(store.is_blocked_sender(&account, "spam@evil.test").unwrap());
    assert!(!store.pictures_allowed(&account, "spam@evil.test", false).unwrap());
    let mut policy = pictures::PolicyInput {
        account: account.clone(),
        sender: "spam@evil.test".into(),
        folder: "INBOX".into(),
        folder_role: "inbox".into(),
        has_policy_evidence: true,
        sender_blocked: store.is_blocked_sender(&account, "spam@evil.test").unwrap(),
        ask_before_downloading: true,
        ..Default::default()
    };
    assert_eq!(
        pictures::decide_pictures(&policy, |a, addr| store.trusted_sender(a, addr).unwrap()),
        pictures::Decision::Block(pictures::BlockReason::BlockedSender)
    );

    jobs::execute(&store, &account, unblock_req).unwrap();
    assert!(!store.is_blocked_sender(&account, "spam@evil.test").unwrap());
    assert!(
        !store.is_safe_sender(&account, "spam@evil.test").unwrap(),
        "plain Unblock sender must NOT add sender to the safe list"
    );
    assert!(!store.trusted_sender(&account, "spam@evil.test").unwrap());

    jobs::execute(&store, &account, safe_req).unwrap();
    assert!(!store.is_blocked_sender(&account, "spam@evil.test").unwrap());
    assert!(store.is_safe_sender(&account, "spam@evil.test").unwrap());
    assert!(store.trusted_sender(&account, "spam@evil.test").unwrap());
    policy.sender_blocked = store.is_blocked_sender(&account, "spam@evil.test").unwrap();
    assert_eq!(
        pictures::decide_pictures(&policy, |a, addr| store.trusted_sender(a, addr).unwrap()),
        pictures::Decision::Allow,
        "safe sender counts as trusted for pictures even when ask_before_downloading is on"
    );
    policy.folder = "Junk".into();
    policy.folder_role = "junk".into();
    assert_eq!(
        pictures::decide_pictures(&policy, |a, addr| store.trusted_sender(a, addr).unwrap()),
        pictures::Decision::Block(pictures::BlockReason::Junk),
        "safe sender must never override Junk"
    );
}

#[test]
fn ribbon_phishing_uses_graph_report_without_moving() {
    let (url, _) = crate::provider::fixtures::http(|req| {
        let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        if req.method == "POST" && req.path == "/v1.0/me/messages/m1/reportMessage"
            && payload == json!({"ReportAction":"phish","IsMessageMoveRequested":false}) {
            (200, json!({"id":"m1"}).to_string())
        } else {
            (400, "{}".into())
        }
    });
    let env = crate::provider::Env {
        graph: format!("{url}/v1.0"), authority: url, https_only: false, browser: |_| Ok(()),
    };
    let g = crate::provider::graph::Graph::new("tok", &env);
    g.report_phishing("m1").unwrap();
    assert!(g.report_phishing("rejected").is_err());
}

#[test]
fn ribbon_delete_only_the_confirmed_message_then_empty_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    folder_fixture(&store, "sample");
    let mut m = mail("Old");
    m["folder"] = json!("Trash");
    for id in ["one", "two"] { store.ingest("sample", id, m.clone(), &[]).unwrap(); }
    let mut req = json!({"op":"ribbon-delete","id":"one","body":{"folder":"Trash","empty":false,"purge":true}});
    jobs::execute(&store, "sample", req.clone()).unwrap();
    assert!(store.record_if_present("sample", "Mail", "one").unwrap().is_none());
    assert!(store.record_if_present("sample", "Mail", "two").unwrap().is_some());
    req["body"]["empty"] = json!(true);
    jobs::execute(&store, "sample", req).unwrap();
    assert!(store.record_if_present("sample", "Mail", "two").unwrap().is_none());
}

#[test]
fn ribbon_ignore_matches_replies_but_never_a_reused_subject() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    folder_fixture(&store, "sample");
    let mut first = mail("Trip");
    first["internetMessageId"] = json!("<first@x>");
    store.ingest("sample", "first", first, &[]).unwrap();
    let result = jobs::execute(&store, "sample", json!({"op":"ignore-conversation","id":"first",
        "body":{"folder":"Inbox","trash":"Trash"}})).unwrap();
    assert_eq!(result["undoable"], true);
    assert_eq!(store.record("sample","Mail","first").unwrap()["folder"], "Trash");
    let rules = store.rules("sample").unwrap();
    let mut reply = mail("Re: Trip");
    reply["inReplyTo"] = json!("<first@x>");
    store.ingest("sample", "reply", reply, &rules).unwrap();
    store.ingest("sample", "other", mail("Trip"), &rules).unwrap();
    assert_eq!(store.record("sample", "Mail", "reply").unwrap()["folder"], "Trash");
    assert_eq!(store.record("sample", "Mail", "other").unwrap()["folder"], "Inbox");
    store.undo_mail("sample").unwrap();
    assert_eq!(store.record("sample","Mail","first").unwrap()["folder"], "Inbox");
    let rules = store.rules("sample").unwrap();
    assert!(rules.is_empty());
    let mut later = mail("Re: Trip");
    later["inReplyTo"] = json!("<first@x>");
    store.ingest("sample", "later", later, &rules).unwrap();
    assert_eq!(store.record("sample","Mail","later").unwrap()["folder"], "Inbox");
}

#[test]
fn ribbon_sweep_future_arrivals_and_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    folder_fixture(&store, "sample");
    let spec = json!({"folder":"Inbox","destination":"Trash","sender":"service@example.test",
        "scope":"Keep latest","always":true});
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-22T00:00:00Z").unwrap().timestamp_micros();
    let add = |id: &str, day: u32| {
        let mut msg = mail(id);
        msg["receivedDateTime"] = json!(format!("2026-12-{day:02}T00:00:00Z"));
        store.ingest("sample", id, msg, &store.rules("sample").unwrap()).unwrap();
    };
    let folder = |id: &str| val(&store.record("sample", "Mail", id).unwrap(), "/folder");
    add("old", 1);
    add("new", 12);
    assert_eq!(store.sweep("sample", &spec, false, now).unwrap(), 1);
    assert_eq!(folder("old"), "Trash");
    assert_eq!(folder("new"), "Inbox");
    add("arrival", 22);
    store.run_sweeps("sample", now).unwrap();
    assert_eq!(folder("new"), "Trash");
    assert_eq!(folder("arrival"), "Inbox");
    store.undo_mail("sample").unwrap();
    assert!(store.rules("sample").unwrap().is_empty());
    assert_eq!(folder("old"), "Inbox");
    add("boundary", 12);
    let mut once = spec;
    once["always"] = json!(false);
    once["scope"] = json!("Older than 10 days");
    assert_eq!(store.sweep("sample", &once, false, now).unwrap(), 1);
    assert_eq!(folder("boundary"), "Inbox");
    once["scope"] = json!("All messages");
    assert_eq!(store.sweep("sample", &once, false, now).unwrap(), 2);
}

#[test]
fn ribbon_quick_step_survives_reopen_and_undo_restores_both_fields() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    folder_fixture(&store, "quick-test");
    store.ingest("quick-test", "m", mail("Hello"), &[]).unwrap();
    let step = json!({"name":"Read and file","first":"Mark read","destination":"Trash"});
    jobs::execute(&store, "quick-test", json!({"op":"save-step","body":step})).unwrap();
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    let step = store.quick_steps("quick-test").unwrap().remove(0);
    jobs::execute(&store, "quick-test", json!({"op":"run-step","id":"m","body":step})).unwrap();
    let row = store.record("quick-test","Mail","m").unwrap();
    assert_eq!(row["folder"], "Trash");
    assert_eq!(row["isRead"], true);
    store.undo_mail("quick-test").unwrap();
    let row = store.record("quick-test","Mail","m").unwrap();
    assert_eq!(row["folder"], "Inbox");
    assert_eq!(row["isRead"], false);
}

#[test]
fn ribbon_sweep_keeps_newest_live_and_skips_missing_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    folder_fixture(&s, "sample");
    for day in 1..=4 {
        let mut msg = mail("notice");
        msg["receivedDateTime"] = json!(format!("2026-12-0{day}T00:00:00Z"));
        if day == 3 { msg["pendingPurge"] = json!("queued"); }
        if day == 4 { msg["wakeAt"] = json!(2000000000); }
        s.ingest("sample", &day.to_string(), msg, &[]).unwrap();
    }
    let mut spec = json!({"folder":"Inbox","destination":"Trash","sender":"service@example.test",
        "scope":"Keep latest","always":true});
    assert_eq!(s.sweep("sample", &spec, false, 0).unwrap(), 1);
    assert_eq!(s.record("sample","Mail","1").unwrap()["folder"], "Trash");
    for id in ["2","3","4"] { assert_eq!(s.record("sample","Mail",id).unwrap()["folder"], "Inbox"); }
    for missing in ["Inbox", "Trash"] {
        folder_fixture(&s, "sample");
        let mut config = s.config("sample").unwrap();
        config["folders"].as_array_mut().unwrap().retain(|f| f["id"] != missing);
        s.save_config("sample", &config).unwrap();
        s.run_sweeps("sample", 0).unwrap();
        assert!(s.sweep("sample", &spec, false, 0).is_err());
    }
    spec["destination"] = json!("foo");
    spec["scope"] = json!("All messages");
    s.sweep("sample", &spec, false, 0).unwrap();
    s.ingest("sample", "later", mail("notice"), &[]).unwrap();
    s.run_sweeps("sample", 0).unwrap();
    assert_eq!(s.record("sample","Mail","later").unwrap()["folder"], "foo");
}

#[test]
fn ribbon_undo_rejects_missing_folder_and_ignores_default_values() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    folder_fixture(&s, "a");
    let mut msg = mail("Trip");
    msg["categories"] = Value::Null;
    s.ingest("a","m",msg,&[]).unwrap();
    for action in [json!({"type":"unpin"}), json!({"type":"uncategorize","value":"Blue"})] {
        assert!(!s.user_mail_action("a","m",&action).unwrap());
        assert!(s.undo_mail("a").is_err());
        assert!(s.pending("a").unwrap().is_empty());
    }
    s.user_mail_action("a","m",&json!({"type":"move","value":"Trash"})).unwrap();
    let mut config = s.config("a").unwrap();
    config["folders"].as_array_mut().unwrap().retain(|f| f["id"] != "Inbox");
    s.save_config("a",&config).unwrap();
    assert!(s.undo_mail("a").is_err());
    assert_eq!(s.record("a","Mail","m").unwrap()["folder"],"Trash");
}

#[test]
fn ribbon_delayed_reply_preserves_newer_undo_and_queue_order() {
    let (local, _local_rx) = mpsc::sync_channel(8);
    let (provider, _provider_rx) = mpsc::sync_channel(8);
    let (toggles, rx) = mpsc::sync_channel(8);
    let queues = WorkQueues { inspect: local.clone(), sign_in: local.clone(), local, provider, toggles };
    for op in ["sweep","ignore-conversation","run-step","undo-mail"] {
        assert!(queues.submit(Work { pending: None, sign_in: None, account:"sample".into(), view:0, form:0,
            request:json!({"op":op}), category_toggle:None, _files:vec![] }, "sample"));
        assert_eq!(rx.try_recv().unwrap().request["op"], op);
    }
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    folder_fixture(&s,"sample");
    s.ingest("sample","m",mail("Trip"),&[]).unwrap();
    let order = store::undo_order();
    s.user_mail_action("sample","m",&json!({"type":"mark read"})).unwrap();
    let step = json!({"first":"Reply","destination":"Trash","originalFolder":"Inbox"});
    s.run_ordered_step("sample","m",&step,order).unwrap();
    s.undo_mail("sample").unwrap();
    let msg = s.record("sample","Mail","m").unwrap();
    assert_eq!(msg["isRead"],false);
    assert_eq!(msg["folder"],"Trash");
    s.undo_mail("sample").unwrap();
    assert_eq!(s.record("sample","Mail","m").unwrap()["folder"],"Inbox");

    let order = store::undo_order();
    s.user_mail_action("sample","m",&json!({"type":"move","value":"Inbox/Sub"})).unwrap();
    let filed = s.run_ordered_step("sample","m",&step,order);
    let outcome = jobs::reply_step_result("draft",&json!(1),&Value::Null,&step,filed);
    assert!(submission_status(&outcome).contains("message has moved"));
    assert_eq!(outcome["undoable"],false);
    assert!(outcome["movedTo"].is_null());
    assert_eq!(s.record("sample","Mail","m").unwrap()["folder"],"Inbox/Sub");
    s.undo_mail("sample").unwrap();
    assert_eq!(s.record("sample","Mail","m").unwrap()["folder"],"Inbox");
    assert!(s.undo_mail("sample").is_err());
}

#[test]
fn ribbon_copy_job_rejects_proton_and_virtual_folders_before_network() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    for (provider, role) in [("proton","trash"),("proton-native","trash"),("imap","label"),
        ("imap","all"),("outlook","search"),("imap","starred")] {
        s.save_config("a",&json!({"id":"a","provider":provider,"folders":[{"id":"dest","role":role}]})).unwrap();
        let err = jobs::execute(&s,"a",json!({"op":"copy-message","id":"m","body":{"value":"dest"}})).unwrap_err();
        assert!(err.to_string().contains("No supported destination"),"{err}");
    }
}

#[test]
fn ribbon_virtual_provider_folders_are_never_sweep_or_copy_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    folder_fixture(&s,"a");
    let mut config = s.config("a").unwrap();
    config["folders"].as_array_mut().unwrap().push(json!({"id":"gmail","name":"Important","role":"","virtual":true}));
    s.save_config("a",&config).unwrap();
    assert!(s.accounts().unwrap()[0].folders.last().unwrap().3);
    for (source,destination) in [("gmail","Trash"),("Inbox","gmail"),("Inbox","Labels/X")] {
        let spec = json!({"folder":source,"destination":destination,"scope":"All messages","sender":"service@example.test"});
        assert!(s.sweep("a",&spec,false,0).is_err());
    }
    for (first,destination) in [("Reply","gmail"),("Flag","Labels/X"),("Flag","gone"),("unknown","Trash")] {
        let step = json!({"first":first,"destination":destination,"name":"bad"});
        assert!(jobs::execute(&s,"a",json!({"op":"save-step","body":step})).is_err());
        assert!(s.run_quick_step("a","m",&step).is_err());
    }
    let mut msg = mail("removing");
    msg["pendingPurge"] = json!("job");
    s.ingest("a","m",msg,&[]).unwrap();
    for (destination,reason) in [("gmail","No supported destination"),("Trash","being deleted")] {
        let err = jobs::execute(&s,"a",json!({"op":"copy-message","id":"m","body":{"value":destination}})).unwrap_err();
        assert!(err.to_string().contains(reason),"{err}");
    }
}

#[test]
fn ribbon_flag_defaults_and_local_date_edits_do_not_queue_binary_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    folder_fixture(&s,"a");
    s.ingest("a","m",mail("notice"),&[]).unwrap();
    assert!(!s.user_mail_action("a","m",&json!({"type":"unflag"})).unwrap());
    assert!(s.pending("a").unwrap().is_empty());
    assert!(s.undo_mail("a").is_err());
    assert!(s.user_mail_action("a","m",&json!({"type":"flag"})).unwrap());
    assert_eq!(s.pending("a").unwrap().len(),1);
    let flag = json!({"flagStatus":"flagged","dueDateTime":{"dateTime":"2026-12-30T00:00:00.0000000","timeZone":"UTC"}});
    assert!(s.user_mail_action("a","m",&json!({"type":"flag","followUp":flag})).unwrap());
    s.undo_mail("a").unwrap();
    assert_eq!(s.pending("a").unwrap().len(),1);
    assert_eq!(s.record("a","Mail","m").unwrap()["flag"],json!({"flagStatus":"flagged"}));
}

#[test]
fn ribbon_reply_result_preserves_send_notice_and_reports_only_actual_moves() {
    let step = json!({"first":"Reply","destination":"Trash"});
    for filed in [Ok(true),Ok(false),Err("Destination removed.".into())] {
        let moved = matches!(filed,Ok(true));
        let expected = match &filed {
            Ok(true) => "Reply sent and original filed.",
            Ok(false) => "Reply sent. The original was already in the destination folder.",
            Err(_) => "Reply sent. Could not file the original: Destination removed.",
        };
        let notice = "Message sent, but saving a Sent copy failed.";
        let outcome = jobs::reply_step_result("m",&json!(1),&json!(notice),&step,filed);
        assert_eq!(submission_status(&outcome),format!("{expected} {notice}"));
        assert_eq!(outcome["undoable"],moved);
        assert_eq!(outcome["movedTo"] == "Trash",moved);
        assert_eq!(val(&outcome,"/note").contains("original filed"),moved);
    }
}

#[test]
fn discard_unplaced_imap_invalidates_condstore_unchanged_and_prunes_phantom_with_modseq_unchanged() {
    use crate::provider::fixtures;
    const NO_MSGID_SPAM: &[u8] = b"From: Spammer <spam@evil.test>\r\nSubject: Offer\r\n\r\nBuy now";
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState {
        modseq: Some(900),
        listed: vec![r#"(\Junk) "/" "Junk""#.into()],
        extra: vec![(
            "INBOX".into(),
            20,
            NO_MSGID_SPAM.to_vec(),
            fixtures::INVOICE_DATE.into(),
        )],
        ..Default::default()
    }));
    let cert = fixtures::cert();
    let port = fixtures::imap(cert.server.clone(), server.clone());
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let config = json!({
        "provider":"imap","email":"condstore@example.test","username":"x","password":"pw",
        "imapHost":"127.0.0.1","imapPort":port,"smtpHost":"127.0.0.1","smtpPort":1025,
        "smtpTls":"STARTTLS","imapTls":"STARTTLS","certificate":cert.pem,"testPinnedTls":true,"folders":[]
    });
    let id = store.connect_account(config).unwrap();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    let spam_id = store
        .remote_id(&id, &crate::provider::imap::remote_key("INBOX", 42, 20))
        .unwrap()
        .unwrap();
    assert_eq!(store.cursors(&id).unwrap()["INBOX"]["scan"]["modseq"], 900);

    // Block sender so the message moves to Junk locally and queues a server move.
    jobs::execute(
        &store,
        &id,
        json!({"op":"sender","body":{"address":"spam@evil.test","list":"blocked","folder":"INBOX","messages":[spam_id]}}),
    )
    .unwrap();

    // Server executes the move to Junk and drops the connection before
    // acknowledging (lost ack), leaving the message gone from INBOX and
    // present in Junk as UID 30 with MODSEQ bumped to 901 and no Message-ID.
    server.lock().unwrap().drop_after_move = true;
    assert!(jobs::execute(&store, &id, json!({"op":"sync"})).is_err());
    {
        let mut s = server.lock().unwrap();
        s.modseq = Some(901);
        s.extra = vec![(
            "Junk".into(),
            30,
            NO_MSGID_SPAM.to_vec(),
            fixtures::INVOICE_DATE.into(),
        )];
    }
    // Next sync finds source UID 20 gone, reconciles (unplaced: no Message-ID),
    // completes INBOX CONDSTORE scan at MODSEQ 901 while spam_id stays
    // protected, and imports the Junk copy.
    let synced = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(synced["unplaced"], 1);
    assert_eq!(store.cursors(&id).unwrap()["INBOX"]["scan"]["modseq"], 901);
    let junk_copy = store
        .remote_id(&id, &crate::provider::imap::remote_key("Junk", 99, 30))
        .unwrap()
        .expect("Junk copy imported");
    assert_ne!(junk_copy, spam_id);
    assert!(store.record(&id, "Mail", &spam_id).is_ok());

    // Discarding restores spam_id to INBOX, clears recheck/dirty, and MUST
    // invalidate INBOX's completed CONDSTORE scan.
    jobs::execute(
        &store,
        &id,
        json!({"op":"placement","body":{"message":spam_id,"discard":true}}),
    )
    .unwrap();
    assert_eq!(val(&store.record(&id, "Mail", &spam_id).unwrap(), "/folder"), "INBOX");
    assert!(store.rechecks(&id).unwrap().is_empty());
    assert!(store.cursors(&id).unwrap()["INBOX"]["scan"].is_null());

    // Keep MODSEQ unchanged at 901: next sync must rescan INBOX and prune the
    // phantom duplicate instead of skipping INBOX via CONDSTORE.
    assert_eq!(server.lock().unwrap().modseq, Some(901));
    let done = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(done["unplaced"], 0);
    assert!(store.record(&id, "Mail", &spam_id).is_err(), "phantom duplicate pruned");
    assert_eq!(
        store.mail(&id, "INBOX", "", 0, false, false, &|| false).unwrap().len(),
        1,
        "only the real invoice remains in INBOX"
    );
    assert_eq!(
        store.mail(&id, "Junk", "", 0, false, false, &|| false).unwrap().len(),
        1,
        "server Junk copy remains in Junk"
    );
    assert_eq!(store.cursors(&id).unwrap()["INBOX"]["scan"]["modseq"], 901);
}

#[test]
fn discard_unplaced_imap_beats_concurrent_checkpoint_and_unchanged_writes() {
    use crate::provider::fixtures;
    const NO_MSGID_SPAM: &[u8] = b"From: Spammer <spam@evil.test>\r\nSubject: Offer\r\n\r\nBuy now";
    const NEW_MAIL: &[u8] = b"From: Friend <friend@example.test>\r\nSubject: Fresh\r\nMessage-ID: <fresh@example.test>\r\n\r\nHello";
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState {
        modseq: Some(900),
        listed: vec![r#"(\Junk) "/" "Junk""#.into()],
        extra: vec![(
            "INBOX".into(),
            20,
            NO_MSGID_SPAM.to_vec(),
            fixtures::INVOICE_DATE.into(),
        )],
        ..Default::default()
    }));
    let cert = fixtures::cert();
    let port = fixtures::imap(cert.server.clone(), server.clone());
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let config = json!({
        "provider":"imap","email":"race@example.test","username":"x","password":"pw",
        "imapHost":"127.0.0.1","imapPort":port,"smtpHost":"127.0.0.1","smtpPort":1025,
        "smtpTls":"STARTTLS","imapTls":"STARTTLS","certificate":cert.pem,"testPinnedTls":true,"folders":[]
    });
    let id = store.connect_account(config).unwrap();
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    let spam_id = store
        .remote_id(&id, &crate::provider::imap::remote_key("INBOX", 42, 20))
        .unwrap()
        .unwrap();

    // Move to Junk locally with a lost ack so spam_id becomes unplaced.
    store.mail_action(&id, &spam_id, json!({"type":"move","value":"Junk"})).unwrap();
    server.lock().unwrap().drop_after_move = true;
    assert!(jobs::execute(&store, &id, json!({"op":"sync"})).is_err());
    {
        let mut s = server.lock().unwrap();
        s.modseq = Some(901);
        s.extra = vec![(
            "Junk".into(),
            30,
            NO_MSGID_SPAM.to_vec(),
            fixtures::INVOICE_DATE.into(),
        )];
    }
    let synced = jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert_eq!(synced["unplaced"], 1);

    // Pause an INBOX scan mid-flight (after cursors_with_scan_gens and before
    // INBOX emits its checkpoint / end unchanged marker) while discard runs.
    let (reached, wait) = std::sync::mpsc::channel();
    let (go, gate) = std::sync::mpsc::channel::<()>();
    {
        let mut s = server.lock().unwrap();
        s.modseq = Some(902);
        s.extra.push((
            "INBOX".into(),
            25,
            NEW_MAIL.to_vec(),
            fixtures::INVOICE_DATE.into(),
        ));
        s.on_body_fetch = Some(Box::new(move || {
            reached.send(()).unwrap();
            gate.recv().unwrap();
        }));
    }
    std::thread::scope(|scope| {
        let sync = scope.spawn(|| jobs::execute(&store, &id, json!({"op":"sync"})).map_err(|e| e.to_string()));
        wait.recv_timeout(std::time::Duration::from_secs(60))
            .expect("sync reached INBOX body fetch");
        jobs::execute(
            &store,
            &id,
            json!({"op":"placement","body":{"message":spam_id,"discard":true}}),
        )
        .unwrap();
        go.send(()).unwrap();
        sync.join().unwrap().unwrap();
    });

    // The in-flight sync's checkpoint and end-of-scan `unchanged` writes must
    // NOT overwrite discard's invalidation.
    assert!(
        store.cursors(&id).unwrap()["INBOX"]["scan"].is_null(),
        "stale concurrent unchanged write must be rejected"
    );

    // With MODSEQ still unchanged at 902, the next sync rescans INBOX and prunes
    // the phantom duplicate.
    assert_eq!(server.lock().unwrap().modseq, Some(902));
    jobs::execute(&store, &id, json!({"op":"sync"})).unwrap();
    assert!(store.record(&id, "Mail", &spam_id).is_err(), "phantom duplicate pruned");
    assert_eq!(
        store.mail(&id, "INBOX", "", 0, false, false, &|| false).unwrap().len(),
        2,
        "invoice and fresh mail remain in INBOX"
    );
    assert_eq!(
        store.mail(&id, "Junk", "", 0, false, false, &|| false).unwrap().len(),
        1,
        "server Junk copy remains in Junk"
    );
    assert_eq!(store.cursors(&id).unwrap()["INBOX"]["scan"]["modseq"], 902);
}

#[test]
fn not_junk_override_suppresses_stale_scl_and_clears_in_place_inbox_marks() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();

    // 1. Outlook: message moved from Junk to Inbox with "Not junk" keeps stale MAPI SCL 9,
    //    but local `notJunkOverride` suppresses ProviderSpamFlag so pictures allow.
    let outlook = s
        .connect_account(json!({
            "provider": "outlook",
            "homeId": "not-junk-outlook",
            "email": "me@outlook.com",
            "folders": [
                {"id": "inbox", "name": "Inbox", "role": "inbox"},
                {"id": "junkemail", "name": "Junk Email", "role": "junk"}
            ]
        }))
        .unwrap();
    s.ingest(
        &outlook,
        "m-scl",
        json!({
            "folder": "junkemail",
            "isJunk": true,
            "exchangeScl": 9,
            "policyEvidenceVersion": pictures::POLICY_EVIDENCE_VERSION,
            "from": {"emailAddress": {"name": "Newsletter", "address": "news@example.com"}},
            "html": "<img src=\"https://cdn.example.com/a.png\">",
            "pictureHtml": "<img src=\"https://cdn.example.com/a.png\">",
            "body": {"contentType": "text", "content": "News"}
        }),
        &[],
    )
    .unwrap();
    s.mail_action(
        &outlook,
        "m-scl",
        json!({"type": "move", "value": "inbox", "report": "notJunk"}),
    )
    .unwrap();
    let after_not_junk = s.record(&outlook, "Mail", "m-scl").unwrap();
    assert_eq!(after_not_junk["folder"], "inbox");
    assert_eq!(after_not_junk["isJunk"], false);
    assert_eq!(after_not_junk["notJunkOverride"], true);
    let policy = pictures::policy_input_from_map(
        &outlook,
        after_not_junk.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Microsoft,
        after_not_junk["html"].as_str().unwrap(),
    );
    assert_eq!(
        pictures::decide_pictures(&policy, |_, _| false),
        pictures::Decision::Allow,
        "Not junk override must suppress stale MAPI SCL >= 5 outside Junk"
    );
    // Moving back to Junk via plain move (WITHOUT report=="junk") MUST also clear `notJunkOverride`.
    s.mail_action(
        &outlook,
        "m-scl",
        json!({"type": "move", "value": "junkemail"}),
    )
    .unwrap();
    let back_in_junk = s.record(&outlook, "Mail", "m-scl").unwrap();
    assert!(
        back_in_junk.get("notJunkOverride").is_none(),
        "plain move into Junk must clear notJunkOverride"
    );
    let policy_junk = pictures::policy_input_from_map(
        &outlook,
        back_in_junk.as_object().unwrap(),
        Some("junk"),
        pictures::ReceivingProvider::Microsoft,
        back_in_junk["html"].as_str().unwrap(),
    );
    assert_eq!(
        pictures::decide_pictures(&policy_junk, |_, _| true),
        pictures::Decision::Block(pictures::BlockReason::Junk)
    );

    // Re-apply Not junk, then move through Junk via server-side provider merge -> clears notJunkOverride,
    // so when moved back to Inbox by server, stale SCL 9 blocks again!
    s.mail_action(
        &outlook,
        "m-scl",
        json!({"type": "move", "value": "inbox", "report": "notJunk"}),
    )
    .unwrap();
    assert_eq!(s.record(&outlook, "Mail", "m-scl").unwrap()["notJunkOverride"], true);
    // Simulate clean remote message (no dirty queue) moved to Junk on server, then back to Inbox.
    s.merge_remote(
        &outlook,
        "r-srv-junk",
        &json!({
            "remote": "r-srv-junk",
            "folder": "inbox",
            "exchangeScl": 9,
            "policyEvidenceVersion": pictures::POLICY_EVIDENCE_VERSION,
            "from": {"emailAddress": {"name": "Sender", "address": "srv@example.com"}},
            "html": "<img src=\"https://cdn.example.com/a.png\">"
        }),
        &[],
    )
    .unwrap();
    let srv_id = s.remote_id(&outlook, "r-srv-junk").unwrap().unwrap();
    // Local Not junk in place sets notJunkOverride (not queued for Outlook in-place).
    s.mail_action(
        &outlook,
        &srv_id,
        json!({"type": "move", "value": "inbox", "report": "notJunk"}),
    )
    .unwrap();
    assert_eq!(s.record(&outlook, "Mail", &srv_id).unwrap()["notJunkOverride"], true);
    // Server-side merge moves it into Junk -> must clear notJunkOverride.
    s.merge_remote(
        &outlook,
        "r-srv-junk",
        &json!({"remote": "r-srv-junk", "folder": "junkemail"}),
        &[],
    )
    .unwrap();
    assert!(
        s.record(&outlook, "Mail", &srv_id).unwrap().get("notJunkOverride").is_none(),
        "server-side move into Junk must clear notJunkOverride"
    );
    // Moving back to Inbox on server does NOT restore notJunkOverride, so SCL 9 blocks again.
    s.merge_remote(
        &outlook,
        "r-srv-junk",
        &json!({"remote": "r-srv-junk", "folder": "inbox"}),
        &[],
    )
    .unwrap();
    let returned = s.record(&outlook, "Mail", &srv_id).unwrap();
    assert!(returned.get("notJunkOverride").is_none());
    let ret_policy = pictures::policy_input_from_map(
        &outlook,
        returned.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Microsoft,
        returned["html"].as_str().unwrap(),
    );
    assert_eq!(
        pictures::decide_pictures(&ret_policy, |_, _| false),
        pictures::Decision::Block(pictures::BlockReason::ProviderSpamFlag)
    );

    // Sender-block move (`junk_sender_mail`) into Junk also clears `notJunkOverride`.
    s.mail_action(
        &outlook,
        &srv_id,
        json!({"type": "move", "value": "inbox", "report": "notJunk"}),
    )
    .unwrap();
    assert_eq!(s.record(&outlook, "Mail", &srv_id).unwrap()["notJunkOverride"], true);
    let moved = s
        .junk_sender_mail(&outlook, "srv@example.com", &["inbox".into()], "junkemail")
        .unwrap();
    assert_eq!(moved, 1);
    assert!(
        s.record(&outlook, "Mail", &srv_id).unwrap().get("notJunkOverride").is_none(),
        "sender-block move into Junk must clear notJunkOverride"
    );

    // 2. Proton / Gmail: message already in Inbox with `isJunk: true` (e.g. Proton SpamScore >= 100)
    //    or Gmail `\Spam` label: in-place Inbox -> Inbox "Not junk" clears marks locally!
    let proton = s
        .connect_account(json!({
            "provider": "proton-native",
            "homeId": "not-junk-proton",
            "email": "me@proton.me",
            "folders": [
                {"id": "0", "name": "Inbox", "role": "inbox"},
                {"id": "4", "name": "Spam", "role": "junk"}
            ]
        }))
        .unwrap();
    s.ingest(
        &proton,
        "p-inbox-junk",
        json!({
            "folder": "0",
            "isJunk": true,
            "labels": ["0", "\\Spam"],
            "from": {"emailAddress": {"name": "Sender", "address": "s@example.com"}},
            "html": "<img src=\"https://cdn.example.com/a.png\">",
            "body": {"contentType": "text", "content": "Hi"}
        }),
        &[],
    )
    .unwrap();
    let before = s.record(&proton, "Mail", "p-inbox-junk").unwrap();
    assert!(pictures::record_is_hard_junk(
        &before,
        "inbox",
        pictures::ReceivingProvider::Proton
    ));
    s.mail_action(
        &proton,
        "p-inbox-junk",
        json!({"type": "move", "value": "0", "report": "notJunk"}),
    )
    .unwrap();
    let cleared = s.record(&proton, "Mail", "p-inbox-junk").unwrap();
    assert_eq!(cleared["isJunk"], false);
    assert_eq!(cleared["notJunkOverride"], true);
    assert!(
        !pictures::record_is_hard_junk(&cleared, "inbox", pictures::ReceivingProvider::Proton),
        "in-place Inbox Not junk must clear Proton/Gmail junk marks locally"
    );
    let p_in = pictures::policy_input_from_map(
        &proton,
        cleared.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Proton,
        cleared["html"].as_str().unwrap(),
    );
    assert_eq!(
        pictures::decide_pictures(&p_in, |_, _| false),
        pictures::Decision::Allow
    );
}

#[test]
fn account_and_workspace_receiving_provider_uses_from_account_config() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let gmail_id = s
        .connect_account(json!({
            "provider": "imap",
            "google": true,
            "imapHost": "imap.gmail.com",
            "email": "me@gmail.com",
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    let outlook_id = s
        .connect_account(json!({
            "provider": "outlook",
            "homeId": "rp-outlook",
            "email": "me@outlook.com",
            "folders": [{"id": "inbox", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    let proton_id = s
        .connect_account(json!({
            "provider": "proton-native",
            "homeId": "rp-proton",
            "email": "me@proton.me",
            "folders": [{"id": "0", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    let generic_id = s
        .connect_account(json!({
            "provider": "imap",
            "imapHost": "mail.fastmail.com",
            "email": "me@fastmail.com",
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    let accounts = s.accounts().unwrap();
    let by_id = |id: &str| {
        accounts
            .iter()
            .find(|a| a.id == id)
            .unwrap()
            .receiving_provider
    };
    assert_eq!(by_id(&gmail_id), pictures::ReceivingProvider::Gmail);
    assert_eq!(by_id(&outlook_id), pictures::ReceivingProvider::Microsoft);
    assert_eq!(by_id(&proton_id), pictures::ReceivingProvider::Proton);
    assert_eq!(by_id(&generic_id), pictures::ReceivingProvider::Generic);
}

#[test]
fn remote_not_junk_override_is_stripped_on_merge_and_junk_still_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = s
        .connect_account(json!({
            "provider": "imap",
            "email": "me@example.test",
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();

    // 1. Direct merge_remote carrying attacker/provider `notJunkOverride: true` + `isJunk: true`.
    s.merge_remote(
        &a,
        "r-spoof",
        &json!({
            "remote": "r-spoof",
            "folder": "INBOX",
            "isJunk": true,
            "notJunkOverride": true,
            "from": {"emailAddress": {"name": "Spam", "address": "spam@evil.test"}},
            "html": "<img src=\"https://evil.test/px.png\">"
        }),
        &[],
    )
    .unwrap();
    let id = s.remote_id(&a, "r-spoof").unwrap().unwrap();
    let stored = s.record(&a, "Mail", &id).unwrap();
    assert!(
        stored.get("notJunkOverride").is_none(),
        "remote notJunkOverride must be stripped during merge"
    );
    let policy = pictures::policy_input_from_map(
        &a,
        stored.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Generic,
        stored["html"].as_str().unwrap(),
    );
    assert_eq!(
        pictures::decide_pictures(&policy, |_, _| true),
        pictures::Decision::Block(pictures::BlockReason::Junk),
        "positive junk flag must still block when remote JSON tried to set notJunkOverride"
    );

    // 2. Graph delta response containing an extraneous `notJunkOverride: true` field is stripped.
    let (url, _) = graph_fixture(move |method, path, _, _, base| match (method, path) {
        ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id": "inbox"})),
        ("GET", "/v1.0/me/mailFolders") => (
            200,
            json!({"value": [
                {"id": "inbox", "displayName": "Inbox", "childFolderCount": 0}
            ]}),
        ),
        ("GET", "/v1.0/me/outlook/masterCategories") => (200, json!({"value": []})),
        ("GET", "/v1.0/me/mailFolders/inbox/messages/delta") => (
            200,
            json!({
                "value": [{
                    "id": "g-spoof",
                    "subject": "Spoof",
                    "from": {"emailAddress": {"name": "Spam", "address": "spam@evil.test"}},
                    "receivedDateTime": "2026-12-14T10:00:00Z",
                    "isRead": false,
                    "flag": {"flagStatus": "notFlagged"},
                    "categories": [],
                    "hasAttachments": false,
                    "inferenceClassification": "focused",
                    "notJunkOverride": true,
                    "isJunk": true,
                    "body": {"contentType": "html", "content": "<img src=\"https://evil.test/px.png\">"}
                }],
                "@odata.deltaLink": format!("{base}/v1.0/me/mailFolders/inbox/messages/delta?$deltatoken=d1")
            }),
        ),
        _ => graph_error(404, "ErrorItemNotFound"),
    });
    let outlook = outlook_account(&s, &url);
    jobs::execute(&s, &outlook, json!({"op": "sync"})).unwrap();
    let gid = s.remote_id(&outlook, "g-spoof").unwrap().unwrap();
    let grec = s.record(&outlook, "Mail", &gid).unwrap();
    assert!(
        grec.get("notJunkOverride").is_none(),
        "Graph delta must strip local-only notJunkOverride"
    );
    let gpol = pictures::policy_input_from_map(
        &outlook,
        grec.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Microsoft,
        grec["html"].as_str().unwrap(),
    );
    assert_eq!(
        pictures::decide_pictures(&gpol, |_, _| true),
        pictures::Decision::Block(pictures::BlockReason::Junk)
    );
}

#[test]
fn unblock_sender_reports_domain_block_honestly_without_trusting() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = s
        .connect_account(json!({
            "provider": "imap",
            "email": "me@example.test",
            "folders": [
                {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                {"id": "Junk", "name": "Junk", "role": "junk"}
            ]
        }))
        .unwrap();
    // Block the whole domain `@spam-domain.test` plus an exact address entry.
    s.change_junk_senders(&a, |list| {
        list.blocked.push("@spam-domain.test".into());
        list.blocked.push("alice@spam-domain.test".into());
        Ok(())
    })
    .unwrap();
    assert!(s.is_blocked_sender(&a, "alice@spam-domain.test").unwrap());

    let res = jobs::execute(
        &s,
        &a,
        json!({
            "op": "sender",
            "body": {
                "address": "alice@spam-domain.test",
                "list": "unblock",
                "folder": "INBOX",
                "messages": []
            }
        }),
    )
    .unwrap();
    let status = res["status"].as_str().unwrap();
    assert!(
        status.contains("@spam-domain.test")
            && status.contains("Accounts \u{2192} Junk email")
            && status.contains("More \u{2192} Junk email options\u{2026}"),
        "Unblock sender must honestly report domain block: {status}"
    );
    assert!(
        s.is_blocked_sender(&a, "alice@spam-domain.test").unwrap(),
        "domain entry still blocks sender"
    );
    assert!(
        !s.is_safe_sender(&a, "alice@spam-domain.test").unwrap(),
        "Unblock sender must NOT add sender to safe senders"
    );
}

#[test]
fn imap_sync_mail_header_backfill_matches_full_mime_and_tracks_completion() {
    use crate::provider::fixtures;
    // Message 1: DMARC fail with dis=REJECT AND an attacker-injected pass placed below
    // DKIM-Signature after the external Received hop.
    let raw_dmarc_fail = concat!(
        "Delivered-To: me@gmail.com\r\n",
        "Received: by 2002:a05:6808:1a12::1 with SMTP id x1;\r\n",
        "Received: from evil.example (evil.example. [198.51.100.42])\r\n",
        "        by mx.google.com with ESMTPS id k19;\r\n",
        "Authentication-Results: mx.google.com;\r\n",
        "        dmarc=fail (p=REJECT sp=REJECT dis=REJECT) header.from=bank.com\r\n",
        "DKIM-Signature: v=1; a=rsa-sha256; d=evil.example; s=s1;\r\n",
        "Authentication-Results: mx.google.com; dmarc=pass header.from=bank.com\r\n",
        "From: Bank <alerts@bank.com>\r\n",
        "Subject: Verify now\r\n",
        "Content-Type: text/html\r\n\r\n",
        "<img src=\"https://evil.example/px.png\">",
    )
    .as_bytes();
    // Message 2: ordinary DKIM-Signature right after external Received (no Gmail A-R),
    // followed by attacker-injected dmarc=fail below DKIM-Signature! Under HEADER.FIELDS
    // that injected header would wrongly look adjacent to Received; under BODY.PEEK[HEADER]
    // DKIM-Signature ends the trace block identically to a full MIME parse.
    let raw_injected_after_dkim = concat!(
        "Delivered-To: me@gmail.com\r\n",
        "Received: by 2002:a05:6808:1a12::1 with SMTP id x2;\r\n",
        "Received: from mail.friend.example ([198.51.100.7])\r\n",
        "        by mx.google.com with ESMTPS id k20;\r\n",
        "DKIM-Signature: v=1; a=rsa-sha256; d=friend.example; s=s1;\r\n",
        "Authentication-Results: mx.google.com; dmarc=fail (p=REJECT dis=REJECT) header.from=friend.example\r\n",
        "From: Friend <friend@friend.example>\r\n",
        "Subject: Dinner\r\n",
        "Content-Type: text/html\r\n\r\n",
        "<img src=\"https://cdn.friend.example/menu.png\">",
    )
    .as_bytes();

    // First verify full-MIME decisions for both messages.
    let when = chrono::DateTime::parse_from_rfc3339("2026-12-14T10:00:00+00:00").unwrap();
    let full_fail = provider::mime::read(raw_dmarc_fail, when);
    let full_fail_pol = pictures::policy_input_from_map(
        "acct",
        full_fail.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Gmail,
        full_fail["html"].as_str().unwrap_or(""),
    );
    assert_eq!(
        pictures::decide_pictures(&full_fail_pol, |_, _| false),
        pictures::Decision::Block(pictures::BlockReason::AuthFailure)
    );
    let full_injected = provider::mime::read(raw_injected_after_dkim, when);
    let full_injected_pol = pictures::policy_input_from_map(
        "acct",
        full_injected.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Gmail,
        full_injected["html"].as_str().unwrap_or(""),
    );
    assert!(full_injected_pol.auth_headers.is_empty());
    assert_eq!(
        pictures::decide_pictures(&full_injected_pol, |_, _| false),
        pictures::Decision::Allow
    );

    // Drive `{"policy": ...}` through `sync_mail` with the IMAP fixture.
    // Start with `headerless: true` so the mock server omits the BODY[HEADER] literal:
    // sync must NOT advance `picture-sync` (must stay eligible for retry!).
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState {
        headerless: true,
        extra: vec![
            (
                "INBOX".into(),
                21,
                raw_dmarc_fail.to_vec(),
                fixtures::INVOICE_DATE.into(),
            ),
            (
                "INBOX".into(),
                22,
                raw_injected_after_dkim.to_vec(),
                fixtures::INVOICE_DATE.into(),
            ),
        ],
        ..Default::default()
    }));
    let cert = fixtures::cert();
    let port = fixtures::imap(cert.server.clone(), server.clone());
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let account = s
        .connect_account(json!({
            "provider": "imap",
            "email": "me@gmail.com",
            "username": "x",
            "password": "pw",
            "imapHost": "127.0.0.1",
            "imapPort": port,
            "smtpHost": "127.0.0.1",
            "smtpPort": 1025,
            "smtpTls": "STARTTLS",
            "imapTls": "STARTTLS",
            "certificate": cert.pem,
            "testPinnedTls": true,
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    // Seed cached records WITH pictureHtml and WITHOUT policyEvidenceVersion (legacy cache)
    // so sync_mail requests header-only backfill instead of BODY.PEEK[].
    let r_fail = provider::imap::remote_key("INBOX", 42, 21);
    let r_inj = provider::imap::remote_key("INBOX", 42, 22);
    let r_inv = provider::imap::remote_key("INBOX", 42, 7);
    for (remote, addr, html) in [
        (&r_fail, "alerts@bank.com", "<img src=\"https://evil.example/px.png\">"),
        (&r_inj, "friend@friend.example", "<img src=\"https://cdn.friend.example/menu.png\">"),
        (&r_inv, "bills@example.test", "<p>Invoice</p>"),
    ] {
        s.merge_remote(
            &account,
            remote,
            &json!({
                "remote": remote,
                "folder": "INBOX",
                "from": {"emailAddress": {"name": "Sender", "address": addr}},
                "html": html,
                "pictureHtml": html,
                "body": {"contentType": "text", "content": "Hi"}
            }),
            &[],
        )
        .unwrap();
    }

    // Pass 1 (`headerless: true`): server omits BODY[HEADER] literals -> backfill must NOT
    // mark `pictures_synced` complete and must NOT fabricate policyEvidenceVersion.
    jobs::execute(&s, &account, json!({"op": "sync"})).unwrap();
    assert!(
        s.needs_picture_sync(&account).unwrap(),
        "missing BODY[HEADER] literals must keep picture-sync backfill eligible for retry"
    );
    let id_fail = s.remote_id(&account, &r_fail).unwrap().unwrap();
    assert!(
        s.record(&account, "Mail", &id_fail)
            .unwrap()
            .get("policyEvidenceVersion")
            .is_none(),
        "missing literal must not fabricate empty policyEvidenceVersion"
    );

    // Pass 2 (`headerless: false`): server returns BODY[HEADER] literals -> backfill stores
    // authHeaders + aboveBoundary via `{"policy": ...}`, matches full-MIME decisions, and
    // marks `pictures_synced` complete without ever issuing `BODY.PEEK[]`!
    {
        let mut srv = server.lock().unwrap();
        srv.headerless = false;
        srv.commands.clear();
    }
    jobs::execute(&s, &account, json!({"op": "sync"})).unwrap();
    assert!(
        !s.needs_picture_sync(&account).unwrap(),
        "completed header backfill must advance picture-sync marker"
    );
    {
        let srv = server.lock().unwrap();
        assert!(
            srv.commands.iter().any(|c| c.contains("BODY.PEEK[HEADER]")),
            "backfill must use BODY.PEEK[HEADER]: {:?}",
            srv.commands
        );
        assert!(
            !srv.commands.iter().any(|c| c.contains("BODY.PEEK[]")),
            "backfill for cached records must NOT fetch BODY.PEEK[]: {:?}",
            srv.commands
        );
    }

    // Verify stored authHeaders/aboveBoundary and AuthFailure decision for raw_dmarc_fail.
    let stored_fail = s.record(&account, "Mail", &id_fail).unwrap();
    assert_eq!(stored_fail["policyEvidenceVersion"], pictures::POLICY_EVIDENCE_VERSION);
    let hdrs = stored_fail["authHeaders"].as_array().unwrap();
    assert_eq!(hdrs.len(), 1);
    assert_eq!(hdrs[0]["aboveBoundary"], false);
    let fail_pol = pictures::policy_input_from_map(
        &account,
        stored_fail.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Gmail,
        stored_fail["html"].as_str().unwrap(),
    );
    assert_eq!(
        pictures::decide_pictures(&fail_pol, |_, _| false),
        pictures::Decision::Block(pictures::BlockReason::AuthFailure)
    );
    assert_eq!(
        pictures::decide_pictures(&fail_pol, |_, _| false),
        pictures::decide_pictures(&full_fail_pol, |_, _| false),
        "backfill decision must match full MIME parse"
    );

    // Verify raw_injected_after_dkim matches full MIME parse (DKIM-Signature ended trace block).
    let id_inj = s.remote_id(&account, &r_inj).unwrap().unwrap();
    let stored_inj = s.record(&account, "Mail", &id_inj).unwrap();
    assert_eq!(stored_inj["policyEvidenceVersion"], pictures::POLICY_EVIDENCE_VERSION);
    assert_eq!(stored_inj["authHeaders"], json!([]));
    let inj_pol = pictures::policy_input_from_map(
        &account,
        stored_inj.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Gmail,
        stored_inj["html"].as_str().unwrap(),
    );
    assert_eq!(
        pictures::decide_pictures(&inj_pol, |_, _| false),
        pictures::Decision::Allow,
        "BODY.PEEK[HEADER] backfill preserves DKIM-Signature trace boundary and allows"
    );
    assert_eq!(
        pictures::decide_pictures(&inj_pol, |_, _| false),
        pictures::decide_pictures(&full_injected_pol, |_, _| false),
        "backfill decision must match full MIME parse for ordinary-header boundary"
    );
}

#[test]
fn cache_policy_headers_returns_single_boxed_policy_target_gone_when_deleted_or_moved() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let account = s
        .connect_account(json!({
            "provider": "imap",
            "email": "me@example.test",
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    let r1 = provider::imap::remote_key("INBOX", 42, 10);
    s.merge_remote(
        &account,
        &r1,
        &json!({
            "remote": r1,
            "folder": "INBOX",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "html": "<p>Hi</p>",
            "pictureHtml": "<img src=\"https://cdn.example.test/a.png\">"
        }),
        &[],
    )
    .unwrap();
    let id = s.remote_id(&account, &r1).unwrap().unwrap();
    // Delete the record after obtaining `id` from `remote_id`, simulating mid-sync deletion.
    s.remove(&account, "Mail", &id).unwrap();
    let mut patch = json!({});
    pictures::apply_policy_headers(&mut patch, std::iter::empty());
    let err = s
        .cache_policy_headers(&account, &id, &r1, &patch)
        .unwrap_err();
    assert!(
        err.is::<store::PolicyTargetGone>(),
        "deleted record must return single-boxed PolicyTargetGone, got: {err}"
    );

    // Also verify moved remote key returns single-boxed PolicyTargetGone.
    let r2 = provider::imap::remote_key("INBOX", 42, 11);
    s.merge_remote(
        &account,
        &r2,
        &json!({
            "remote": r2,
            "folder": "INBOX",
            "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
            "html": "<p>Hi</p>"
        }),
        &[],
    )
    .unwrap();
    let id2 = s.remote_id(&account, &r2).unwrap().unwrap();
    let err_moved = s
        .cache_policy_headers(&account, &id2, &provider::imap::remote_key("INBOX", 42, 99), &patch)
        .unwrap_err();
    assert!(
        err_moved.is::<store::PolicyTargetGone>(),
        "moved remote must return single-boxed PolicyTargetGone, got: {err_moved}"
    );
}

#[test]
fn imap_policy_backfill_interrupted_sync_and_retry_budget() {
    use crate::provider::fixtures;
    let raw_msg = concat!(
        "Authentication-Results: mx.example.org; dmarc=fail (p=REJECT dis=REJECT) header.from=bank.com\r\n",
        "Received: from evil.example ([198.51.100.42]) by mx.example.org with ESMTPS;\r\n",
        "From: Bank <alerts@bank.com>\r\n",
        "Subject: Alert\r\n",
        "Content-Type: text/html\r\n\r\n",
        "<img src=\"https://evil.example/px.png\">",
    )
    .as_bytes();

    // 1. Interrupted sync / checkpoint-resume case: if a policy-backfill pass misses headers
    //    (persisting the outstanding remote key) and a mid-folder scan checkpoint had advanced
    //    past that UID before interruption, the next sync must ignore the checkpoint, rescan
    //    from the top, backfill UID 31, and only then advance picture-sync.
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState {
        headerless: true,
        extra: vec![(
            "INBOX".into(),
            31,
            raw_msg.to_vec(),
            fixtures::INVOICE_DATE.into(),
        )],
        ..Default::default()
    }));
    let cert = fixtures::cert();
    let port = fixtures::imap(cert.server.clone(), server.clone());
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let account = s
        .connect_account(json!({
            "provider": "imap",
            "email": "me@example.org",
            "username": "x",
            "password": "pw",
            "imapHost": "127.0.0.1",
            "imapPort": port,
            "smtpHost": "127.0.0.1",
            "smtpPort": 1025,
            "smtpTls": "STARTTLS",
            "imapTls": "STARTTLS",
            "certificate": cert.pem,
            "testPinnedTls": true,
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    let r31 = provider::imap::remote_key("INBOX", 42, 31);
    let r7 = provider::imap::remote_key("INBOX", 42, 7);
    for remote in [&r31, &r7] {
        s.merge_remote(
            &account,
            remote,
            &json!({
                "remote": remote,
                "folder": "INBOX",
                "from": {"emailAddress": {"name": "Bank", "address": "alerts@bank.com"}},
                "html": "<img src=\"https://evil.example/px.png\">",
                "pictureHtml": "<img src=\"https://evil.example/px.png\">",
                "body": {"contentType": "text", "content": "Alert"}
            }),
            &[],
        )
        .unwrap();
    }
    // Pass 1 omits header literals -> persists r31 in pending_policy_headers & stays incomplete.
    jobs::execute(&s, &account, json!({"op": "sync"})).unwrap();
    assert!(
        s.needs_picture_sync(&account).unwrap(),
        "missing headers must keep picture-sync incomplete"
    );
    assert!(
        s.pending_policy_headers(&account).unwrap().contains(&r31),
        "policy backfill must persist outstanding missing header keys"
    );
    // Simulate a saved mid-folder scan checkpoint already past UID 31 (as from an interrupted pass).
    s.set_cursor(
        &account,
        "INBOX",
        &json!({
            "validity": 42,
            "scan": {"validity": 42, "remaining": 1, "top": 31, "before": 8, "count": 1, "labels": null}
        }),
    )
    .unwrap();
    // Pass 2 returns headers: because r31 is persisted as pending, sync strips the stale scan
    // checkpoint, rescans UID 31 from the top, stores its headers, and completes picture-sync!
    server.lock().unwrap().headerless = false;
    jobs::execute(&s, &account, json!({"op": "sync"})).unwrap();
    assert!(!s.needs_picture_sync(&account).unwrap());
    assert!(s.pending_policy_headers(&account).unwrap().is_empty());
    let id31 = s.remote_id(&account, &r31).unwrap().unwrap();
    let rec31 = s.record(&account, "Mail", &id31).unwrap();
    assert_eq!(rec31["policyEvidenceVersion"], pictures::POLICY_EVIDENCE_VERSION);
    assert_eq!(rec31["authHeaders"].as_array().unwrap().len(), 1);

    // 2. Retry budget case: a server that never returns BODY[HEADER] literals (`headerless: true`)
    //    must keep policyBackfill active for syncs 1 and 2, then on sync 3 write empty evidence
    //    (policyEvidenceVersion=2, allow) and advance picture-sync so it does not loop forever.
    let budget_srv = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState {
        headerless: true,
        ..Default::default()
    }));
    let bport = fixtures::imap(cert.server.clone(), budget_srv);
    let bdir = tempfile::tempdir().unwrap();
    let bs = Store::open(bdir.path()).unwrap();
    let bacct = bs
        .connect_account(json!({
            "provider": "imap",
            "email": "budget@example.org",
            "username": "x",
            "password": "pw",
            "imapHost": "127.0.0.1",
            "imapPort": bport,
            "smtpHost": "127.0.0.1",
            "smtpPort": 1025,
            "smtpTls": "STARTTLS",
            "imapTls": "STARTTLS",
            "certificate": cert.pem,
            "testPinnedTls": true,
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    bs.merge_remote(
        &bacct,
        &r7,
        &json!({
            "remote": r7,
            "folder": "INBOX",
            "from": {"emailAddress": {"name": "Bills", "address": "bills@example.test"}},
            "html": "<img src=\"https://cdn.example.test/a.png\">",
            "pictureHtml": "<img src=\"https://cdn.example.test/a.png\">",
            "body": {"contentType": "text", "content": "Invoice"}
        }),
        &[],
    )
    .unwrap();
    let bid = bs.remote_id(&bacct, &r7).unwrap().unwrap();
    for attempt in 1..=2 {
        jobs::execute(&bs, &bacct, json!({"op": "sync"})).unwrap();
        assert!(
            bs.needs_picture_sync(&bacct).unwrap(),
            "attempt {attempt} (< 3) must remain eligible for retry"
        );
        assert!(bs.record(&bacct, "Mail", &bid).unwrap().get("policyEvidenceVersion").is_none());
    }
    // Attempt 3 exhausts the budget: writes empty policyEvidenceVersion=2 (allow) & advances marker.
    jobs::execute(&bs, &bacct, json!({"op": "sync"})).unwrap();
    assert!(
        !bs.needs_picture_sync(&bacct).unwrap(),
        "attempt 3 must exhaust retry budget and advance picture-sync"
    );
    let final_rec = bs.record(&bacct, "Mail", &bid).unwrap();
    assert_eq!(final_rec["policyEvidenceVersion"], pictures::POLICY_EVIDENCE_VERSION);
    assert_eq!(final_rec["authHeaders"], json!([]));
    assert!(final_rec["spamFlag"].is_null());
    assert!(final_rec["exchangeScl"].is_null());
    let pol = pictures::policy_input_from_map(
        &bacct,
        final_rec.as_object().unwrap(),
        Some("inbox"),
        pictures::ReceivingProvider::Generic,
        final_rec["html"].as_str().unwrap(),
    );
    assert_eq!(pictures::decide_pictures(&pol, |_, _| false), pictures::Decision::Allow);
}

#[test]
fn cached_proton_message_with_obsolete_evidence_displays_immediately_without_network_wait() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    // Connect a Proton account with NO reachable server / no credentials: any blocking network
    // call inside `reader::read` would fail or stall.
    let a = s
        .connect_account(json!({
            "provider": "proton-native",
            "homeId": "proton-nonblock",
            "email": "me@proton.me",
            "folders": [{"id": "0", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    s.merge_remote(
        &a,
        "p-cached",
        &json!({
            "remote": "p-cached",
            "folder": "0",
            "subject": "Cached body",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "protonBody": true,
            "policyEvidenceVersion": 1,
            "body": {"contentType": "text", "content": "Instant cached body"},
            "html": "<p>Instant cached body</p><img src=\"https://cdn.example.test/a.png\">",
            "pictureHtml": "<p>Instant cached body</p><img src=\"https://cdn.example.test/a.png\">"
        }),
        &[],
    )
    .unwrap();
    let id = s.remote_id(&a, "p-cached").unwrap().unwrap();
    let mut job = None;
    let outcome = reader::read(
        &s,
        reader::Query::Detail {
            account: a,
            kind: "Mail".into(),
            id,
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
    let reader::Data::Detail(_, record, _) = outcome else {
        panic!("expected Detail outcome");
    };
    assert_eq!(record["body"]["content"], "Instant cached body");
    let job = job.expect("picture job prepared immediately from cached body");
    assert_eq!(job.policy.provider, pictures::ReceivingProvider::Proton);
    assert!(
        !job.policy.has_policy_evidence,
        "obsolete v1 evidence marks has_policy_evidence=false so Worker schedules background refresh"
    );
    assert_eq!(
        pictures::decide_pictures(&job.policy, |_, _| false),
        pictures::Decision::Allow
    );
}

#[test]
fn shared_write_mail_boundary_clears_not_junk_override_on_source_gone_and_ack_refile() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let account = s
        .connect_account(json!({
            "provider": "outlook",
            "homeId": "boundary-clear",
            "email": "me@outlook.com",
            "folders": [
                {"id": "inbox", "name": "Inbox", "role": "inbox"},
                {"id": "junkemail", "name": "Junk Email", "role": "junk"}
            ]
        }))
        .unwrap();
    // User clicks Not junk in-place (Inbox) setting local `notJunkOverride: true`,
    // then queues a non-move action (`mark read`).
    s.merge_remote(
        &account,
        "r-j1",
        &json!({
            "remote": "r-j1",
            "folder": "inbox",
            "exchangeScl": 9,
            "policyEvidenceVersion": pictures::POLICY_EVIDENCE_VERSION,
            "from": {"emailAddress": {"name": "Sender", "address": "s@example.test"}},
            "html": "<img src=\"https://cdn.example.test/a.png\">"
        }),
        &[],
    )
    .unwrap();
    let id = s.remote_id(&account, "r-j1").unwrap().unwrap();
    s.mail_action(
        &account,
        &id,
        json!({"type": "move", "value": "inbox", "report": "notJunk"}),
    )
    .unwrap();
    s.mail_action(&account, &id, json!({"type": "mark read"}))
        .unwrap();
    assert_eq!(s.record(&account, "Mail", &id).unwrap()["notJunkOverride"], true);
    let pending = s.pending(&account).unwrap();
    assert_eq!(pending.len(), 1);
    let job_key = &pending[0].0;

    // Server reports source_gone with the message now residing in `junkemail`:
    // the shared `write_mail_with` boundary MUST clear `notJunkOverride`.
    s.source_gone(
        &account,
        &id,
        job_key,
        &json!({"gone": true, "folder": "junkemail", "remote": "r-j1-server"}),
    )
    .unwrap();
    let after = s.record(&account, "Mail", &id).unwrap();
    assert_eq!(after["folder"], "junkemail");
    assert!(
        after.get("notJunkOverride").is_none(),
        "source_gone placing message in Junk must clear notJunkOverride at shared write_mail_with boundary"
    );

    // Also verify `ack_with_folder` refiling a message into Junk clears `notJunkOverride`.
    s.mail_action(
        &account,
        &id,
        json!({"type": "move", "value": "inbox", "report": "notJunk"}),
    )
    .unwrap();
    assert_eq!(s.record(&account, "Mail", &id).unwrap()["notJunkOverride"], true);
    let pending2 = s.pending(&account).unwrap();
    let move_key = &pending2.last().unwrap().0;
    s.ack_with_folder(&account, &id, move_key, "r-j1-refiled", Some("junkemail"))
        .unwrap();
    let after_ack = s.record(&account, "Mail", &id).unwrap();
    assert_eq!(after_ack["folder"], "junkemail");
    assert!(
        after_ack.get("notJunkOverride").is_none(),
        "ack_with_folder refiling into Junk must clear notJunkOverride at shared write_mail_with boundary"
    );
}

#[test]
fn change_junk_senders_blocked_full_bumps_picture_policy_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let account = s
        .connect_account(json!({
            "provider": "imap",
            "email": "me@example.test",
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    // Fill blocked list to MAX_ENTRIES (5,000).
    let full_blocked: Vec<String> = (0..5000).map(|i| format!("b{i}@spam.test")).collect();
    let full_safe: Vec<String> = (0..5000).map(|i| format!("s{i}@safe.test")).collect();
    s.set_junk_senders_checked(
        &account,
        &crate::junk::Senders {
            blocked: full_blocked,
            safe: full_safe,
        },
        None,
    )
    .unwrap();

    // Blocking at capacity tightens permissions -> MUST bump picture_policy_epoch.
    let epoch_before = s.picture_policy_epoch();
    assert!(s
        .change_junk_senders(&account, |list| list.block("overflow@spam.test"))
        .is_err());
    assert!(
        s.picture_policy_epoch() > epoch_before,
        "BLOCKED_FULL capacity error must bump picture_policy_epoch"
    );

    // Allow/safe list full changes nothing -> epoch stays unchanged.
    let epoch_safe = s.picture_policy_epoch();
    assert!(s
        .change_junk_senders(&account, |list| list.trust("overflow@safe.test"))
        .is_err());
    assert_eq!(
        s.picture_policy_epoch(),
        epoch_safe,
        "SAFE_FULL capacity error changes nothing and should not bump epoch"
    );
}

#[test]
fn tdd_old_imap_checkpoint_without_policy_version_does_not_skip_backfill() {
    use crate::provider::fixtures;
    let raw_msg = concat!(
        "Authentication-Results: mx.example.org; dmarc=fail (p=REJECT dis=REJECT) header.from=bank.com\r\n",
        "Received: from evil.example ([198.51.100.42]) by mx.example.org with ESMTPS;\r\n",
        "From: Bank <alerts@bank.com>\r\n",
        "Subject: Alert\r\n",
        "Content-Type: text/html\r\n\r\n",
        "<img src=\"https://evil.example/px.png\">",
    )
    .as_bytes();
    let server = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState {
        extra: vec![(
            "INBOX".into(),
            31,
            raw_msg.to_vec(),
            fixtures::INVOICE_DATE.into(),
        )],
        ..Default::default()
    }));
    let cert = fixtures::cert();
    let port = fixtures::imap(cert.server.clone(), server);
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let account = s
        .connect_account(json!({
            "provider": "imap",
            "email": "me@example.org",
            "username": "x",
            "password": "pw",
            "imapHost": "127.0.0.1",
            "imapPort": port,
            "smtpHost": "127.0.0.1",
            "smtpPort": 1025,
            "smtpTls": "STARTTLS",
            "imapTls": "STARTTLS",
            "certificate": cert.pem,
            "testPinnedTls": true,
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }))
        .unwrap();
    let r31 = provider::imap::remote_key("INBOX", 42, 31);
    let r7 = provider::imap::remote_key("INBOX", 42, 7);
    for remote in [&r31, &r7] {
        s.merge_remote(
            &account,
            remote,
            &json!({
                "remote": remote,
                "folder": "INBOX",
                "from": {"emailAddress": {"name": "Bank", "address": "alerts@bank.com"}},
                "html": "<img src=\"https://evil.example/px.png\">",
                "pictureHtml": "<img src=\"https://evil.example/px.png\">",
                "body": {"contentType": "text", "content": "Alert"}
            }),
            &[],
        )
        .unwrap();
    }
    // Pre-upgrade checkpoint with NO pending missing keys: must be treated as incompatible
    // during policy backfill so UID 31 is NOT skipped before picture-sync completes.
    s.set_cursor(
        &account,
        "INBOX",
        &json!({
            "validity": 42,
            "scan": {"validity": 42, "remaining": 1, "top": 31, "before": 8, "count": 1, "labels": null}
        }),
    )
    .unwrap();
    assert!(s.pending_policy_headers(&account).unwrap().is_empty());

    jobs::execute(&s, &account, json!({"op": "sync"})).unwrap();
    assert!(!s.needs_picture_sync(&account).unwrap());
    let id31 = s.remote_id(&account, &r31).unwrap().unwrap();
    let rec31 = s.record(&account, "Mail", &id31).unwrap();
    assert_eq!(
        rec31["policyEvidenceVersion"],
        pictures::POLICY_EVIDENCE_VERSION,
        "old pre-upgrade IMAP scan checkpoint must not skip UID 31 during policy backfill"
    );
    assert_eq!(rec31["authHeaders"].as_array().unwrap().len(), 1);
}

#[test]
fn tdd_direct_mail_write_note_meeting_clears_legacy_not_junk_override_in_junk() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let account = s
        .connect_account(json!({
            "provider": "outlook",
            "homeId": "direct-write-clear",
            "email": "me@outlook.com",
            "folders": [
                {"id": "inbox", "name": "Inbox", "role": "inbox"},
                {"id": "junkemail", "name": "Junk Email", "role": "junk"}
            ]
        }))
        .unwrap();
    s.ingest(
        &account,
        "m-legacy-junk",
        json!({
            "folder": "junkemail",
            "from": {"emailAddress": {"name": "Sender", "address": "s@example.test"}},
            "html": "<p>Invite</p>",
            "body": {"contentType": "text", "content": "Invite"}
        }),
        &[],
    )
    .unwrap();
    // Simulate a legacy Junk record on disk that still carries `notJunkOverride: true`.
    let mut raw_rec = s.record(&account, "Mail", "m-legacy-junk").unwrap();
    raw_rec["notJunkOverride"] = json!(true);
    let packed = s.pack_for_test(&raw_rec);
    s.put_raw(&["record", &account, "Mail", "m-legacy-junk"], &packed)
        .unwrap();
    assert_eq!(
        s.record(&account, "Mail", "m-legacy-junk").unwrap()["notJunkOverride"],
        true
    );

    // Updating meeting metadata via direct write (`note_meeting`) must clear `notJunkOverride`.
    s.note_meeting(&account, "m-legacy-junk", &json!({"eventId": "ev-1"}))
        .unwrap();
    let updated = s.record(&account, "Mail", "m-legacy-junk").unwrap();
    assert_eq!(updated["meeting"]["eventId"], "ev-1");
    assert!(
        updated.get("notJunkOverride").is_none(),
        "direct Mail write (note_meeting) must clear legacy notJunkOverride on Junk records"
    );
}


#[test]
fn inspection_source_does_not_block_send() {
    let (local,_l) = std::sync::mpsc::sync_channel(4);
    let (provider,_p) = std::sync::mpsc::sync_channel(1);
    let q = WorkQueues { inspect:local.clone(), sign_in:local.clone(),toggles:local.clone(),local,provider };
    for op in ["message-source","send"] {
        assert!(q.submit(Work {pending:None,sign_in:None,account:"a".into(),view:0,form:0,request:json!({"op":op}),category_toggle:None,_files:vec![]},"outlook"),"blocked {op}");
    }
}

#[test]
fn native_maximize_hover_delays_the_tip_and_dismisses_on_press_or_leave() {
    let _lang = i18n::test_support::ScopedLang::new(i18n::Lang::En);
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    ui.show().unwrap();
    let tick = |ms| i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
    let tip = || ui.global::<Tips>().get_message();
    tick(1);
    for press in [false, true] {
        ui.set_maximize_hovered(true);
        tick(1);
        tick(400);
        assert_eq!(tip(), "");
        tick(120);
        assert_eq!(tip(), "Maximize or restore");
        if press {
            ui.set_maximize_pressed(true);
        } else {
            ui.set_maximize_hovered(false);
        }
        tick(1);
        assert_eq!(tip(), "");
        tick(520);
        assert_eq!(tip(), "");
    }
}

#[test]
fn maximize_hit_testing_yields_only_to_overlays_covering_the_caption() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    ui.show().unwrap();
    assert!(!ui.get_maximize_covered());

    let menu = slint::ModelRc::new(slint::VecModel::from(vec![slint::SharedString::from("Move")]));
    ui.set_flyout(menu.clone());
    assert!(ui.get_maximize_covered());
    ui.set_mode("Calendar".into());
    ui.set_flyout(menu.clone());
    assert!(!ui.get_maximize_covered());
    ui.set_mode("Mail".into());
    ui.set_form("Compose".into());
    ui.set_flyout(menu);
    assert!(!ui.get_maximize_covered());
    ui.set_flyout(Default::default());

    ui.set_cat_menu_open(true);
    assert!(!ui.get_maximize_covered());
    ui.set_form("".into());
    assert!(ui.get_maximize_covered());
    ui.set_cat_manage_open(true);
    assert!(!ui.get_maximize_covered());
    ui.set_cat_menu_open(false);
    ui.set_cat_manage_open(false);

    ui.set_help_open(true);
    ui.set_notices_open(true);
    assert!(!ui.get_maximize_covered());
    ui.set_available("0.7".into());
    assert!(!ui.get_maximize_covered());
    ui.set_update_busy(true);
    assert!(ui.get_maximize_covered());
    ui.set_update_busy(false);
    assert!(!ui.get_maximize_covered());

    ui.set_key_tips(true);
    assert!(ui.get_maximize_covered());
    ui.set_key_tips(false);
    assert!(!ui.get_maximize_covered());
}

#[test]
fn maximize_bounds_follow_the_caption_button_on_resize_and_direction_change() {
    use i_slint_backend_testing::ElementHandle;
    let _lang = i18n::test_support::ScopedLang::new(i18n::Lang::En);
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    let activated = Rc::new(Cell::new(false));
    ui.on_chrome({
        let activated = activated.clone();
        move |action| activated.set(action == "maximize")
    });
    ui.show().unwrap();
    for (width, rtl) in [(1180., false), (1440., false), (1440., true), (1180., true)] {
        ui.window().set_size(slint::LogicalSize::new(width, 800.));
        ui.global::<Dir>().set_rtl(rtl);
        ui.set_rtl(rtl);
        let button = ElementHandle::find_by_accessible_label(&ui, "Maximize or restore")
            .next().unwrap();
        let bounds = ui.get_maximize_bounds();
        let pos = button.absolute_position();
        let size = button.size();
        assert_eq!((bounds.x, bounds.y), (pos.x, pos.y));
        assert_eq!((bounds.width, bounds.height), (size.width, size.height));
        assert!(bounds.width > 0. && bounds.height > 0.);
        assert!(if rtl { bounds.x < 100. } else { bounds.x > width - 100. });
        button.invoke_accessible_default_action();
        assert!(activated.replace(false));
    }
}

#[test]
fn about_bareed_shows_about_slint_and_opens_the_open_source_licences() {
    use i_slint_backend_testing::ElementHandle;
    use slint::Model;
    let _lang = i18n::test_support::ScopedLang::new(i18n::Lang::En);
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    wire_notices(&ui);
    ui.set_profile_loaded(true);
    ui.set_mode("Settings".into());
    ui.set_release_version(env!("CARGO_PKG_VERSION").into());
    ui.show().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1180., 2400.));
    let one = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap_or_else(|| panic!("no element labelled {label:?}"))
    };

    // Slint's royalty-free licence, section 2 (a): the AboutSlint widget in an About screen.
    let about: Vec<_> = ElementHandle::find_by_element_type_name(&ui, "AboutSlint").collect();
    assert_eq!(about.len(), 1, "Settings shows AboutSlint once");
    let size = about[0].size();
    assert!(size.width >= 200. && size.height >= 60., "AboutSlint is laid out: {size:?}");
    let badge = one("#MadeWithSlint");
    let title = one("About Bareed");
    assert!(badge.absolute_position().y > title.absolute_position().y, "the badge is in About Bareed");
    assert!(one(&format!("Bareed {}", env!("CARGO_PKG_VERSION"))).is_valid());
    assert!(one("Licence: MPL-2.0").is_valid());
    assert!(one("Open the Mozilla Public License 2.0 in your browser").is_valid());

    // The button opens the licences, read from THIRD-PARTY-NOTICES.txt.
    assert!(!ui.get_notices_open());
    one("Show the licences of the open-source software in Bareed").invoke_accessible_default_action();
    assert!(ui.get_notices_open());
    let text: String = ui.get_notices().iter().map(|l| format!("{l}\n")).collect();
    for needle in [
        "THIRD-PARTY SOFTWARE NOTICES FOR BAREED",
        "Mozilla Public License 2.0",
        "slint 1.19.1 (GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0)",
        "Slint Royalty-free Desktop, Mobile, and Web Applications License",
        "serde_json ",
        "rustls ",
        "webpki-roots ",
        "rocksdb/LICENSE.Apache",
        "Noto Sans Arabic font",
        "Alexandria font",
        "SIL OPEN FONT LICENSE",
        "Microsoft.Web.WebView2 1.0.3800.47 (WebView2LoaderStatic.lib, linked into Bareed.exe on Windows",
        "Copyright (C) Microsoft Corporation. All rights reserved.",
    ] {
        assert!(text.contains(needle), "the licences mention {needle:?}");
    }
    assert!(!text.contains("GNU GENERAL PUBLIC LICENSE\n                       Version 3"), "Slint's GPL text is not ours to show");
    let list: Vec<_> = ElementHandle::find_by_element_type_name(&ui, "ListView").collect();
    assert_eq!(list.len(), 1, "the licences scroll in one list");
    assert!(list[0].size().height > 300., "the list fills the view: {:?}", list[0].size());

    // Close leaves the licences loaded for the next time.
    one("Close open-source licences").invoke_accessible_default_action();
    assert!(!ui.get_notices_open());
    assert!(ui.get_notices().row_count() > 1000);
    ui.hide().unwrap();
}

#[test]
fn notices_file_lists_shipped_crates_from_cargo_lock() {
    // Every package Cargo.lock pins for the app is either listed or not shipped
    // (build tools, test helpers); the ones below always ship.
    let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.lock")).unwrap().replace("\r\n", "\n");
    for name in ["slint", "rustls", "serde_json", "mail-parser", "rocksdb", "ammonia", "fernet", "webpki-roots"] {
        let version = lock
            .split("[[package]]")
            .find_map(|p| {
                p.contains(&format!("\nname = \"{name}\"\n"))
                    .then(|| p.split("version = \"").nth(1)?.split('"').next())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("{name} is in Cargo.lock"));
        assert!(
            NOTICES.contains(&format!("\n{name} {version} (")),
            "THIRD-PARTY-NOTICES.txt lists {name} {version}: run cargo xtask notices"
        );
    }
}

/// `BAREED_CAPTURE_ABOUT=1 cargo test capture_about_screenshots` writes the
/// About Bareed screenshots to docs/design/about/.
#[test]
fn capture_about_screenshots() {
    if std::env::var_os("BAREED_CAPTURE_ABOUT").is_none() {
        return;
    }
    use slint::platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, WindowAdapter,
    };
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    struct Headless(std::rc::Rc<MinimalSoftwareWindow>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> std::result::Result<std::rc::Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless(win.clone())));
    i18n::register_bundled_fonts();
    let ui = Desktop::new().unwrap();
    wire_notices(&ui);
    let (w, h) = (1180u32, 1500u32);
    win.set_size(slint::PhysicalSize::new(w, h));
    ui.set_profile_loaded(true);
    ui.set_mode("Settings".into());
    ui.set_release_version(env!("CARGO_PKG_VERSION").into());
    ui.set_account_names(workspace::strings(&["alex@contoso.com"]));
    ui.set_has_account(true);
    ui.show().unwrap();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/design/about");
    std::fs::create_dir_all(&dir).unwrap();
    let capture = |name: &str, dark: bool, lang: i18n::Lang, notices: bool, crop: (u32, u32)| {
        let _lang = i18n::test_support::ScopedLang::new(lang);
        i18n::apply_ui_lang(&ui);
        ui.set_dark(dark);
        if notices {
            ui.invoke_open_notices();
        } else {
            ui.set_notices_open(false);
        }
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        win.request_redraw();
        win.draw_if_needed(|renderer| {
            renderer.render(&mut buf, w as usize);
        });
        let (top, height) = crop;
        let rgba: Vec<u8> = buf[(top * w) as usize..((top + height) * w) as usize]
            .iter()
            .flat_map(|p| [p.red, p.green, p.blue, p.alpha])
            .collect();
        image::save_buffer(dir.join(format!("{name}.png")), &rgba, w, height, image::ColorType::Rgba8).unwrap();
    };
    let about = (0, h);
    capture("about-light", false, i18n::Lang::En, false, about);
    capture("about-dark", true, i18n::Lang::En, false, about);
    capture("about-ar-light", false, i18n::Lang::Ar, false, about);
    capture("about-ar-dark", true, i18n::Lang::Ar, false, about);
    capture("licences-light", false, i18n::Lang::En, true, (0, 900));
    capture("licences-ar-dark", true, i18n::Lang::Ar, true, (0, 900));
}

#[test]
fn update_mutations_exclude_refreshes() {
    for op in [
        "sync",
        "refresh-organizer",
        "categories-sync",
        "auto-replies-read",
        "check-invitation",
        "print-message",
        "message-source",
        "message-details",
    ] {
        assert!(!mutates(op), "{op}");
    }
    for op in [
        "draft",
        "send",
        "schedule-change",
        "due",
        "flush-moves",
        "wake",
        "archive-inbox",
        "snooze",
        "mail",
        "categories-create",
        "continue-rename",
        "item",
        "remove-item",
        "rule",
        "theme",
    ] {
        assert!(mutates(op), "{op}");
    }
}

#[test]
fn hint_only_profile_and_redirected_root() {
    let tmp = tempfile::tempdir().unwrap();
    let victim = tmp.path().join("victim");
    std::fs::create_dir(&victim).unwrap();
    let link = tmp.path().join("link");
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(&victim)
        .status()
        .unwrap()
        .success());
    #[cfg(unix)]
    std::os::unix::fs::symlink(&victim, &link).unwrap();
    let _ = save_theme_hint(&link, "Dark");
    assert!(!victim.join("theme.txt").exists());
    save_theme_hint(&victim, "Light").unwrap();
    security::profile(&victim, true).unwrap();
    assert_eq!(theme_hint(&victim).as_deref(), Some("Light"));
}

#[test]
fn startup_layout_and_portable_updates() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    assert!(!ui.get_show_folders());
    assert!(!ui.get_profile_loaded());
    update::bind(
        &ui,
        false,
        tempfile::tempdir().unwrap().path().to_owned(),
        false,
    );
    ui.invoke_update(false);
    assert!(!ui.get_update_busy());
    assert!(!ui.get_updates_enabled());
}

#[test]
fn capture_startup_states() {
    let Some(out) = std::env::var_os("REVIEW_CAPTURE") else {
        return;
    };
    let out = std::path::PathBuf::from(out);
    use slint::platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, WindowAdapter,
    };
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    struct Headless(std::rc::Rc<MinimalSoftwareWindow>);
    impl Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<std::rc::Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless(win.clone())));
    let (wd, ht) = (1180u32, 740u32);
    win.set_size(slint::PhysicalSize::new(wd, ht));
    let shot = |ui: &Desktop, name: &str| {
        ui.show().unwrap();
        slint::platform::update_timers_and_animations();
        win.request_redraw();
        let mut buf = vec![PremultipliedRgbaColor::default(); (wd * ht) as usize];
        win.draw_if_needed(|r| {
            r.render(&mut buf, wd as usize);
        });
        let rgba: Vec<u8> = buf
            .iter()
            .flat_map(|p| [p.red, p.green, p.blue, p.alpha])
            .collect();
        image::save_buffer(
            out.join(format!("{name}.png")),
            &rgba,
            wd,
            ht,
            image::ColorType::Rgba8,
        )
        .unwrap();
        ui.hide().unwrap();
    };
    i18n::register_bundled_fonts();
    for lang in ["en", "ar"] {
        i18n::set_lang(i18n::resolve_lang(Some(lang)));
        for dark in [false, true] {
            let ui = Desktop::new().unwrap();
            i18n::apply_ui_lang(&ui);
            ui.set_dark(dark);
            let prefix = format!("{lang}-{}", if dark { "dark" } else { "light" });
            shot(&ui, &format!("{prefix}-loading"));
            let error = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
            ui.set_profile_error(profile_message(&error).into());
            shot(&ui, &format!("{prefix}-error"));
            ui.set_profile_error("".into());
            let tmp = tempfile::tempdir().unwrap();
            let store = Arc::new(Store::open(tmp.path()).unwrap());
            let reader = reader::Reader::new(store, ui.as_weak());
            let mut w = Workspace::new(reader, vec![]).unwrap();
            w.refresh(&ui).unwrap();
            // The headless platform does not run the asynchronous reader's event
            // loop. Deliver the empty mailbox result through the real presenter.
            w.present(vec![], vec![], vec![], (0, 0), &ui).unwrap();
            assert!(!ui.get_body().is_empty());
            assert!(ui.get_profile_loaded());
            ui.set_updates_enabled(true);
            ui.set_available("0.6.31".into());
            shot(&ui, &format!("{prefix}-ready"));
        }
    }
}

#[cfg(windows)]
#[test]
fn seed_legacy_profile_for_frame_capture() {
    let Some(root) = std::env::var_os("BAREED_FRAME_PROFILE") else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    assert!(root.starts_with(std::env::temp_dir()) && !root.exists());
    std::fs::create_dir_all(&root).unwrap();
    Store::open_profile(&root, true)
        .unwrap()
        .set_theme("Dark")
        .unwrap();
    assert!(!root.join("theme.txt").exists());
}

/// Run in its own test process so winit owns a fresh event loop. Host color
/// preference is test-only, never written to the user's Windows settings.
#[cfg(windows)]
#[test]
fn native_legacy_profile_frames() {
    let Some(root) = std::env::var_os("BAREED_FRAME_PROFILE") else { return };
    let path = std::path::Path::new(&root);
    assert!(path.starts_with(std::env::temp_dir()) && !path.join("theme.txt").exists());
    let lang = std::env::var_os("BAREED_FRAME_LANG").unwrap();
    crate::start_with_args(["--data-dir".into(), root, "--lang".into(), lang].into_iter()).unwrap();
}

/// An IMAP/SMTP mailbox for the Outbox tests, sending as an Arabic name with
/// a Reply-To; `smtp` is the outgoing port (a closed one means offline).
fn outbox_mailbox(s: &Store, smtp: u16, imap: u16, pem: &str) -> Value {
    let config = json!({"id":"box","provider":"imap","email":"hamza@box.example","username":"local","password":"fixture",
        "displayName":"حمزة العلي","replyTo":"team@box.example",
        "imapHost":"127.0.0.1","imapPort":imap,"imapTls":"STARTTLS",
        "smtpHost":"127.0.0.1","smtpPort":smtp.to_string(),"smtpTls":"STARTTLS",
        "certificate":pem,"testPinnedTls":true});
    s.save_config("box", &config).unwrap();
    config
}
fn closed_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}
fn reconnect_smtp(s: &Store, config: &mut Value, port: u16) {
    config["smtpPort"] = json!(port.to_string());
    s.save_config("box", config).unwrap();
}
fn at(seconds: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(1_760_000_000 + seconds, 0).unwrap()
}
/// Sends while the server can't be reached: the message must wait in the Outbox.
fn send_offline(s: &Store, subject: &str) -> String {
    let r = jobs::run_at(s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":subject,"body":"Hello"}}), at(0)).unwrap();
    assert_eq!(r["queued"], true, "{r}");
    assert!(r["error"].is_null(), "a queued send is not an error: {r}");
    val(&r, "/id")
}
fn outbox_rows(s: &Store) -> Vec<(String, String)> {
    s.items("box", "waiting", "", 0, &|| false).unwrap().into_iter().map(|e| (e.title, e.subtitle)).collect()
}

#[test]
fn offline_send_waits_in_the_outbox_and_goes_once_when_the_connection_returns() {
    use crate::provider::fixtures;
    use crate::reminders::Clock;
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState::default()));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outbox_mailbox(&s, closed_port(), imap_port, &cert.pem);

    let id = send_offline(&s, "Offline hello");
    let queued = s.record("box", "drafts", &id).unwrap();
    assert_eq!(queued["outbox"], true);
    assert!(crate::timed::outbox_waiting(&queued));
    let message_id = val(&queued, "/messageId");
    assert!(message_id.starts_with('<') && message_id.ends_with("@box.example>"), "{message_id}");
    // It shows in the Outbox only, with its status, and the folder counts it.
    let rows = outbox_rows(&s);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].1.starts_with("Waiting to send"), "{rows:?}");
    assert!(s.items("box", "drafts", "", 0, &|| false).unwrap().is_empty());
    assert!(s.items("box", "scheduled", "", 0, &|| false).unwrap().is_empty());
    assert_eq!(s.outbox_count("box"), 1);
    assert_eq!(s.accounts().unwrap()[0].outbox_count, 1);

    // Still offline when it comes due: tried again quietly, with a longer wait.
    let notice = Clock::mail_due(&s, "box", at(61)).unwrap();
    assert!(notice["notice"].is_null(), "a retry says nothing: {notice}");
    let again = s.record("box", "drafts", &id).unwrap();
    assert_eq!(again["attempt"], 2);
    assert!(again["retryAt"].as_i64().unwrap() > at(61).timestamp() + 60);
    assert_eq!(s.outbox_count("box"), 1);

    // The connection returns. Before the backoff ends nothing goes...
    reconnect_smtp(&s, &mut config, smtp_port);
    Clock::mail_due(&s, "box", at(70)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 0);
    // ...until a successful sync says the server answers again.
    assert_eq!(s.wake_outbox("box", at(70).timestamp()).unwrap(), 1);
    let notice = Clock::mail_due(&s, "box", at(70)).unwrap();
    assert!(val(&notice, "/notice").contains("from the Outbox"), "{notice}");
    let state = smtp.lock().unwrap();
    assert_eq!(state.submissions, 1);
    let sent = mail_parser::MessageParser::default().parse(&state.message[..]).unwrap();
    assert_eq!(format!("<{}>", sent.message_id().unwrap()), message_id, "the Message-ID stays the same");
    let from = sent.from().unwrap().first().unwrap();
    assert_eq!((from.name(), from.address()), (Some("حمزة العلي"), Some("hamza@box.example")));
    assert_eq!(sent.reply_to().unwrap().first().unwrap().address(), Some("team@box.example"));
    drop(state);
    assert_eq!(s.outbox_count("box"), 0);
    assert!(outbox_rows(&s).is_empty());
    // Sent once only.
    Clock::mail_due(&s, "box", at(100_000)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 1);
}

#[test]
fn a_busy_server_answer_waits_in_the_outbox_too() {
    use crate::provider::fixtures;
    use crate::reminders::Clock;
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState { defer_once: true, ..Default::default() }));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    outbox_mailbox(&s, smtp_port, imap_port, &cert.pem);
    // 451 at DATA: nothing was accepted, so it waits rather than failing.
    let id = send_offline(&s, "Busy");
    assert_eq!(smtp.lock().unwrap().submissions, 0);
    assert!(val(&s.record("box", "drafts", &id).unwrap(), "/outboxReason").contains("451"));
    Clock::mail_due(&s, "box", at(61)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 1);
    assert_eq!(s.outbox_count("box"), 0);
}

#[test]
fn a_permanent_failure_stays_in_the_outbox_with_its_reason_until_retried_or_deleted() {
    use crate::provider::fixtures;
    use crate::reminders::Clock;
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState { reject_data: true, ..Default::default() }));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outbox_mailbox(&s, closed_port(), imap_port, &cert.pem);
    let id = send_offline(&s, "Bounce");
    reconnect_smtp(&s, &mut config, smtp_port);
    s.wake_outbox("box", at(5).timestamp()).unwrap();
    // The server refuses it for good: the user hears once, with the reason.
    let notice = val(&Clock::mail_due(&s, "box", at(5)).unwrap(), "/notice");
    assert!(notice.contains("Couldn't send") && notice.contains("554"), "{notice}");
    let failed = s.record("box", "drafts", &id).unwrap();
    assert_eq!((failed["outbox"].clone(), failed["deliveryNeverSent"].clone()), (json!(true), json!(true)));
    assert!(!crate::timed::outbox_waiting(&failed));
    let rows = outbox_rows(&s);
    assert!(rows[0].1.starts_with("Not sent.") && rows[0].1.contains("554"), "{rows:?}");
    assert_eq!(s.outbox_count("box"), 1);
    assert!(s.due("box", "outbox", i64::MAX).unwrap().is_empty(), "no automatic retry");
    assert!(Clock::mail_due(&s, "box", at(100_000)).unwrap()["notice"].is_null(), "notified once");
    assert_eq!(smtp.lock().unwrap().submissions, 1);

    // Retry, once the cause is fixed, sends it as it is.
    jobs::outbox_retry_ready(&failed, at(200).timestamp()).unwrap();
    smtp.lock().unwrap().reject_data = false;
    let r = jobs::run_at(&s, "box", json!({"op":"outbox-retry","id":id,"revision":failed["revision"]}), at(200)).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(smtp.lock().unwrap().submissions, 2);
    assert_eq!(s.outbox_count("box"), 0);

    // Retry that fails for good again keeps it in the Outbox; Delete removes it.
    reconnect_smtp(&s, &mut config, closed_port());
    let other = send_offline(&s, "Second");
    reconnect_smtp(&s, &mut config, smtp_port);
    smtp.lock().unwrap().reject_data = true;
    let rev = s.record("box", "drafts", &other).unwrap()["revision"].clone();
    let r = jobs::run_at(&s, "box", json!({"op":"outbox-retry","id":other,"revision":rev}), at(300)).unwrap();
    assert_eq!(r["permanent"], true, "{r}");
    assert_eq!(s.outbox_count("box"), 1);
    s.remove("box", "drafts", &other).unwrap();
    assert_eq!(s.outbox_count("box"), 0);
    assert!(s.due("box", "outbox", i64::MAX).unwrap().is_empty());
}

#[test]
fn a_send_whose_outcome_is_unknown_is_never_sent_twice() {
    use crate::provider::fixtures;
    use crate::reminders::Clock;
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState { drop_after_data: true, ..Default::default() }));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outbox_mailbox(&s, closed_port(), imap_port, &cert.pem);
    let id = send_offline(&s, "Maybe");
    reconnect_smtp(&s, &mut config, smtp_port);
    s.wake_outbox("box", at(5).timestamp()).unwrap();
    // The server hung up after the message: it may have been delivered.
    let notice = val(&Clock::mail_due(&s, "box", at(5)).unwrap(), "/notice");
    assert!(notice.contains("may have been sent"), "{notice}");
    assert_eq!(smtp.lock().unwrap().submissions, 1);
    let unsure = s.record("box", "drafts", &id).unwrap();
    assert_eq!(unsure["outbox"], true);
    assert!(unsure["deliveryNote"].is_string() && unsure["deliveryNeverSent"].is_null());
    assert!(unsure["serverSent"].is_null(), "plain IMAP does not guarantee a server Sent copy");
    assert_eq!(s.outbox_count("box"), 1);
    let first = smtp.lock().unwrap().message.clone();
    // Plain IMAP: neither the timer, nor a reconnect, nor unconfirmed Retry — even after a day — sends it again.
    smtp.lock().unwrap().drop_after_data = false;
    assert_eq!(s.wake_outbox("box", at(10).timestamp()).unwrap(), 0);
    Clock::mail_due(&s, "box", at(200_000)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 1, "no automatic second send");
    assert!(!jobs::send_again_offered(&unsure, at(5 + 86_400).timestamp()));
    assert!(jobs::send_again_needs_confirmation(&unsure));
    assert!(jobs::outbox_retry_ready(&unsure, at(86_405).timestamp()).is_err());
    let err = jobs::run_at(&s, "box", json!({"op":"outbox-retry","id":id,"revision":unsure["revision"]}), at(86_405)).unwrap_err();
    assert!(err.to_string().contains("may have been sent"), "{err}");
    assert_eq!(smtp.lock().unwrap().submissions, 1);
    // Explicit confirmation on plain IMAP sends it again once, with the same Message-ID.
    let r = jobs::run_at(&s, "box", json!({"op":"outbox-retry","id":id,"revision":unsure["revision"],"confirmed":true}), at(86_406)).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(smtp.lock().unwrap().submissions, 2, "sent again once after confirmation");
    let header = |m: &[u8]| String::from_utf8_lossy(m).lines().find(|l| l.starts_with("Message-ID:")).map(str::to_owned);
    assert_eq!(header(&smtp.lock().unwrap().message), header(&first), "with the same Message-ID");
    assert!(header(&first).is_some());
    assert_eq!(s.outbox_count("box"), 0);
    assert_eq!(s.settle_uncertain("box").unwrap(), 0, "nothing left to look for");

    // Server that keeps its own Sent copy (Gmail, Outlook, Proton): still no automatic
    // second send, Retry refused within the day, and Retry without extra confirmation offered a day on.
    assert!(crate::store::server_keeps_sent(&json!({"provider":"imap","smtpHost":"smtp.gmail.com"})));
    assert!(crate::store::server_keeps_sent(&json!({"provider":"imap","google":true})));
    assert!(crate::store::server_keeps_sent(&json!({"provider":"outlook"})));
    assert!(crate::store::server_keeps_sent(&json!({"provider":"proton-native"})));
    assert!(crate::store::server_keeps_sent(&json!({"provider":"proton"})));
    assert!(!crate::store::server_keeps_sent(&json!({"provider":"imap","smtpHost":"mail.example.test"})));
    smtp.lock().unwrap().drop_after_data = true;
    config["provider"] = json!("proton");
    s.save_config("box", &config).unwrap();
    reconnect_smtp(&s, &mut config, closed_port());
    let gid = send_offline(&s, "Maybe Proton");
    reconnect_smtp(&s, &mut config, smtp_port);
    s.wake_outbox("box", at(200_005).timestamp()).unwrap();
    Clock::mail_due(&s, "box", at(200_005)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 3);
    let gfirst = smtp.lock().unwrap().message.clone();
    let gunsure = s.record("box", "drafts", &gid).unwrap();
    assert_eq!(gunsure["serverSent"], true, "{gunsure}");
    assert!(!jobs::send_again_needs_confirmation(&gunsure));
    smtp.lock().unwrap().drop_after_data = false;
    assert_eq!(s.wake_outbox("box", at(200_010).timestamp()).unwrap(), 0);
    Clock::mail_due(&s, "box", at(400_000)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 3, "no automatic second send even after a day");
    assert_eq!(s.settle_uncertain("box").unwrap(), 0);
    assert!(!jobs::send_again_offered(&gunsure, at(200_005 + 86_399).timestamp()));
    assert!(jobs::outbox_retry_ready(&gunsure, at(200_005 + 86_399).timestamp()).is_err());
    assert!(jobs::send_again_offered(&gunsure, at(200_005 + 86_400).timestamp()));
    let r = jobs::run_at(&s, "box", json!({"op":"outbox-retry","id":gid,"revision":gunsure["revision"]}), at(200_005 + 86_400)).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(smtp.lock().unwrap().submissions, 4, "sent again once without extra confirmation");
    assert_eq!(header(&smtp.lock().unwrap().message), header(&gfirst), "with the same Message-ID");
    assert_eq!(s.outbox_count("box"), 0);
}

#[test]
fn rule_scheduled_and_permanent_immediate_sends_keep_their_old_paths() {
    use crate::provider::fixtures;
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState { reject_data: true, ..Default::default() }));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outbox_mailbox(&s, smtp_port, imap_port, &cert.pem);
    // A final refusal while the form is open is shown there, as before.
    let r = jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Now","body":"x"}}), at(0)).unwrap();
    assert!(r["error"].as_str().unwrap().contains("554"), "{r}");
    assert!(r["queued"].is_null());
    assert_eq!(s.outbox_count("box"), 0);
    // A send scheduled for later stays in Scheduled while it waits.
    reconnect_smtp(&s, &mut config, closed_port());
    let r = jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Later","body":"x","sendAt":at(3600).timestamp()}}), at(0)).unwrap();
    assert_eq!(r["scheduled"], true, "{r}");
    assert_eq!(s.items("box", "scheduled", "", 0, &|| false).unwrap().len(), 1);
    assert_eq!(s.outbox_count("box"), 0);
}

/// A copy of the profile as it is on disk right now: what Bareed finds after
/// being killed at this moment.
fn crash_image(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            crash_image(&entry.path(), &target);
        } else if entry.file_name() != "LOCK" {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Bareed is killed after the server took the message but before Bareed heard
/// so. Started again, it must say the message may have gone, and never resend
/// it: not from the timer, a returning connection, or Retry.
#[test]
fn closing_mid_send_never_sends_twice() {
    use crate::provider::fixtures;
    use crate::reminders::Clock;
    let cert = fixtures::cert();
    // `first`: the very first attempt is cut off. Otherwise an Outbox retry is.
    for first in [true, false] {
        let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState {
            stall_after_data: Some(std::time::Duration::from_secs(8)),
            ..Default::default()
        }));
        let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
        let imap_port = fixtures::imap(cert.server.clone(), Default::default());
        let tmp = tempfile::tempdir().unwrap();
        let image = tempfile::tempdir().unwrap();
        let copy = image.path().join("profile");
        let s = Store::open(tmp.path()).unwrap();
        let mut config = outbox_mailbox(&s, if first { smtp_port } else { closed_port() }, imap_port, &cert.pem);
        if !first {
            send_offline(&s, "Cut off");
            reconnect_smtp(&s, &mut config, smtp_port);
            s.wake_outbox("box", at(5).timestamp()).unwrap();
        }
        std::thread::scope(|scope| {
            let sending = scope.spawn(|| {
                if first {
                    jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Cut off","body":"Hello"}}), at(5)).unwrap();
                } else {
                    Clock::mail_due(&s, "box", at(5)).unwrap();
                }
            });
            let started = std::time::Instant::now();
            while smtp.lock().unwrap().submissions == 0 {
                assert!(started.elapsed() < std::time::Duration::from_secs(60), "the server never got the message");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            // The server has it and hasn't answered yet.
            crash_image(tmp.path(), &copy);
            assert!(!sending.is_finished(), "the copy must be taken mid-send");
            sending.join().unwrap();
        });
        assert_eq!(smtp.lock().unwrap().submissions, 1);
        smtp.lock().unwrap().stall_after_data = None;

        let again = Store::open(&copy).unwrap();
        let rows = again.items("box", "waiting", "", 0, &|| false).unwrap();
        assert_eq!(rows.len(), 1, "first={first}: the message is still there to check");
        let draft = again.record("box", "drafts", &rows[0].id).unwrap();
        assert!(val(&draft, "/deliveryNote").contains("May have been sent"), "{draft}");
        assert!(draft["delivery"].is_null() && draft["deliveryNeverSent"].is_null());
        assert!(!crate::timed::outbox_waiting(&draft));
        assert_eq!((again.outbox_count("box"), again.sending_count("box")), (1, 0));
        assert!(again.due("box", "outbox", i64::MAX).unwrap().is_empty(), "nothing is queued to go again");
        assert_eq!(again.wake_outbox("box", at(10).timestamp()).unwrap(), 0);
        Clock::mail_due(&again, "box", at(100_000)).unwrap();
        assert!(jobs::run_at(&again, "box", json!({"op":"outbox-retry","id":draft["id"],"revision":draft["revision"]}), at(100_001)).is_err());
        // Nor does sending the same draft without having edited it.
        assert!(jobs::run_at(&again, "box", json!({"op":"send","body":draft}), at(100_002)).is_err());
        assert_eq!(smtp.lock().unwrap().submissions, 1, "first={first}");
    }
}

/// The connection drops after the message was handed over on the first
/// attempt: it is not queued, as it may already have been delivered.
#[test]
fn a_first_send_cut_off_after_the_message_is_not_queued() {
    use crate::provider::fixtures;
    use crate::reminders::Clock;
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState { drop_after_data: true, ..Default::default() }));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    outbox_mailbox(&s, smtp_port, imap_port, &cert.pem);
    let r = jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Once","body":"Hello"}}), at(0)).unwrap();
    assert_eq!(r["uncertain"], true, "{r}");
    assert!(r["queued"].is_null() && r["retry"] == false);
    smtp.lock().unwrap().drop_after_data = false;
    assert_eq!(s.wake_outbox("box", at(1).timestamp()).unwrap(), 0);
    Clock::mail_due(&s, "box", at(100_000)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 1);
}

/// Edit takes a waiting message out of the Outbox, so the old text can't go
/// while the form is open; sending it again sends the new text, once.
#[test]
fn editing_a_waiting_message_holds_it_until_it_is_sent_again() {
    use crate::provider::fixtures;
    use crate::reminders::Clock;
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState::default()));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outbox_mailbox(&s, closed_port(), imap_port, &cert.pem);
    let id = send_offline(&s, "Old");
    let queued = s.record("box", "drafts", &id).unwrap();
    let r = jobs::run_at(&s, "box", json!({"op":"outbox-edit","id":id,"revision":queued["revision"]}), at(1)).unwrap();
    assert_eq!((r["edit"].clone(), r["id"].clone()), (json!(true), json!(id)));
    assert_eq!(s.outbox_count("box"), 0);
    reconnect_smtp(&s, &mut config, smtp_port);
    Clock::mail_due(&s, "box", at(100_000)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 0, "it waits for the user now");
    let mut draft = s.record("box", "drafts", &id).unwrap();
    assert_eq!(draft["revision"], r["revision"]);
    draft["subject"] = json!("New");
    let r = jobs::run_at(&s, "box", json!({"op":"send","body":draft}), at(100_001)).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let state = smtp.lock().unwrap();
    assert_eq!(state.submissions, 1);
    let sent = mail_parser::MessageParser::default().parse(&state.message[..]).unwrap();
    assert_eq!(sent.subject(), Some("New"));
    assert_ne!(format!("<{}>", sent.message_id().unwrap()), val(&queued, "/messageId"), "an edited message is a new one");
}

/// Reconnecting a mailbox keeps the name it sends under and its Reply-To,
/// unless the sign-in form gives another name.
#[test]
fn reconnecting_keeps_the_sender_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = json!({"provider":"imap","email":"ann@box.example","username":"ann","imapHost":"mail.box.example","folders":[]});
    let id = s.connect_account(config.clone()).unwrap();
    s.set_sender_identity(&id, "Ann Lee", "team@box.example").unwrap();
    assert_eq!(s.connect_account(config.clone()).unwrap(), id);
    let kept = s.config(&id).unwrap();
    assert_eq!((val(&kept, "/displayName"), val(&kept, "/replyTo")), ("Ann Lee".into(), "team@box.example".into()));
    config["displayName"] = json!("Ann");
    s.connect_account(config.clone()).unwrap();
    let kept = s.config(&id).unwrap();
    assert_eq!((val(&kept, "/displayName"), val(&kept, "/replyTo")), ("Ann".into(), "team@box.example".into()));
}

/// No connection, as the system reports it: the server's name can't be looked
/// up. A first send waits in the Outbox, and so does a retry, for each kind of
/// mailbox that sends over the web or has to renew its sign-in first.
#[test]
fn a_failed_name_lookup_waits_in_the_outbox_for_every_provider() {
    use crate::reminders::Clock;
    const GONE: &str = "http://no-such-host.invalid";
    let soon = chrono::Utc::now().timestamp() + 3600;
    for (name, config) in [
        ("outlook", json!({"provider":"outlook","email":"me@outlook.test","homeId":"u.a",
            "folders":[{"id":"inbox","name":"Inbox","role":"inbox"}],
            "oauth":{"accessToken":"t","refreshToken":"r","expiresAt":soon},
            "testEnv":{"graph":format!("{GONE}/v1.0"),"authority":GONE}})),
        ("outlook with a sign-in to renew", json!({"provider":"outlook","email":"me@outlook.test","homeId":"u.a","clientId":"00000000-0000-0000-0000-000000000001",
            "folders":[{"id":"inbox","name":"Inbox","role":"inbox"}],
            "oauth":{"accessToken":"t","refreshToken":"r","expiresAt":1},
            "testEnv":{"graph":format!("{GONE}/v1.0"),"authority":GONE}})),
        ("proton", json!({"provider":"proton-native","email":"t@x.test","homeId":"user",
            "testEnv":{"proton":GONE},"oauth":{"uid":"uid","accessToken":"old","refreshToken":"first","keyPass":"abc"}})),
        ("gmail with a sign-in to renew", json!({"provider":"imap","google":true,"username":"user@example.test","email":"user@example.test",
            "imapHost":"127.0.0.1","imapPort":1,"imapTls":"STARTTLS","smtpHost":"127.0.0.1","smtpPort":1,"smtpTls":"STARTTLS",
            "oauth":{"accessToken":"old","refreshToken":"refresh","expiresAt":1},"testEnv":{"authority":GONE}})),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        let mut config = config;
        config["id"] = json!("box");
        s.save_config("box", &config).unwrap();
        let r = jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Off","body":"b"}}), at(0)).unwrap();
        assert_eq!(r["queued"], true, "{name}: {r}");
        let id = val(&r, "/id");
        assert!(crate::timed::outbox_waiting(&s.record("box", "drafts", &id).unwrap()), "{name}");
        let notice = Clock::mail_due(&s, "box", at(61)).unwrap();
        assert!(notice["notice"].is_null(), "{name}: {notice}");
        let again = s.record("box", "drafts", &id).unwrap();
        assert!(crate::timed::outbox_waiting(&again), "{name} stopped for good while only offline: {again}");
        assert_eq!(again["attempt"], 2, "{name}");
    }
}

/// Incoming mail works while sending doesn't: syncs must not cut the growing
/// pauses short. Once the connection was really gone, the first sync that
/// works again makes waiting mail due at once.
#[test]
fn only_a_returning_connection_cuts_the_retry_pause_short() {
    use crate::{provider::fixtures, reminders::Clock};
    let cert = fixtures::cert();
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outbox_mailbox(&s, closed_port(), imap_port, &cert.pem);
    let sync = |t: i64| jobs::run_at(&s, "box", json!({"op":"sync"}), at(t));
    sync(0).unwrap();
    let id = send_offline(&s, "Blocked");
    let retry = || s.record("box", "drafts", &id).unwrap()["retryAt"].as_i64().unwrap();
    assert_eq!(retry(), at(60).timestamp());
    sync(5).unwrap();
    assert_eq!(retry(), at(60).timestamp(), "a sync that works is not a returning connection");
    Clock::mail_due(&s, "box", at(60)).unwrap();
    let paused = retry();
    assert_eq!(paused, at(60).timestamp() + 120);
    sync(70).unwrap();
    assert_eq!(retry(), paused);
    // Now the connection goes, and comes back.
    config["imapPort"] = json!(closed_port());
    s.save_config("box", &config).unwrap();
    assert!(sync(80).is_err());
    assert_eq!(retry(), paused);
    config["imapPort"] = json!(imap_port);
    s.save_config("box", &config).unwrap();
    sync(90).unwrap();
    assert_eq!(retry(), at(90).timestamp());
}

/// Scheduled mail that came due offline stays in Scheduled and goes as soon
/// as the connection returns, not an hour later.
#[test]
fn scheduled_mail_due_offline_goes_when_the_connection_returns() {
    use crate::{provider::fixtures, reminders::Clock};
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState::default()));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outbox_mailbox(&s, closed_port(), closed_port(), &cert.pem);
    let send = |subject: &str, t: i64| val(&jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":subject,"body":"b","sendAt":at(t).timestamp()}}), at(0)).unwrap(), "/id");
    let due = send("Due", 100);
    let later = send("Later", 9000);
    let mut t = 100;
    for _ in 0..5 {
        Clock::mail_due(&s, "box", at(t)).unwrap();
        t = s.record("box", "drafts", &due).unwrap()["retryAt"].as_i64().unwrap() - at(0).timestamp();
    }
    assert!(t > 1900, "the pause has grown: {t}");
    assert_eq!(s.items("box", "scheduled", "", 0, &|| false).unwrap().len(), 2);
    reconnect_smtp(&s, &mut config, smtp_port);
    config["imapPort"] = json!(imap_port);
    s.save_config("box", &config).unwrap();
    jobs::run_at(&s, "box", json!({"op":"sync"}), at(1200)).unwrap();
    Clock::mail_due(&s, "box", at(1200)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 1);
    assert!(s.record("box", "drafts", &due).is_err(), "sent");
    assert!(s.record("box", "drafts", &later).is_ok(), "its time hasn't come");
    Clock::mail_due(&s, "box", at(5000)).unwrap();
    assert_eq!(smtp.lock().unwrap().submissions, 1);
}

/// Closed while still signing in to the server: the message never left, so it
/// waits in the Outbox and goes by itself, once.
#[test]
fn closing_before_the_message_left_sends_it_later_once() {
    use crate::{provider::fixtures, reminders::Clock};
    let cert = fixtures::cert();
    let stalled = Arc::new(std::sync::Mutex::new(fixtures::SmtpState {
        stall_at_mail: Some(std::time::Duration::from_secs(6)), reject_data: true, ..Default::default()
    }));
    let stalled_port = fixtures::smtp(cert.server.clone(), stalled.clone());
    let imap_port = fixtures::imap(cert.server.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let image = tempfile::tempdir().unwrap();
    let copy = image.path().join("profile");
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outbox_mailbox(&s, stalled_port, imap_port, &cert.pem);
    std::thread::scope(|scope| {
        let sending = scope.spawn(|| {
            jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Early","body":"Hello"}}), at(5)).unwrap();
        });
        let started = std::time::Instant::now();
        while stalled.lock().unwrap().envelope.is_empty() {
            assert!(started.elapsed() < std::time::Duration::from_secs(60));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // What the close warning counts.
        assert_eq!((s.sending_count("box"), s.outbox_count("box"), s.unsent_count("box")), (1, 0, 1));
        crash_image(tmp.path(), &copy);
        assert!(!sending.is_finished());
        sending.join().unwrap();
    });
    assert_eq!((s.sending_count("box"), s.unsent_count("box")), (0, 0));

    let again = Store::open(&copy).unwrap();
    let rows = again.items("box", "waiting", "", 0, &|| false).unwrap();
    assert_eq!(rows.len(), 1);
    let draft = again.record("box", "drafts", &rows[0].id).unwrap();
    assert!(crate::timed::outbox_waiting(&draft), "{draft}");
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState::default()));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    reconnect_smtp(&again, &mut config, smtp_port);
    let due = chrono::DateTime::from_timestamp(draft["retryAt"].as_i64().unwrap(), 0).unwrap();
    for _ in 0..2 {
        Clock::mail_due(&again, "box", due).unwrap();
    }
    assert_eq!(smtp.lock().unwrap().submissions, 1);
    assert_eq!(again.unsent_count("box"), 0);
}

/// An ordinary send from an IMAP mailbox leaves one copy in Sent: Bareed's, or
/// the server's if it saves its own. When saving it fails, the message still
/// counts as sent.
#[test]
fn an_immediate_imap_send_leaves_one_sent_copy() {
    use crate::{provider::fixtures, reminders::Clock};
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState::default()));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    for (case, state) in [
        ("plain", fixtures::ImapState::default()),
        ("server saved it", fixtures::ImapState { sent_copies: vec![40], ..Default::default() }),
        ("server saves it late", fixtures::ImapState { late_sent_copy: true, ..Default::default() }),
        ("saving fails", fixtures::ImapState { drop_at_append: true, ..Default::default() }),
        ("search unreadable", fixtures::ImapState { odd_search: true, ..Default::default() }),
    ] {
        let before = smtp.lock().unwrap().submissions;
        let imap = Arc::new(std::sync::Mutex::new(state));
        let imap_port = fixtures::imap(cert.server.clone(), imap.clone());
        let mut config = outbox_mailbox(&s, smtp_port, imap_port, &cert.pem);
        config["folders"] = json!([{"id":"Sent Mail","name":"Sent Mail","role":"sent"}]);
        s.save_config("box", &config).unwrap();
        let r = jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":case,"body":"Hello"}}), at(0)).unwrap();
        assert_eq!(r["ok"], true, "{case}: {r}");
        let failed = val(&r, "/notice").contains("saving a Sent copy failed");
        assert_eq!(failed, case == "saving fails", "{case}: {r}");
        assert!(s.record("box", "drafts", &val(&r, "/id")).is_err(), "{case}: settled as sent");
        assert_eq!(s.unsent_count("box"), 0, "{case}");
        Clock::mail_due(&s, "box", at(100_000)).unwrap();
        assert_eq!(smtp.lock().unwrap().submissions, before + 1, "{case}: sent once");
        let state = imap.lock().unwrap();
        match case {
            "plain" | "search unreadable" => {
                assert_eq!(state.appends, 1, "{case}");
                // SMTP ends the message with the line break its framing needs; the copy is the same message.
                let sent = smtp.lock().unwrap().message.clone();
                assert_eq!(state.appended, sent.strip_suffix(b"\r\n").unwrap_or(&sent), "{case}: the copy is what was sent");
            }
            "server saved it" => assert_eq!(state.appends, 0, "{case}"),
            "server saves it late" => assert_eq!((state.appends, state.sent_copies.clone()), (1, vec![40]), "Bareed's copy is taken back"),
            _ => assert_eq!(state.appends, 0, "{case}"),
        }
    }
}

/// The connection drops while Outlook files upload, so the draft on the server
/// can't be removed. The next try removes it before sending, and once sent
/// nothing is left behind.
#[test]
fn a_leftover_outlook_draft_is_removed_on_the_next_try() {
    use std::sync::atomic::Ordering;
    use crate::{provider::fixtures::http, reminders::Clock};
    use base64::Engine;
    let down = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let made = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let drafts = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::<String>::new()));
    let base = Arc::new(std::sync::Mutex::new(String::new()));
    let (d, m, left, b) = (down.clone(), made.clone(), drafts.clone(), base.clone());
    let (url, log) = http(move |r| {
        let down = d.load(Ordering::Relaxed);
        let path = r.path.split('?').next().unwrap();
        let id = path.strip_prefix("/v1.0/me/messages/").unwrap_or("").split('/').next().unwrap().to_owned();
        match (r.method.as_str(), path) {
            ("POST", "/v1.0/me/messages") => {
                let id = format!("d{}", m.fetch_add(1, Ordering::Relaxed) + 1);
                left.lock().unwrap().insert(id.clone());
                (201, json!({"id":id}).to_string())
            }
            (_, p) if down && p.starts_with("/v1.0/me/messages/") => (0, String::new()),
            ("POST", p) if p.ends_with("/createUploadSession") => (201, json!({"uploadUrl":format!("{}/upload", b.lock().unwrap())}).to_string()),
            ("PUT", "/upload") => {
                let head = r.headers.to_lowercase();
                let range = head.split("content-range: bytes ").nth(1).unwrap().split("\r\n").next().unwrap().to_owned();
                let (span, total) = range.split_once('/').unwrap();
                let end: u64 = span.split_once('-').unwrap().1.parse().unwrap();
                if end + 1 < total.trim().parse::<u64>().unwrap() {
                    (200, json!({"nextExpectedRanges":[format!("{}-", end + 1)]}).to_string())
                } else {
                    (201, "{}".into())
                }
            }
            ("POST", p) if p.ends_with("/send") => {
                left.lock().unwrap().remove(&id);
                (202, String::new())
            }
            ("GET", _) if left.lock().unwrap().contains(&id) => (200, json!({"isDraft":true}).to_string()),
            ("DELETE", _) if left.lock().unwrap().remove(&id) => (204, String::new()),
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    *base.lock().unwrap() = url.clone();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("box", &json!({"id":"box","provider":"outlook","email":"me@outlook.test","homeId":"u.a",
        "folders":[{"id":"inbox","name":"Inbox","role":"inbox"}],
        "oauth":{"accessToken":"t","refreshToken":"r","expiresAt":chrono::Utc::now().timestamp()+3600},
        "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}})).unwrap();
    let big = base64::engine::general_purpose::STANDARD.encode(vec![7u8; 5 << 20]);
    let r = jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Big","body":"b",
        "attachments":[{"name":"v.mp4","contentType":"video/mp4","contentBytes":big}]}}), at(0)).unwrap();
    assert_eq!(r["queued"], true, "{r}");
    let id = val(&r, "/id");
    assert_eq!(s.record("box", "drafts", &id).unwrap()["serverDrafts"], json!(["d1"]));
    assert_eq!(drafts.lock().unwrap().len(), 1);
    down.store(false, Ordering::Relaxed);
    Clock::mail_due(&s, "box", at(61)).unwrap();
    assert!(s.record("box", "drafts", &id).is_err(), "sent");
    assert!(drafts.lock().unwrap().is_empty(), "nothing left on the server");
    let log = log.lock().unwrap();
    assert_eq!(log.iter().filter(|r| r.path.ends_with("/send")).count(), 1);
    assert!(!log.iter().any(|r| r.method == "DELETE" && r.path.contains("/d2")), "the message itself is left alone");
}
/// A message marked "may have been sent" that shows up in Sent went: it
/// leaves Drafts and the Outbox. Each provider finds it its own way.
#[test]
fn may_have_been_sent_clears_itself_when_it_shows_up_in_sent() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    // Bareed lost track of each message half an hour before its copy's date.
    let lost = chrono::DateTime::parse_from_rfc3339("2026-12-10T08:30:00Z").unwrap().timestamp();
    let unsure = |account: &str, provider: &str, draft: Value, step: &dyn Fn(&str)| -> String {
        s.save_config(account, &json!({"id":account,"provider":provider,"email":"me@box.example",
            "folders":[{"id":"S","name":"Sent","role":"sent"},{"id":"Inbox","name":"Inbox","role":"inbox"}]})).unwrap();
        let id = val(&s.store_item(account, "drafts", draft, true).unwrap(), "/id");
        step(&id);
        s.finish_send(account, &id, "uncertain", json!({"now":lost,"outbox":true,"error":""})).unwrap();
        assert_eq!(s.outbox_count(account), 1);
        id
    };
    let sent = |account: &str, id: &str, fields: Value| {
        let mut m = mail("Quarterly report");
        m["folder"] = json!("S");
        m["toRecipients"] = json!([{"emailAddress":{"address":"friend@example.test"}}]);
        for (k, v) in fields.as_object().unwrap() {
            m[k] = v.clone();
        }
        s.ingest(account, id, m, &[]).unwrap();
    };
    let draft = |extra: Value| {
        let mut d = json!({"to":"Friend <Friend@Example.test>","subject":"Quarterly report","body":"b"});
        for (k, v) in extra.as_object().unwrap() {
            d[k] = v.clone();
        }
        d
    };
    let gone = |account: &str, id: &str| {
        assert_eq!(s.settle_uncertain(account).unwrap(), 1, "{account}");
        assert!(s.record(account, "drafts", id).is_err(), "{account}: settled as sent");
        assert_eq!(s.outbox_count(account), 0, "{account}");
        assert_eq!(s.settle_uncertain(account).unwrap(), 0, "{account}: once");
    };
    let none = |_: &str| {};

    // IMAP: by Message-ID. A copy that only looks alike is not it.
    let id = unsure("imap", "imap", draft(json!({"messageId":"<q7@box.example>"})), &none);
    sent("imap", "alike", json!({"internetMessageId":"<other@box.example>"}));
    assert_eq!(s.settle_uncertain("imap").unwrap(), 0);
    assert!(s.record("imap", "drafts", &id).is_ok());
    sent("imap", "copy", json!({"internetMessageId":"<Q7@box.example>"}));
    gone("imap", &id);

    // Proton: the draft it went from keeps its ID in Sent.
    let id = unsure("proton", "proton-native", draft(json!({})), &|id| s.checkpoint_proton("proton", id, "P1").unwrap());
    sent("proton", "p-local", json!({"remote":"P1"}));
    gone("proton", &id);

    // Outlook, sent from a draft on the server: by that draft's ID.
    let id = unsure("outlook", "outlook", draft(json!({})), &|id| {
        s.checkpoint_step("outlook", id, &json!({"serverDraft":"G1"})).unwrap();
        s.checkpoint_step("outlook", id, &json!({"handover":true,"serverDraft":"G1"})).unwrap();
    });
    sent("outlook", "G2", json!({}));
    assert_eq!(s.settle_uncertain("outlook").unwrap(), 0, "the same subject and recipients are not enough here");
    sent("outlook", "G1", json!({}));
    gone("outlook", &id);

    // Outlook's direct sends: by subject and recipients, dated from when the send started
    // (allowing 30s clock skew). A pre-existing copy sent minutes earlier must NOT match.
    let started = chrono::DateTime::parse_from_rfc3339("2026-12-10T08:30:00Z").unwrap().timestamp();
    let id = unsure("direct", "outlook", draft(json!({"sendStartedAt":started})), &none);
    sent("direct", "preexisting", json!({"receivedDateTime":"2026-12-10T08:25:00Z"}));
    sent("direct", "older", json!({"receivedDateTime":"2026-12-10T06:00:00Z"}));
    sent("direct", "elsewhere", json!({"toRecipients":[{"emailAddress":{"address":"someone@example.test"}}]}));
    sent("direct", "inbox", json!({"folder":"Inbox"}));
    assert_eq!(s.settle_uncertain("direct").unwrap(), 0, "pre-existing copy must not match");
    assert!(s.record("direct", "drafts", &id).is_ok());
    // Within 30s clock skew of when the send started matches.
    sent("direct", "copy", json!({"receivedDateTime":"2026-12-10T08:29:40Z"}));
    gone("direct", &id);

    // Pinned messages sort above unpinned messages in Sent regardless of date:
    // an old pinned message must not stop the scan from finding the real copy.
    let id = unsure("pinned", "imap", draft(json!({"messageId":"<pin-scan@box.example>"})), &none);
    sent("pinned", "old-pin", json!({"pinned":true,"receivedDateTime":"2024-01-01T00:00:00Z","internetMessageId":"<ancient@box.example>"}));
    sent("pinned", "real-copy", json!({"receivedDateTime":"2026-12-10T08:31:00Z","internetMessageId":"<pin-scan@box.example>"}));
    gone("pinned", &id);

    // Never shows up: plain IMAP does not offer unconfirmed Retry after a day;
    // a server that keeps its own Sent copy (Gmail/Outlook/Proton) does.
    let id = unsure("late", "imap", draft(json!({"messageId":"<never@box.example>"})), &none);
    assert_eq!(s.settle_uncertain("late").unwrap(), 0);
    let d = s.record("late", "drafts", &id).unwrap();
    assert!(val(&d, "/deliveryNote").contains("May have been sent"));
    assert!(d["serverSent"].is_null());
    assert!(jobs::outbox_retry_ready(&d, lost + 86_400).is_err());

    let gid = unsure("late-outlook", "outlook", draft(json!({"messageId":"<never-o@box.example>"})), &none);
    assert_eq!(s.settle_uncertain("late-outlook").unwrap(), 0);
    let gd = s.record("late-outlook", "drafts", &gid).unwrap();
    assert_eq!(gd["serverSent"], true);
    assert!(jobs::outbox_retry_ready(&gd, lost + 3600).is_err());
    jobs::outbox_retry_ready(&gd, lost + 86_400).unwrap();
}

/// Closing right after the SMTP server accepts the message, while IMAP APPEND
/// is still saving the Sent copy, still sees an active Sent-copy save guard.
#[test]
fn saving_sent_copy_raises_close_guard_after_server_accepts() {
    use crate::provider::fixtures;
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState::default()));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let imap = Arc::new(std::sync::Mutex::new(fixtures::ImapState {
        on_append: Some(Arc::new(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.lock().unwrap().recv_timeout(std::time::Duration::from_secs(10));
        })),
        ..Default::default()
    }));
    let imap_port = fixtures::imap(cert.server.clone(), imap.clone());
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    let mut config = outbox_mailbox(&s, smtp_port, imap_port, &cert.pem);
    config["folders"] = json!([{"id":"Sent Mail","name":"Sent Mail","role":"sent"}]);
    s.save_config("box", &config).unwrap();
    let s2 = s.clone();
    let handle = std::thread::spawn(move || {
        jobs::run_at(&s2, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Saving","body":"Hi"}}), at(0)).unwrap()
    });
    entered_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    assert_eq!(s.sending_count("box"), 0, "already accepted by SMTP and settled");
    assert_eq!(s.saving_sent_count(), 1, "still saving Sent copy: close must warn");
    release_tx.send(()).unwrap();
    let r = handle.join().unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(s.saving_sent_count(), 0, "guard dropped once Sent copy finished");
}

/// If Bareed is cut off after Outlook creates a server draft and before the
/// response arrives, the next try finds that draft by its hidden marker and
/// deletes it so no stray draft is left behind.
#[test]
fn a_stray_outlook_draft_with_lost_create_response_is_removed_on_retry() {
    use std::sync::atomic::Ordering;
    use crate::{provider::fixtures::http, reminders::Clock};
    use base64::Engine;
    let drop_first_create = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let made = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // Server drafts: id -> optional BareedDraftTag value.
    let drafts = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::<String, Option<String>>::new()));
    let base = Arc::new(std::sync::Mutex::new(String::new()));
    let (drop_create, m, left, b) = (drop_first_create.clone(), made.clone(), drafts.clone(), base.clone());
    let (url, log) = http(move |r| {
        let (path, query) = r.path.split_once('?').unwrap_or((&r.path, ""));
        let id = path.strip_prefix("/v1.0/me/messages/").unwrap_or("").split('/').next().unwrap().to_owned();
        match (r.method.as_str(), path) {
            ("POST", "/v1.0/me/messages") => {
                let id = format!("d{}", m.fetch_add(1, Ordering::Relaxed) + 1);
                let body: Value = serde_json::from_str(&r.body).unwrap_or_default();
                let tag = body["singleValueExtendedProperties"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|p| p["id"] == crate::provider::graph::BAREED_DRAFT_TAG_PROP)
                    .and_then(|p| p["value"].as_str())
                    .map(str::to_owned);
                left.lock().unwrap().insert(id.clone(), tag);
                if drop_create.swap(false, Ordering::Relaxed) {
                    // Response lost after server created the draft.
                    return (0, String::new());
                }
                (201, json!({"id":id}).to_string())
            }
            ("GET", "/v1.0/me/mailFolders/drafts/messages") => {
                let decoded = percent_encoding::percent_decode_str(query).decode_utf8_lossy().into_owned();
                let items: Vec<Value> = left
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, tag)| {
                        tag.as_deref().is_some_and(|t| decoded.contains("BareedDraftTag") && decoded.contains(t))
                    })
                    .map(|(id, _)| json!({"id":id,"isDraft":true}))
                    .collect();
                (200, json!({"value":items}).to_string())
            }
            ("POST", p) if p.ends_with("/createUploadSession") => (201, json!({"uploadUrl":format!("{}/upload", b.lock().unwrap())}).to_string()),
            ("PUT", "/upload") => {
                let head = r.headers.to_lowercase();
                let range = head.split("content-range: bytes ").nth(1).unwrap().split("\r\n").next().unwrap().to_owned();
                let (span, total) = range.split_once('/').unwrap();
                let end: u64 = span.split_once('-').unwrap().1.parse().unwrap();
                if end + 1 < total.trim().parse::<u64>().unwrap() {
                    (200, json!({"nextExpectedRanges":[format!("{}-", end + 1)]}).to_string())
                } else {
                    (201, "{}".into())
                }
            }
            ("POST", p) if p.ends_with("/send") => {
                left.lock().unwrap().remove(&id);
                (202, String::new())
            }
            ("GET", _) if left.lock().unwrap().contains_key(&id) => (200, json!({"isDraft":true}).to_string()),
            ("DELETE", _) if left.lock().unwrap().remove(&id).is_some() => (204, String::new()),
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    *base.lock().unwrap() = url.clone();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("box", &json!({"id":"box","provider":"outlook","email":"me@outlook.test","homeId":"u.a",
        "folders":[{"id":"inbox","name":"Inbox","role":"inbox"}],
        "oauth":{"accessToken":"t","refreshToken":"r","expiresAt":chrono::Utc::now().timestamp()+3600},
        "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}})).unwrap();
    let big = base64::engine::general_purpose::STANDARD.encode(vec![7u8; 5 << 20]);
    let r = jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Lost create","body":"b",
        "attachments":[{"name":"v.mp4","contentType":"video/mp4","contentBytes":big}]}}), at(0)).unwrap();
    assert_eq!(r["queued"], true, "{r}");
    let id = val(&r, "/id");
    let saved = s.record("box", "drafts", &id).unwrap();
    assert!(saved["serverDrafts"].as_array().is_none_or(|a| a.is_empty()), "draft ID never arrived: {saved}");
    assert_eq!(saved["serverDraftTags"].as_array().map(Vec::len), Some(1), "tag was checkpointed before POST: {saved}");
    assert_eq!(drafts.lock().unwrap().len(), 1, "stray d1 exists on server");
    // Retry finds d1 by its hidden marker, deletes it, creates and sends d2.
    Clock::mail_due(&s, "box", at(61)).unwrap();
    assert!(s.record("box", "drafts", &id).is_err(), "sent");
    assert!(drafts.lock().unwrap().is_empty(), "stray d1 was deleted and d2 was sent");
    let log = log.lock().unwrap();
    assert!(log.iter().any(|r| r.method == "GET" && r.path.contains("/me/mailFolders/drafts/messages")), "looked up stray draft by marker");
    assert!(log.iter().any(|r| r.method == "DELETE" && r.path.contains("/d1")), "deleted stray d1");
    assert_eq!(log.iter().filter(|r| r.path.ends_with("/send")).count(), 1);
    assert!(!log.iter().any(|r| r.method == "DELETE" && r.path.contains("/d2")), "sent message d2 left alone");
}

/// The warning says how many Outbox messages go with the account. Should
/// that change before the removal, Bareed asks again with the new number.
#[test]
fn removing_an_account_counts_the_outbox_again_first() {
    use crate::provider::fixtures;
    let cert = fixtures::cert();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    outbox_mailbox(&s, closed_port(), closed_port(), &cert.pem);
    send_offline(&s, "Waiting");
    let r = jobs::execute(&s, "box", json!({"op":"remove-account","account":"box","outbox":0})).unwrap();
    assert_eq!((r["outboxChanged"].clone(), r["outbox"].clone()), (json!(true), json!(1)), "{r}");
    assert!(s.config("box").is_ok(), "nothing was removed");
    assert_eq!(s.outbox_count("box"), 1);
    let r = jobs::execute(&s, "box", json!({"op":"remove-account","account":"box","outbox":1})).unwrap();
    assert!(r["outboxChanged"].is_null(), "{r}");
    assert!(s.config("box").is_err(), "removed once the count was the one shown");
}

/// The server saved its own Sent copy only after Bareed stopped looking:
/// the next sync takes Bareed's back, never the server's.
#[test]
fn a_late_server_sent_copy_takes_the_place_of_bareeds() {
    use crate::provider::fixtures;
    let cert = fixtures::cert();
    let smtp = Arc::new(std::sync::Mutex::new(fixtures::SmtpState::default()));
    let smtp_port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let imap = Arc::new(std::sync::Mutex::new(fixtures::ImapState { append_uid: true, ..Default::default() }));
    let imap_port = fixtures::imap(cert.server.clone(), imap.clone());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outbox_mailbox(&s, smtp_port, imap_port, &cert.pem);
    config["folders"] = json!([{"id":"Sent Mail","name":"Sent Mail","role":"sent"}]);
    s.save_config("box", &config).unwrap();
    let r = jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Late","body":"Hello"}}), at(0)).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(imap.lock().unwrap().sent_copies, vec![41], "Bareed saved the only copy");
    assert_eq!(s.sent_copies("box", at(1).timestamp()).unwrap().len(), 1);
    // No server copy yet: Bareed's stays, and is looked at again.
    jobs::run_at(&s, "box", json!({"op":"sync"}), at(60)).unwrap();
    assert_eq!(imap.lock().unwrap().sent_copies, vec![41]);
    assert_eq!(s.sent_copies("box", at(61).timestamp()).unwrap().len(), 1);
    // The server's own copy arrives.
    imap.lock().unwrap().sent_copies = vec![40, 41];
    jobs::run_at(&s, "box", json!({"op":"sync"}), at(120)).unwrap();
    assert_eq!(imap.lock().unwrap().sent_copies, vec![40], "only Bareed's copy went");
    assert!(s.sent_copies("box", at(121).timestamp()).unwrap().is_empty());
    // A copy the server never doubles is let go after two days, untouched.
    imap.lock().unwrap().sent_copies.clear();
    s.save_config("box", &config).unwrap();
    let r = jobs::run_at(&s, "box", json!({"op":"send","body":{"to":"friend@example.test","subject":"Alone","body":"Hi"}}), at(200)).unwrap();
    assert!(r["ok"] == true && r["notice"].is_null(), "{r}");
    assert_eq!(s.sent_copies("box", at(201).timestamp()).unwrap().len(), 1);
    assert!(s.sent_copies("box", at(200 + 2 * 86_400 + 1).timestamp()).unwrap().is_empty());
    assert_eq!(imap.lock().unwrap().sent_copies, vec![41]);
}
