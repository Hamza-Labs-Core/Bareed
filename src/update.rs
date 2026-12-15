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
        StatusState::Blocked => crate::i18n::tr("Finish saving before updating.").to_owned(),
        StatusState::RelaunchFailed => {
            crate::i18n::tr("Setup failed. Check for updates to retry.").to_owned()
        }
        StatusState::Closing => {
            crate::i18n::tr("Closing Bareed to finish the update...").to_owned()
        }
        StatusState::Failed(e) => crate::i18n::tr1("Update failed. {}", e),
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
fn verify(data: &[u8], key: &VerifyingKey, current: &str) -> Result<Option<Update>> {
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
    Ok((version > Version::parse(current)?).then_some(Update { version, asset }))
}
fn get(url: &str, seconds: u64) -> Result<impl Read> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(seconds)))
        .build()
        .into();
    Ok(agent.get(url).call()?.into_body().into_reader())
}
fn check() -> Result<Option<Update>> {
    let mut data = vec![];
    get(FEED, 15)?.take(65537).read_to_end(&mut data)?;
    if data.len() > 65536 {
        return Err(crate::i18n::tr("Release information too large").into());
    }
    verify(
        &data,
        &VerifyingKey::from_bytes(&bytes(include_str!("../packaging/release.pub").trim())?)?,
        CURRENT,
    )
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

fn matching_release(expected: &str, release: Option<Update>) -> Result<Update> {
    let release = release.ok_or(crate::i18n::tr("Release withdrawn. Check again."))?;
    if expected != release.version.to_string() {
        return Err(crate::i18n::tr("Available version changed. Check again.").into());
    }
    Ok(release)
}

fn download(expected: String, cache: PathBuf) -> Result<Ready> {
    let release = matching_release(&expected, check()?)?;
    let url=format!("https://github.com/Hamza-Labs-Core/Bareed/releases/download/v{expected}/BareedSetup-{expected}-{TARGET}{}",std::env::consts::EXE_SUFFIX);
    let path = stage(get(&url, 180)?, &release.asset, &cache)?;
    Ok(Ready {
        version: expected,
        path,
        asset: release.asset,
    })
}

impl Ready {
    fn launch(self) -> Result<()> {
        // Never execute a mutable cache entry on trust. Keep a Windows
        // read lock through CreateProcess, including the final digest check.
        let mut options = fs::File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
        }
        let mut file = options.open(&self.path)?;
        let mut digest = Sha256::new();
        if std::io::copy(&mut (&mut file).take(self.asset.size + 1), &mut digest)?
            != self.asset.size
            || format!("{:x}", digest.finalize()) != self.asset.sha256
        {
            return Err(crate::i18n::tr("Installer verification failed").into());
        }
        Command::new(&*self.path)
            .arg("--update")
            .current_dir(self.path.parent().unwrap())
            .spawn()?;
        #[cfg(windows)]
        let _ = self.path.keep();
        Ok(())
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
            let Some(ready) = STAGED.with(|s| s.borrow_mut().take()) else {
                return;
            };
            match ready.launch() {
                Ok(()) => {
                    let _ = slint::quit_event_loop();
                }
                Err(e) => {
                    ui.set_available("".into());
                    ui.set_update_busy(false);
                    ui.set_update_blocked(true);
                    set_status_state(ui, StatusState::Failed(e.to_string()));
                }
            }
        }
        BeforeRestart::Block => {
            ui.set_update_busy(false);
            ui.set_update_blocked(true);
            set_status_state(ui, StatusState::Blocked);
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
                let Some(release) = check()? else {
                    return Ok(None);
                };
                let _ = weak
                    .upgrade_in_event_loop(|ui| set_status_state(&ui, StatusState::Downloading));
                download(release.version.to_string(), cache).map(Some)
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
        set_status_state(ui, StatusState::RelaunchFailed);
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
            let body=json!({"version":"0.4.0","assets":{(target):{"size":4,"sha256":format!("{:x}",Sha256::digest(b"test"))}}}).to_string();
            let signature: String = key
                .sign(body.as_bytes())
                .to_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            serde_json::to_vec(&json!({"body":body,"signature":signature})).unwrap()
        };
        let data = sign(TARGET);
        let verify_at = |d: &[u8], v: &str| verify(d, &key.verifying_key(), v);
        assert!(verify_at(&data, "0.4.0").unwrap().is_none());
        assert!(verify_at(&data, "1.0.0").unwrap().is_none());
        assert!(verify_at(&sign("other"), "0.3.0").is_err());
        let tampered = String::from_utf8(data.clone())
            .unwrap()
            .replace("0.4.0", "0.5.0");
        assert!(verify_at(tampered.as_bytes(), "0.3.0").is_err());
        assert!(matching_release("0.5.0", verify_at(&data, "0.3.0").unwrap()).is_err());
        let asset = verify_at(&data, "0.3.0").unwrap().unwrap().asset;
        let dir = tempfile::tempdir().unwrap();
        for invalid in ["tes", "fake", "test!"] {
            assert!(stage(invalid.as_bytes(), &asset, dir.path()).is_err());
        }
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        assert!(stage(&b"test"[..], &asset, dir.path()).is_ok());
    }
}
