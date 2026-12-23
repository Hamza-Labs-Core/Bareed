//! Managed per-user installation paths and locks for Bareed, backed by
//! `maktab_kit::update::install_paths::AppPaths::bareed()`.

use maktab_kit::update::install_paths::{self as kit, AppPaths};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub use kit::UPDATE_FAILED;
#[cfg(test)]
use kit::{LAUNCH_WAIT, SETTLE_DELAY, SETTLE_RETRIES};

#[allow(unused_imports)]
pub use kit::plain;

#[cfg(windows)]
#[allow(unused_imports)]
pub use kit::open_image;

fn bareed() -> AppPaths {
    AppPaths::bareed()
}

#[allow(dead_code)]
pub fn base(var: &str) -> io::Result<PathBuf> {
    AppPaths::base(var)
}

pub fn destination() -> io::Result<PathBuf> {
    bareed().destination()
}

#[allow(dead_code)]
pub fn executable(dir: &Path) -> PathBuf {
    bareed().executable(dir)
}

/// Setup asks a running Bareed to close by creating this file next to the
/// install lock; the installed app watches for it.
pub fn quit_request(dir: &Path) -> PathBuf {
    bareed().quit_request(dir)
}

#[allow(dead_code)]
pub fn lock(dir: &Path) -> io::Result<fs::File> {
    bareed().lock(dir)
}

#[allow(dead_code)]
pub fn installed_lock() -> io::Result<Option<maktab_kit::update::install_paths::FileLock>> {
    bareed().installed_lock()
}

/// Where setup keeps what an unfinished uninstall left while it installs.
#[allow(dead_code)]
pub fn set_aside(dir: &Path) -> PathBuf {
    bareed().unfinished_uninstall(dir)
}

/// Deletes what an earlier setup set aside and could not delete. Called
/// with the install lock shared, so no setup is running, and only once the
/// app is in place.
#[allow(dead_code)]
pub fn forget_set_aside(dir: &Path) {
    bareed().forget_set_aside(dir);
}

#[allow(dead_code)]
pub fn write_failure(dir: &Path, reason: &str) -> io::Result<()> {
    bareed().write_failure(dir, reason)
}

#[allow(dead_code)]
pub fn take_failure(dir: &Path) -> Option<String> {
    bareed().take_failure(dir)
}

#[cfg(unix)]
#[allow(dead_code)]
pub fn launch_managed(dir: &Path) -> crate::Result<()> {
    bareed().launch_managed(dir).map_err(Into::into)
}

/// The returned shared lock must outlive validation and process creation.
/// Never restore a backup while another installer owns the swap.
#[allow(dead_code)]
pub fn launch_guard(
    dir: &Path,
    limit: std::time::Duration,
) -> crate::Result<maktab_kit::update::install_paths::FileLock> {
    bareed().launch_guard(dir, limit).map_err(Into::into)
}

#[allow(dead_code)]
pub fn managed_version(dir: &Path) -> crate::Result<semver::Version> {
    bareed().managed_version(dir).map_err(Into::into)
}

#[test]
fn bareed_deletes_what_setup_left_aside_once_it_is_installed() {
    let temp = tempfile::tempdir().unwrap();
    let current = temp.path().join("current");
    let aside = set_aside(&current);
    let leftover = || {
        fs::create_dir_all(&aside).unwrap();
        fs::write(aside.join("BareedUninstall.exe"), b"old").unwrap();
    };
    // Not while the folder isn't an install: setup puts it back from there.
    leftover();
    forget_set_aside(&current);
    assert!(aside.join("BareedUninstall.exe").is_file());
    fs::create_dir_all(executable(&current).parent().unwrap()).unwrap();
    fs::write(executable(&current), b"app").unwrap();
    #[cfg(target_os = "macos")]
    let marker = current.join("Contents/Resources/.bareed-version");
    #[cfg(not(target_os = "macos"))]
    let marker = current.join(".bareed-version");
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(marker, "1.0.0").unwrap();
    forget_set_aside(&current);
    assert_eq!(fs::read(aside.join("BareedUninstall.exe")).unwrap(), b"old");
    maktab_kit::update::owned_tree::write_manifest(&aside, 1 << 20).unwrap();
    forget_set_aside(&current);
    assert!(!aside.exists() && executable(&current).is_file());
}

#[test]
fn launch_deadline_covers_setup_and_recovery_contention() {
    let temp = tempfile::tempdir().unwrap();
    assert!(LAUNCH_WAIT >= std::time::Duration::from_secs(90)
        + SETTLE_DELAY * SETTLE_RETRIES * 6);
    let current = temp.path().join("current");
    let holder = lock(&current).unwrap();
    for exclusive in [true, false] {
        if exclusive { holder.lock().unwrap(); } else { holder.lock_shared().unwrap(); }
        let error = launch_guard(&current, std::time::Duration::from_millis(50)).unwrap_err();
        assert_eq!(error.downcast_ref::<io::Error>().unwrap().kind(), io::ErrorKind::TimedOut);
        holder.unlock().unwrap();
    }
}

#[test]
fn launch_waits_for_swap_and_keeps_shared_lock_through_validation() {
    let temp = tempfile::tempdir().unwrap();
    let current = temp.path().join("current");
    let previous = temp.path().join(".bareed-previous");
    let marker = |path: &Path| {
        if cfg!(target_os = "macos") { path.join("Contents/Resources/.bareed-version") }
        else { path.join(".bareed-version") }
    };
    let fixture = |dir: &Path, version: &str| {
        fs::create_dir_all(executable(dir).parent().unwrap()).unwrap();
        fs::create_dir_all(marker(dir).parent().unwrap()).unwrap();
        fs::write(executable(dir), b"fixture").unwrap();
        fs::write(marker(dir), version).unwrap();
    };
    let swap = lock(&current).unwrap();
    swap.lock().unwrap();
    fixture(&previous, "0.6.33");
    let pending = current.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let launch = std::thread::spawn(move || {
        tx.send(()).unwrap();
        launch_guard(&pending, LAUNCH_WAIT).unwrap()
    });
    rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(!current.exists() && !launch.is_finished());
    fixture(&current, "0.6.34");
    swap.unlock().unwrap();
    let guard = launch.join().unwrap();
    assert!(matches!(swap.try_lock(), Err(fs::TryLockError::WouldBlock)));
    assert_eq!(managed_version(&current).unwrap().to_string(), "0.6.34");
    drop(guard);
    swap.try_lock().unwrap();
    fs::rename(&current, temp.path().join("abandoned")).unwrap();
    swap.unlock().unwrap();
    let _guard = launch_guard(&current, LAUNCH_WAIT).unwrap();
    assert_eq!(managed_version(&current).unwrap().to_string(), "0.6.33");
    assert!(!previous.exists());
}
