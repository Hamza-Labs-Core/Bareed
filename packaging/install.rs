#[cfg(test)]
use std::path::PathBuf;
use crate::{paths::*, Result, VERSION};
use flate2::read::GzDecoder;
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

#[cfg(test)]
pub fn marker(dir: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    return dir.join("Contents/Resources/.bareed-version");
    #[cfg(not(target_os = "macos"))]
    return dir.join(".bareed-version");
}
pub fn recover(dir:&Path) -> Result<()> {
    let previous = dir.parent().unwrap().join(".bareed-previous");
    if !dir.try_exists()? {
        version(&previous)?;
        settle(&previous,false,&mut |_,_,_| false,|| fs::rename(&previous,dir))?;
    }
    version(dir)?;
    Ok(())
}

pub use crate::paths::managed_version as version;

/// Windows keeps a folder busy for a moment after Bareed, its helper
/// processes or a virus scan let go of a file in it. Retry sharing and
/// access errors for a while before giving up. `hold` hears about each retry
/// with whether stopping is still safe there, and returns true to stop.
pub type Hold<'a> = &'a mut dyn FnMut(&Path, bool, u32) -> bool;
pub fn settle(
    path: &Path,
    stoppable: bool,
    hold: Hold,
    mut step: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match step() {
            Err(e) if tries < SETTLE_RETRIES && busy(&e) => {
                tries += 1;
                thread::sleep(SETTLE_DELAY);
                // Asked right before the next try, so a Cancel during the
                // pause is never followed by a rename that goes ahead.
                if hold(path, stoppable, tries) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "Installation cancelled",
                    ));
                }
            }
            // Name the folder, so a copied error says what was in the way.
            Err(e) => return Err(std::io::Error::new(e.kind(), format!("{e} ({})", path.display()))),
            ok => return ok,
        }
    }
}
fn busy(e: &std::io::Error) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
}
fn switch(
    current: &Path,
    next: &Path,
    register: impl FnOnce() -> Result<()>,
    hold: Hold,
) -> Result<()> {
    let previous = current.parent().unwrap().join(".bareed-previous");
    if previous.try_exists()? || previous.is_symlink() {
        version(&previous)?;
        if !current.try_exists()? {
            settle(&previous, false, hold, || fs::rename(&previous, current))?;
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
            settle(&previous, false, hold, || fs::remove_dir_all(&previous))?;
        }
        #[cfg(target_os = "macos")]
        {
            // Finder launches the bundle directly. Atomically exchange the two
            // bundles so its menu path remains valid even if both processes die.
            use std::os::unix::ffi::OsStrExt;
            let a = std::ffi::CString::new(current.as_os_str().as_bytes())?;
            let b = std::ffi::CString::new(next.as_os_str().as_bytes())?;
            let exchange = || -> std::io::Result<()> {
                if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            };
            exchange()?;
            hold(current, false, 0);
            if let Err(e) = register() {
                exchange()?;
                return Err(e);
            }
            fs::rename(next, &previous)?;
            return Ok(());
        }
        #[cfg(not(target_os = "macos"))]
        {
        // Only this step may stop: the rename either happened or it did not.
        settle(current, true, hold, || fs::rename(current, &previous))?;
        hold(current, false, 0);
        }
    }
    if let Err(e) = settle(current, false, hold, || fs::rename(next, current)) {
        if upgrade {
            settle(&previous, false, hold, || fs::rename(&previous, current))?
        }
        return Err(e.into());
    }
    if let Err(e) = register() {
        settle(current, false, hold, || fs::rename(current, next))?;
        if upgrade {
            settle(&previous, false, hold, || fs::rename(&previous, current))?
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
    notify: impl FnMut(&str, bool),
) -> Result<Option<String>> {
    run_bounded(dir,payload,cancel,wait,None,notify)
}

/// Takes the install lock, which a running Bareed holds shared. While
/// `wait`, asks Bareed to close and waits for it, as `--quiet --close` and
/// the setup window do; otherwise a running Bareed is an error. Setup and
/// uninstall both hold the returned lock while they change the folder.
pub fn close(
    dir: &Path,
    cancel: &AtomicBool,
    wait: bool,
    limit: Option<Duration>,
    notify: &mut dyn FnMut(&str, bool),
) -> Result<fs::File> {
    let started = std::time::Instant::now();
    let lock = lock(dir)?;
    // While waiting, hold an exclusive lock on the request file: Bareed
    // closes only while some setup holds it, and the system drops it when
    // setup exits in any way, so a crashed or cancelled setup leaves no
    // request. Bareed probes with a shared lock, which never contends with
    // another probe. A second setup takes the request over if the first goes.
    let cancelled = || cancel.load(Ordering::Acquire);
    let mut asking = None;
    while let Err(e) = lock.try_lock() {
        if let fs::TryLockError::Error(err) = e {
            return Err(err.into());
        }
        if limit.is_some_and(|d| started.elapsed() >= d) {
            return Err("Timed out waiting for Bareed to close.".into());
        }
        if !wait {
            return Err("Close Bareed before installing.".into());
        }
        if cancelled() {
            return Err("Installation cancelled".into());
        }
        if asking.is_none() {
            let request = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(quit_request(dir))?;
            match request.try_lock() {
                Ok(()) => asking = Some(request),
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(err)) => return Err(err.into()),
            }
        }
        notify("Closing Bareed. If an editor is open in Bareed, save or cancel it.", true);
        // Short steps, so Cancel lets go of the request at once.
        for _ in 0..14 {
            if cancelled() {
                return Err("Installation cancelled".into());
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    drop(asking);
    Ok(lock)
}

pub fn run_bounded(
    dir: &Path,
    payload: &[u8],
    cancel: &AtomicBool,
    wait: bool,
    limit: Option<Duration>,
    mut notify: impl FnMut(&str, bool),
) -> Result<Option<String>> {
    let base = dir.parent().unwrap();
    fs::create_dir_all(base)?;
    let _lock = close(dir, cancel, wait, limit, &mut notify)?;
    let cancelled = || cancel.load(Ordering::Acquire);
    // Only the lock owner can have a live stage. Ignore other names and
    // redirects, including directory junctions on Windows.
    for entry in fs::read_dir(base)?.flatten() {
        let name = entry.file_name();
        if name.as_encoded_bytes().strip_prefix(b".bareed-stage-").is_some_and(|suffix|
            suffix.len() == 6 && suffix.iter().all(u8::is_ascii_alphanumeric))
            && plain(&entry.path(), true) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    if limit.is_some() { recover(dir)?; }
    if cancelled() {
        return Err("Installation cancelled".into());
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
    // A file still in use is retried; after a moment say what setup waits on,
    // and let Cancel stop it while nothing has been changed yet.
    let mut hold = |path: &Path, stoppable: bool, tries: u32| {
        if tries == 0 {
            // Past the point of no return: Cancel goes away again.
            notify("Finishing installation...", false);
            return false;
        }
        if tries == 1 {
            let message = format!(
                "Waiting for Windows to release {}. Close any window or program using it.",
                path.display().to_string().replace('/', std::path::MAIN_SEPARATOR_STR)
            );
            notify(&message, stoppable);
        }
        stoppable && cancelled()
    };
    switch(dir, &next, || Ok(()), &mut hold)?;
    // Bareed is installed and runs without the menu entry or its line in
    // Settings > Apps; only report them.
    #[allow(unused_mut)]
    let mut notice = register(dir).err().map(|e| e.to_string());
    #[cfg(windows)]
    if let Err(e) = crate::uninstall::register(dir, &crate::uninstall::Scope::system()) {
        let e = format!("Unable to list Bareed in Settings > Apps. {e}");
        notice = Some(notice.map_or(e.clone(), |n| format!("{n} {e}")));
    }
    #[cfg(windows)]
    refresh_icons(dir);
    Ok(notice)
}
/// Windows caches icons by path, and an update keeps Bareed.exe at the same
/// path, so the Start menu and taskbar would go on showing the old icon. Tell
/// the shell the files changed so it reads the new one.
#[cfg(windows)]
fn refresh_icons(dir: &Path) {
    use windows_sys::Win32::UI::Shell::{
        SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNE_UPDATEITEM, SHCNF_FLUSH, SHCNF_IDLIST, SHCNF_PATHW,
    };
    let mut paths = vec![executable(dir)];
    if let Ok(folder) = base("APPDATA") {
        paths.push(folder.join("Microsoft/Windows/Start Menu/Programs/Bareed.lnk"));
    }
    for path in paths {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .replace('/', "\\")
            .encode_utf16()
            .chain([0])
            .collect();
        unsafe { SHChangeNotify(SHCNE_UPDATEITEM as i32, SHCNF_PATHW | SHCNF_FLUSH, wide.as_ptr().cast(), std::ptr::null()) };
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST | SHCNF_FLUSH, std::ptr::null(), std::ptr::null()) };
}
#[cfg(windows)]
fn register(dir: &Path) -> Result<()> {
    let folder = base("APPDATA")?.join("Microsoft/Windows/Start Menu/Programs");
    fs::create_dir_all(&folder)?;
    let (target, link) = (executable(dir), folder.join("Bareed.lnk"));
    // COM wants a thread whose apartment it can own for the call.
    thread::spawn(move || shortcut::create(&target, &link))
        .join()
        .map_err(|_| "Unable to create the Start menu shortcut.")?
        .map_err(|e| format!("Unable to create the Start menu shortcut. {e}").into())
}
/// Writes a .lnk through the Windows shell (IShellLinkW + IPersistFile),
/// without a script host or PowerShell that policies may block.
#[cfg(windows)]
mod shortcut {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path, ptr};
    use windows_sys::{
        core::{GUID, HRESULT},
        Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
    };
    const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
    const IID_SHELL_LINK_W: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
    const IID_PERSIST_FILE: GUID = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);
    type Call = unsafe extern "system" fn(*mut c_void) -> u32;
    type SetText = unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT;
    type Query = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
    type Save = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT;
    fn wide(p: &Path) -> Vec<u16> {
        // Windows paths for the shell: no forward slashes from joined parts.
        let slash = u16::from(b'/');
        p.as_os_str().encode_wide().map(|c| if c == slash { u16::from(b'\\') } else { c }).chain([0]).collect()
    }
    /// The method at `index` in a COM object's vtable.
    unsafe fn method<T: Copy>(object: *mut c_void, index: usize) -> T {
        let table = *(object as *const *const usize);
        std::mem::transmute_copy(&*table.add(index))
    }
    fn check(hr: HRESULT, what: &str) -> Result<(), String> {
        if hr < 0 {
            return Err(format!("{what} failed (0x{:08X}).", hr as u32));
        }
        Ok(())
    }
    pub fn create(target: &Path, link: &Path) -> Result<(), String> {
        unsafe {
            let init = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
            check(init, "Starting the Windows shell")?;
            let result = (|| {
                let mut shell: *mut c_void = ptr::null_mut();
                check(
                    CoCreateInstance(&CLSID_SHELL_LINK, ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_SHELL_LINK_W, &mut shell),
                    "Opening the shortcut writer",
                )?;
                let release = |o: *mut c_void| {
                    method::<Call>(o, 2)(o);
                };
                let folder = target.parent().unwrap_or(target);
                let steps = (|| {
                    // IShellLinkW: SetWorkingDirectory = 9, SetPath = 20.
                    check(method::<SetText>(shell, 20)(shell, wide(target).as_ptr()), "Setting the shortcut target")?;
                    check(method::<SetText>(shell, 9)(shell, wide(folder).as_ptr()), "Setting the shortcut folder")?;
                    let mut file: *mut c_void = ptr::null_mut();
                    check(method::<Query>(shell, 0)(shell, &IID_PERSIST_FILE, &mut file), "Preparing the shortcut file")?;
                    // IPersistFile::Save = 6.
                    let saved = check(method::<Save>(file, 6)(file, wide(link).as_ptr(), 1), "Saving the shortcut");
                    release(file);
                    saved
                })();
                release(shell);
                steps
            })();
            CoUninitialize();
            result
        }
    }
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
    // The desktop also handles --launch. A stable hard link survives both
    // renames without retaining a second copy of the whole installer.
    let base = dir.parent().unwrap();
    let scratch = tempfile::tempdir_in(base)?;
    let launcher = scratch.path().join("launcher");
    if fs::hard_link(executable(dir), &launcher).is_err() {
        fs::copy(executable(dir), &launcher)?;
    }
    fs::rename(launcher, base.join(".bareed-recover"))?;
    let command = base.to_str().ok_or("Invalid installation path")?;
    let file = tempfile::NamedTempFile::new_in(&folder)?;
    fs::write(file.path(),format!("[Desktop Entry]\nName=Bareed\nType=Application\nExec=\"{command}/.bareed-recover\" --launch\nIcon={path}/logo.png\nCategories=Network;Email;\nTerminal=false\n"))?;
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
    #[test]
    fn abrupt_exit_during_swap_restores_managed_app() {
        const CASE:&str = "BAREED_TEST_SWAP_ROOT";
        if let Some(root) = std::env::var_os(CASE) {
            let root = PathBuf::from(root);
            let temp = std::env::temp_dir().canonicalize().unwrap();
            assert!(root.canonicalize().unwrap().starts_with(&temp));
            let current = root.join("current");
            let next = root.join("next");
            switch(&current,&next,|| Ok(()),&mut |_,_,tries| {
                if tries == 0 { std::process::exit(71); }
                false
            }).unwrap();
            panic!("missing rename checkpoint");
        }
        let tmp = tempfile::tempdir().unwrap();
        let current = tmp.path().join("current");
        fixture(&current,"0.1.0");
        fixture(&tmp.path().join("next"),VERSION);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","install::tests::abrupt_exit_during_swap_restores_managed_app"])
            .env(CASE,tmp.path()).status().unwrap();
        assert_eq!(status.code(),Some(71));
        assert_eq!(current.exists(), cfg!(target_os = "macos"));
        recover(&current).unwrap();
        assert_eq!(version(&current).unwrap().to_string(), if cfg!(target_os = "macos") { VERSION } else { "0.1.0" });
    }

    #[test]
    fn restore_gap_but_never_launch_unmanaged() {
        let tmp = tempfile::tempdir().unwrap();
        let current = tmp.path().join("current");
        fixture(&tmp.path().join(".bareed-previous"),VERSION);
        recover(&current).unwrap();
        assert!(version(&current).is_ok());
        fs::remove_file(marker(&current)).unwrap();
        assert!(recover(&current).is_err());
    }

    #[test]
    fn update_lock_timeout_and_bounded_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("current");
        fixture(&dir,VERSION);
        let guard = lock(&dir).unwrap();
        guard.try_lock().unwrap();
        let err = run_bounded(&dir,&[],&AtomicBool::new(false),true,Some(Duration::ZERO),|_,_|{}).unwrap_err();
        assert!(err.to_string().contains("Timed out"));
        write_failure(&dir,&"x".repeat(2000)).unwrap();
        assert!(take_failure(&dir).unwrap().len() <= 512);
        assert!(take_failure(&dir).is_none());
    }

    fn fixture(d: &Path, v: &str) {
        fs::create_dir_all(marker(d).parent().unwrap()).unwrap();
        fs::create_dir_all(executable(d).parent().unwrap()).unwrap();
        fs::write(executable(d), v).unwrap();
        fs::write(marker(d), v).unwrap();
    }
    #[cfg(windows)]
    #[test]
    fn writes_a_start_menu_shortcut_without_powershell() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("app/Bareed.exe");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"x").unwrap();
        let link = tmp.path().join("Bareed.lnk");
        thread::spawn({
            let (target, link) = (target.clone(), link.clone());
            move || shortcut::create(&target, &link)
        })
        .join()
        .unwrap()
        .unwrap();
        let bytes = fs::read(&link).unwrap();
        // A shell link starts with its header size and carries the target path.
        assert_eq!(&bytes[..4], &[0x4c, 0, 0, 0]);
        let text: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let wanted: Vec<u16> = "Bareed.exe".encode_utf16().collect();
        assert!(text.windows(wanted.len()).any(|w| w == wanted.as_slice()) || bytes.windows(10).any(|w| w == b"Bareed.exe"));
    }
    #[cfg(windows)]
    #[test]
    fn upgrade_waits_for_a_file_still_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("current");
        let next = tmp.path().join("new");
        fixture(&dir, "0.2.1");
        fixture(&next, VERSION);
        // Like a Bareed helper that has not exited yet: no sharing at all.
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(executable(&dir)).unwrap();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(900));
            drop(held);
        });
        switch(&dir, &next, || Ok(()), &mut |_, _, _| false).unwrap();
        release.join().unwrap();
        assert_eq!(version(&dir).unwrap().to_string(), VERSION);
    }
    #[cfg(windows)]
    #[test]
    fn cancel_stops_a_wait_for_a_file_in_use_and_leaves_the_install_alone() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("current");
        let next = tmp.path().join("new");
        fixture(&dir, "0.2.1");
        fixture(&next, VERSION);
        // Something that never lets go, like a locked-down folder.
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(executable(&dir)).unwrap();
        let mut heard = Vec::new();
        let result = switch(&dir, &next, || Ok(()), &mut |_, stoppable, tries| {
            heard.push((stoppable, tries));
            tries == 3
        });
        drop(held);
        assert_eq!(result.unwrap_err().to_string(), "Installation cancelled");
        assert_eq!(heard, [(true, 1), (true, 2), (true, 3)]);
        // Nothing moved: the old version is still in place and the new one untouched.
        assert_eq!(version(&dir).unwrap().to_string(), "0.2.1");
        assert_eq!(version(&next).unwrap().to_string(), VERSION);
        assert!(!dir.parent().unwrap().join(".bareed-previous").exists());
    }
    #[test]
    fn install_upgrade_restore_and_refuse_downgrade() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("current");
        let next = tmp.path().join("new");
        fixture(&next, VERSION);
        switch(&dir, &next, || Ok(()), &mut |_, _, _| false).unwrap();
        fixture(&dir, "0.2.1");
        fixture(&next, VERSION);
        assert!(switch(&dir, &next, || Err("shortcut failed".into()), &mut |_, _, _| false).is_err());
        assert_eq!(version(&dir).unwrap().to_string(), "0.2.1");
        switch(&dir, &next, || Ok(()), &mut |_, _, _| false).unwrap();
        assert_eq!(version(&dir).unwrap().to_string(), VERSION);
        fixture(&next, VERSION);
        fixture(&dir, "99.0.0");
        assert!(switch(&dir, &next, || Ok(()), &mut |_, _, _| false).is_err());
        fs::remove_file(marker(&dir)).unwrap();
        assert!(switch(&dir, &next, || Ok(()), &mut |_, _, _| false).is_err());
        assert_eq!(fs::read_to_string(executable(&dir)).unwrap(), "99.0.0");
    }
}

#[test]
fn stale_stages_removed_only_under_lock() {
    let root = tempfile::tempdir().unwrap();
    let current = root.path().join("current");
    let stale = root.path().join(".bareed-stage-xQ8a42");
    fs::create_dir(&stale).unwrap();
    let unrelated = root.path().join(".bareed-stage-personal-data");
    fs::create_dir(&unrelated).unwrap();
    let run = || run_bounded(&current, &[], &AtomicBool::new(false), false, None, |_, _| {});
    let lock = lock(&current).unwrap();
    lock.try_lock().unwrap();
    assert!(run().is_err() && stale.exists());
    drop(lock);
    assert!(run().is_err());
    assert!(!stale.exists() && unrelated.exists());
}
