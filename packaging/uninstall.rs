//! Removing Bareed the way Windows apps uninstall. Setup lists Bareed under
//! HKCU's Uninstall key, so Settings > Apps and Programs and Features show
//! it, and the app's folder carries a small uninstaller, BareedUninstall.exe,
//! for them to run. Uninstalling removes the program, its shortcuts, the
//! update downloads, the attachment viewer's app container and the entry.
//! The mail profile stays unless the user asks for it to go.
//!
//! Bareed registers no autostart entry and no file or protocol (mailto:)
//! association, so there are none to take back.
use crate::{closing, paths::*, Result, VERSION};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

/// The key under HKCU that lists per-user programs.
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
/// Bareed's own subkey under it.
pub const NAME: &str = "Bareed";
/// The uninstaller in the app's folder, run by Settings > Apps.
pub const UNINSTALLER: &str = "BareedUninstall.exe";
/// Points tests, xtask and the update e2e script at a throwaway HKCU key
/// (`Software\BareedTest-...`), and keeps them off the real app container.
pub const TEST_ROOT: &str = "BAREED_TEST_REGISTRY_ROOT";
/// The attachment viewer's app container profile.
pub const CONTAINER: &str = "hamzalabs.bareed.attachmentviewer";
/// Where a copy of setup runs from while it removes the one it started as.
const WORKER: &str = "BareedUninstall-";

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Text(String),
    Number(u32),
}

/// Windows paths for the registry and the shell: no forward slashes from
/// joined parts.
fn windows_path(path: &Path) -> String {
    path.display().to_string().replace('/', "\\")
}

/// Bareed's entry in the Uninstall key, for an install in `dir` taking
/// `size` KiB.
pub fn entry(dir: &Path, size: u32) -> Vec<(&'static str, Value)> {
    use Value::*;
    let base = dir.parent().unwrap();
    let uninstaller = windows_path(&dir.join(UNINSTALLER));
    vec![
        ("DisplayName", Text("Bareed".into())),
        ("DisplayVersion", Text(VERSION.into())),
        ("Publisher", Text("Hamza Labs".into())),
        ("DisplayIcon", Text(format!("{},0", windows_path(&executable(dir))))),
        ("InstallLocation", Text(windows_path(base))),
        ("EstimatedSize", Number(size)),
        ("UninstallString", Text(format!("\"{uninstaller}\""))),
        ("QuietUninstallString", Text(format!("\"{uninstaller}\" --quiet"))),
        ("URLInfoAbout", Text("https://bareed.hamzalabs.dev/".into())),
        ("NoModify", Number(1)),
        ("NoRepair", Number(1)),
    ]
}

fn bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(path).map_or(0, |entries| entries.flatten().map(|e| bytes(&e.path())).sum())
}

/// The app folder, uninstaller included, in KiB, as EstimatedSize wants it.
pub fn size(dir: &Path) -> u32 {
    bytes(dir).div_ceil(1024).min(u32::MAX as u64) as u32
}

/// What setup and the uninstaller may change outside the install folder.
/// With BAREED_TEST_REGISTRY_ROOT set, a test install lists itself under that
/// throwaway key and leaves the real app container and desktop alone.
pub struct Scope {
    /// Parent of the Uninstall entry, under HKCU.
    pub registry: Option<String>,
    /// Whether to delete the attachment viewer's app container.
    pub container: bool,
    /// The desktop, for a Bareed shortcut the user made there.
    pub desktop: Option<PathBuf>,
}

impl Scope {
    pub fn isolated() -> Scope {
        Scope { registry: None, container: false, desktop: None }
    }

    #[cfg(windows)]
    pub fn system() -> Scope {
        use windows_sys::Win32::UI::Shell::FOLDERID_Desktop;
        match env::var(TEST_ROOT) {
            Ok(root) => Scope { registry: test_parent(&root), ..Scope::isolated() },
            Err(_) => Scope {
                registry: Some(UNINSTALL_KEY.into()),
                container: true,
                desktop: known(&FOLDERID_Desktop),
            },
        }
    }
}

/// The Uninstall key under a test root. Anything but a BareedTest key is
/// refused, so a stray value can never point setup at real settings.
pub fn test_parent(root: &str) -> Option<String> {
    let root = root.strip_prefix(r"HKCU\").unwrap_or(root).trim_end_matches('\\');
    let name = root.strip_prefix(r"Software\BareedTest-")?;
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .then(|| format!(r"{root}\Uninstall"))
}

#[cfg(windows)]
fn known(folder: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{System::Com::CoTaskMemFree, UI::Shell::SHGetKnownFolderPath};
    unsafe {
        let mut path = std::ptr::null_mut();
        let found = SHGetKnownFolderPath(folder, 0, std::ptr::null_mut(), &mut path) >= 0 && !path.is_null();
        let result = found.then(|| {
            let len = (0..).take_while(|&i| *path.add(i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(path, len)))
        });
        CoTaskMemFree(path as _);
        result
    }
}

/// Lists Bareed in Settings > Apps. Install and update both end here, so
/// the version and size stay current.
#[cfg(windows)]
pub fn register(dir: &Path, scope: &Scope) -> Result<()> {
    if let Some(parent) = &scope.registry {
        registry::write(parent, NAME, &entry(dir, size(dir)))?;
    }
    Ok(())
}

/// The program files in the install folder's parent `base`: the app, its
/// backup, unfinished stages, setup's own notes and the
/// Python providers 0.4 and earlier installed. Not the install lock, which
/// goes last, and nothing setup did not put there.
pub fn program_files(base: &Path) -> Vec<PathBuf> {
    let fixed = ["current", ".bareed-previous", ".bareed-quit", ".bareed-update-failed", ".bareed-recover", "providers"];
    let Ok(entries) = fs::read_dir(base) else { return Vec::new() };
    let mut found: Vec<_> = entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            fixed.contains(&name.as_ref()) || name.starts_with(".bareed-stage-")
        })
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

/// The downloaded setups in the profile's update folder. The folder also
/// holds the newest release the profile has seen, which stays with the mail.
pub fn staged_updates(updates: &Path) -> Vec<PathBuf> {
    if !plain(updates, true) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(updates) else { return Vec::new() };
    let mut found: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("BareedSetup-"))
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

/// Everything uninstall works on, so a test can point it at a temporary
/// install, profile and registry key.
pub struct Plan {
    pub dir: PathBuf,
    pub scope: Scope,
    /// The Start menu's Programs folder.
    pub start_menu: Option<PathBuf>,
    pub profile: PathBuf,
    /// %LOCALAPPDATA%\Packages, where Windows keeps app container data.
    pub packages: Option<PathBuf>,
    pub delete_data: bool,
}

impl Plan {
    #[cfg(windows)]
    pub fn system(dir: &Path) -> Result<Plan> {
        let local = base("LOCALAPPDATA")?;
        Ok(Plan {
            dir: dir.to_owned(),
            scope: Scope::system(),
            start_menu: base("APPDATA").ok().map(|a| a.join("Microsoft/Windows/Start Menu/Programs")),
            profile: local.join("Bareed").join("Desktop"),
            packages: Some(local.join("Packages")),
            delete_data: false,
        })
    }

    /// Shortcuts to the installed app: the Start menu entry setup made and
    /// a desktop one only if it opens this install.
    pub fn shortcuts(&self) -> Vec<PathBuf> {
        let mut links: Vec<_> = self.start_menu.iter().map(|f| f.join("Bareed.lnk")).filter(|l| l.is_file()).collect();
        if let Some(desktop) = &self.scope.desktop {
            let link = desktop.join("Bareed.lnk");
            if opens(&link, &executable(&self.dir)) {
                links.push(link);
            }
        }
        links
    }
}

/// Whether a shell link names `target`. Links keep the target as ANSI and
/// as UTF-16 text; either will do.
fn opens(link: &Path, target: &Path) -> bool {
    let Ok(bytes) = fs::read(link) else { return false };
    let wanted = windows_path(target).to_lowercase();
    let narrow = String::from_utf8_lossy(&bytes).to_lowercase();
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    narrow.contains(&wanted) || String::from_utf16_lossy(&units).to_lowercase().contains(&wanted)
}

fn remove(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    // remove_dir_all takes a junction away without following it.
    let step = || if meta.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
    match closing::settle(path, false, &mut |_, _, _| false, step) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Removes Bareed. Returns what could be left behind without harm, such as
/// a container Windows would not delete, for the caller to report. Fails,
/// and keeps the Settings > Apps entry so the user can try again, if any
/// program file stays.
pub fn run(
    plan: &Plan,
    cancel: &AtomicBool,
    limit: Option<Duration>,
    mut notify: impl FnMut(&str, bool),
) -> Result<Vec<String>> {
    let dir = &plan.dir;
    let base = dir.parent().unwrap();
    let mut problems = Vec::new();
    let lock = if base.is_dir() { Some(closing::close(dir, cancel, true, limit, &mut notify)?) } else { None };
    notify("Removing Bareed...", false);
    for link in plan.shortcuts() {
        if let Err(e) = remove(&link) {
            problems.push(format!("{} ({e})", link.display()));
        }
    }
    for staged in staged_updates(&plan.profile.join("updates")) {
        if let Err(e) = remove(&staged) {
            problems.push(format!("{} ({e})", staged.display()));
        }
    }
    let _ = fs::remove_dir(plan.profile.join("updates"));
    let mut left = Vec::new();
    // The uninstaller Settings started waits for the copy this is, so its
    // image is still in use: move it out before the folder goes.
    let running = dir.join(UNINSTALLER);
    if let Err(e) = match fs::remove_file(&running) {
        Err(e) if closing::busy(&e) => park(&running),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    } {
        left.push(format!("{} ({e})", running.display()));
    }
    for path in program_files(base) {
        if let Err(e) = remove(&path) {
            left.push(format!("{} ({e})", path.display()));
        }
    }
    if plan.delete_data {
        if let Err(e) = remove(&plan.profile) {
            left.push(format!("{} ({e})", plan.profile.display()));
        }
        if let Some(parent) = plan.profile.parent() {
            let _ = fs::remove_dir(parent);
        }
    }
    #[cfg(windows)]
    if plan.scope.container {
        if let Err(e) = delete_container(CONTAINER) {
            problems.push(format!("Unable to delete the attachment viewer's container. {e}"));
        }
    }
    if let Some(packages) = &plan.packages {
        let leftover = packages.join(CONTAINER);
        if plain(&leftover, true) {
            if let Err(e) = remove(&leftover) {
                problems.push(format!("{} ({e})", leftover.display()));
            }
        }
    }
    if !left.is_empty() {
        return Err(format!("Some files could not be removed: {}", left.join("; ")).into());
    }
    #[cfg(windows)]
    if let Some(parent) = &plan.scope.registry {
        registry::delete(parent, NAME)?;
    }
    if let Some(lock) = lock {
        drop(lock);
        let _ = fs::remove_file(base.join(".bareed-install.lock"));
        let _ = fs::remove_dir(base);
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_FLUSH, SHCNF_IDLIST};
        SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST | SHCNF_FLUSH, std::ptr::null(), std::ptr::null());
    }
    for problem in &problems {
        eprintln!("Bareed uninstall: {problem}");
    }
    Ok(problems)
}

/// Moves a running image out of the install folder, which Windows allows on
/// the same volume, into the folder this copy runs from so it goes with it.
/// Elsewhere, Windows deletes it at the next restart where it may.
fn park(path: &Path) -> io::Result<()> {
    let folder = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_owned))
        .filter(|f| f.file_name().is_some_and(|n| n.to_string_lossy().starts_with(WORKER)))
        .unwrap_or_else(env::temp_dir);
    let parked = folder.join(format!("BareedUninstall-{}.exe", uuid::Uuid::new_v4().simple()));
    match fs::rename(path, &parked) {
        Ok(()) => {
            delete_at_restart(&parked);
            Ok(())
        }
        Err(e) => {
            if delete_at_restart(path) { Ok(()) } else { Err(e) }
        }
    }
}

/// MoveFileEx(MOVEFILE_DELAY_UNTIL_REBOOT): Windows lets only an
/// administrator queue it, so this is a fallback that may do nothing.
fn delete_at_restart(path: &Path) -> bool {
    #[cfg(windows)]
    unsafe {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        return MoveFileExW(wide.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) != 0;
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// A running program cannot delete its own image. When started from the
/// install folder, as Settings > Apps does, run a copy from %TEMP% and wait
/// for it, so whoever started uninstall sees how it ended. Returns the
/// copy's exit code, or None when this process should uninstall itself.
#[cfg(windows)]
pub fn relocate(dir: &Path) -> Result<Option<i32>> {
    let exe = env::current_exe()?;
    let inside = match (exe.canonicalize(), dir.parent().unwrap().canonicalize()) {
        (Ok(exe), Ok(base)) => exe.starts_with(base),
        _ => false,
    };
    if !inside {
        return Ok(None);
    }
    let folder = tempfile::Builder::new().prefix(WORKER).tempdir()?.keep();
    let copy = folder.join(UNINSTALLER);
    fs::copy(&exe, &copy)?;
    let status = std::process::Command::new(&copy)
        .args(env::args_os().skip(1))
        .current_dir(env::temp_dir())
        .status()?;
    Ok(Some(status.code().unwrap_or(1)))
}

/// Run by the copy in %TEMP% as it exits: removes its folder once it and
/// the setup that started it are gone, through a hidden command prompt, the
/// usual way for an uninstaller.
#[cfg(windows)]
pub fn leave() {
    use std::os::windows::process::CommandExt;
    let Ok(exe) = env::current_exe() else { return };
    let Some(folder) = exe.parent() else { return };
    if !folder.file_name().is_some_and(|n| n.to_string_lossy().starts_with(WORKER)) {
        return;
    }
    if let Ok(entries) = fs::read_dir(folder) {
        for entry in entries.flatten() {
            delete_at_restart(&entry.path());
        }
    }
    delete_at_restart(folder);
    let text = windows_path(folder);
    let Some(system) = env::var_os("SystemRoot").map(PathBuf::from) else { return };
    if text.contains(['%', '"']) {
        return;
    }
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new(system.join("System32").join("cmd.exe"))
        .raw_arg(format!("/d /q /s /c \"ping -n 6 127.0.0.1 >nul & rd /s /q \"{text}\"\""))
        .current_dir(env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// Deletes an app container profile by name. One that is not there counts
/// as deleted.
#[cfg(windows)]
pub fn delete_container(name: &str) -> Result<()> {
    use windows_sys::Win32::Security::Isolation::DeleteAppContainerProfile;
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let hr = unsafe { DeleteAppContainerProfile(wide.as_ptr()) };
    if hr >= 0 || not_found(hr) {
        return Ok(());
    }
    Err(format!("Windows answered 0x{:08X}.", hr as u32).into())
}

/// HRESULT_FROM_WIN32 of ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND and
/// ERROR_NOT_FOUND.
fn not_found(hr: i32) -> bool {
    matches!(hr as u32, 0x8007_0002 | 0x8007_0003 | 0x8007_0490)
}

/// HKCU values through the Win32 registry API.
#[cfg(windows)]
pub mod registry {
    use super::Value;
    use std::{io, ptr};
    use windows_sys::Win32::System::Registry::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn check(code: u32) -> io::Result<()> {
        if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
    }

    pub fn write(parent: &str, key: &str, values: &[(&str, Value)]) -> io::Result<()> {
        let path = wide(&format!("{parent}\\{key}"));
        let mut handle: HKEY = ptr::null_mut();
        unsafe {
            check(RegCreateKeyExW(
                HKEY_CURRENT_USER, path.as_ptr(), 0, ptr::null(), REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE, ptr::null(), &mut handle, ptr::null_mut(),
            ))?;
            let result = values.iter().try_for_each(|(name, value)| {
                let name = wide(name);
                check(match value {
                    Value::Text(text) => {
                        let data = wide(text);
                        RegSetValueExW(handle, name.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
                    }
                    Value::Number(n) => {
                        RegSetValueExW(handle, name.as_ptr(), 0, REG_DWORD, (n as *const u32).cast(), 4)
                    }
                })
            });
            RegCloseKey(handle);
            result
        }
    }

    /// One value, or None when the key or the value is missing.
    pub fn read(parent: &str, key: &str, name: &str) -> Option<Value> {
        let path = wide(&format!("{parent}\\{key}"));
        let name = wide(name);
        let mut handle: HKEY = ptr::null_mut();
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_QUERY_VALUE, &mut handle) != 0 {
                return None;
            }
            let (mut kind, mut size) = (0u32, 0u32);
            let mut value = None;
            if RegQueryValueExW(handle, name.as_ptr(), ptr::null(), &mut kind, ptr::null_mut(), &mut size) == 0 {
                let mut data = vec![0u8; size as usize];
                if RegQueryValueExW(handle, name.as_ptr(), ptr::null(), &mut kind, data.as_mut_ptr(), &mut size) == 0 {
                    value = match kind {
                        REG_DWORD if size == 4 => Some(Value::Number(u32::from_le_bytes(data[..4].try_into().unwrap()))),
                        REG_SZ => {
                            let units: Vec<u16> = data[..size as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                            Some(Value::Text(String::from_utf16_lossy(&units).trim_end_matches('\0').to_owned()))
                        }
                        _ => None,
                    };
                }
            }
            RegCloseKey(handle);
            value
        }
    }

    /// Deletes a key and everything under it. A missing key is deleted.
    pub fn delete(parent: &str, key: &str) -> io::Result<()> {
        let path = wide(&format!("{parent}\\{key}"));
        match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, path.as_ptr()) } {
            0 | 2 => Ok(()),
            code => check(code),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(dir: &Path) {
        fs::create_dir_all(executable(dir).parent().unwrap()).unwrap();
        fs::write(executable(dir), vec![7u8; 3000]).unwrap();
        fs::write(dir.join(".bareed-version"), VERSION).unwrap();
        fs::write(dir.join(UNINSTALLER), vec![1u8; 5000]).unwrap();
    }

    #[test]
    fn entry_lists_bareed_for_settings_and_programs_and_features() {
        let dir = Path::new(r"C:\Users\someone\AppData\Local").join("Programs/Bareed/current");
        let values = entry(&dir, 2048);
        let get = |name: &str| values.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone()).unwrap();
        let text = |s: &str| Value::Text(s.into());
        assert_eq!(get("DisplayName"), text("Bareed"));
        assert_eq!(get("DisplayVersion"), text(VERSION));
        assert_eq!(get("Publisher"), text("Hamza Labs"));
        assert_eq!(get("DisplayIcon"), text(r"C:\Users\someone\AppData\Local\Programs\Bareed\current\Bareed.exe,0"));
        assert_eq!(get("InstallLocation"), text(r"C:\Users\someone\AppData\Local\Programs\Bareed"));
        assert_eq!(get("EstimatedSize"), Value::Number(2048));
        assert_eq!(get("UninstallString"), text(r#""C:\Users\someone\AppData\Local\Programs\Bareed\current\BareedUninstall.exe""#));
        assert_eq!(get("QuietUninstallString"), text(r#""C:\Users\someone\AppData\Local\Programs\Bareed\current\BareedUninstall.exe" --quiet"#));
        assert_eq!(get("NoModify"), Value::Number(1));
        assert_eq!(get("NoRepair"), Value::Number(1));
    }

    #[test]
    fn size_counts_the_app_folder_in_kib() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("current");
        fixture(&dir);
        let total = 3000 + VERSION.len() as u64 + 5000;
        assert_eq!(size(&dir) as u64, total.div_ceil(1024));
    }

    #[test]
    fn only_a_bareed_test_key_can_stand_in_for_the_registry() {
        assert_eq!(test_parent(r"HKCU\Software\BareedTest-1f2e").as_deref(), Some(r"Software\BareedTest-1f2e\Uninstall"));
        assert_eq!(test_parent(r"Software\BareedTest-ab-12\").as_deref(), Some(r"Software\BareedTest-ab-12\Uninstall"));
        for wrong in ["", r"Software\Microsoft\Windows\CurrentVersion", r"Software\BareedTest-", r"Software\BareedTest-x\..\Microsoft", r"HKLM\Software\BareedTest-1"] {
            assert_eq!(test_parent(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn removes_only_what_setup_put_in_the_install_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        for dir in ["current", ".bareed-previous", ".bareed-stage-aB3dE9", "providers"] {
            fixture(&base.join(dir));
        }
        for file in [".bareed-quit", ".bareed-update-failed", ".bareed-install.lock", "notes.txt"] {
            fs::write(base.join(file), b"x").unwrap();
        }
        fs::create_dir(base.join("Other")).unwrap();
        let names: Vec<_> = program_files(base)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [
            ".bareed-previous", ".bareed-quit", ".bareed-stage-aB3dE9", ".bareed-update-failed", "current", "providers",
        ]);
    }

    #[test]
    fn staged_updates_are_the_downloaded_setups_only() {
        let temp = tempfile::tempdir().unwrap();
        let updates = temp.path().join("updates");
        fs::create_dir(&updates).unwrap();
        fs::write(updates.join("BareedSetup-a1b2c3.exe"), b"x").unwrap();
        fs::create_dir(updates.join("BareedSetup-d4e5f6")).unwrap();
        fs::write(updates.join("release"), b"0.6.52").unwrap();
        let names: Vec<_> = staged_updates(&updates)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["BareedSetup-a1b2c3.exe", "BareedSetup-d4e5f6"]);
        assert!(staged_updates(&temp.path().join("missing")).is_empty());
    }

    #[test]
    fn a_container_that_is_not_there_counts_as_deleted() {
        assert!(not_found(0x8007_0002u32 as i32));
        assert!(not_found(0x8007_0490u32 as i32));
        assert!(!not_found(0x8007_0005u32 as i32));
        #[cfg(windows)]
        delete_container(&format!("bareed.test.{}", uuid::Uuid::new_v4().simple())).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn deletes_an_app_container_profile_by_name() {
        use windows_sys::Win32::Security::{FreeSid, Isolation::CreateAppContainerProfile, PSID};
        // HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)
        const EXISTS: u32 = 0x8007_00B7;
        let name = format!("bareed.test.{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let create = || unsafe {
            let mut sid: PSID = std::ptr::null_mut();
            let hr = CreateAppContainerProfile(wide.as_ptr(), wide.as_ptr(), wide.as_ptr(), std::ptr::null(), 0, &mut sid);
            if !sid.is_null() {
                FreeSid(sid);
            }
            hr as u32
        };
        assert_eq!(create(), 0, "could not make the throwaway container {name}");
        assert_eq!(create(), EXISTS);
        delete_container(&name).unwrap();
        // Gone: making it again succeeds instead of finding it.
        let again = create();
        delete_container(&name).unwrap();
        assert_eq!(again, 0);
        delete_container(&name).unwrap();
    }

    /// A temporary HKCU key, deleted when the test ends however it ends.
    #[cfg(windows)]
    struct TestKey(String);
    #[cfg(windows)]
    impl Drop for TestKey {
        fn drop(&mut self) {
            let (parent, key) = self.0.rsplit_once('\\').unwrap();
            registry::delete(parent, key).unwrap();
        }
    }

    #[cfg(windows)]
    fn test_key() -> TestKey {
        TestKey(format!(r"Software\BareedTest-{}", uuid::Uuid::new_v4().simple()))
    }

    #[cfg(windows)]
    #[test]
    fn registry_entry_round_trips_and_deletes() {
        let key = test_key();
        let parent = test_parent(&key.0).unwrap();
        let dir = Path::new(r"C:\Users\someone\AppData\Local\Programs\Bareed\current");
        registry::write(&parent, NAME, &entry(dir, 4096)).unwrap();
        for (name, value) in entry(dir, 4096) {
            assert_eq!(registry::read(&parent, NAME, name), Some(value), "{name}");
        }
        registry::delete(&parent, NAME).unwrap();
        assert_eq!(registry::read(&parent, NAME, "DisplayName"), None);
        registry::delete(&parent, NAME).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn uninstalls_a_temporary_install_and_keeps_the_mail() {
        let key = test_key();
        let parent = test_parent(&key.0).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("Local/Programs/Bareed");
        let dir = base.join("current");
        fixture(&dir);
        fixture(&base.join(".bareed-previous"));
        fs::write(base.join(".bareed-quit"), b"").unwrap();
        let start_menu = temp.path().join("Start Menu");
        let desktop = temp.path().join("Desktop");
        fs::create_dir_all(&start_menu).unwrap();
        fs::create_dir_all(&desktop).unwrap();
        fs::write(start_menu.join("Bareed.lnk"), b"link").unwrap();
        // A desktop shortcut to this install goes; one elsewhere stays.
        let to_this: Vec<u8> = windows_path(&executable(&dir)).encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(desktop.join("Bareed.lnk"), to_this).unwrap();
        let profile = temp.path().join("Local/Bareed/Desktop");
        fs::create_dir_all(profile.join("updates/BareedSetup-q1w2e3")).unwrap();
        fs::write(profile.join("updates/BareedSetup-a1b2c3.exe"), b"x").unwrap();
        fs::write(profile.join("updates/release"), b"watermark").unwrap();
        fs::write(profile.join("mail.rocks"), b"mail").unwrap();
        let packages = temp.path().join("Local/Packages");
        fs::create_dir_all(packages.join(CONTAINER).join("AC")).unwrap();
        fs::create_dir_all(packages.join("someone.else")).unwrap();
        // Registered as install and update do.
        let scope = Scope { registry: Some(parent.clone()), container: false, desktop: Some(desktop.clone()) };
        register(&dir, &scope).unwrap();
        assert_eq!(registry::read(&parent, NAME, "EstimatedSize"), Some(Value::Number(size(&dir))));
        // The uninstaller Settings started is still running from the app
        // folder: here a copy of cmd.exe that waits on its input.
        fs::copy(env::var_os("ComSpec").unwrap(), dir.join(UNINSTALLER)).unwrap();
        let _running = Running(
            std::process::Command::new(dir.join(UNINSTALLER))
                .arg("/d")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let parked = || -> Vec<PathBuf> {
            fs::read_dir(env::temp_dir()).unwrap().flatten().map(|e| e.path())
                .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("BareedUninstall-") && p.is_file())
                .collect()
        };
        let before = parked();
        let mut plan = Plan {
            dir: dir.clone(),
            scope,
            start_menu: Some(start_menu.clone()),
            profile: profile.clone(),
            packages: Some(packages.clone()),
            delete_data: false,
        };
        let mut heard = Vec::new();
        let problems = run(&plan, &AtomicBool::new(false), Some(Duration::from_secs(5)), |m, _| heard.push(m.to_owned())).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(heard, ["Removing Bareed..."]);
        assert!(!base.exists(), "install folder left: {:?}", fs::read_dir(&base).map(|d| d.count()));
        assert!(!start_menu.join("Bareed.lnk").exists() && !desktop.join("Bareed.lnk").exists());
        assert!(!profile.join("updates/BareedSetup-a1b2c3.exe").exists() && !profile.join("updates/BareedSetup-q1w2e3").exists());
        assert_eq!(fs::read(profile.join("mail.rocks")).unwrap(), b"mail");
        assert_eq!(fs::read(profile.join("updates/release")).unwrap(), b"watermark");
        assert!(!packages.join(CONTAINER).exists() && packages.join("someone.else").exists());
        assert_eq!(registry::read(&parent, NAME, "DisplayName"), None);
        // Its image moved out of the way, to go when it exits.
        let moved: Vec<_> = parked().into_iter().filter(|p| !before.contains(p)).collect();
        assert_eq!(moved.len(), 1);
        drop(_running);
        fs::remove_file(&moved[0]).unwrap();

        // Asked to, a second uninstall also takes the mail; nothing else is
        // left to remove and that is no failure.
        fs::write(desktop.join("Bareed.lnk"), b"someone else's").unwrap();
        plan.delete_data = true;
        run(&plan, &AtomicBool::new(false), Some(Duration::from_secs(5)), |_, _| {}).unwrap();
        assert!(!temp.path().join("Local/Bareed").exists());
        assert!(desktop.join("Bareed.lnk").exists());
    }

    /// A child process this test started, stopped when the test ends.
    #[cfg(windows)]
    struct Running(std::process::Child);
    #[cfg(windows)]
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_running_bareed_keeps_its_files_until_it_closes() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("Programs/Bareed/current");
        fixture(&dir);
        let running = lock(&dir).unwrap();
        running.lock_shared().unwrap();
        let plan = Plan {
            dir: dir.clone(),
            scope: Scope::isolated(),
            start_menu: None,
            profile: temp.path().join("profile"),
            packages: None,
            delete_data: false,
        };
        let error = run(&plan, &AtomicBool::new(false), Some(Duration::from_millis(400)), |_, _| {}).unwrap_err();
        assert_eq!(error.to_string(), "Timed out waiting for Bareed to close.");
        assert!(executable(&dir).is_file());
        drop(running);
        run(&plan, &AtomicBool::new(false), Some(Duration::from_secs(5)), |_, _| {}).unwrap();
        assert!(!dir.exists());
    }
}
