use super::*;
use std::{
    sync::{Arc, Barrier},
    time::Instant,
};
use store::Store;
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
    let restore_deadline = Instant::now() + Duration::from_secs(2);
    while unsafe { IsIconic(hwnd) } != 0 {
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
        thread::sleep(Duration::from_millis(160));
        unsafe {
            PostMessageW(hwnd, WM_KEYDOWN, 0x1b, 1);
            PostMessageW(hwnd, WM_KEYUP, 0x1b, 0);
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
