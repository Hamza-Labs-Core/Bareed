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
    Failed(String),
}

thread_local! {
    static LAST_STATUS: RefCell<StatusState> = const { RefCell::new(StatusState::Idle) };
}

pub fn format_status(state: &StatusState) -> String {
    match state {
        StatusState::Idle => String::new(),
        StatusState::Checking => crate::i18n::tr("Checking for updates...").to_owned(),
        StatusState::Downloading => crate::i18n::tr("Downloading and verifying setup...").to_owned(),
        StatusState::Latest => crate::i18n::tr("You have the latest version.").to_owned(),
        StatusState::Available(v) => crate::i18n::tr1("Bareed {} is available.", v),
        StatusState::Closing => crate::i18n::tr("Closing Bareed to finish the update...").to_owned(),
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
fn download(expected: &str, cache: PathBuf) -> Result<()> {
    let release = check()?.ok_or(crate::i18n::tr("Release withdrawn. Check again."))?;
    if expected != release.version.to_string() {
        return Err(crate::i18n::tr("Available version changed. Check again.").into());
    }
    let url=format!("https://github.com/Hamza-Labs-Core/Bareed/releases/download/v{expected}/BareedSetup-{expected}-{TARGET}{}",std::env::consts::EXE_SUFFIX);
    let path = stage(get(&url, 180)?, &release.asset, &cache)?;
    // Not from Bareed's own folder, which setup has to move.
    Command::new(&*path).arg("--update").current_dir(&cache).spawn()?;
    // A running Windows image cannot be unlinked until setup exits.
    #[cfg(windows)]
    {
        let _ = path.keep();
    }
    Ok(())
}
pub fn bind(ui: &Desktop, installed: bool, profile: PathBuf) {
    ui.set_release_version(CURRENT.into());
    let cache = profile.join("updates");
    #[cfg(windows)]
    if installed {
        let cache = cache.clone();
        std::thread::spawn(move || {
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
        });
    }
    let weak = ui.as_weak();
    ui.on_update(move |install| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_update_busy() || !ui.get_form().is_empty() {
            return;
        }
        ui.set_update_confirm(false);
        let expected = ui.get_available().to_string();
        let weak = weak.clone();
        let cache = cache.clone();
        ui.set_update_busy(true);
        set_status_state(
            &ui,
            if install {
                StatusState::Downloading
            } else {
                StatusState::Checking
            },
        );
        std::thread::spawn(move || {
            let result = if install {
                download(&expected, cache).map(|_| None)
            } else {
                check()
            }
            .map_err(|e| e.to_string());
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_update_busy(false);
                let state = match result {
                    Err(e) => {
                        ui.set_available("".into());
                        StatusState::Failed(e)
                    }
                    Ok(Some(u)) => {
                        ui.set_available(u.version.to_string().into());
                        StatusState::Available(u.version.to_string())
                    }
                    Ok(None) if install => {
                        ui.set_available("".into());
                        StatusState::Closing
                    }
                    Ok(None) => {
                        ui.set_available("".into());
                        StatusState::Latest
                    }
                };
                set_status_state(&ui, state);
            });
        });
    });
    if installed {
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_secs(5), move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_update(false)
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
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
        let asset = verify_at(&data, "0.3.0").unwrap().unwrap().asset;
        let dir = tempfile::tempdir().unwrap();
        for invalid in ["tes", "fake", "test!"] {
            assert!(stage(invalid.as_bytes(), &asset, dir.path()).is_err());
        }
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        assert!(stage(&b"test"[..], &asset, dir.path()).is_ok());
    }
}
