use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub fn base(var: &str) -> io::Result<PathBuf> {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other(format!("Missing {var} directory")))
}
pub fn destination() -> io::Result<PathBuf> {
    #[cfg(windows)]
    return Ok(base("LOCALAPPDATA")?.join("Programs/Bareed/current"));
    #[cfg(target_os = "linux")]
    return Ok(base("HOME")?.join(".local/opt/Bareed/current"));
    #[cfg(target_os = "macos")]
    return Ok(base("HOME")?.join("Applications/Bareed.app"));
}
pub fn executable(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    return dir.join("Bareed.exe");
    #[cfg(target_os = "linux")]
    return dir.join("Bareed");
    #[cfg(target_os = "macos")]
    return dir.join("Contents/MacOS/Bareed");
}
/// Setup asks a running Bareed to close by creating this file next to the
/// install lock; the installed app watches for it.
pub fn quit_request(dir: &Path) -> PathBuf {
    dir.parent().unwrap().join(".bareed-quit")
}
pub fn lock(dir: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.parent().unwrap().join(".bareed-install.lock"))
}
#[allow(dead_code)]
pub fn installed_lock() -> io::Result<Option<fs::File>> {
    let dest = destination()?;
    if env::current_exe()?.canonicalize()? != executable(&dest).canonicalize().unwrap_or_default() {
        return Ok(None);
    }
    let guard = lock(&dest)?;
    guard.try_lock_shared().map_err(|_| {
        io::Error::other("Bareed Setup is updating the app. Try again when it finishes.")
    })?;
    forget_set_aside(&dest);
    Ok(Some(guard))
}

/// Where setup keeps what an unfinished uninstall left while it installs.
#[allow(dead_code)]
pub fn set_aside(dir: &Path) -> PathBuf {
    dir.with_file_name(".bareed-unfinished-uninstall")
}

/// Deletes what an earlier setup set aside and could not delete. Called
/// with the install lock shared, so no setup is running, and only once the
/// app is in place.
#[allow(dead_code)]
pub fn forget_set_aside(dir: &Path) {
    let aside = set_aside(dir);
    if plain(&aside, true) && managed_version(dir).is_ok() {
        let _ = fs::remove_dir_all(aside);
    }
}

pub const UPDATE_FAILED: &str = "--update-failed";

fn failure_path(dir: &Path) -> PathBuf {
    dir.parent().unwrap().join(".bareed-update-failed")
}

#[allow(dead_code)]
pub fn write_failure(dir: &Path, reason: &str) -> io::Result<()> {
    use io::Write;
    let mut file = tempfile::NamedTempFile::new_in(dir.parent().unwrap())?;
    let mut text = String::new();
    for c in reason.chars().filter(|c| !c.is_control()) {
        if text.len() + c.len_utf8() > 512 {
            break;
        }
        text.push(c);
    }
    file.write_all(text.as_bytes())?;
    file.persist(failure_path(dir))?;
    Ok(())
}

#[allow(dead_code)]
pub fn take_failure(dir: &Path) -> Option<String> {
    use io::Read;
    let path = failure_path(dir);
    if !plain(&path, false) {
        return None;
    }
    let mut opts = fs::File::options();
    opts.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        &mut opts,
        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
    );
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut reason = String::new();
    let result = opts.open(&path).ok()?.take(513).read_to_string(&mut reason);
    let _ = fs::remove_file(path);
    result.ok()?;
    (!reason.is_empty() && reason.len() <= 512 && !reason.contains(char::is_control))
        .then_some(reason)
}

pub fn plain(path: &Path, directory: bool) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
        return false;
    }
    if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    }
}

#[cfg(windows)]
fn resolved(file: &fs::File) -> io::Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buf = vec![0u16; 32768];
    let n = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
    } as usize;
    if n == 0 || n >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(std::ffi::OsString::from_wide(&buf[..n]).into())
}

/// Both desktop and supervisor pin the image and its directory through
/// CreateProcess. Never execute the caller's unresolved path.
#[cfg(windows)]
pub fn open_image(path: &Path) -> io::Result<(fs::File, fs::File, PathBuf)> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::*;
    let parent = path.parent().ok_or_else(|| io::Error::other("Missing update directory"))?;
    let canonical = parent.canonicalize()?;
    let dir = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(parent)?;
    if dir.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || resolved(&dir)? != canonical {
        return Err(io::Error::other("Unsafe update directory"));
    }
    let file = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let exe = resolved(&file)?;
    if exe.parent() != Some(canonical.as_path())
        || file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(io::Error::other("Unsafe installer path"));
    }
    Ok((dir, file, exe))
}

#[cfg(unix)]
#[allow(dead_code)]
pub fn launch_managed(dir: &Path) -> crate::Result<()> {
    let _guard = launch_guard(dir, LAUNCH_WAIT)?;
    managed_version(dir)?;
    std::process::Command::new(executable(dir)).spawn()?;
    Ok(())
}

pub const SETTLE_RETRIES: u32 = 120;
pub const SETTLE_DELAY: std::time::Duration = std::time::Duration::from_millis(250);
// Budget for recovery, backup removal, both swap moves and both rollback
// moves, plus time for extraction, registration and lock handoff.
#[allow(dead_code)]
pub const LAUNCH_WAIT: std::time::Duration = std::time::Duration::from_secs(90)
    .saturating_add(SETTLE_DELAY.saturating_mul(SETTLE_RETRIES * 6));

/// The returned shared lock must outlive validation and process creation.
/// Never restore a backup while another installer owns the swap.
#[allow(dead_code)]
pub fn launch_guard(dir: &Path, limit: std::time::Duration) -> crate::Result<fs::File> {
    // Normal launches coexist with an open mailbox. Only the rename needs
    // exclusive access. Recheck after changing lock mode in case setup won.
    let guard = lock(dir)?;
    let start = std::time::Instant::now();
    let wait = || {
        let remaining = limit.saturating_sub(start.elapsed());
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(25)));
    };
    loop {
        if start.elapsed() >= limit {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Timed out waiting for Bareed Setup").into());
        }
        match guard.try_lock_shared() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => { wait(); continue; }
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        if dir.try_exists()? { return Ok(guard); }
        guard.unlock()?;
        match guard.try_lock() {
            Ok(()) => {
                if !dir.try_exists()? {
                    let previous = dir.parent().unwrap().join(".bareed-previous");
                    managed_version(&previous)?;
                    match fs::rename(previous, dir) {
                        Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => wait(),
                        other => other?,
                    }
                }
                guard.unlock()?;
            }
            Err(fs::TryLockError::WouldBlock) => wait(),
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

pub fn managed_version(dir: &Path) -> crate::Result<semver::Version> {
    #[cfg(target_os = "macos")]
    let marker = dir.join("Contents/Resources/.bareed-version");
    #[cfg(not(target_os = "macos"))]
    let marker = dir.join(".bareed-version");
    if !plain(dir, true) || !plain(&executable(dir), false) || !plain(&marker, false) {
        return Err("Unexpected installation directory".into());
    }
    let value = fs::read_to_string(marker)
        .map_err(|_| "Existing folder is not managed by Bareed Setup")?;
    Ok(value.trim().parse()?)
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
