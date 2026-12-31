use super::*;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use kit::{
    awake, clock, recheck_delay, retry_delay, spread, verify as kit_verify, Gate, Recheck,
    ReleaseAsset, Skip, StagedUpdate, TransferCause as Cause, TransferError as Failure,
    VerifyOptions, BACKGROUND_SHARE, CURRENT_TARGET as TARGET, RECHECK_FLOOR, RECHECK_INTERVAL,
    RETRY_FIRST, RETRY_LONGEST,
};
use semver::Version;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{atomic::AtomicBool, Arc},
    time::Instant,
};
static RESTART_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn verify(
    data: &[u8],
    key: &VerifyingKey,
    current: &str,
    cache: &Path,
) -> Result<Option<kit::VerifiedUpdate>> {
    let options = VerifyOptions {
        release_floor: publication_floor(),
        watermark_dir: Some(cache.to_owned()),
        ..VerifyOptions::default()
    };
    Ok(kit::verify_feed_bytes(
        data, key, current, TARGET, &options,
    )?)
}

fn remember_release(cache: &std::path::Path, version: &Version, published: u64) -> Result<()> {
    let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let manifest = kit_verify::ReleaseManifest {
        version: version.to_string(),
        published: Some(published),
        assets: std::collections::BTreeMap::from([(
            TARGET.to_owned(),
            ReleaseAsset {
                size: 4,
                sha256: "00".repeat(32),
                url: None,
                filename: None,
            },
        )]),
    };
    let envelope = kit_verify::sign_manifest(&manifest, &key)?;
    let data = serde_json::to_vec(&envelope)?;
    verify(&data, &key.verifying_key(), "0.0.1", cache)?;
    Ok(())
}

fn local_config(root: &Path, base: &str, key: &SigningKey) -> UpdateConfig {
    let mut cfg = config(root.join("installed"), root.to_owned()).unwrap();
    cfg.current_version = "0.6.30".into();
    cfg.feed_url = format!("{base}/release.json");
    cfg.download_base_url = Some(base.into());
    cfg.verifying_key = key.verifying_key().to_bytes();
    cfg.set_allow_insecure_loopback_for_tests(true);
    cfg
}

fn staged(root: &Path, bytes: &[u8]) -> StagedUpdate {
    let path = root.join(format!(
        "BareedSetup-partial{}",
        std::env::consts::EXE_SUFFIX
    ));
    fs::write(&path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    StagedUpdate {
        version: "1.0.0".into(),
        target: TARGET.into(),
        path,
        asset: ReleaseAsset {
            size: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(bytes)),
            url: None,
            filename: None,
        },
    }
}

fn partial_file(folder: &Path) -> PathBuf {
    folder.join(if cfg!(windows) {
        "BareedSetup-partial.exe"
    } else {
        "Bareed-partial.tar.gz"
    })
}
fn partial_record(folder: &Path) -> PathBuf {
    folder.join("Bareed-partial.json")
}

// A cached result or failed client can leave a request missing. Bound both
// the accept and the I/O on the accepted socket (including on Windows).
fn request(listener: &TcpListener) -> (TcpStream, String) {
    let deadline = Instant::now() + Duration::from_secs(15);
    listener.set_nonblocking(true).unwrap();
    let mut socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "missing loopback request");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("accept failed: {e}"),
        }
    };
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        assert!(
            head.len() < 16384 && Instant::now() < deadline,
            "incomplete request headers"
        );
        socket.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    (socket, String::from_utf8(head).unwrap())
}

fn finish_server<T>(thread: std::thread::JoinHandle<T>) -> T {
    assert!(
        settles(|| thread.is_finished()),
        "loopback server did not finish"
    );
    thread.join().unwrap()
}

fn wait_for_child(
    mut child: std::process::Child,
    label: &str,
    seconds: u64,
) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let killed = child.kill();
            panic!("{label} exceeded {seconds}s (kill result {killed:?})");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// Setup relaunches Bareed. A descendant can keep output pipes open after
// the test process exits. Use a regular file and wait only for that process.
fn run_isolated(name: &str, command: &mut std::process::Command, seconds: u64) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.log");
    let log = fs::File::create(&path).unwrap();
    let child = command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let status = wait_for_child(child, name, seconds);
    let output = fs::read(&path).unwrap();
    let output = String::from_utf8_lossy(&output);
    assert!(
        status.success() && output.contains("1 passed"),
        "{name} exited with {status}: {output}"
    );
}

/// A server for one download: answers each connection with the next step,
/// behind a redirect as on GitHub, and returns the requests it got.
struct Server {
    url: String,
    thread: std::thread::JoinHandle<Vec<String>>,
}
type Step = Box<dyn FnOnce(&str, &mut std::net::TcpStream) + Send>;
impl Server {
    fn start(steps: Vec<Step>) -> Server {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let url = format!("{base}/setup");
        let thread = std::thread::spawn(move || {
            let accept = || {
                let (socket, head) = request(&listener);
                (socket, head.to_ascii_lowercase())
            };
            steps
                    .into_iter()
                    .map(|step| {
                        let (mut socket, _) = accept();
                        write!(socket, "HTTP/1.1 302 Found\r\nLocation: {base}/file\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                        drop(socket);
                        let (mut socket, head) = accept();
                        assert!(head.starts_with("get /file "));
                        step(&head, &mut socket);
                        head
                    })
                    .collect()
        });
        Server { url, thread }
    }
}

/// Sends `body[from..to]` as the answer for the whole file, or for the
/// part from `from` on when `status` is 206, then closes.
fn serve(status: u16, tag: &'static str, body: &Arc<Vec<u8>>, from: usize, to: usize) -> Step {
    let body = body.clone();
    Box::new(move |_, socket| {
        head(status, tag, body.len(), from, socket);
        let _ = socket.write_all(&body[from..to]);
    })
}
fn head(status: u16, tag: &str, size: usize, from: usize, socket: &mut std::net::TcpStream) {
    let range = if status == 206 {
        format!("Content-Range: bytes {from}-{}/{size}\r\n", size - 1)
    } else {
        String::new()
    };
    let tag = if tag.is_empty() {
        String::new()
    } else {
        format!("ETag: {tag}\r\n")
    };
    write!(
        socket,
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{range}{tag}Connection: close\r\n\r\n",
        size - from
    )
    .unwrap();
}

const IDLE: Duration = Duration::from_millis(700);
const HALF: usize = 100_000;
struct Fetch {
    cache: tempfile::TempDir,
    body: Arc<Vec<u8>>,
    asset: ReleaseAsset,
}
impl Fetch {
    fn new() -> Fetch {
        let body: Vec<u8> = (0..HALF as u32 * 2)
            .map(|n| (n.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let asset = ReleaseAsset {
            url: None,
            filename: None,
            size: body.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&body)),
        };
        Fetch {
            cache: tempfile::tempdir().unwrap(),
            body: Arc::new(body),
            asset,
        }
    }
    fn folder(&self) -> PathBuf {
        self.cache.path().join("updates")
    }
    fn get(&self, server: &Server, asked: bool) -> std::result::Result<PathBuf, Failure> {
        kit::download_verified_asset(&kit::DownloadRequest {
            app_name: "Bareed",
            version: "1.0.0",
            target: TARGET,
            url: &server.url,
            asset: &self.asset,
            staging_dir: &self.folder(),
            allowed_hosts: &[],
            asked: &AtomicBool::new(asked),
            cancelled: None,
            idle_timeout: IDLE,
            user_agent: "Bareed/test",
            allow_insecure_loopback: true,
            log_file: None,
        })
    }
    /// One background try against a server that takes `steps`.
    fn run(&self, steps: Vec<Step>) -> (std::result::Result<PathBuf, Failure>, Vec<String>) {
        let server = Server::start(steps);
        let result = self.get(&server, false);
        (result, finish_server(server.thread))
    }
    /// Leaves the first half behind, as a dropped connection does.
    fn drop_halfway(&self) {
        let (result, requests) = self.run(vec![serve(200, "\"one\"", &self.body, 0, HALF)]);
        assert_eq!(result.unwrap_err().cause, Cause::Stalled);
        assert!(!requests[0].contains("range:"));
        assert_eq!(
            fs::metadata(partial_file(&self.folder())).unwrap().len(),
            HALF as u64
        );
    }
    fn verified(&self, result: std::result::Result<PathBuf, Failure>) {
        assert!(fs::read(result.unwrap()).unwrap() == *self.body);
    }
    fn used(&self) -> u64 {
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(partial_record(&self.folder())).unwrap(),
        )
        .unwrap()["used"]
            .as_u64()
            .unwrap()
    }
}

#[test]
fn a_slow_download_finishes_but_a_silent_one_stops() {
    let fetch = Fetch::new();
    let body = fetch.body.clone();
    let started = std::time::Instant::now();
    let (result, _) = fetch.run(vec![Box::new(move |_, socket| {
        head(200, "\"one\"", body.len(), 0, socket);
        for part in body.chunks(body.len() / 10) {
            std::thread::sleep(IDLE / 3);
            socket.write_all(part).unwrap();
        }
    })]);
    assert!(
        started.elapsed() > IDLE * 2,
        "not slow enough to prove anything"
    );
    fetch.verified(result);

    let fetch = Fetch::new();
    let body = fetch.body.clone();
    let started = std::time::Instant::now();
    let (result, _) = fetch.run(vec![Box::new(move |_, socket| {
        head(200, "\"one\"", body.len(), 0, socket);
        socket.write_all(&body[..HALF]).unwrap();
        // Until the client gives up and closes.
        let _ = socket.read(&mut [0]);
    })]);
    assert_eq!(result.unwrap_err().cause, Cause::Stalled);
    assert!(started.elapsed() >= IDLE && started.elapsed() < Duration::from_secs(20));
    assert_eq!(
        fs::metadata(partial_file(&fetch.folder())).unwrap().len(),
        HALF as u64
    );
}

#[test]
fn a_dropped_download_continues_where_it_stopped() {
    let fetch = Fetch::new();
    fetch.drop_halfway();
    let (result, requests) = fetch.run(vec![serve(206, "\"one\"", &fetch.body, HALF, HALF * 2)]);
    fetch.verified(result);
    assert!(
        requests[0].contains(&format!("range: bytes={HALF}-\r\n"))
            && requests[0].contains("if-range: \"one\"\r\n")
    );
    assert_eq!(fetch.used(), fetch.asset.size, "bytes were fetched twice");
    // Opened again before installing: no new download at all.
    let (result, _) = fetch.run(vec![]);
    fetch.verified(result);
}

#[test]
fn a_changed_file_is_never_joined_to_the_old_part() {
    // The server notices and sends the new file whole.
    let fetch = Fetch::new();
    let mut old = fetch.body.to_vec();
    old[5] ^= 1;
    let old = Arc::new(old);
    let leave_old = |fetch: &Fetch| {
        let (result, _) = fetch.run(vec![serve(200, "\"old\"", &old, 0, HALF)]);
        assert_eq!(result.unwrap_err().cause, Cause::Stalled);
    };
    leave_old(&fetch);
    let (result, _) = fetch.run(vec![serve(200, "\"new\"", &fetch.body, 0, HALF * 2)]);
    fetch.verified(result);

    // It continues, but marks another file, another size or another place.
    let other = Arc::new(vec![0; HALF * 3]);
    for wrong in [
        serve(206, "\"new\"", &fetch.body, HALF, HALF * 2),
        serve(206, "\"old\"", &other, HALF, HALF * 3),
        serve(206, "\"old\"", &fetch.body, HALF + 1, HALF * 2),
        // It says nothing and only the checksum can tell.
        serve(206, "\"old\"", &fetch.body, HALF, HALF * 2),
        // The part asked for is not there.
        Box::new(|_, socket| head(416, "", 0, 0, socket)),
    ] {
        let fetch = Fetch::new();
        leave_old(&fetch);
        let (result, requests) =
            fetch.run(vec![wrong, serve(200, "\"new\"", &fetch.body, 0, HALF * 2)]);
        fetch.verified(result);
        assert!(requests[0].contains("range:") && !requests[1].contains("range:"));
    }

    // A whole file that fails the check is refused, and not kept.
    let fetch = Fetch::new();
    let (result, _) = fetch.run(vec![serve(200, "\"old\"", &old, 0, HALF * 2)]);
    let error = result.unwrap_err();

    assert!(matches!(error.error, kit::UpdateError::ChecksumMismatch));
    assert!(!partial_file(&fetch.folder()).exists());
}

#[test]
fn a_server_without_ranges_starts_over() {
    // It ignores the request to continue and sends everything.
    let fetch = Fetch::new();
    fetch.drop_halfway();
    let (result, _) = fetch.run(vec![serve(200, "\"one\"", &fetch.body, 0, HALF * 2)]);
    fetch.verified(result);
    // Without a mark there is no way to tell it is the same file.
    for tag in ["", "W/\"weak\""] {
        let fetch = Fetch::new();
        assert!(fetch
            .run(vec![serve(200, tag, &fetch.body, 0, HALF)])
            .0
            .is_err());
        let (result, requests) = fetch.run(vec![serve(200, tag, &fetch.body, 0, HALF * 2)]);
        fetch.verified(result);
        assert!(!requests[0].contains("range:"));
    }
}

#[test]
fn background_downloads_stop_at_their_share_until_asked() {
    let fetch = Fetch::new();
    // Every try loses the connection just before the end and starts over.
    let mut tries = 0;
    let stopped = loop {
        let error = fetch
            .run(vec![serve(200, "", &fetch.body, 0, HALF * 2 - 1)])
            .0
            .unwrap_err();
        tries += 1;
        if error.cause != Cause::Stalled {
            break error;
        }
        assert!(tries < 10);
    };
    assert_eq!((stopped.cause, tries), (Cause::Paused, 4));
    // After that, not even a request.
    let (again, requests) = fetch.run(vec![]);
    assert_eq!(again.unwrap_err().cause, Cause::Paused);
    assert!(requests.is_empty());
    let used = fetch.used();
    assert!(
        used <= fetch.asset.size * BACKGROUND_SHARE + 65536,
        "{used}"
    );
    // Asked for, it goes on and doesn't count.
    let server = Server::start(vec![serve(200, "", &fetch.body, 0, HALF * 2)]);
    fetch.verified(fetch.get(&server, true));
    finish_server(server.thread);
    assert_eq!(fetch.used(), used);
}

#[test]
fn a_download_that_cannot_connect_is_offline() {
    let fetch = Fetch::new();
    fetch.drop_halfway();
    let (result, _) = fetch.run(vec![]);
    let error = result.unwrap_err();
    assert_eq!(error.cause, Cause::Offline);
    assert_eq!(
        fs::metadata(partial_file(&fetch.folder())).unwrap().len(),
        HALF as u64
    );
}

#[test]
fn arabic_setup_errors_are_translated() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    for reason in [
        "Timed out waiting for Bareed to close.",
        "A newer version is already installed.",
        "Setup stopped unexpectedly.",
        "Unexpected installation directory",
        "Existing folder is not managed by Bareed Setup",
        "Installer payload version mismatch",
    ] {
        assert!(!format_status(&StatusState::Failed(reason.into())).contains(reason));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn sealed_setup_executes_verified_image() {
    let dir = tempfile::tempdir().unwrap();
    let data = fs::read("/bin/true").unwrap();

    let ready = staged(dir.path(), &data);
    ready
        .with_verified_image(|exe| {
            assert!(fs::OpenOptions::new()
                .write(true)
                .open(exe)?
                .set_len(0)
                .is_err());
            assert!(wait_for_child(
                kit::command_without_console(exe).spawn()?,
                "sealed image",
                15
            )
            .success());
            Ok(())
        })
        .unwrap();
    let child = kit::handoff_supervised_update(
        &ready,
        Lang::En,
        false,
        kit::AuthenticodePolicy::VerifyIfSigned,
        None,
        None,
    )
    .unwrap();
    assert!(wait_for_child(child, "sealed setup", 15).success());
}

#[test]
fn signed_release_watermark_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let remember = |v, t| remember_release(dir.path(), &Version::parse(v).unwrap(), t);
    let now = publication_floor();
    assert!(now > 0);
    assert!(remember("9.0.0", now - 1).is_err());
    remember("1.2.0", now).unwrap();
    remember("1.2.0", now).unwrap(); // retry after a failed download or a restart
    assert!(remember("1.3.0", now).is_err());
    remember("1.1.9", now + 2).unwrap();
    assert!(remember("1.4.0", now + 1).is_err());
    remember("1.3.0", now + 3).unwrap();
}

#[test]
fn concurrent_watermark_writer_waits_for_lock() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("updates");
    remember_release(&cache, &Version::new(1, 0, 0), publication_floor()).unwrap();
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(cache.join("release.lock"))
        .unwrap();
    lock.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        tx.send(()).unwrap();
        remember_release(&cache, &Version::new(1, 0, 1), publication_floor() + 1).unwrap();
    });
    rx.recv().unwrap();
    drop(lock);
    writer.join().unwrap();
}

#[test]
fn local_signed_release_uses_one_manifest() {
    let temp = match std::env::var_os("BAREED_TEST_ROOT") {
        Some(root) => tempfile::tempdir_in(root).unwrap(),
        None => tempfile::tempdir().unwrap(),
    };
    let setup = std::env::var_os("BAREED_TEST_SETUP");
    // Kit starts setup with the current environment. Isolate both the real
    // installer and the update in a child without changing other tests.
    if setup.is_some() && std::env::var_os("BAREED_TEST_ISOLATED").is_none() {
        let root = temp.path().join("isolated");
        run_isolated(
            "update::tests::local_signed_release_uses_one_manifest",
            kit::command_without_console(std::env::current_exe().unwrap())
                .env("LOCALAPPDATA", root.join("Local"))
                .env("APPDATA", root.join("Roaming"))
                .env("BAREED_TEST_ISOLATED", &root),
            240,
        );
        eprintln!("Isolated install retained at {}", temp.keep().display());
        return;
    }
    let payload = setup
        .as_ref()
        .map(fs::read)
        .transpose()
        .unwrap()
        .unwrap_or_else(|| b"test".to_vec());
    let key = SigningKey::from_bytes(&[24; 32]);
    let target_version = std::env::var("BAREED_TEST_VERSION").unwrap_or_else(|_| "0.6.31".into());

    let filename = format!(
        "BareedSetup-{target_version}-{TARGET}{}",
        std::env::consts::EXE_SUFFIX
    );
    let request_path = format!("/v{target_version}/{filename}");
    let body = json!({"published":publication_floor(),"version":target_version,"assets":{(TARGET):{"filename":filename,"size":payload.len(),"sha256":format!("{:x}",Sha256::digest(&payload))}}}).to_string();
    let signature: String = key
        .sign(body.as_bytes())
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let feed = serde_json::to_vec(&json!({"body":body,"signature":signature})).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (path, data) in [("/release.json", feed), (request_path.as_str(), payload)] {
            let (mut socket, request) = request(&listener);
            assert!(request.starts_with(&format!("GET {path} ")));
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                data.len()
            )
            .unwrap();
            socket.write_all(&data).unwrap();
        }
    });

    let cfg = local_config(temp.path(), &base, &key);
    eprintln!("Checking signed loopback release");
    let ready = kit::run_check(
        &cfg,
        &AtomicBool::new(false),
        &AtomicBool::new(false),
        || eprintln!("Downloading signed setup"),
    )
    .unwrap()
    .unwrap();
    finish_server(server);
    assert_eq!(ready.version, target_version);
    ready
        .with_verified_image(|exe| {
            assert_eq!(fs::metadata(exe)?.len(), ready.asset.size);
            Ok(())
        })
        .unwrap();
    if let Some(setup) = setup {
        let root = PathBuf::from(std::env::var_os("BAREED_TEST_ISOLATED").unwrap());
        let installed = root.join("Local/Programs/Bareed/current");
        // A real installation: a lone copied Bareed.exe is not provably
        // ours, so setup would keep it and wait for someone to read that.
        eprintln!("Installing initial copy");
        let initial = kit::command_without_console(setup)
            .arg("--quiet")
            .spawn()
            .unwrap();
        assert!(wait_for_child(initial, "initial quiet installation", 60).success());
        fs::write(installed.join(".bareed-version"), "0.6.30").unwrap();
        eprintln!("Starting supervised update");
        let child = kit::handoff_supervised_update(
            &ready,
            Lang::En,
            true,
            kit::AuthenticodePolicy::VerifyIfSigned,
            None,
            None,
        )
        .unwrap();
        assert!(wait_for_child(child, "supervised update", 60).success());
        assert!(!installed.join("Bareed (kept).exe").exists());
        assert_eq!(
            fs::read_to_string(installed.join(".bareed-version"))
                .unwrap()
                .trim(),
            target_version
        );
    }
}

#[test]
fn timed_out_mutation_leaves_workspace_open() {
    let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    ui.set_update_busy(true);
    ui.set_profile_loaded(true);
    let _write = crate::Pending::new();
    Rc::new(Preparation::default()).restart(
        &ui,
        false,
        crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire),
        std::time::Instant::now() - Duration::from_secs(31),
    );
    assert!(ui.get_update_blocked());
    assert!(!ui.get_update_busy());
    assert!(ui.get_profile_loaded());
    assert_eq!(
        ui.get_update_status().as_str(),
        format_status(&StatusState::Waiting(1))
    );
}

#[test]
fn empty_stage_releases_busy() {
    let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    ui.set_update_busy(true);
    Rc::new(Preparation::default()).restart(
        &ui,
        false,
        crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire),
        std::time::Instant::now(),
    );
    assert!(!ui.get_update_busy());
}

#[cfg(windows)]
#[test]
fn verified_cache_cannot_be_redirected() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("updates");

    fs::create_dir(&cache).unwrap();
    let ready = staged(&cache, b"test");
    ready
        .with_verified_image(|exe| {
            // Holding the directory must deny the rename needed to substitute a junction.
            assert!(fs::rename(&cache, tmp.path().join("old")).is_err());
            assert_eq!(fs::read(exe)?, b"test");
            Ok(())
        })
        .unwrap();
}

/// Starts the background parts the way Bareed does once a profile is
/// open: the reminder clock, the account workers, recipient suggestions
/// (warmed by one lookup), the message reader, sender logos and the
/// avatar loader. Returns the account workers' queue.
fn start_background(
    store: &std::sync::Arc<crate::store::Store>,
    ui: &Desktop,
) -> std::sync::mpsc::SyncSender<crate::Work> {
    use std::sync::Arc;
    let weak = ui.as_weak();
    let clock = crate::reminders::spawn(store.clone(), |_, _, _| true);
    crate::CLOCK.with(|c| *c.borrow_mut() = Some(clock));
    let (queue, jobs) = std::sync::mpsc::sync_channel(8);
    let renames = crate::rename_worker(store.clone(), weak.clone());
    crate::workers(renames, store.clone(), jobs, weak.clone(), 2);
    crate::QUEUES.with(|q| {
        *q.borrow_mut() = Some(crate::WorkQueues {
            sign_in: queue.clone(),
            local: queue.clone(),
            provider: queue.clone(),
            background: queue.clone(),
            inspect: queue.clone(),
            toggles: queue.clone(),
        })
    });
    let suggestions = Arc::new(crate::avatar::AutocompleteWorker::new(
        store.clone(),
        Duration::ZERO,
        |_, _, _, _, _| {},
    ));
    suggestions.submit("local".into(), 0, "a".into());
    assert!(suggestions.wait_idle(Duration::from_secs(10)));
    crate::AUTOCOMPLETE.with(|c| *c.borrow_mut() = Some(suggestions));
    let people =
        crate::avatar::AutocompleteWorker::new(store.clone(), Duration::ZERO, |_, _, _, _, _| {});
    crate::SEARCH_PEOPLE.with(|c| *c.borrow_mut() = Some(people));
    let reader = crate::reader::Reader::new(store.clone(), weak);
    let mut w = crate::Workspace::new(reader, store.accounts().unwrap()).unwrap();
    w.set_bimi(Arc::new(crate::bimi::Worker::new(
        store.clone(),
        Arc::new(|_, _| {}),
    )));
    let avatars = crate::avatar::AvatarLoader::with_brand_logo_stamped(
        store.clone(),
        true,
        None,
        |_, _, _, _, _, _, _, _| {},
    );
    w.set_avatars(Arc::new(avatars), true, ui);
    crate::STATE.with(|s| *s.borrow_mut() = Some(w));
    crate::DB.with(|d| *d.borrow_mut() = Some(store.clone()));
    queue
}

/// Runs the test `name` in a process of its own, as these tests start
/// background parts that count in the process-wide pending writes and
/// set the process-wide update flag. True in that process.
fn in_own_process(name: &str) -> bool {
    const CHILD: &str = "BAREED_UPDATE_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    run_isolated(
        name,
        kit::command_without_console(std::env::current_exe().unwrap()).env(CHILD, "1"),
        120,
    );
    false
}

/// Waits until `ready` holds, at most ten seconds.
fn settles(mut ready: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !ready() {
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[test]
fn the_old_teardown_left_recipient_suggestions_holding_the_mailbox() {
    use crate::holders::Holder;
    if !in_own_process(
        "update::tests::the_old_teardown_left_recipient_suggestions_holding_the_mailbox",
    ) {
        return;
    }
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(crate::store::Store::open(tmp.path()).unwrap());
    let _queue = start_background(&store, &ui);
    assert!(settles(|| {
        let live = store.holders.live();
        live.contains(&Holder::AvatarLoader) && live.contains(&Holder::Autocomplete)
    }));
    drop(store);
    // Exactly what 0.6.41's restart() let go of before it waited.
    let store = crate::DB.with(|d| d.borrow_mut().take()).unwrap();
    if let Some(clock) = crate::CLOCK.with(|c| c.borrow_mut().take()) {
        clock.stop();
    }
    drop(crate::STATE.with(|s| s.borrow_mut().take()));
    drop(crate::QUEUES.with(|q| q.borrow_mut().take()));
    // Later than 0.6.41: the people suggested under the search box.
    drop(crate::SEARCH_PEOPLE.with(|c| c.borrow_mut().take()));
    // Everything else lets go; recipient suggestions never does, and
    // its one handle is the "1 background tasks" 0.6.41 waited for.
    assert!(
        settles(|| std::sync::Arc::strong_count(&store) == 2),
        "{:?}",
        store.holders.live()
    );
    assert_eq!(store.holders.live(), [Holder::Autocomplete]);
    assert_eq!(
        crate::holders::waiting_reason(&[], std::sync::Arc::strong_count(&store) - 1),
        "Waiting for 1 background tasks"
    );
    let mailbox = std::sync::Arc::downgrade(&store);
    assert_eq!(
        release(store, Duration::from_millis(500)).err().as_deref(),
        Some("Waiting for recipient suggestions")
    );
    // Close the mailbox on this thread. If the suggestions worker closed it
    // while the process exits, RocksDB could lock a mutex already destroyed.
    let store = mailbox.upgrade().unwrap();
    drop(crate::AUTOCOMPLETE.with(|c| c.borrow_mut().take()));
    assert!(settles(|| std::sync::Arc::strong_count(&store) == 1));
    drop(store);
}

#[test]
fn an_update_during_a_read_does_not_count_against_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(crate::store::Store::open(tmp.path()).unwrap());
    crate::DB.with(|d| *d.borrow_mut() = Some(store.clone()));
    assert!(store
        .reading_begins(&("a".into(), "1".into()), &|| false)
        .unwrap());
    assert!(store.is_reading_noted());
    let held = let_go_of_mailbox().expect("the window held the mailbox");
    assert!(std::sync::Arc::ptr_eq(&held, &store));
    assert!(!store.is_reading_noted());
    assert!(crate::DB.with(|d| d.borrow().is_none()));
}

#[test]
fn release_names_every_part_still_holding_the_mailbox() {
    use crate::holders::Holder;
    let tmp = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(crate::store::Store::open(tmp.path()).unwrap());
    let sync = (store.clone(), store.holders.hold(Holder::AccountSync));
    let avatars = (store.clone(), store.holders.hold(Holder::AvatarLoader));
    assert_eq!(
        release(store.clone(), Duration::ZERO).err().as_deref(),
        Some("Waiting for account sync · Waiting for the avatar loader")
    );
    {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        assert_eq!(
            release(store.clone(), Duration::ZERO).err().as_deref(),
            Some("بانتظار مزامنة الحساب · بانتظار تحميل صور جهات الاتصال")
        );
    }
    drop((sync, avatars));
    let unnamed = store.clone();
    assert_eq!(
        release(store, Duration::ZERO).err().as_deref(),
        Some("Waiting for 1 background tasks")
    );
    assert!(release(unnamed, Duration::ZERO).is_ok());
}

/// An update started while accounts sync, avatars load and recipient
/// suggestions are warm stops them all and reaches setup. It owns the
/// process-wide update flag, so it runs in a process of its own.
#[test]
fn update_stops_background_parts_and_reaches_setup() {
    if !in_own_process("update::tests::update_stops_background_parts_and_reaches_setup") {
        return;
    }
    use crate::holders::Holder;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    };
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    // Microsoft answers nothing until the test ends: the sync stays in flight.
    let (reached, syncing) = mpsc::channel();
    let reached = Mutex::new(Some(reached));
    let hang = Arc::new(AtomicBool::new(true));
    let hanging = hang.clone();
    let (url, _) = crate::provider::fixtures::http(move |_| {
        if let Some(reached) = reached.lock().unwrap().take() {
            let _ = reached.send(());
        }
        let until = std::time::Instant::now() + Duration::from_secs(60);
        while hanging.load(Ordering::SeqCst) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        (503, "{}".into())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::store::Store::open(tmp.path()).unwrap());
    let account = store
            .connect_account(json!({
                "provider":"outlook","email":"busy@outlook.com","homeId":"u.t",
                "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
                "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
                "testEnv":{"graph":format!("{url}/v1.0"),"authority":url,"ipcTimeoutMs":120_000}
            }))
            .unwrap();
    let queue = start_background(&store, &ui);
    queue
        .send(crate::Work {
            pending: None,
            saving: None,
            sign_in: None,
            account,
            view: u64::MAX,
            form: u64::MAX,
            request: json!({"op":"sync"}),
            category_toggle: None,
            cancel: None,
            sync_gen: 0,
            _files: vec![],
        })
        .unwrap();
    syncing
        .recv_timeout(Duration::from_secs(20))
        .expect("the account starts syncing");
    // A part shows up once its thread runs, and stays until it is stopped.
    let parts = [
        Holder::AccountSync,
        Holder::AvatarLoader,
        Holder::Autocomplete,
        Holder::MailReader,
        Holder::SenderLogos,
    ];
    assert!(
        settles(|| {
            let live = store.holders.live();
            parts.iter().all(|part| live.contains(part))
        }),
        "not all of {parts:?} run: {:?}",
        store.holders.live()
    );
    drop(store);

    // What the Install button and restart() do.
    crate::UPDATING.store(true, Ordering::Release);
    let store = let_go_of_mailbox().expect("the window held the mailbox");
    let started = std::time::Instant::now();
    let result = close_mailbox(store, RELEASE_WAIT);
    hang.store(false, Ordering::SeqCst);
    assert_eq!(result, Ok(()));

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the background parts stop promptly: {:?}",
        started.elapsed()
    );
}

#[test]
fn restart_waits_for_draft_and_blocks_on_save_failure() {
    use crate::compose_pane::CloseSafety;
    use BeforeRestart::*;
    assert_eq!(
        before_restart("New message", false, false, false, CloseSafety::Safe),
        SaveDraft
    );
    assert_eq!(
        before_restart("New message", true, true, true, CloseSafety::Safe),
        Wait
    );
    assert_eq!(
        before_restart("New message", false, false, true, CloseSafety::Safe),
        Block
    );
    assert_eq!(
        before_restart("", false, true, true, CloseSafety::Safe),
        Wait
    );
    assert_eq!(
        before_restart("", false, false, true, CloseSafety::Safe),
        Launch
    );
    assert_eq!(
        before_restart("Event", false, false, false, CloseSafety::Safe),
        Block
    );
    // N4: Compose pane / pop-out sessions use the same shared CloseSafety check.
    assert_eq!(
        before_restart("", false, false, false, CloseSafety::UnsavedDrafts),
        SaveDraft
    );
    assert_eq!(
        before_restart("", false, false, true, CloseSafety::UnsavedDrafts),
        Block
    );
    assert_eq!(
        before_restart("", false, false, false, CloseSafety::ActiveWork),
        Wait
    );
}

#[test]
fn restart_submits_the_current_editor_before_launch() {
    let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
    use std::{cell::Cell, rc::Rc};
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    ui.set_form("New message".into());
    ui.set_editor_body("Latest unsaved text".into());
    let saved = Rc::new(Cell::new(false));
    let observed = saved.clone();
    let weak = ui.as_weak();
    ui.on_submit(move |action| {
        let ui = weak.upgrade().unwrap();
        assert_eq!(action, "Save draft");
        assert_eq!(ui.get_editor_body(), "Latest unsaved text");
        observed.set(true);
        ui.set_busy(true);
    });
    let failures = crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire);
    Rc::new(Preparation::default()).restart(&ui, false, failures, std::time::Instant::now());
    assert!(saved.get());
    assert_eq!(
        before_restart(
            &ui.get_form(),
            ui.get_busy(),
            true,
            true,
            crate::compose_pane::CloseSafety::Safe
        ),
        BeforeRestart::Wait
    );
    ui.set_busy(false);
    Rc::new(Preparation::default()).restart(&ui, true, failures, std::time::Instant::now());
    assert!(ui.get_update_blocked());
    assert_eq!(ui.get_editor_body(), "Latest unsaved text");
}

#[test]
fn n4_update_restart_saves_dirty_compose_pane_drafts_instead_of_closing_over_them() {
    let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
    use std::{cell::RefCell, rc::Rc};
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    let submitted = Rc::new(RefCell::new(Vec::<(u64, String, serde_json::Value)>::new()));
    let sub_clone = submitted.clone();
    crate::compose_pane::install(
        &ui,
        crate::compose_pane::ComposeHostCallbacks::simple(Rc::new(
            move |sid, acct, req, _files, _auto| {
                sub_clone.borrow_mut().push((sid, acct, req));
            },
        )),
    );
    let sid = crate::compose_pane::open_draft(
        crate::compose_pane::DraftInit {
            account: "acc1".into(),
            account_label: "me@example.com".into(),
            provider: "local".into(),
            accounts: vec![],
            can_switch_account: false,
            draft_id: None,
            draft_base: json!({}),
            to: "alice@example.com".into(),
            cc: String::new(),
            bcc: String::new(),
            subject: "Unsaved before update".into(),
            body: "Important text".into(),
            has_quote: false,
            quote_summary: String::new(),
            delivery_note: String::new(),
            initial_status: String::new(),
            files: vec![],
            default_rtl: false,
            prefilled_init: crate::compose_recipients::ComposePrefilledInit::None,
            receiving_provider: crate::pictures::ReceivingProvider::Generic,
            restored_schedule: None,
        },
        None,
    );

    ui.set_available("1.0.0".into());
    let failures = crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire);
    // Must NOT launch setup over the unsaved compose draft; must trigger draft save instead!
    Rc::new(Preparation::default()).restart(&ui, false, failures, std::time::Instant::now());
    assert_eq!(
        submitted.borrow().len(),
        1,
        "update restart must save dirty compose drafts before launching setup"
    );
    assert_eq!(submitted.borrow()[0].0, sid);
    assert_eq!(submitted.borrow()[0].2["op"], "draft");

    assert_eq!(ui.get_available(), "1.0.0");
    // Simulate save failure: restart must block and preserve the draft + staged update!
    crate::compose_pane::on_job_done(sid, "draft", false, Err("disk full".into()));
    Rc::new(Preparation::default()).restart(&ui, true, failures, std::time::Instant::now());
    assert!(
        ui.get_update_blocked(),
        "failed draft save must block update restart"
    );

    assert_eq!(ui.get_available(), "1.0.0");
    crate::compose_pane::uninstall_for_test();
}

/// A word that the input method has not finished is no change yet. The update takes it
/// along all the same.
#[test]
fn a_word_that_is_being_composed_is_saved_before_the_update() {
    let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
    use std::{cell::RefCell, rc::Rc};
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    let jobs = Rc::new(RefCell::new(Vec::<serde_json::Value>::new()));
    let sent = jobs.clone();
    crate::compose_pane::install(
        &ui,
        crate::compose_pane::ComposeHostCallbacks::simple(Rc::new(
            move |_, _, req, _files, _auto| sent.borrow_mut().push(req),
        )),
    );
    let id = crate::compose_pane::open_draft(
        crate::compose_pane::DraftInit {
            account: "acc1".into(),
            account_label: "me@example.com".into(),
            provider: "local".into(),
            accounts: vec![],
            can_switch_account: false,
            draft_id: Some("d1".into()),
            draft_base: json!({"id": "d1", "revision": 1}),
            to: "alice@example.com".into(),
            cc: String::new(),
            bcc: String::new(),
            subject: "Saved".into(),
            body: "Text ".into(),
            has_quote: false,
            quote_summary: String::new(),
            delivery_note: String::new(),
            initial_status: String::new(),
            files: vec![],
            default_rtl: false,
            prefilled_init: crate::compose_recipients::ComposePrefilledInit::None,
            receiving_provider: crate::pictures::ReceivingProvider::Generic,
            restored_schedule: None,
        },
        None,
    );
    crate::compose_pane::compose_word_for_test(id, "unfinished");
    assert_eq!(
        crate::compose_pane::check_close_safety(None),
        crate::compose_pane::CloseSafety::Safe
    );
    let failures = crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire);
    Rc::new(Preparation::default()).restart(&ui, false, failures, std::time::Instant::now());
    assert_eq!(jobs.borrow().len(), 1, "it is saved first");
    let body = jobs.borrow()[0]["body"]["body"].to_string();
    assert!(body.contains("unfinished"), "{body}");
    crate::compose_pane::uninstall_for_test();
}

#[test]
fn verifies_signature_version_target_and_installer() {
    let key = SigningKey::from_bytes(&[42; 32]);
    let sign = |target: &str| {
        let body=json!({"published":publication_floor(),"version":"0.4.0","assets":{(target):{"size":4,"sha256":format!("{:x}",Sha256::digest(b"test"))}}}).to_string();
        let signature: String = key
            .sign(body.as_bytes())
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        serde_json::to_vec(&json!({"body":body,"signature":signature})).unwrap()
    };
    let data = sign(TARGET);
    let verify_at = |d: &[u8], v: &str| {
        let cache = tempfile::tempdir().unwrap();
        verify(d, &key.verifying_key(), v, cache.path())
    };
    assert!(verify_at(&data, "0.4.0").unwrap().is_none());
    assert!(verify_at(&data, "1.0.0").unwrap().is_none());
    assert!(verify_at(&sign("other"), "0.3.0").is_err());
    let tampered = String::from_utf8(data.clone())
        .unwrap()
        .replace("0.4.0", "0.5.0");
    assert!(verify_at(tampered.as_bytes(), "0.3.0").is_err());
    let cache = tempfile::tempdir().unwrap();
    let retry = || {
        verify(&data, &key.verifying_key(), "0.3.0", cache.path())
            .unwrap()
            .unwrap()
    };
    let first = retry();

    let ready = staged(cache.path(), b"test");
    assert_eq!(ready.asset.sha256, first.asset.sha256);
    for invalid in ["tes", "fake", "test!"] {
        fs::write(&ready.path, invalid).unwrap();
        assert!(ready.with_verified_image(|_| Ok(())).is_err());
    }
    fs::write(&ready.path, b"test").unwrap();
    ready.with_verified_image(|_| Ok(())).unwrap();
}
#[cfg(windows)]
#[test]
fn no_update_forget_partial_keeps_record_while_locked_and_junction_cache_is_untouched() {
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("updates");
    crate::security::directory(&cache).unwrap();

    let record = json!({"version":CURRENT,"sha256":format!("{:x}",Sha256::digest(b"exe!")),"tag":null,"used":0});
    fs::write(partial_record(&cache), record.to_string()).unwrap();
    fs::write(partial_file(&cache), b"exe!").unwrap();

    // Hold the setup executable without FILE_SHARE_DELETE so remove_file fails.
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ only
        .open(partial_file(&cache))
        .unwrap();

    kit::cleanup_stale_downloads(&cache, "Bareed", TARGET, CURRENT);
    kit::forget_partial(&cache, "Bareed", TARGET);
    assert!(partial_record(&cache).exists());
    assert!(partial_file(&cache).exists());
    drop(lock);
    // Unsigned test bytes must stay even after unlocking.
    kit::cleanup_stale_downloads(&cache, "Bareed", TARGET, CURRENT);
    assert!(partial_file(&cache).exists());
    let old_partial_file = |dir: &Path| dir.join("BareedSetup-partial");

    // 2. Windows junction at `updates` must NEVER delete files in the target
    //    directory (neither legacy extensionless partial nor current partial).
    let target = tmp.path().join("victim");
    fs::create_dir_all(&target).unwrap();
    fs::write(old_partial_file(&target), b"keep-legacy").unwrap();
    fs::write(partial_file(&target), b"keep-current").unwrap();
    fs::write(partial_record(&target), record.to_string()).unwrap();

    let link = tmp.path().join("updates-link");
    let child = kit::command_without_console("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .spawn()
        .unwrap();
    assert!(wait_for_child(child, "create junction", 15).success());

    kit::cleanup_stale_downloads(&link, "Bareed", TARGET, CURRENT);
    kit::forget_partial(&link, "Bareed", TARGET);
    assert!(old_partial_file(&target).exists());
    assert!(partial_file(&target).exists());
    assert!(partial_record(&target).exists());
}

#[test]
fn restart_without_workspace_preserves_verified_setup() {
    if !in_own_process("update::tests::restart_without_workspace_preserves_verified_setup") {
        return;
    }
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();

    let key = SigningKey::from_bytes(&[0x33; 32]);
    let payload = b"bareed-test-key-setup-payload-bytes".to_vec();
    let expected_sha = format!("{:x}", Sha256::digest(&payload));
    let body = json!({
        "published": publication_floor().saturating_add(60),
        "version": "99.0.1",
        "assets": {
            (TARGET): {
                "size": payload.len(),
                "sha256": expected_sha,
            }
        }
    })
    .to_string();
    let sig: String = key
        .sign(body.as_bytes())
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let feed_bytes = serde_json::to_vec(&json!({"body": body, "signature": sig})).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let feed_clone = feed_bytes.clone();
    let payload_clone = payload.clone();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut sock, head) = request(&listener);
            let req_line = head.lines().next().unwrap();
            let body_out: &[u8] = if req_line.contains("/release.json") {
                &feed_clone
            } else {
                &payload_clone
            };
            write!(
                    sock,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v99\"\r\nConnection: close\r\n\r\n",
                    body_out.len()
                )
                .unwrap();
            let _ = sock.write_all(body_out);
        }
    });

    let cache = tempfile::tempdir().unwrap();

    let cfg = local_config(cache.path(), &format!("http://{addr}"), &key);
    let folder = cfg.staging_dir.clone();
    let host = Host {
        ui: ui.as_weak(),
        preparation: RefCell::default(),
        installing: Cell::new(false),
    };
    let controller = UpdateController::new(cfg, true, InstallMode::Supervised, host).unwrap();
    CONTROLLER.set(Rc::downgrade(&controller));
    // The manual check must join the quiet one. The server serves exactly
    // one feed and one payload.
    controller.poll();
    assert!(!ui.get_update_busy());
    controller.check();
    assert!(ui.get_update_busy());
    assert!(settles(|| {
        controller.poll();
        !ui.get_update_busy()
    }));
    assert_eq!(ui.get_available(), "99.0.1");
    finish_server(server);
    let bytes = fs::read(partial_file(&folder)).unwrap();
    assert_eq!(bytes, payload);
    assert_eq!(format!("{:x}", Sha256::digest(&bytes)), expected_sha);
    {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        refresh_status(&ui);
        assert_eq!(
            ui.get_update_status().as_str(),
            format_status(&StatusState::Available("99.0.1".into()))
        );
    }
    install_now(&ui);
    assert!(ui.get_restarting());
    assert!(settles(|| {
        controller.poll();
        !ui.get_restarting() && !ui.get_update_busy()
    }));
    assert!(ui.get_update_blocked());
    assert_eq!(controller.view().version, "99.0.1");
    assert!(!crate::updating());
}

#[test]
fn supervised_handoff_rejects_changed_setup() {
    let root = tempfile::tempdir().unwrap();
    let ready = staged(root.path(), b"verified");
    fs::write(&ready.path, b"replaced").unwrap();
    assert!(matches!(
        kit::handoff_supervised_update(
            &ready,
            Lang::Ar,
            true,
            kit::AuthenticodePolicy::VerifyIfSigned,
            None,
            None
        ),
        Err(kit::UpdateError::ChecksumMismatch)
    ));
}

fn ready() -> Gate {
    Gate {
        installed: true,
        ..Gate::default()
    }
}

#[test]
fn recheck_waits_four_hours_give_or_take_fifteen_minutes() {
    let low = Duration::from_secs(4 * 3600 - 15 * 60);
    let high = Duration::from_secs(4 * 3600 + 15 * 60);
    assert_eq!(recheck_delay(0), low);
    assert_eq!(recheck_delay(30 * 60), high);
    assert_eq!(recheck_delay(15 * 60), RECHECK_INTERVAL);
    for sample in [1, 7, 899, 1801, 12_345, u64::MAX / 3, u64::MAX] {
        let delay = recheck_delay(sample);
        assert!((low..=high).contains(&delay), "{sample}: {delay:?}");
    }
}

#[test]
fn background_checks_keep_thirty_minutes_apart() {
    let start = clock();
    let mut recheck = Recheck::default();
    assert_eq!(recheck.allow_background(start, ready()), Ok(()));
    let soon = start + RECHECK_FLOOR - Duration::from_secs(1);
    assert_eq!(recheck.allow_background(soon, ready()), Err(Skip::TooSoon));
    assert_eq!(
        recheck.allow_background(start + RECHECK_FLOOR, ready()),
        Ok(())
    );
    // A manual check also counts as the last check.
    let manual = start + Duration::from_secs(3 * 3600);
    recheck.record_manual(manual);
    let woke = manual + Duration::from_secs(60);
    assert_eq!(recheck.allow_background(woke, ready()), Err(Skip::TooSoon));
    assert_eq!(
        recheck.allow_background(manual + RECHECK_FLOOR, ready()),
        Ok(())
    );
}

#[test]
fn background_checks_skip_when_pointless() {
    let now = clock();
    let cases = [
        (
            Gate {
                installed: false,
                ..ready()
            },
            Skip::NotInstalled,
        ),
        (
            Gate {
                staged: true,
                ..ready()
            },
            Skip::Staged,
        ),
        (
            Gate {
                busy: true,
                ..ready()
            },
            Skip::Busy,
        ),
        (
            Gate {
                blocked: true,
                ..ready()
            },
            Skip::Blocked,
        ),
    ];
    for (gate, skip) in cases {
        let mut recheck = Recheck::default();
        assert_eq!(recheck.allow_background(now, gate), Err(skip));
        // A skipped check does not start the 30-minute floor.
        assert_eq!(recheck.allow_background(now, ready()), Ok(()));
    }
}

const MINUTE: Duration = Duration::from_secs(60);

#[test]
fn network_failures_retry_soon_then_back_off() {
    let mut recheck = Recheck::default();
    let mut now = clock();
    assert_eq!(recheck.allow_background(now, ready()), Ok(()));
    for minutes in [1, 2, 4, 8, 16, 30, 30] {
        recheck.plan(now, Cause::Offline, 0);
        let wait = MINUTE * minutes;
        // Looks at the clock as often as the timer does.
        for passed in 0..minutes {
            let then = now + MINUTE * passed;
            assert!(!recheck.due(then, then), "{minutes}: {passed}");
        }
        now += wait;
        assert!(recheck.due(now, now), "{minutes}");
        assert_eq!(recheck.allow_background(now, ready()), Ok(()));
    }
    assert_eq!(retry_delay(u32::MAX), RETRY_LONGEST);
    // An answer ends the retries, and the usual wait and floor are back.
    recheck.plan(now, Cause::Settled, 0);
    assert!(!recheck.due(now + MINUTE, now + MINUTE));
    assert_eq!(
        recheck.allow_background(now + MINUTE, ready()),
        Err(Skip::TooSoon)
    );
    assert_eq!(recheck.next_check(), Some(now + recheck_delay(0)));
    // So does reaching the data limit. A broken download waits longer than
    // a missing server, and each one the same.
    recheck.plan(now, Cause::Paused, 0);
    assert_eq!(recheck.next_check(), Some(now + recheck_delay(0)));
    for _ in 0..3 {
        recheck.plan(now, Cause::Stalled, 0);
        assert_eq!(recheck.next_check(), Some(now + RETRY_LONGEST));
        assert_eq!(recheck.allow_background(now + MINUTE, ready()), Ok(()));
    }
}

#[test]
fn retry_times_are_spread_a_little() {
    for wait in [RETRY_FIRST, RETRY_LONGEST] {
        let times: std::collections::HashSet<_> = (0..50u64)
            .map(|n| spread(wait, n.wrapping_mul(0x9E37_79B9_7F4A_7C15)))
            .collect();
        assert!(times.len() > 40, "{}", times.len());
        assert!(times.iter().all(|t| (wait..=wait + wait / 4).contains(t)));
    }
}

#[test]
fn waking_from_sleep_checks_at_once_when_due() {
    // `due` takes the time with sleep, then the time awake.
    let start = clock();
    // Asleep past the 4 hours: the first look after waking checks.
    let mut recheck = Recheck::default();
    recheck.plan(start, Cause::Settled, 0);
    assert!(!recheck.due(start + MINUTE, start + MINUTE));
    assert!(recheck.due(start + MINUTE * 8 * 60, start + MINUTE * 2));
    // A short sleep is not a reason to check by itself.
    recheck.plan(start, Cause::Settled, 0);
    recheck.due(start, start);
    assert!(!recheck.due(start + MINUTE * 30, start));
    // But it ends a long wait to retry, and the backoff starts over.
    for _ in 0..6 {
        recheck.plan(start, Cause::Offline, 0);
    }
    recheck.due(start, start);
    assert!(!recheck.due(start + MINUTE, start + MINUTE));
    let (woke, awake) = (start + MINUTE * 10, start + MINUTE);
    assert!(recheck.due(woke, awake));
    assert_eq!(recheck.allow_background(woke, ready()), Ok(()));
    recheck.plan(woke, Cause::Offline, 0);
    assert_eq!(recheck.next_check(), Some(woke + MINUTE));
    // A broken download also continues on waking.
    recheck.plan(woke, Cause::Stalled, 0);
    recheck.due(woke, awake);
    assert!(!recheck.due(woke + MINUTE, awake + MINUTE));
    assert!(recheck.due(woke + MINUTE * 10, awake + MINUTE));
}

#[test]
fn a_held_back_timer_is_no_sleep() {
    // macOS can run a background app's timer minutes late. The time awake
    // moves with it, so retries keep backing off.
    let mut recheck = Recheck::default();
    let mut now = clock();
    recheck.due(now, now);
    for failures in 1..=6 {
        recheck.plan(now, Cause::Offline, 0);
        assert_eq!(recheck.consecutive_failures(), failures);
        now += MINUTE * 40;
        assert!(recheck.due(now, now));
        assert_eq!(recheck.allow_background(now, ready()), Ok(()));
    }
    assert_eq!(
        recheck.next_check(),
        Some(now - MINUTE * 40 + RETRY_LONGEST)
    );
}

#[cfg(unix)]
#[test]
fn the_clock_runs_and_counts_sleep() {
    let before = clock();
    std::thread::sleep(Duration::from_millis(20));
    let passed = clock() - before;
    assert!(
        passed >= Duration::from_millis(20) && passed < Duration::from_secs(30),
        "{passed:?}"
    );
    // Since boot, sleep included, is never less than time awake.
    #[cfg(target_os = "linux")]
    const AWAKE: libc::clockid_t = libc::CLOCK_MONOTONIC;
    #[cfg(target_os = "macos")]
    const AWAKE: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(unsafe { libc::clock_gettime(AWAKE, &mut time) }, 0);
    assert!(clock().as_secs() + 1 >= time.tv_sec as u64);
    assert!(
        awake().as_secs() <= time.tv_sec as u64 + 1 && awake() <= clock() + Duration::from_secs(1)
    );
}

#[test]
fn the_awake_clock_runs_and_never_passes_the_other() {
    let (before, with_sleep) = (awake(), clock());
    std::thread::sleep(Duration::from_millis(30));
    let passed = awake() - before;
    assert!(
        passed >= Duration::from_millis(20) && passed < Duration::from_secs(30),
        "{passed:?}"
    );
    // Only differences count: awake never moves faster than the clock.
    assert!(passed <= clock() - with_sleep + Duration::from_millis(20));
}

#[test]
fn only_network_failures_count_as_offline() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/x", listener.local_addr().unwrap());
    let answer = |response: &'static str| {
        let listener = listener.try_clone().unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = request(&listener);
            socket.write_all(response.as_bytes()).unwrap();
        })
    };
    let fetch = || {
        kit::fetch_feed_bytes(
            &url,
            None,
            65536,
            Duration::from_secs(10),
            "Bareed/test",
            true,
            None,
        )
    };
    let server = answer("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    assert_eq!(fetch().unwrap_err().cause, Cause::Settled);
    finish_server(server);
    // Cut off in the middle of the answer.
    let server = answer("HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc");
    let cut = fetch().unwrap_err();
    assert!(cut.cause == Cause::Offline && matches!(cut.error, kit::UpdateError::Network(_)));
    finish_server(server);
    drop(listener);
    assert_eq!(fetch().unwrap_err().cause, Cause::Offline);
    // A full disk or a bad signature is not the network.
    let disk = std::io::Error::from(std::io::ErrorKind::StorageFull);
    assert_eq!(Failure::from(disk).cause, Cause::Settled);
    let rejected = kit::UpdateError::InvalidSignature;
    assert_eq!(Failure::from(rejected).cause, Cause::Settled);
}

#[test]
fn production_config_uses_bareed_release_and_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let install = tmp.path().join("Bareed");
    let cfg = config(install.clone(), tmp.path().to_owned()).unwrap();
    assert_eq!(cfg.feed_url, "https://bareed.hamzalabs.dev/release.json");
    assert_eq!(cfg.install_dir, install);
    assert_eq!(cfg.staging_dir, tmp.path().join("updates"));
    assert_eq!(cfg.release_floor, publication_floor());
    assert_eq!(cfg.current_version, CURRENT);
    assert!(!cfg.allows_insecure_loopback());
    assert_eq!(
        kit::encode_hex(&cfg.verifying_key),
        include_str!("../../packaging/release.pub")
            .trim()
            .to_ascii_lowercase()
    );
    let mut update = kit::VerifiedUpdate {
        version: Version::new(1, 0, 0),
        published: Some(publication_floor()),
        target: "windows-x64".into(),
        asset: ReleaseAsset {
            size: 4,
            sha256: "00".repeat(32),
            url: None,
            filename: None,
        },
    };
    for (target, suffix) in [
        ("windows-x64", ".exe"),
        ("macos-arm64", ""),
        ("linux-x64", ""),
    ] {
        update.target = target.into();
        let name = format!("BareedSetup-1.0.0-{target}{suffix}");
        if suffix.is_empty() {
            update.asset.filename = Some(name.clone());
        }
        assert_eq!(
            cfg.resolve_download_url(&update).unwrap(),
            format!("https://github.com/Hamza-Labs-Core/Bareed/releases/download/v1.0.0/{name}")
        );
    }
}

#[test]
fn provider_stand_in_child() {
    if std::env::var_os("BAREED_FAKE_PROVIDER_CHILD").is_none() {
        return;
    }
    let mut sink = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut sink);
}

#[test]
fn install_stops_provider_children_and_allows_cancelling_peer_wait() {
    if !in_own_process(
        "update::tests::install_stops_provider_children_and_allows_cancelling_peer_wait",
    ) {
        return;
    }
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    ui.on_cancel_update(|| {
        cancel_install();
    });

    let key = SigningKey::from_bytes(&[0x44; 32]);
    let payload = b"bareed-0.6.94-provider-hang-regression-payload".to_vec();
    let expected_sha = format!("{:x}", Sha256::digest(&payload));
    let body = json!({
        "published": publication_floor().saturating_add(120),
        "version": "99.0.2",
        "assets": {
            (TARGET): {
                "size": payload.len(),
                "sha256": expected_sha,
            }
        }
    })
    .to_string();
    let sig: String = key
        .sign(body.as_bytes())
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let feed_bytes = serde_json::to_vec(&json!({"body": body, "signature": sig})).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let payload_clone = payload.clone();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut sock, head) = request(&listener);
            let req_line = head.lines().next().unwrap();
            let body_out: &[u8] = if req_line.contains("/release.json") {
                &feed_bytes
            } else {
                &payload_clone
            };
            write!(
                sock,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v99-2\"\r\nConnection: close\r\n\r\n",
                body_out.len()
            )
            .unwrap();
            let _ = sock.write_all(body_out);
        }
    });

    let cache = tempfile::tempdir().unwrap();
    let cfg = local_config(cache.path(), &format!("http://{addr}"), &key);
    fs::create_dir_all(&cfg.install_dir).unwrap();
    let current_exe = std::env::current_exe().unwrap();
    let installed_exe = cfg
        .install_dir
        .join(current_exe.file_name().expect("test binary filename"));
    // Always copy (never hard-link): on macOS/XNU, hard-linking the running test
    // binary into `install_dir` shares its kernel vnode, so `execve` on the link
    // updates the vnode's cached path (`proc_pidpath`) for the outer parent test
    // runner too and makes `wait_for_unregistered` treat the parent runner as an
    // unregistered process inside `install_dir`.
    fs::copy(&current_exe, &installed_exe).unwrap();

    let spawn_stand_in = || {
        kit::command_without_console(&installed_exe)
            .args([
                "update::tests::provider_stand_in_child",
                "--exact",
                "--nocapture",
            ])
            .env("BAREED_FAKE_PROVIDER_CHILD", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };

    let host = Host {
        ui: ui.as_weak(),
        preparation: RefCell::default(),
        installing: Cell::new(false),
    };
    let controller = UpdateController::new(cfg, true, InstallMode::Supervised, host).unwrap();
    CONTROLLER.set(Rc::downgrade(&controller));
    controller.check();
    assert!(settles(|| {
        controller.poll();
        !ui.get_update_busy()
    }));
    assert_eq!(ui.get_available(), "99.0.2");
    finish_server(server);

    // 1. A `--provider` helper running from `install_dir` must be stopped as soon
    //    as `install_now` begins, before `wait_for_unregistered` blocks `Host::prepare`.
    let mut provider_child = spawn_stand_in();
    let provider_stdin = provider_child.stdin.take();
    let watcher = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !crate::updating() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(provider_stdin);
        let _ = provider_child.kill();
        let _ = provider_child.wait();
    });

    install_now(&ui);
    assert!(ui.get_restarting());
    assert!(
        settles(|| {
            controller.poll();
            !ui.get_restarting() && !ui.get_update_busy()
        }),
        "install_now hung behind --provider child in install_dir"
    );
    watcher.join().unwrap();
    assert!(ui.get_update_blocked());
    assert!(!crate::updating());

    // 2. When a genuinely separate unregistered process runs from `install_dir`,
    //    the UI exposes `update_can_cancel` and cancelling unblocks the window
    //    and resets `UPDATING` cleanly.
    ui.set_update_blocked(false);
    NOTICE.set(None);
    let mut foreign_child = spawn_stand_in();
    let foreign_stdin = foreign_child.stdin.take();

    install_now(&ui);
    assert!(ui.get_restarting());
    assert!(crate::updating());
    assert!(
        settles(|| {
            controller.poll();
            ui.get_update_can_cancel()
        }),
        "update_can_cancel never became true while waiting on unregistered peer"
    );
    ui.invoke_cancel_update();
    assert!(
        settles(|| {
            controller.poll();
            !ui.get_restarting() && !ui.get_update_busy() && !ui.get_update_can_cancel()
        }),
        "cancel_update did not release restarting state"
    );
    assert!(!crate::updating());
    assert_eq!(ui.get_available(), "99.0.2");

    drop(foreign_stdin);
    let _ = foreign_child.kill();
    let _ = foreign_child.wait();
}
