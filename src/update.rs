use crate::{Desktop, Result};
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::Command,
    time::Duration,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StatusState {
    #[default]
    Idle,
    Checking,
    Downloading,
    Latest,
    Available(String),
    Closing,
    Blocked,
    Waiting(usize),
    RelaunchFailed,
    Failed(String),
}

thread_local! {
    static LAST_STATUS: RefCell<StatusState> = const { RefCell::new(StatusState::Idle) };
}

pub fn format_status(state: &StatusState) -> String {
    match state {
        StatusState::Idle => String::new(),
        StatusState::Checking => crate::i18n::tr("Checking for updates...").to_owned(),
        StatusState::Downloading => {
            crate::i18n::tr("Downloading and verifying setup...").to_owned()
        }
        StatusState::Latest => crate::i18n::tr("You have the latest version.").to_owned(),
        StatusState::Available(v) => crate::i18n::tr1("Bareed {} is available.", v),
        StatusState::Waiting(n) => crate::i18n::tr1("Waiting for {} background tasks", n),
        StatusState::Blocked => crate::i18n::tr("Finish saving before updating.").to_owned(),
        StatusState::RelaunchFailed => {
            crate::i18n::tr("Setup failed. Check for updates to retry.").to_owned()
        }
        StatusState::Closing => {
            crate::i18n::tr("Closing Bareed to finish the update...").to_owned()
        }
        StatusState::Failed(e) => crate::i18n::tr1("Update failed. {}", &crate::i18n::tr_str(e)),
    }
}

fn set_status_state(ui: &Desktop, state: StatusState) {
    let text = format_status(&state);
    LAST_STATUS.with(|s| *s.borrow_mut() = state);
    ui.set_update_status(text.into());
}

/// Re-renders `update-status` in the active UI language after a live language switch.
pub fn refresh_status(ui: &Desktop) {
    let text = LAST_STATUS.with(|s| format_status(&s.borrow()));
    ui.set_update_status(text.into());
}

/// Signed in CI with packaging/release.pub's key. Bareed 0.5.2 and earlier read
/// update.json instead, which points them at a release whose setup upgrades them.
const FEED: &str = "https://bareed.hamzalabs.dev/release.json";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
#[cfg(all(windows, target_arch = "x86_64"))]
const TARGET: &str = "windows-x64";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const TARGET: &str = "linux-x64";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const TARGET: &str = "macos-arm64";
#[cfg(not(any(
    all(windows, target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
)))]
const TARGET: &str = "unsupported";

#[derive(Deserialize)]
struct Envelope {
    body: String,
    signature: String,
}
#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    published: Option<u64>,
    version: String,
    assets: HashMap<String, Asset>,
}
#[derive(Deserialize)]
struct Asset {
    size: u64,
    sha256: String,
}
struct Update {
    version: Version,
    asset: Asset,
}
fn bytes<const N: usize>(s: &str) -> Result<[u8; N]> {
    if s.len() != 2 * N || !s.is_ascii() {
        return Err(crate::i18n::tr("Malformed release signature").into());
    }
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)?;
    }
    Ok(out)
}
fn publication_floor() -> u64 {
    env!("BAREED_RELEASE_FLOOR").parse().expect("build timestamp")
}

fn remember_release(cache: &std::path::Path, version: &Version, published: u64) -> Result<()> {
    if published < publication_floor() {
        return Err(crate::i18n::tr("Outdated release information").into());
    }
    crate::security::directory(cache)?;
    let path = cache.join("release-watermark");
    let lock = cache.join("release.lock");
    let mut options = fs::File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    crate::security::nofollow(&mut options, &lock)?;
    let lock = options.open(lock)?;
    crate::security::private_file(&lock)?;
    lock.lock()?;
    if crate::security::plain(&path, false)? {
        let mut options = fs::File::options();
        options.read(true);
        crate::security::nofollow(&mut options, &path)?;
        let file = options.open(&path)?;
        crate::security::private_file(&file)?;
        let (last, time): (String, u64) = serde_json::from_reader(file.take(512))?;
        // Verification precedes download. Retrying the same signed release
        // must remain possible after a failed transfer or an app restart.
        if published == time && last == version.to_string() {
            return Ok(());
        }
        if published <= time {
            return Err(crate::i18n::tr("Outdated release information").into());
        }
    }
    let mut out = tempfile::NamedTempFile::new_in(cache)?;
    serde_json::to_writer(&mut out, &(version.to_string(), published))?;
    out.as_file().sync_all()?;
    out.persist(path)?;
    Ok(())
}

fn verify(data: &[u8], key: &VerifyingKey, current: &str, cache: &std::path::Path) -> Result<Option<Update>> {
    let envelope: Envelope = serde_json::from_slice(data)?;
    key.verify_strict(
        envelope.body.as_bytes(),
        &Signature::from_bytes(&bytes(&envelope.signature)?),
    )
    .map_err(|_| crate::i18n::tr("Release signature rejected"))?;
    let mut manifest: Manifest = serde_json::from_str(&envelope.body)?;
    let version = Version::parse(&manifest.version)?;
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Err(crate::i18n::tr("Invalid release version").into());
    }
    let asset = manifest
        .assets
        .remove(TARGET)
        .ok_or(crate::i18n::tr("No build for this platform"))?;
    bytes::<32>(&asset.sha256)?;
    if !(1..=100 * 1024 * 1024).contains(&asset.size) {
        return Err(crate::i18n::tr("Invalid installer size").into());
    }
    let current = Version::parse(current)?;
    let published = manifest.published.filter(|t| *t > 0)
        .ok_or(crate::i18n::tr("Missing release publication time"))?;
    remember_release(cache, &version, published)?;
    Ok((version > current).then_some(Update { version, asset }))
}
#[cfg(test)]
thread_local! {
    static TEST_SOURCE: RefCell<Option<(String,VerifyingKey)>> = const { RefCell::new(None) };
}

/// A request that failed on the way to the server, not because of its answer.
#[derive(Debug)]
struct Offline(String);
impl std::fmt::Display for Offline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Offline {}

/// Marks connection losses while reading, so they differ from disk errors.
struct Network<R>(R);
impl<R: Read> Read for Network<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf).map_err(|e| match e.kind() {
            std::io::ErrorKind::Interrupted => e,
            kind => std::io::Error::new(kind, Offline(e.to_string())),
        })
    }
}

/// Why a check failed, and whether the network was the reason.
struct Failure {
    reason: String,
    offline: bool,
}
impl From<Box<dyn std::error::Error>> for Failure {
    fn from(e: Box<dyn std::error::Error>) -> Self {
        let inner = e.downcast_ref::<std::io::Error>().and_then(|e| e.get_ref());
        Failure { offline: inner.is_some_and(|e| e.is::<Offline>()), reason: e.to_string() }
    }
}

fn get(url: &str, seconds: u64) -> Result<impl Read> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(!cfg!(test) || !url.starts_with("http://127.0.0.1:"))
        .timeout_global(Some(Duration::from_secs(seconds)))
        .build()
        .into();
    let response = agent.get(url).call().map_err(|e| -> Box<dyn std::error::Error> {
        match e {
            ureq::Error::Io(_)
            | ureq::Error::Timeout(_)
            | ureq::Error::HostNotFound
            | ureq::Error::ConnectionFailed => std::io::Error::other(Offline(e.to_string())).into(),
            e => e.into(),
        }
    })?;
    Ok(Network(response.into_body().into_reader()))
}
fn check_from(current: &str, cache: &std::path::Path) -> Result<Option<Update>> {
    let mut data = vec![];
    let source = (
        FEED.to_owned(),
        VerifyingKey::from_bytes(&bytes(include_str!("../packaging/release.pub").trim())?)?,
    );
    #[cfg(test)]
    let source = TEST_SOURCE
        .with(|v| {
            v.borrow()
                .as_ref()
                .map(|(url, key)| (format!("{url}/release.json"), *key))
        })
        .unwrap_or(source);
    get(&source.0, 15)?.take(65537).read_to_end(&mut data)?;
    if data.len() > 65536 {
        return Err(crate::i18n::tr("Release information too large").into());
    }
    verify(&data, &source.1, current, cache)
}
fn stage(reader: impl Read, asset: &Asset, folder: &std::path::Path) -> Result<tempfile::TempPath> {
    crate::security::directory(folder)?;
    let mut file = tempfile::Builder::new()
        .prefix("BareedSetup-")
        .suffix(std::env::consts::EXE_SUFFIX)
        .tempfile_in(folder)?;
    let mut digest = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut input = reader.take(asset.size + 1);
    let mut count = 0;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        digest.update(&buf[..n]);
        file.write_all(&buf[..n])?;
    }
    if count != asset.size || format!("{:x}", digest.finalize()) != asset.sha256 {
        return Err(crate::i18n::tr("Installer verification failed").into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    file.as_file().sync_all()?;
    Ok(file.into_temp_path())
}
struct Ready {
    version: String,
    path: tempfile::TempPath,
    asset: Asset,
}

fn download(release: Update, cache: PathBuf) -> Result<Ready> {
    let expected = release.version.to_string();
    let url=format!("https://github.com/Hamza-Labs-Core/Bareed/releases/download/v{expected}/BareedSetup-{expected}-{TARGET}{}",std::env::consts::EXE_SUFFIX);
    #[cfg(test)]
    let url = TEST_SOURCE
        .with(|v| v.borrow().as_ref().map(|(base, _)| format!("{base}/setup")))
        .unwrap_or(url);
    let path = stage(get(&url, 180)?, &release.asset, &cache)?;
    Ok(Ready {
        version: expected,
        path,
        asset: release.asset,
    })
}

impl Ready {
    fn with_verified<T>(&self, run: impl FnOnce(&std::path::Path) -> Result<T>) -> Result<T> {
        let cache = self
            .path
            .parent()
            .ok_or(crate::i18n::tr("Missing update directory"))?;
        if !crate::security::plain(cache, true)? {
            return Err(crate::i18n::tr("Missing update directory").into());
        }
        #[cfg(windows)]
        let (_directory, mut file, exe) = crate::install_paths::open_image(&self.path)
            .map_err(|e| crate::i18n::tr_str(&e.to_string()))?;
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::File::options().read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&self.path)?
        };
        #[cfg(target_os = "macos")]
        let mut file = file;
        crate::security::private_file(&file)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if file.metadata()?.mode() & 0o7777 != 0o700 {
                return Err(crate::i18n::tr("Unsafe installer permissions").into());
            }
        }
        #[cfg(target_os = "linux")]
        let mut file = {
            use std::{io::Seek, os::fd::{AsRawFd, FromRawFd}};
            // Seal the copy before hashing so even an already-open writer
            // to the staged file cannot affect the image passed to exec.
            let fd = unsafe { libc::memfd_create(c"BareedSetup".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
            if fd < 0 { return Err(std::io::Error::last_os_error().into()); }
            let mut image = unsafe { fs::File::from_raw_fd(fd) };
            std::io::copy(&mut file.take(self.asset.size + 1), &mut image)?;
            let seals = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
            if unsafe { libc::fcntl(image.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            image.rewind()?;
            image
        };
        #[cfg(target_os = "linux")]
        let exe = {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
        };
        #[cfg(target_os = "macos")]
        // macOS lacks sealed memfd execution. A new 0700 directory limits
        // exposure, but a same-uid writer could still race hash and exec.
        let private = tempfile::Builder::new()
            .prefix("BareedSetup-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()?;
        #[cfg(target_os = "macos")]
        let exe = {
            use std::os::unix::fs::OpenOptionsExt;
            let path = private.path().join("BareedSetup");
            let mut copy = fs::File::options()
                .create_new(true)
                .write(true)
                .mode(0o700)
                .open(&path)?;
            std::io::copy(&mut (&mut file).take(self.asset.size + 1), &mut copy)?;
            drop(copy);
            file = fs::File::open(&path)?;
            path
        };
        let mut digest = Sha256::new();
        if std::io::copy(&mut (&mut file).take(self.asset.size + 1), &mut digest)?
            != self.asset.size
            || format!("{:x}", digest.finalize()) != self.asset.sha256
        {
            return Err(crate::i18n::tr("Installer verification failed").into());
        }
        let result = run(&exe);
        #[cfg(target_os = "macos")]
        if result.is_ok() {
            // The supervisor needs its image until the worker starts.
            let _ = private.keep();
        }
        result
    }

    fn spawn(self, configure: impl FnOnce(&mut Command)) -> Result<std::process::Child> {
        let child = self.with_verified(|exe| {
            let mut cmd = Command::new(exe);
            cmd.arg("--update").current_dir(std::env::temp_dir());
            configure(&mut cmd);
            cmd.arg(format!("{}:{}", self.asset.sha256, self.asset.size));
            Ok(cmd.spawn()?)
        })?;
        #[cfg(windows)]
        let _ = self.path.keep();
        Ok(child)
    }
}

#[derive(Debug, PartialEq)]
enum BeforeRestart {
    Wait,
    SaveDraft,
    Launch,
    Block,
}

fn before_restart(form: &str, busy: bool, pending: bool, saving: bool) -> BeforeRestart {
    match (form, busy, pending, saving) {
        (_, _, true, _) | (_, true, _, true) => BeforeRestart::Wait,
        (_, true, _, false) => BeforeRestart::Block,
        ("", _, _, _) => BeforeRestart::Launch,
        ("New message", _, _, false) => BeforeRestart::SaveDraft,
        _ => BeforeRestart::Block,
    }
}

thread_local! { static STAGED: RefCell<Option<Ready>> = const { RefCell::new(None) }; }

fn blocked(ui: &Desktop, state: StatusState) {
    crate::UPDATING.store(false, std::sync::atomic::Ordering::Release);
    ui.set_update_busy(false);
    ui.set_update_blocked(true);
    set_status_state(ui, state);
}

/// How long the stopped background parts get to let go of the mailbox.
const RELEASE_WAIT: Duration = Duration::from_secs(30);

/// Waits, at most `wait`, until `store` is the last handle on the mailbox
/// and takes it. Otherwise names the parts still using it.
fn release(
    mut store: std::sync::Arc<crate::store::Store>,
    wait: Duration,
) -> std::result::Result<crate::store::Store, String> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        // Once this succeeds no background part can open the store again.
        store = match std::sync::Arc::try_unwrap(store) {
            Ok(store) => return Ok(store),
            Err(store) => store,
        };
        if std::time::Instant::now() >= deadline {
            let handles = std::sync::Arc::strong_count(&store) - 1;
            return Err(crate::holders::waiting_reason(
                &store.holders.live(),
                handles,
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Closes the mailbox once the background parts let go of it, makes its
/// writes durable and starts setup.
fn close_and_launch(
    store: std::sync::Arc<crate::store::Store>,
    wait: Duration,
    launch: impl FnOnce() -> Result<()>,
) -> std::result::Result<(), String> {
    let store = release(store, wait)?;
    store.sync_for_update().map_err(|e| e.to_string())?;
    drop(store);
    launch().map_err(|e| e.to_string())
}

// Keep the event loop painting until the last reader releases RocksDB.
// After teardown a failed launch reopens the installed app with the reason.
fn finish(ui: &Desktop, ready: Ready, store: std::sync::Arc<crate::store::Store>) {
    let weak = ui.as_weak();
    let lang = crate::i18n::current_lang().code();
    let theme = if ui.get_dark() { "Dark" } else { "Light" };
    std::thread::spawn(move || {
        let result = close_and_launch(store, RELEASE_WAIT, || {
            ready.spawn(|cmd| {
                cmd.arg(lang).arg(theme);
            })?;
            Ok(())
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if let Err(reason) = result {
                if let Ok(dir) = crate::install_paths::destination() {
                    let _ = crate::install_paths::write_failure(&dir, &reason);
                }
                if std::env::current_exe()
                    .and_then(|exe| {
                        Command::new(exe)
                            .arg(crate::install_paths::UPDATE_FAILED)
                            .spawn()
                    })
                    .is_err()
                {
                    ui.set_available("".into());
                    ui.set_profile_loaded(false);
                    ui.set_profile_error(reason.clone().into());
                    blocked(&ui, StatusState::Failed(reason));
                    return;
                }
            }
            let _ = slint::quit_event_loop();
        });
    });
}

fn restart(ui: &Desktop, saving: bool, failures: usize, started: std::time::Instant) {
    let pending = crate::pending_writes();
    // Never strand the app behind a slow network job, or close over a
    // failed write. A retry always requires a new click.
    let action = if crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire) != failures
        || started.elapsed() > Duration::from_secs(30)
    {
        BeforeRestart::Block
    } else {
        before_restart(
            &ui.get_form(),
            ui.get_busy() || ui.get_cat_manage_open(),
            pending,
            saving,
        )
    };
    match action {
        BeforeRestart::Launch => {
            if crate::DB.with(|d| d.borrow().is_none()) {
                blocked(ui, StatusState::Blocked);
                return;
            }
            let Some(ready) = STAGED.with(|s| s.borrow_mut().take()) else {
                crate::UPDATING.store(false, std::sync::atomic::Ordering::Release);
                ui.set_update_busy(false);
                return;
            };
            // Every background part stops and lets go of the mailbox, so
            // it can close before setup replaces Bareed.
            let Some(store) = crate::stop_background() else {
                blocked(ui, StatusState::Blocked);
                return;
            };
            finish(ui, ready, store);
        }
        BeforeRestart::Block => {
            let count = crate::PENDING.load(std::sync::atomic::Ordering::Acquire);
            blocked(
                ui,
                if count > 0 {
                    StatusState::Waiting(count)
                } else {
                    StatusState::Blocked
                },
            );
        }
        BeforeRestart::Wait | BeforeRestart::SaveDraft => {
            if action == BeforeRestart::SaveDraft {
                ui.invoke_submit("Save draft".into());
            }
            let weak = ui.as_weak();
            slint::Timer::single_shot(Duration::from_millis(60), move || {
                if let Some(ui) = weak.upgrade() {
                    restart(
                        &ui,
                        saving || action == BeforeRestart::SaveDraft,
                        failures,
                        started,
                    );
                }
            });
        }
    }
}

/// Like Office, a running Bareed keeps checking: every 4 hours, give or take
/// up to 15 minutes so clients spread their requests to the feed.
const RECHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const RECHECK_JITTER: Duration = Duration::from_secs(15 * 60);
/// No background check starts within 30 minutes of the last check, except to
/// retry one the network failed.
const RECHECK_FLOOR: Duration = Duration::from_secs(30 * 60);
/// How often to look whether a check is due. A timer alone would be late
/// after sleep, which timers do not count on macOS and Linux.
const RECHECK_TICK: Duration = Duration::from_secs(60);
/// Retries after a network failure: 1, 2, 4, 8 and 16 minutes, then every 30.
const RETRY_FIRST: Duration = Duration::from_secs(60);
const RETRY_LONGEST: Duration = Duration::from_secs(30 * 60);

/// Time since some fixed moment, counting time asleep. `Instant` stops during
/// sleep on macOS and Linux; on Windows it does not.
fn clock() -> Duration {
    #[cfg(windows)]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }
    #[cfg(unix)]
    {
        #[cfg(target_os = "linux")]
        const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
        // Unlike on Linux, this one keeps counting while a Mac sleeps.
        #[cfg(not(target_os = "linux"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::clock_gettime(CLOCK, &mut time) };
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }
}

/// What the UI says about the updater when a background check is due.
#[derive(Clone, Copy, Debug, Default)]
struct Gate {
    installed: bool,
    staged: bool,
    busy: bool,
    blocked: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Skip {
    NotInstalled,
    Staged,
    Busy,
    Blocked,
    TooSoon,
}

/// Decides when a background check is due and whether it may start. The
/// clock is passed in.
#[derive(Default)]
struct Recheck {
    last: Option<Duration>,
    next: Option<Duration>,
    /// Checks the network failed since the last one that got an answer.
    failures: u32,
    /// The last look at the clock.
    seen: Option<Duration>,
}

impl Recheck {
    /// Whether the next check is due. Called every RECHECK_TICK; a much
    /// longer gap means the computer slept, so a retry no longer waits.
    fn due(&mut self, now: Duration) -> bool {
        let woke = self.seen.is_some_and(|seen| now.saturating_sub(seen) > RECHECK_TICK * 3);
        self.seen = Some(now);
        if woke && self.failures > 0 {
            self.failures = 1;
            self.next = Some(now);
        }
        self.next.is_some_and(|next| now >= next)
    }

    /// Plans the next check after one ended, or when Bareed starts.
    fn plan(&mut self, now: Duration, offline: bool, sample: u64) {
        let wait = if offline {
            self.failures = self.failures.saturating_add(1);
            retry_delay(self.failures)
        } else {
            self.failures = 0;
            recheck_delay(sample)
        };
        self.next = Some(now + wait);
    }

    fn background(&mut self, now: Duration, gate: Gate) -> std::result::Result<(), Skip> {
        if !gate.installed {
            return Err(Skip::NotInstalled);
        }
        if gate.staged {
            return Err(Skip::Staged);
        }
        if gate.busy {
            return Err(Skip::Busy);
        }
        if gate.blocked {
            return Err(Skip::Blocked);
        }
        if self.failures == 0
            && self.last.is_some_and(|last| now.saturating_sub(last) < RECHECK_FLOOR)
        {
            return Err(Skip::TooSoon);
        }
        self.last = Some(now);
        Ok(())
    }

    fn manual(&mut self, now: Duration) {
        self.last = Some(now);
    }
}

/// The wait before the next background check, from a random `sample`.
fn recheck_delay(sample: u64) -> Duration {
    let span = RECHECK_JITTER.as_secs() * 2 + 1;
    RECHECK_INTERVAL - RECHECK_JITTER + Duration::from_secs(sample % span)
}

/// The wait after `failures` checks in a row that the network failed.
fn retry_delay(failures: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(5))
        .min(RETRY_LONGEST)
}

fn random() -> u64 {
    let mut sample = [0u8; 8];
    let _ = getrandom::fill(&mut sample);
    u64::from_le_bytes(sample)
}

/// The status after a check. A failed background check keeps what was shown,
/// so only "Check for updates" reports a failure.
fn outcome(
    manual: bool,
    previous: StatusState,
    result: std::result::Result<Option<String>, String>,
) -> StatusState {
    match result {
        Err(e) if manual => StatusState::Failed(e),
        Err(_) => previous,
        Ok(Some(version)) => StatusState::Available(version),
        Ok(None) => StatusState::Latest,
    }
}

/// The check that is running. There is never more than one.
struct Check {
    /// Whether someone asked for it, at the start or while it ran.
    manual: bool,
    /// What it is doing, and the status to return to if it fails unasked.
    state: StatusState,
    previous: StatusState,
}

thread_local! {
    static RECHECK: RefCell<Recheck> = RefCell::new(Recheck::default());
    static CHECK: RefCell<Option<Check>> = const { RefCell::new(None) };
}

/// Notes that a check starts and returns true, or joins the one that is
/// already running. Only a check someone asked for shows as busy.
fn begin(ui: &Desktop, manual: bool) -> bool {
    let running = CHECK.with(|c| {
        c.borrow_mut().as_mut().map(|check| {
            check.manual |= manual;
            check.state.clone()
        })
    });
    let start = running.is_none();
    if start {
        let previous = LAST_STATUS.with(|s| s.borrow().clone());
        let check = Check { manual, state: StatusState::Checking, previous };
        CHECK.with(|c| *c.borrow_mut() = Some(check));
    }
    if manual {
        RECHECK.with(|r| r.borrow_mut().manual(clock()));
        ui.set_update_busy(true);
        ui.set_available("".into());
        set_status_state(ui, running.unwrap_or(StatusState::Checking));
    }
    start
}

fn downloading(ui: &Desktop) {
    CHECK.with(|c| {
        if let Some(check) = c.borrow_mut().as_mut() {
            check.state = StatusState::Downloading;
        }
    });
    set_status_state(ui, StatusState::Downloading);
}

fn end(ui: &Desktop, result: std::result::Result<Option<Ready>, Failure>) {
    let Some(check) = CHECK.with(|c| c.borrow_mut().take()) else { return };
    let offline = result.as_ref().is_err_and(|e| e.offline);
    RECHECK.with(|r| r.borrow_mut().plan(clock(), offline, random()));
    if check.manual {
        ui.set_update_busy(false);
    }
    let result = result.map_err(|e| e.reason).map(|ready| {
        ready.map(|ready| {
            let version = ready.version.clone();
            STAGED.with(|s| *s.borrow_mut() = Some(ready));
            ui.set_available(version.clone().into());
            version
        })
    });
    set_status_state(ui, outcome(check.manual, check.previous, result));
}

fn check(ui: &Desktop, cache: PathBuf, manual: bool) {
    if !begin(ui, manual) {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        #[cfg(windows)]
        clean(&cache);
        let result = (|| -> Result<Option<Ready>> {
            let Some(release) = check_from(CURRENT, &cache)? else {
                return Ok(None);
            };
            let _ = weak.upgrade_in_event_loop(|ui| downloading(&ui));
            download(release, cache).map(Some)
        })()
        .map_err(Failure::from);
        let _ = weak.upgrade_in_event_loop(move |ui| end(&ui, result));
    });
}

/// Starts a background check unless one would be pointless or too soon.
fn background_check(ui: &Desktop, cache: &std::path::Path) {
    let gate = Gate {
        installed: ui.get_updates_enabled(),
        staged: STAGED.with(|s| s.borrow().is_some()),
        busy: ui.get_update_busy() || CHECK.with(|c| c.borrow().is_some()),
        blocked: ui.get_update_blocked(),
    };
    if RECHECK.with(|r| r.borrow_mut().background(clock(), gate)).is_ok() {
        check(ui, cache.to_owned(), false);
    }
}

/// Keeps checking while Bareed runs. A check that is due but can't start yet
/// gets its chance at the next look.
fn schedule_recheck(weak: slint::Weak<Desktop>, cache: PathBuf) {
    slint::Timer::single_shot(RECHECK_TICK, move || {
        let Some(ui) = weak.upgrade() else { return };
        if RECHECK.with(|r| r.borrow_mut().due(clock())) {
            background_check(&ui, &cache);
        }
        schedule_recheck(weak, cache);
    });
}

pub fn bind(ui: &Desktop, installed: bool, profile: PathBuf, failed: bool) {
    ui.set_release_version(CURRENT.into());
    ui.set_updates_enabled(installed);
    if !installed {
        return;
    }
    let cache = profile.join("updates");
    let weak = ui.as_weak();
    let manual_cache = cache.clone();
    ui.on_update(move |install| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_update_busy() {
            return;
        }
        ui.set_update_blocked(false);
        if install {
            if STAGED.with(|s| s.borrow().is_none()) {
                return;
            }
            ui.set_update_busy(true);
            crate::UPDATING.store(true, std::sync::atomic::Ordering::Release);
            set_status_state(&ui, StatusState::Closing);
            restart(
                &ui,
                false,
                crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire),
                std::time::Instant::now(),
            );
            return;
        }
        check(&ui, manual_cache.clone(), true);
    });
    if failed {
        ui.set_update_blocked(true);
        let reason = crate::install_paths::destination()
            .ok()
            .and_then(|dir| crate::install_paths::take_failure(&dir));
        set_status_state(
            ui,
            reason
                .map(StatusState::Failed)
                .unwrap_or(StatusState::RelaunchFailed),
        );
    } else {
        let weak = ui.as_weak();
        let cache = cache.clone();
        slint::Timer::single_shot(Duration::from_secs(5), move || {
            if let Some(ui) = weak.upgrade() {
                background_check(&ui, &cache);
            }
        });
    }
    RECHECK.with(|r| r.borrow_mut().plan(clock(), false, random()));
    schedule_recheck(ui.as_weak(), cache);
}

#[cfg(windows)]
fn clean(cache: &std::path::Path) {
    if !matches!(crate::security::plain(&cache, true), Ok(true))
        || crate::security::directory(&cache).is_err()
    {
        return;
    }
    if let Ok(files) = fs::read_dir(cache) {
        for file in files.flatten() {
            let name = file.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("BareedSetup-")
                && name.ends_with(".exe")
                && file.file_type().is_ok_and(|t| t.is_file())
            {
                // In-use Windows executables remain locked until setup exits.
                let _ = fs::remove_file(file.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Gate {
        Gate { installed: true, ..Gate::default() }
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
        assert_eq!(recheck.background(start, ready()), Ok(()));
        let soon = start + RECHECK_FLOOR - Duration::from_secs(1);
        assert_eq!(recheck.background(soon, ready()), Err(Skip::TooSoon));
        assert_eq!(recheck.background(start + RECHECK_FLOOR, ready()), Ok(()));
        // A manual check also counts as the last check.
        let manual = start + Duration::from_secs(3 * 3600);
        recheck.manual(manual);
        let woke = manual + Duration::from_secs(60);
        assert_eq!(recheck.background(woke, ready()), Err(Skip::TooSoon));
        assert_eq!(recheck.background(manual + RECHECK_FLOOR, ready()), Ok(()));
    }

    #[test]
    fn background_checks_skip_when_pointless() {
        let now = clock();
        let cases = [
            (Gate { installed: false, ..ready() }, Skip::NotInstalled),
            (Gate { staged: true, ..ready() }, Skip::Staged),
            (Gate { busy: true, ..ready() }, Skip::Busy),
            (Gate { blocked: true, ..ready() }, Skip::Blocked),
        ];
        for (gate, skip) in cases {
            let mut recheck = Recheck::default();
            assert_eq!(recheck.background(now, gate), Err(skip));
            // A skipped check does not start the 30-minute floor.
            assert_eq!(recheck.background(now, ready()), Ok(()));
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn network_failures_retry_soon_then_back_off() {
        let mut recheck = Recheck::default();
        let mut now = clock();
        assert_eq!(recheck.background(now, ready()), Ok(()));
        for minutes in [1, 2, 4, 8, 16, 30, 30] {
            recheck.plan(now, true, 0);
            let wait = MINUTE * minutes;
            // Looks at the clock as often as the timer does.
            for passed in 0..minutes {
                assert!(!recheck.due(now + MINUTE * passed), "{minutes}: {passed}");
            }
            now += wait;
            assert!(recheck.due(now), "{minutes}");
            assert_eq!(recheck.background(now, ready()), Ok(()));
        }
        assert_eq!(retry_delay(u32::MAX), RETRY_LONGEST);
        // An answer ends the retries, and the usual wait and floor are back.
        recheck.plan(now, false, 0);
        assert!(!recheck.due(now + MINUTE));
        assert_eq!(recheck.background(now + MINUTE, ready()), Err(Skip::TooSoon));
        assert_eq!(recheck.next, Some(now + recheck_delay(0)));
    }

    #[test]
    fn waking_from_sleep_checks_at_once_when_due() {
        let start = clock();
        // Asleep past the 4 hours: the first look after waking checks.
        let mut recheck = Recheck::default();
        recheck.plan(start, false, 0);
        assert!(!recheck.due(start + MINUTE));
        assert!(recheck.due(start + MINUTE * 8 * 60));
        // A short sleep is not a reason to check by itself.
        recheck.plan(start, false, 0);
        recheck.due(start);
        assert!(!recheck.due(start + MINUTE * 30));
        // But it ends a long wait to retry, and the backoff starts over.
        for _ in 0..6 {
            recheck.plan(start, true, 0);
        }
        recheck.due(start);
        assert!(!recheck.due(start + MINUTE));
        let woke = start + MINUTE * 10;
        assert!(recheck.due(woke));
        assert_eq!(recheck.background(woke, ready()), Ok(()));
        recheck.plan(woke, true, 0);
        assert_eq!(recheck.next, Some(woke + MINUTE * 2));
    }

    #[cfg(unix)]
    #[test]
    fn the_clock_runs_and_counts_sleep() {
        let before = clock();
        std::thread::sleep(Duration::from_millis(20));
        let passed = clock() - before;
        assert!(passed >= Duration::from_millis(20) && passed < Duration::from_secs(30), "{passed:?}");
        // Since boot, sleep included, is never less than time awake.
        #[cfg(target_os = "linux")]
        const AWAKE: libc::clockid_t = libc::CLOCK_MONOTONIC;
        #[cfg(target_os = "macos")]
        const AWAKE: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        assert_eq!(unsafe { libc::clock_gettime(AWAKE, &mut time) }, 0);
        assert!(clock().as_secs() + 1 >= time.tv_sec as u64);
    }

    #[test]
    fn only_network_failures_count_as_offline() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", listener.local_addr().unwrap());
        let answer = |response: &'static str| {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                assert!(socket.read(&mut request).unwrap() > 0);
                socket.write_all(response.as_bytes()).unwrap();
            })
        };
        let fetch = || -> Result<Vec<u8>> {
            let mut data = vec![];
            get(&url, 10)?.read_to_end(&mut data)?;
            Ok(data)
        };
        let server = answer("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        assert!(!Failure::from(fetch().unwrap_err()).offline);
        server.join().unwrap();
        // Cut off in the middle of the answer.
        let server = answer("HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc");
        let cut = Failure::from(fetch().unwrap_err());
        assert!(cut.offline && !cut.reason.is_empty());
        server.join().unwrap();
        drop(listener);
        assert!(Failure::from(fetch().unwrap_err()).offline);
        // A full disk or a bad signature is not the network.
        let disk = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(!Failure::from(Box::<dyn std::error::Error>::from(disk)).offline);
        assert!(!Failure::from(Box::<dyn std::error::Error>::from("Release signature rejected")).offline);
    }

    #[test]
    fn pressing_check_joins_a_background_check() {
        let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        let temp = tempfile::tempdir().unwrap();
        bind(&ui, true, temp.path().to_owned(), false);
        let status = |state: StatusState| assert_eq!(ui.get_update_status().as_str(), format_status(&state));
        let fail = || Err(Failure { reason: "offline".into(), offline: true });
        set_status_state(&ui, StatusState::Latest);

        // In the background nothing is disabled, and a failure stays quiet.
        assert!(begin(&ui, false));
        assert!(!ui.get_update_busy());
        status(StatusState::Latest);
        assert!(!begin(&ui, false), "a second check started");
        downloading(&ui);
        assert!(!ui.get_update_busy());
        end(&ui, fail());
        status(StatusState::Latest);
        RECHECK.with(|r| assert_eq!(r.borrow().failures, 1));

        // Pressed while one runs: it shows that check's progress and result.
        assert!(begin(&ui, false));
        downloading(&ui);
        ui.invoke_update(false);
        assert!(ui.get_update_busy());
        status(StatusState::Downloading);
        assert!(CHECK.with(|c| c.borrow().as_ref().is_some_and(|c| c.manual)));
        end(&ui, fail());
        assert!(!ui.get_update_busy());
        status(StatusState::Failed("offline".into()));

        assert!(begin(&ui, false));
        ui.invoke_update(false);
        status(StatusState::Checking);
        end(&ui, Ok(None));
        assert!(!ui.get_update_busy() && CHECK.with(|c| c.borrow().is_none()));
        status(StatusState::Latest);
        RECHECK.with(|r| assert_eq!(r.borrow().failures, 0));
    }

    #[test]
    fn failed_background_check_keeps_the_last_good_state() {
        let available = StatusState::Available("9.9.9".into());
        for previous in [available.clone(), StatusState::Latest, StatusState::Idle] {
            assert_eq!(outcome(false, previous.clone(), Err("offline".into())), previous);
        }
        assert_eq!(
            outcome(true, StatusState::Latest, Err("offline".into())),
            StatusState::Failed("offline".into())
        );
        assert_eq!(outcome(false, StatusState::Latest, Ok(Some("9.9.9".into()))), available);
        assert_eq!(outcome(false, StatusState::Idle, Ok(None)), StatusState::Latest);
    }
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
    static RESTART_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[test]
    fn restart_without_workspace_preserves_verified_setup() {
        let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let asset = Asset { size: 4, sha256: format!("{:x}", Sha256::digest(b"test")) };
        let path = stage(&b"test"[..], &asset, &temp.path().join("updates")).unwrap();
        STAGED.with(|s| *s.borrow_mut() = Some(Ready { version: "1.0.0".into(), path, asset }));
        restart(&ui, false, crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire), std::time::Instant::now());
        assert!(STAGED.with(|s| s.borrow_mut().take()).is_some());
    }

    #[test]
    fn arabic_setup_errors_are_translated() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        for reason in ["Timed out waiting for Bareed to close.", "A newer version is already installed.",
            "Setup stopped unexpectedly.", "Unexpected installation directory",
            "Existing folder is not managed by Bareed Setup", "Installer payload version mismatch"] {
            assert!(!format_status(&StatusState::Failed(reason.into())).contains(reason));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sealed_setup_executes_verified_image() {
        let dir = tempfile::tempdir().unwrap();
        let data = fs::read("/bin/true").unwrap();
        let asset = Asset { size: data.len() as u64, sha256: format!("{:x}", Sha256::digest(&data)) };
        let path = stage(&data[..], &asset, &dir.path().join("updates")).unwrap();
        let ready = Ready { version: "1.0.0".into(), path, asset };
        ready.with_verified(|exe| {
            assert!(fs::OpenOptions::new().write(true).open(exe)?.set_len(0).is_err());
            assert!(Command::new(exe).status()?.success());
            Ok(())
        }).unwrap();
        assert!(ready.spawn(|_| {}).unwrap().wait().unwrap().success());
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
        let lock = fs::File::options().read(true).write(true).open(cache.join("release.lock")).unwrap();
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
        use std::net::TcpListener;
        let temp = match std::env::var_os("BAREED_TEST_ROOT") {
            Some(root) => tempfile::tempdir_in(root).unwrap(),
            None => tempfile::tempdir().unwrap(),
        };
        let setup = std::env::var_os("BAREED_TEST_SETUP");
        let payload = setup
            .as_ref()
            .map(fs::read)
            .transpose()
            .unwrap()
            .unwrap_or_else(|| b"test".to_vec());
        let key = SigningKey::from_bytes(&[24; 32]);
        let target_version = std::env::var("BAREED_TEST_VERSION").unwrap_or_else(|_| "0.6.31".into());
        let body = json!({"published":publication_floor(),"version":target_version,"assets":{(TARGET):{"size":payload.len(),"sha256":format!("{:x}",Sha256::digest(&payload))}}}).to_string();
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
            for (path, data) in [("/release.json", feed), ("/setup", payload)] {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = String::new();
                let mut reader = std::io::BufReader::new(&socket);
                while !request.ends_with("\r\n\r\n") {
                    assert!(std::io::BufRead::read_line(&mut reader, &mut request).unwrap() > 0);
                }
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
        TEST_SOURCE.with(|v| *v.borrow_mut() = Some((base, key.verifying_key())));
        let ready = download(check_from("0.6.30", &temp.path().join("updates")).unwrap().unwrap(), temp.path().join("updates")).unwrap();
        TEST_SOURCE.with(|v| *v.borrow_mut() = None);
        server.join().unwrap();
        assert_eq!(ready.version, target_version);
        if setup.is_some() {
            let root = temp.path().join("isolated");
            let installed = root.join("Local/Programs/Bareed/current");
            let old = std::env::var_os("BAREED_TEST_DESKTOP").unwrap();
            fs::create_dir_all(&installed).unwrap();
            fs::copy(old, installed.join("Bareed.exe")).unwrap();
            fs::write(installed.join(".bareed-version"), "0.6.30").unwrap();
            let mut child = ready
                .spawn(|cmd| {
                    cmd.args(["en", "Dark"]).env("LOCALAPPDATA", root.join("Local"))
                        .env("APPDATA", root.join("Roaming"));
                })
                .unwrap();
            assert!(child.wait().unwrap().success());
            assert_eq!(
                fs::read_to_string(installed.join(".bareed-version"))
                    .unwrap()
                    .trim(),
                target_version
            );
            eprintln!("Isolated install retained at {}", temp.keep().display());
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
        restart(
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
        restart(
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
        let asset = Asset {
            size: 4,
            sha256: format!("{:x}", Sha256::digest(b"test")),
        };
        let path = stage(&b"test"[..], &asset, &cache).unwrap();
        let ready = Ready {
            version: "1.0.0".into(),
            path,
            asset,
        };
        ready
            .with_verified(|exe| {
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
        let clock = crate::reminders::spawn(store.clone(), |_, _| true);
        crate::CLOCK.with(|c| *c.borrow_mut() = Some(clock));
        let (queue, jobs) = std::sync::mpsc::sync_channel(8);
        let renames = crate::rename_worker(store.clone(), weak.clone());
        crate::workers(renames, store.clone(), jobs, weak.clone(), 2);
        crate::QUEUES.with(|q| {
            *q.borrow_mut() = Some(crate::WorkQueues {
                sign_in: queue.clone(),
                local: queue.clone(),
                provider: queue.clone(),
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
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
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
                sign_in: None,
                account,
                view: u64::MAX,
                form: u64::MAX,
                request: json!({"op":"sync"}),
                category_toggle: None,
                _files: vec![],
            })
            .unwrap();
        syncing
            .recv_timeout(Duration::from_secs(20))
            .expect("the account starts syncing");
        let live = store.holders.live();
        for holder in [
            Holder::AccountSync,
            Holder::AvatarLoader,
            Holder::Autocomplete,
            Holder::MailReader,
            Holder::SenderLogos,
        ] {
            assert!(live.contains(&holder), "{holder:?} not running: {live:?}");
        }
        drop(store);

        // What the Install button and restart() do.
        crate::UPDATING.store(true, Ordering::Release);
        let store = crate::stop_background().expect("the window held the mailbox");
        let started = std::time::Instant::now();
        let mut launched = false;
        let result = close_and_launch(store, RELEASE_WAIT, || {
            launched = true;
            Ok(())
        });
        hang.store(false, Ordering::SeqCst);
        assert_eq!(result, Ok(()));
        assert!(launched, "setup starts");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the background parts stop promptly: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn restart_waits_for_draft_and_blocks_on_save_failure() {
        use BeforeRestart::*;
        assert_eq!(
            before_restart("New message", false, false, false),
            SaveDraft
        );
        assert_eq!(before_restart("New message", true, true, true), Wait);
        assert_eq!(before_restart("New message", false, false, true), Block);
        assert_eq!(before_restart("", false, true, true), Wait);
        assert_eq!(before_restart("", false, false, true), Launch);
        assert_eq!(before_restart("Event", false, false, false), Block);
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
        restart(&ui, false, failures, std::time::Instant::now());
        assert!(saved.get());
        assert_eq!(
            before_restart(&ui.get_form(), ui.get_busy(), true, true),
            BeforeRestart::Wait
        );
        ui.set_busy(false);
        restart(&ui, true, failures, std::time::Instant::now());
        assert!(ui.get_update_blocked());
        assert_eq!(ui.get_editor_body(), "Latest unsaved text");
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
        let retry = || verify(&data, &key.verifying_key(), "0.3.0", cache.path()).unwrap().unwrap();
        let first = retry();
        assert!(stage(&b"bad"[..], &first.asset, cache.path()).is_err());
        let asset = retry().asset;
        assert_eq!(asset.sha256, first.asset.sha256);
        let dir = tempfile::tempdir().unwrap();
        for invalid in ["tes", "fake", "test!"] {
            assert!(stage(invalid.as_bytes(), &asset, dir.path()).is_err());
        }
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        assert!(stage(&b"test"[..], &asset, dir.path()).is_ok());
    }
}
