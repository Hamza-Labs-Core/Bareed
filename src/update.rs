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

fn get(url: &str, seconds: u64) -> Result<impl Read> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(!cfg!(test) || !url.starts_with("http://127.0.0.1:"))
        .timeout_global(Some(Duration::from_secs(seconds)))
        .build()
        .into();
    Ok(agent.get(url).call()?.into_body().into_reader())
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

// Keep the event loop painting until the last reader releases RocksDB.
// After teardown a failed launch reopens the installed app with the reason.
fn finish(
    ui: &Desktop,
    ready: Ready,
    store: std::sync::Arc<crate::store::Store>,
    started: std::time::Instant,
) {
    let weak = ui.as_weak();
    let lang = crate::i18n::current_lang().code();
    let theme = if ui.get_dark() { "Dark" } else { "Light" };
    std::thread::spawn(move || {
        let result = (|| -> Result<()> {
            while std::sync::Arc::strong_count(&store) != 1 {
                if started.elapsed() > Duration::from_secs(30) {
                    return Err(crate::i18n::tr1(
                        "Waiting for {} background tasks",
                        &(std::sync::Arc::strong_count(&store) - 1),
                    )
                    .into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let store = std::sync::Arc::try_unwrap(store)
                .map_err(|_| crate::i18n::tr("Mailbox still in use"))?;
            store.sync_for_update()?;
            drop(store);
            ready.spawn(|cmd| {
                cmd.arg(lang).arg(theme);
            })?;
            Ok(())
        })()
        .map_err(|e| e.to_string());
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
            let Some(store) = crate::DB.with(|d| d.borrow_mut().take()) else {
                blocked(ui, StatusState::Blocked);
                return;
            };
            if let Some(clock) = crate::CLOCK.with(|c| c.borrow_mut().take()) {
                clock.stop();
            }
            crate::STATE.with(|s| s.borrow_mut().take());
            crate::QUEUES.with(|q| q.borrow_mut().take());
            finish(ui, ready, store, started);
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

pub fn bind(ui: &Desktop, installed: bool, profile: PathBuf, failed: bool) {
    ui.set_release_version(CURRENT.into());
    ui.set_updates_enabled(installed);
    if !installed {
        return;
    }
    let cache = profile.join("updates");
    let weak = ui.as_weak();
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
        ui.set_update_busy(true);
        ui.set_available("".into());
        set_status_state(&ui, StatusState::Checking);
        let weak = weak.clone();
        let cache = cache.clone();
        std::thread::spawn(move || {
            #[cfg(windows)]
            if installed {
                clean(&cache);
            }
            let result = (|| -> Result<Option<Ready>> {
                let Some(release) = check_from(CURRENT, &cache)? else {
                    return Ok(None);
                };
                let _ = weak
                    .upgrade_in_event_loop(|ui| set_status_state(&ui, StatusState::Downloading));
                download(release, cache).map(Some)
            })()
            .map_err(|e| e.to_string());
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_update_busy(false);
                let state = match result {
                    Err(e) => StatusState::Failed(e),
                    Ok(Some(ready)) => {
                        let version = ready.version.clone();
                        STAGED.with(|s| *s.borrow_mut() = Some(ready));
                        ui.set_available(version.clone().into());
                        StatusState::Available(version)
                    }
                    Ok(None) => StatusState::Latest,
                };
                set_status_state(&ui, state);
            });
        });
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
    } else if installed {
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_secs(5), move || {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.get_available().is_empty()) {
                ui.invoke_update(false)
            }
        });
    }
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
