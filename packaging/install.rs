use crate::{paths::*, Result, VERSION};
use flate2::read::GzDecoder;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

pub fn marker(dir: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    return dir.join("Contents/Resources/.bareed-version");
    #[cfg(not(target_os = "macos"))]
    return dir.join(".bareed-version");
}
fn version(dir: &Path) -> Result<semver::Version> {
    if dir.is_symlink() || !executable(dir).is_file() {
        return Err("Unexpected installation directory".into());
    }
    let value = fs::read_to_string(marker(dir))
        .map_err(|_| "Existing folder is not managed by Bareed Setup")?;
    Ok(value.trim().parse()?)
}
fn switch(current: &Path, next: &Path, register: impl FnOnce() -> Result<()>) -> Result<()> {
    let previous = current.parent().unwrap().join(".bareed-previous");
    if previous.try_exists()? || previous.is_symlink() {
        version(&previous)?;
        if !current.try_exists()? {
            fs::rename(&previous, current)?;
        }
    }
    let desired = version(next)?;
    if desired.to_string() != VERSION {
        return Err("Installer payload version mismatch".into());
    }
    let upgrade = current.try_exists()? || current.is_symlink();
    if upgrade {
        if version(current)? > desired {
            return Err("A newer version is already installed.".into());
        }
        if previous.try_exists()? {
            fs::remove_dir_all(&previous)?;
        }
        fs::rename(current, &previous)?;
    }
    if let Err(e) = fs::rename(next, current) {
        if upgrade {
            fs::rename(&previous, current)?
        }
        return Err(e.into());
    }
    if let Err(e) = register() {
        fs::rename(current, next)?;
        if upgrade {
            fs::rename(&previous, current)?
        }
        return Err(e);
    }
    Ok(())
}
pub fn run(
    dir: &Path,
    payload: &[u8],
    cancel: &AtomicBool,
    wait: bool,
    mut notify: impl FnMut(&str, bool),
) -> Result<()> {
    let base = dir.parent().unwrap();
    fs::create_dir_all(base)?;
    let lock = lock(dir)?;
    while let Err(e) = lock.try_lock() {
        if let fs::TryLockError::Error(err) = e {
            return Err(err.into());
        }
        if !wait {
            return Err("Close Bareed before installing.".into());
        }
        notify("Save your work and close Bareed to continue.", true);
        if cancel.load(Ordering::Acquire) {
            return Err("Installation cancelled".into());
        }
        thread::sleep(Duration::from_millis(350));
    }
    notify("Preparing application files...", true);
    let stage = tempfile::Builder::new()
        .prefix(".bareed-stage-")
        .tempdir_in(base)?;
    tar::Archive::new(GzDecoder::new(payload)).unpack(stage.path())?;
    let next = stage.path().join("app");
    if cancel.load(Ordering::Acquire) {
        return Err("Installation cancelled".into());
    }
    notify("Finishing installation...", false);
    switch(dir, &next, || register(dir))
}
#[cfg(windows)]
fn register(dir: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let folder = base("APPDATA")?.join("Microsoft/Windows/Start Menu/Programs");
    fs::create_dir_all(&folder)?;
    let status = std::process::Command::new(
        base("SystemRoot")?.join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    )
    .creation_flags(0x08000000)
    .env("BAREED_TARGET", executable(dir))
    .env("BAREED_LINK", folder.join("Bareed.lnk"))
    .args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        r#"
            $ErrorActionPreference='Stop'
            $link=(New-Object -ComObject WScript.Shell).CreateShortcut($env:BAREED_LINK)
            $link.TargetPath=$env:BAREED_TARGET
            $link.Arguments=''
            $link.WorkingDirectory=Split-Path -LiteralPath $env:BAREED_TARGET
            $link.Save()"#,
    ])
    .status()?;
    if !status.success() {
        return Err("Unable to create the Start menu shortcut.".into());
    }
    Ok(())
}
#[cfg(target_os = "linux")]
fn register(dir: &Path) -> Result<()> {
    let folder = base("XDG_DATA_HOME")
        .or_else(|_| base("HOME").map(|h| h.join(".local/share")))?
        .join("applications");
    fs::create_dir_all(&folder)?;
    let path = dir.to_str().ok_or("Invalid installation path")?;
    if path.contains(['\n', '\r', '"', '\x60', '$', '\\', '%']) {
        return Err("Unsupported desktop entry path".into());
    }
    let file = tempfile::NamedTempFile::new_in(&folder)?;
    fs::write(file.path(),format!("[Desktop Entry]\nName=Bareed\nType=Application\nExec=\"{path}/Bareed\"\nIcon={path}/logo.png\nCategories=Network;Email;\nTerminal=false\n"))?;
    file.persist(folder.join("dev.hamzalabs.bareed.desktop"))?;
    Ok(())
}
#[cfg(target_os = "macos")]
fn register(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(d: &Path, v: &str) {
        fs::create_dir_all(marker(d).parent().unwrap()).unwrap();
        fs::create_dir_all(executable(d).parent().unwrap()).unwrap();
        fs::write(executable(d), v).unwrap();
        fs::write(marker(d), v).unwrap();
    }
    #[test]
    fn install_upgrade_restore_and_refuse_downgrade() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("current");
        let next = tmp.path().join("new");
        fixture(&next, VERSION);
        switch(&dir, &next, || Ok(())).unwrap();
        fixture(&dir, "0.2.1");
        fixture(&next, VERSION);
        assert!(switch(&dir, &next, || Err("shortcut failed".into())).is_err());
        assert_eq!(version(&dir).unwrap().to_string(), "0.2.1");
        switch(&dir, &next, || Ok(())).unwrap();
        assert_eq!(version(&dir).unwrap().to_string(), VERSION);
        fixture(&next, VERSION);
        fixture(&dir, "99.0.0");
        assert!(switch(&dir, &next, || Ok(())).is_err());
        fs::remove_file(marker(&dir)).unwrap();
        assert!(switch(&dir, &next, || Ok(())).is_err());
        assert_eq!(fs::read_to_string(executable(&dir)).unwrap(), "99.0.0");
    }
}
