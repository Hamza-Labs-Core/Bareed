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
    Ok(Some(guard))
}

pub const UPDATE_FAILED: &str = "--update-failed";
