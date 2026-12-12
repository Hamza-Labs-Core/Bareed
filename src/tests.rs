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
            ("POST", "/v1.0/me/calendar/events") if body["subject"] == "Reject" => graph_error(400, "ErrorInvalidRequest"),
            ("POST", "/v1.0/me/calendar/events") => {
                let id = format!("ev{}", events.len() + 1);
                let mut event = graph_times(body.clone());
                event["id"] = json!(id);
                events.insert(id, event.clone());
                (201, event)
            }
            (_, p) if p.starts_with("/v1.0/me/calendar/events/") => {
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
            ("GET", "/v1.0/me/calendarView") => {
                assert!(query.contains("$select=id,subject,start,end,isAllDay,location,recurrence,seriesMasterId"), "{query}");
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
            "/v1.0/me/calendar/events".to_owned(),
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
            "/v1.0/me/calendar/events/ev1".to_owned(),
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

    // Delete removes the event on Microsoft first, then here.
    log.lock().unwrap().clear();
    jobs::execute(&s, &id, json!({"op":"remove-item","kind":"calendar","id":"ev1"})).unwrap();
    assert_eq!(writes(&log), [("DELETE".to_owned(), "/v1.0/me/calendar/events/ev1".to_owned(), Value::Null)]);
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
