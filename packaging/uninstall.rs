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
    thread,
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
    /// The user's own folders, where the running uninstaller may wait when
    /// the install is a link to another drive.
    pub own: Vec<PathBuf>,
}

impl Scope {
    pub fn isolated() -> Scope {
        Scope { registry: None, container: false, desktop: None, own: Vec::new() }
    }

    #[cfg(windows)]
    pub fn system() -> Scope {
        use windows_sys::Win32::UI::Shell::FOLDERID_Desktop;
        match env::var(TEST_ROOT) {
            Ok(root) => Scope { registry: test_parent(&root), ..Scope::isolated() },
            Err(_) => {
                use windows_sys::Win32::UI::Shell::{
                    FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData, FOLDERID_Profile,
                    FOLDERID_RoamingAppData,
                };
                let own = [&FOLDERID_LocalAppData, &FOLDERID_RoamingAppData, &FOLDERID_Profile, &FOLDERID_Documents, &FOLDERID_Downloads];
                Scope {
                    registry: Some(UNINSTALL_KEY.into()),
                    container: true,
                    desktop: known(&FOLDERID_Desktop),
                    own: own.into_iter().filter_map(known).collect(),
                }
            }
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

/// Only known backup and stage layouts are candidates for inspection.
pub fn program_files(base: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(base) else { return Vec::new() };
    let mut paths: Vec<_> = entries.flatten().filter(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        matches!(name.as_ref(), ".bareed-previous" | ".bareed-unfinished-uninstall")
            || name.strip_prefix(".bareed-stage-").is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    }).map(|e| e.path()).collect();
    paths.sort();
    paths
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
    /// The temporary folder which holds the worker image.
    pub worker: PathBuf,
    pub delete_data: bool,
    /// Words problems and errors, in Arabic when the window is. `{0}` takes
    /// the second argument.
    pub say: Say,
}

pub type Say = fn(&str, &str) -> String;
pub fn english(text: &str, arg: &str) -> String {
    text.replace("{0}", arg)
}

/// Every string this file passes to `Plan::say`.
pub const TEXT: &[&str] = &[
    "Some files could not be removed: {0}",
    "another program is using it",
    "access was denied",
    "Unable to delete the attachment viewer's container. {0}",
    "Windows answered {0}.",
    "Bareed could not be taken off the list of installed apps. {0}",
    "Windows could not finish this step.",
];

/// What uninstall left behind.
#[derive(Debug, Default)]
pub struct Done {
    /// Items that stayed without harm, such as a shortcut.
    pub problems: Vec<String>,
    pub links: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    /// A still-mapped image which Windows could not release.
    pub parked: Option<PathBuf>,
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
            worker: worker().unwrap_or_else(env::temp_dir),
            delete_data: false,
            say: english,
        })
    }

    /// Why Windows refused, without Rust's English error number. Windows
    /// words the rest in its own language.
    fn reason(&self, e: &io::Error) -> String {
        match e.raw_os_error() {
            Some(32 | 33) => (self.say)("another program is using it", ""),
            Some(5) => (self.say)("access was denied", ""),
            Some(_) => {
                let text = e.to_string();
                (self.say)(text.split(" (os error ").next().unwrap_or_default().trim(), "")
            }
            None if e.kind() == io::ErrorKind::PermissionDenied => (self.say)("access was denied", ""),
            // An error worded by a library rather than by Windows: in Arabic,
            // a general sentence rather than English.
            None => {
                const GENERAL: &str = "Windows could not finish this step.";
                let text = e.to_string();
                let said = (self.say)(&text, "");
                if said == text && (self.say)(GENERAL, "") != GENERAL { (self.say)(GENERAL, "") } else { said }
            }
        }
    }

    fn item(&self, path: &Path, e: &io::Error) -> String {
        format!("{} ({})", shown(path), self.reason(e))
    }

    /// An error in the window's language. Cancelling is no error to show, so
    /// it keeps the text callers look for.
    pub fn explain(&self, e: Box<dyn std::error::Error>) -> String {
        match e.downcast_ref::<io::Error>() {
            Some(e) => self.reason(e),
            None if e.to_string() == CANCELLED => CANCELLED.into(),
            None => (self.say)(&e.to_string(), ""),
        }
    }

    fn unfinished(&self, left: &[String]) -> Box<dyn std::error::Error> {
        (self.say)("Some files could not be removed: {0}", &left.join("; ")).into()
    }
}

/// What `closing::close` answers when the user cancels.
pub const CANCELLED: &str = "Installation cancelled";

/// How often to retry a busy file, SETTLE_DELAY apart: 30 seconds, and less
/// in tests, which hold files open on purpose.
const PATIENCE: u32 = if cfg!(test) { 12 } else { SETTLE_RETRIES };

/// Like `closing::settle`, but keeps Windows' error code and can't be
/// cancelled.
fn patient<T>(mut step: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut tries = 0;
    loop {
        match step() {
            Err(e) if tries < PATIENCE && closing::busy(&e) => {
                tries += 1;
                thread::sleep(SETTLE_DELAY);
            }
            other => return other,
        }
    }
}

pub fn shown(path: &Path) -> String {
    let text = windows_path(path);
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

#[path = "../src/verified_file.rs"]
pub(crate) mod verified_file;
#[path = "shortcut.rs"]
pub(crate) mod shortcut;
use verified_file::{first_link, pin, reparse, unlink, verified};
use sha2::{Digest, Sha256};

fn digest(mut file: &fs::File) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn expected(name: &str) -> io::Result<Option<String>> {
    #[cfg(test)]
    {
        // The same payload as fixture(), plus the running-image stand-in.
        let bytes = match name {
            "Bareed.exe" => vec![7; 3000],
            ".bareed-version" => VERSION.as_bytes().to_vec(),
            "README.md" => b"read me".to_vec(),
            UNINSTALLER => return digest(&fs::File::open(system_folder().unwrap().join("cmd.exe"))?).map(Some),
            _ => return Ok(None),
        };
        Ok(Some(format!("{:x}", Sha256::digest(bytes))))
    }
    #[cfg(not(test))]
    {
        if name == UNINSTALLER {
            return digest(&fs::File::open(env::current_exe()?)?).map(Some);
        }
        Ok(option_env!("BAREED_FILES").unwrap_or("").split(';')
            .filter_map(|line| line.split_once(':'))
            .find(|(file, _)| *file == name).map(|(_, hash)| hash.to_owned()))
    }
}

// The Windows payload is flat. No recursive descent into arbitrary folders.
fn remove_app(dir: &Path, running: bool, done: &mut Done, plan: &Plan) -> io::Result<()> {
    let guard = pin(dir)?;
    let mut entries = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    if entries.is_empty() {
        done.kept.push(dir.to_owned());
        return Ok(());
    }
    entries.sort_by_key(|e| (e.file_name() == ".bareed-version", e.file_name() == "Bareed.exe"));
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        if running && name == UNINSTALLER && plain(&path, false) { continue; }
        let meta = fs::symlink_metadata(&path)?;
        if reparse(&meta) {
            if running { done.kept.push(path); continue; }
            unlink(&path)?;
            done.links.push(path);
            continue;
        }
        if meta.is_file() {
            if let Some(hash) = expected(&name.to_string_lossy())? {
                match patient(|| verified(&path, |f| Ok(digest(f)? == hash))) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e) => return Err(io::Error::other(plan.item(&path, &e))),
                }
            }
        }
        done.kept.push(path);
    }
    drop(guard);
    if !running {
        remove_if_empty(dir)?;
    }
    Ok(())
}

fn remove_if_empty(dir: &Path) -> io::Result<()> {
    match fs::remove_dir(dir) {
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty) => Ok(()),
        other => other,
    }
}

fn program_folder(path: &Path, done: &mut Done, plan: &Plan) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if reparse(&meta) {
        unlink(path)?;
        done.links.push(path.to_owned());
    } else if meta.is_dir() {
        let name = path.file_name().unwrap().to_string_lossy();
        if name.starts_with(".bareed-stage-") {
            let guard = pin(path)?;
            let mut contents = fs::read_dir(path)?.peekable();
            if contents.peek().is_none() {
                done.kept.push(path.to_owned());
                return Ok(());
            }
            for item in contents {
                let child = item?.path();
                if child.file_name().is_some_and(|n| n == "app" || n == "ready") && plain(&child, true) {
                    remove_app(&child, false, done, plan)?;
                } else {
                    done.kept.push(child);
                }
            }
            drop(guard);
            remove_if_empty(path)?;
        } else {
            remove_app(path, false, done, plan)?;
        }
    } else {
        done.kept.push(path.to_owned());
    }
    Ok(())
}

// Accept local absolute paths only. Opening a shortcut must never cause
// a network lookup, traverse a junction or reinterpret a device path.
fn local_path(path: &Path, directory: bool) -> bool {
    use std::path::{Component, Prefix};
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        && parts.next() == Some(Component::RootDir)
        && parts.all(|c| matches!(c, Component::Normal(n) if n.to_str().is_some_and(|s|
            !s.ends_with(['.', ' ']) && !s.contains([':', '"', '\0']))))
        && (directory || !path.as_os_str().to_string_lossy().ends_with(['/', '\\']))
}

fn file_id(file: &fs::File) -> io::Result<(u64, [u8; 16])> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FileIdInfo, GetFileInformationByHandleEx, FILE_ID_INFO};
    let mut info = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(file.as_raw_handle(), FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(), size_of::<FILE_ID_INFO>() as u32)
    } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn same_path(actual: &Path, wanted: &Path, directory: bool) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES};
    if !local_path(actual, directory) || !local_path(wanted, directory) { return false; }
    let compare = || -> io::Result<bool> {
        let parent = |p: &Path| pin(if directory { p } else { p.parent().ok_or(io::ErrorKind::InvalidInput)? });
        let a = parent(actual)?;
        let b = parent(wanted)?;
        let same_parent = || -> io::Result<bool> {
            Ok(file_id(a.last().ok_or(io::ErrorKind::InvalidInput)?)?
                == file_id(b.last().ok_or(io::ErrorKind::InvalidInput)?)?)
        };
        if directory { return same_parent(); }
        let open = |path: &Path| fs::File::options().access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path);
        match (open(actual), open(wanted)) {
            (Ok(left), Ok(right)) => {
                for f in [&left, &right] {
                    let meta = f.metadata()?;
                    if !meta.is_file() || reparse(&meta) { return Ok(false); }
                }
                Ok(file_id(&left)? == file_id(&right)?)
            }
            // A retry can find both leaf names gone. Resolve every parent
            // component, including short names. Never guess a missing alias.
            (Err(l), Err(r)) if l.kind() == io::ErrorKind::NotFound && r.kind() == io::ErrorKind::NotFound => {
                Ok(same_parent()? && actual.file_name().is_some_and(|name|
                    wanted.file_name().is_some_and(|other| name.eq_ignore_ascii_case(other))))
            }
            _ => Ok(false),
        }
    };
    compare().unwrap_or(false)
}

// Parse through the shell with a stable file, then require identical bytes
// under the deletion handle. The icon and description are never targets.
fn shortcut_digest(link: &Path, target: &Path) -> io::Result<Option<String>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    let _guard = pin(link.parent().unwrap())?;
    let f = fs::File::options().read(true).share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(link)?;
    let meta = f.metadata()?;
    if reparse(&meta) || !meta.is_file() || meta.len() > 65536 || meta.len() < 76 {
        return Ok(None);
    }
    use std::io::{Read, Seek};
    let mut reader = &f;
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    if !shortcut::complete(&bytes) { return Ok(None); }
    reader.rewind()?;
    if !shortcut::target(link).is_some_and(|path| same_path(&path, target, false)) { return Ok(None); }
    digest(&f).map(Some)
}

fn checked_shortcuts(plan: &Plan, done: &mut Done) -> Vec<(PathBuf, String)> {
    let mut checked = Vec::new();
    for folder in plan.start_menu.iter().chain(plan.scope.desktop.iter()) {
        let link = folder.join("Bareed.lnk");
        let mut attempt = || -> io::Result<bool> {
            if first_link(&link)?.is_some() { return Ok(false); }
            let Some(hash) = shortcut_digest(&link, &executable(&plan.dir))? else { return Ok(false) };
            checked.push((link.clone(), hash));
            Ok(true)
        };
        match attempt() {
            Ok(true) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => done.kept.push(link),
        }
    }
    checked
}

// A checked box authorizes only this profile, never the target of a link.
// Keep parent directories pinned while enumerating each level.
fn remove_mail(path: &Path, done: &mut Done) -> io::Result<()> {
    if let Some(link) = first_link(path)? {
        if link != path && Some(link.as_path()) != path.parent() {
            done.kept.push(link);
            return Ok(());
        }
        unlink(&link)?;
        done.links.push(link);
        return Ok(());
    }
    if !path.try_exists()? { return Ok(()); }
    if !plain(path, true) {
        done.kept.push(path.to_owned());
        return Ok(());
    }
    let mut stack = vec![(path.to_owned(), false)];
    while let Some((p, visited)) = stack.pop() {
        let _parent = pin(p.parent().unwrap())?;
        let meta = match fs::symlink_metadata(&p) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        if reparse(&meta) {
            unlink(&p)?;
            done.links.push(p);
        } else if meta.is_file() {
            if !verified(&p, |_| Ok(true))? { return Err(io::Error::other(shown(&p))); }
        } else if visited {
            fs::remove_dir(&p)?;
        } else {
            let _guard = pin(&p)?;
            stack.push((p.clone(), true));
            let mut items = fs::read_dir(&p)?.collect::<io::Result<Vec<_>>>()?;
            items.sort_by_key(|e| (e.file_name() != "vault", e.file_name() != "mail.rocks"));
            for item in items { stack.push((item.path(), false)); }
        }
    }
    Ok(())
}

fn clean_profile(plan: &Plan, done: &mut Done) -> io::Result<()> {
    if plan.delete_data {
        return remove_mail(&plan.profile, done);
    }
    let updates = plan.profile.join("updates");
    if let Some(link) = first_link(&updates)? {
        done.kept.push(link);
        return Ok(());
    }
    if !plain(&updates, true) { return Ok(()); }
    let _guard = pin(&updates)?;
    for item in fs::read_dir(&updates)? {
        let item = item?;
        if item.file_name().to_string_lossy().starts_with("BareedSetup-")
            && !verified_file::remove_download(&item.path()).unwrap_or(false) {
            done.kept.push(item.path());
        }
    }
    Ok(())
}

fn owns_entry(dir: &Path, read: impl Fn(&str) -> Option<Value>) -> bool {
    let command = |key, suffix| {
        let Some(Value::Text(text)) = read(key) else { return false };
        text.strip_prefix('"').and_then(|p| p.strip_suffix(suffix))
            .is_some_and(|path| same_path(Path::new(path), &dir.join(UNINSTALLER), false))
    };
    command("UninstallString", "\"") && command("QuietUninstallString", "\" --quiet")
        && matches!(read("InstallLocation"), Some(Value::Text(path))
            if same_path(Path::new(&path), dir.parent().unwrap(), true))
        && read("Publisher") == Some(Value::Text("Hamza Labs".into()))
}

/// The last steps: the uninstaller, the app's folder and the entry in
/// Settings > Apps. If one fails, the others are put back, so the entry
/// always runs an uninstaller that is there.
fn finish(plan: &Plan, done: &mut Done) -> Result<Option<PathBuf>> {
    let dir = &plan.dir;
    let running = dir.join(UNINSTALLER);
    // Get file IDs before parking the image and removing its directory.
    // Require the same registration again at deletion time.
    let registration = |parent: &str| ["UninstallString", "QuietUninstallString", "InstallLocation", "Publisher"]
        .map(|key| (key, registry::read(parent, NAME, key)));
    let owned = plan.scope.registry.as_deref().map(registration).filter(|values| {
        owns_entry(dir, |key| values.iter().find(|(name, _)| *name == key).and_then(|(_, v)| v.clone()))
    });
    let failed = |path: &Path, e: &io::Error| plan.unfinished(&[plan.item(path, e)]);
    let guard = if plain(dir, true) { Some(pin(dir)?) } else { None };
    let parked = if guard.is_some() && plain(&running, false) {
        let hash = expected(UNINSTALLER)?;
        let matches = |file: &fs::File| -> io::Result<bool> { Ok(Some(digest(file)?) == hash) };
        let check = |p: &Path| -> io::Result<bool> {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
            let _guard = pin(p.parent().unwrap())?;
            let f = fs::File::options().read(true).share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(p)?;
            if reparse(&f.metadata()?) { return Ok(false); }
            matches(&f)
        };
        if !check(&running).map_err(|e| failed(&running, &e))? {
            done.kept.push(running.clone());
            None
        } else {
            let parked = park(&running, &plan.worker, &plan.scope.own).map_err(|e| failed(&running, &e))?;
            // A replacement between the first check and rename must be put back.
            if check(&parked).unwrap_or(false) {
                Some(parked)
            } else {
                let kept = if !running.exists() && rename_new(&parked, &running).is_ok() { running.clone() } else { parked };
                done.kept.push(kept);
                None
            }
        }
    } else { None };
    drop(guard);
    let restore = || {
        if let Some(parked) = &parked {
            let _ = fs::create_dir(dir);
            if patient(|| rename_new(parked, &running)).is_ok() {
                unpark(parked, &plan.worker);
            }
        }
    };
    // Only an empty folder or a link is left here.
    if let Err(e) = match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) if done.kept.iter().any(|p| p == dir) => Ok(()),
        Ok(_) => patient(|| remove_if_empty(dir)),
    } {
        restore();
        return Err(failed(dir, &e));
    }
    #[cfg(windows)]
    if let Some(parent) = &plan.scope.registry {
        if owned.as_ref() != Some(&registration(parent)) {
            if registry::read(parent, NAME, "UninstallString").is_some()
                || registry::read(parent, NAME, "Publisher").is_some() {
                done.kept.push(PathBuf::from(format!(r"HKCU\{parent}\{NAME}")));
            }
        } else if let Err(e) = registry::delete(parent, NAME) {
            restore();
            let reason = plan.reason(&e);
            return Err((plan.say)("Bareed could not be taken off the list of installed apps. {0}", &reason).into());
        }
    }
    Ok(parked.filter(|parked| {
        let gone = verified(parked, |f| Ok(Some(digest(f)?) == expected(UNINSTALLER)?)).unwrap_or(false);
        if gone {
            unpark(parked, &plan.worker);
        }
        if !gone {
            // Never schedule a later recursive deletion by path. The image
            // may still be mapped by the process waiting for this worker.
            done.kept.push(parked.to_owned());
        }
        !gone
    }))
}

/// Removes Bareed and says what could be left behind without harm. Fails,
/// and keeps the registration for retry if a verified program file is busy.
pub fn run(
    plan: &Plan,
    cancel: &AtomicBool,
    limit: Option<Duration>,
    mut notify: impl FnMut(&str, bool),
) -> Result<Done> {
    let dir = &plan.dir;
    let base = dir.parent().unwrap();
    let mut done = Done::default();
    if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err(CANCELLED.into()); }
    if let Some(link) = first_link(base)? {
        // An ancestor may be shared by other apps. Do not remove or traverse it.
        if link == base {
            unlink(&link)?;
            done.links.push(link);
        } else {
            done.kept.push(link);
        }
        return Ok(done);
    }
    let base_guard = if base.exists() { Some(pin(base)?) } else { None };
    let lock = if base_guard.is_some() {
        for name in [".bareed-install.lock", ".bareed-quit"] {
            let path = base.join(name);
            if first_link(&path)?.is_some() {
                unlink(&path)?;
                done.links.push(path);
            }
        }
        Some(closing::close(dir, cancel, true, limit, &mut notify).map_err(|e| plan.explain(e))?)
    } else {
        None
    };
    if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err(CANCELLED.into()); }
    notify("Removing Bareed...", false);
    let failed = |path: &Path, e: io::Error| plan.unfinished(&[plan.item(path, &e)]);
    if base_guard.is_some() {
        #[cfg(not(test))]
        if let Some(app) = expected("Bareed.exe")? {
            let path = base.join(format!(".bareed-files-{app}"));
            if plain(&path, false) {
                let files = option_env!("BAREED_FILES").unwrap_or("");
                let image = expected(UNINSTALLER)?.unwrap_or_default();
                let receipt = format!("{files}{UNINSTALLER}:{image};");
                let receipt = format!("{:x}\n{receipt}", Sha256::digest(receipt.as_bytes()));
                let hash = format!("{:x}", Sha256::digest(receipt.as_bytes()));
                let _ = verified(&path, |file| Ok(digest(file)? == hash));
            }
        }
        let folders = program_files(base);
        for item in fs::read_dir(base)? {
            let item = item?;
            let path = item.path();
            if folders.contains(&path) {
                program_folder(&path, &mut done, plan).map_err(|e| failed(&path, e))?;
            } else if !item.file_name().eq_ignore_ascii_case("current")
                && item.file_name() != ".bareed-install.lock" {
                done.kept.push(path);
            }
        }
    }
    let checked = checked_shortcuts(plan, &mut done);
    if let Some(link) = first_link(dir)? {
        unlink(&link)?;
        done.links.push(link);
    } else if plain(dir, true) {
        remove_app(dir, true, &mut done, plan).map_err(|e| plan.unfinished(&[e.to_string()]))?;
    }
    for (link, hash) in checked {
        if !verified(&link, |f| Ok(digest(f)? == hash)).unwrap_or(false) {
            done.kept.push(link);
        }
    }
    clean_profile(plan, &mut done).map_err(|e| failed(&plan.profile, e))?;
    if plan.scope.container {
        // Only remove the registered Windows container. A directory in
        // Packages with a similar name is not proof of ownership.
        if let Err(hr) = delete_container(CONTAINER) {
            let answer = (plan.say)("Windows answered {0}.", &format!("0x{hr:08X}"));
            done.problems.push((plan.say)("Unable to delete the attachment viewer's container. {0}", &answer));
        }
    }
    done.parked = finish(plan, &mut done)?;
    drop(lock);
    drop(base_guard);
    for path in &done.kept { eprintln!("Bareed kept {}", shown(path)); }
    for path in &done.links { eprintln!("Bareed removed only the link {}", shown(path)); }
    #[cfg(all(windows, not(test)))]
    unsafe {
        use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_FLUSH, SHCNF_IDLIST};
        SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST | SHCNF_FLUSH, std::ptr::null(), std::ptr::null());
    }
    for problem in &done.problems {
        eprintln!("Bareed uninstall: {problem}");
    }
    Ok(done)
}

// Windows rename normally replaces a destination. A file created while
// rolling back an uninstall must never be overwritten.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(from), wide(to));
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Moves a running image out of the install folder, which Windows allows only
/// on the same drive: into the folder this copy runs from, so it goes with
/// it, or, when that is on another drive, into a new folder next to the
/// install, in one of the user's own folders, or at the top of the drive.
/// Returns where it went.
fn park(path: &Path, worker: &Path, own: &[PathBuf]) -> io::Result<PathBuf> {
    let name = format!("{WORKER}{}.exe", uuid::Uuid::new_v4().simple());
    let beside = worker.join(&name);
    if pin(worker).is_ok_and(|_guard| rename_new(path, &beside).is_ok()) {
        return Ok(beside);
    }
    // <programs>/Bareed/current/BareedUninstall.exe. When Bareed is a link to
    // another drive, a folder of the user's own on that drive, or else its
    // top, is on the uninstaller's drive. The folder the link points to and
    // the one around it are not used: a folder left there would keep them,
    // and the link, from going.
    let base = path.ancestors().nth(2).ok_or(io::ErrorKind::NotFound)?;
    let mut places: Vec<PathBuf> = base.parent().map(Path::to_owned).into_iter().collect();
    if let Ok(real) = fs::canonicalize(base) {
        let top = real.ancestors().last().unwrap_or(&real);
        let allowed = |place: &Path| !place.starts_with(&real) && Some(place) != real.parent();
        for place in own.iter().filter_map(|p| fs::canonicalize(p).ok()) {
            if place.starts_with(top) && allowed(&place) && !places.contains(&place) {
                places.push(place);
            }
        }
        if top != real && allowed(top) {
            places.push(top.to_owned());
        }
    }
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for place in places {
        let Ok(_guard) = pin(&place) else { continue };
        let folder = place.join(format!("{WORKER}{}", uuid::Uuid::new_v4().simple()));
        if let Err(e) = fs::create_dir(&folder) {
            last = e;
            continue;
        }
        let parked = folder.join(&name);
        match patient(|| rename_new(path, &parked)) {
            Ok(()) => return Ok(parked),
            Err(e) => {
                let _ = fs::remove_dir(&folder);
                last = e;
            }
        }
    }
    Err(last)
}

/// Removes the folder `park` made next to the install, once it is empty.
fn unpark(parked: &Path, worker: &Path) {
    if let Some(folder) = parked.parent().filter(|f| *f != worker) {
        let _ = fs::remove_dir(folder);
    }
}

/// A running program cannot delete its own image. When started from the
/// install folder, as Settings > Apps does, run a copy from %TEMP% and wait
/// for it, so whoever started uninstall sees how it ended. Returns the
/// copy's exit code, or None when this process should uninstall itself.
#[cfg(windows)]
pub fn relocate(dir: &Path) -> Result<Option<i32>> {
    let exe = env::current_exe()?;
    if first_link(dir)?.is_some() { return Ok(None); }
    let inside = match (exe.canonicalize(), dir.parent().unwrap().canonicalize()) {
        (Ok(exe), Ok(base)) => exe.starts_with(base),
        _ => false,
    };
    if !inside {
        return Ok(None);
    }
    // Made here rather than by a library, so a failure keeps Windows' own
    // wording, in the user's language.
    let folder = env::temp_dir().join(format!("{WORKER}{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&folder)?;
    let copy = folder.join(UNINSTALLER);
    let mut source = fs::File::open(&exe)?;
    let mut output = fs::File::create_new(&copy)?;
    io::copy(&mut source, &mut output)?;
    drop(output);
    let expected = digest(&fs::File::open(&exe)?)?;
    let status = std::process::Command::new(&copy)
        .args(env::args_os().skip(1))
        .current_dir(env::temp_dir())
        .status()?;
    // After the worker exits its executable can be verified and deleted by
    // handle. Do not sweep the folder or queue a recursive command for later.
    let _ = verified(&copy, |file| Ok(digest(file)? == expected));
    let _ = fs::remove_dir(&folder);
    Ok(Some(status.code().unwrap_or(1)))
}

/// The folder of the copy `relocate` started, when this is that copy.
fn worker() -> Option<PathBuf> {
    let folder = env::current_exe().ok()?.parent()?.to_owned();
    folder.file_name()?.to_string_lossy().starts_with(WORKER).then_some(folder)
}

/// System32, asked of Windows rather than the environment.
#[cfg(windows)]
fn system_folder() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = [0u16; 260];
    let n = unsafe {
        windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32)
    } as usize;
    (n > 0 && n < buffer.len()).then(|| std::ffi::OsString::from_wide(&buffer[..n]).into())
}

/// Deletes an app container profile by name. One that is not there counts
/// as deleted. Fails with Windows' HRESULT.
#[cfg(windows)]
pub fn delete_container(name: &str) -> std::result::Result<(), u32> {
    use windows_sys::Win32::Security::Isolation::DeleteAppContainerProfile;
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let hr = unsafe { DeleteAppContainerProfile(wide.as_ptr()) };
    if hr >= 0 || not_found(hr) {
        return Ok(());
    }
    Err(hr as u32)
}

/// HRESULT_FROM_WIN32 of ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND and
/// ERROR_NOT_FOUND.
fn not_found(hr: i32) -> bool {
    matches!(hr as u32, 0x8007_0002 | 0x8007_0003 | 0x8007_0490)
}

// Unit tests cannot reach HKCU, including on an early error path.
#[cfg(test)]
pub mod registry {
    use super::Value;
    use std::{cell::RefCell, collections::BTreeMap, io};
    thread_local! {
        static KEYS: RefCell<BTreeMap<String, BTreeMap<String, Value>>> = const { RefCell::new(BTreeMap::new()) };
    }
    pub fn write(parent: &str, key: &str, values: &[(&str, Value)]) -> io::Result<()> {
        KEYS.with_borrow_mut(|keys| {
            let entry = keys.entry(format!(r"{parent}\{key}")).or_default();
            for (name, value) in values { entry.insert(name.to_string(), value.clone()); }
        });
        Ok(())
    }
    pub fn read(parent: &str, key: &str, name: &str) -> Option<Value> {
        KEYS.with_borrow(|keys| keys.get(&format!(r"{parent}\{key}"))?.get(name).cloned())
    }
    pub fn delete(parent: &str, key: &str) -> io::Result<()> {
        KEYS.with_borrow_mut(|keys| keys.remove(&format!(r"{parent}\{key}")));
        Ok(())
    }
}

/// HKCU values through the Win32 registry API.
#[cfg(all(windows, not(test)))]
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
                if size > 131072 { RegCloseKey(handle); return None; }
                let mut data = vec![0u8; size as usize];
                if RegQueryValueExW(handle, name.as_ptr(), ptr::null(), &mut kind, data.as_mut_ptr(), &mut size) == 0 {
                    value = match kind {
                        REG_DWORD if size == 4 => Some(Value::Number(u32::from_le_bytes(data[..4].try_into().unwrap()))),
                        REG_SZ if size % 2 == 0 => {
                            let units: Vec<u16> = data[..size as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                            units.strip_suffix(&[0]).and_then(|text| String::from_utf16(text).ok()).map(Value::Text)
                        }
                        _ => None,
                    };
                }
            }
            RegCloseKey(handle);
            value
        }
    }

    /// Refuse a key with unrelated subkeys.
    pub fn delete(parent: &str, key: &str) -> io::Result<()> {
        let path = wide(&format!("{parent}\\{key}"));
        match unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, path.as_ptr()) } {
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
        fs::copy(system_folder().unwrap().join("cmd.exe"), dir.join(UNINSTALLER)).unwrap();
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
        let total = 3000 + VERSION.len() as u64 + fs::metadata(dir.join(UNINSTALLER)).unwrap().len();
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
            ".bareed-previous", ".bareed-stage-aB3dE9",
        ]);
    }

    fn isolated_plan(root: &Path) -> Plan {
        let dir = root.join("Local/Programs/Bareed/current");
        fixture(&dir);
        Plan {
            dir, scope: Scope::isolated(), start_menu: Some(root.join("Menu")),
            profile: root.join("Local/Bareed/Desktop"), packages: None,
            worker: root.to_owned(), delete_data: false, say: english,
        }
    }

    #[test]
    fn maintenance_empty_backup_and_stage_survive() {
        let tmp = tempfile::tempdir().unwrap();
        let p = isolated_plan(tmp.path());
        for name in [".bareed-previous", ".bareed-stage-Ab12Cd"] {
            fs::create_dir(p.dir.with_file_name(name)).unwrap();
        }
        let done = run(&p, &AtomicBool::new(false), None, |_,_|{}).unwrap();
        for name in [".bareed-previous", ".bareed-stage-Ab12Cd"] {
            let path = p.dir.with_file_name(name);
            assert!(path.is_dir() && done.kept.contains(&path));
        }
    }

    #[test]
    fn maintenance_keeps_unknown_files_and_replacements_on_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let p = isolated_plan(tmp.path());
        let base = p.dir.parent().unwrap();
        let paths = ["current/personal.txt", "current/sub/mine.pdf", "current/README.md",
            "current/BareedUninstall.exe", ".bareed-previous/mine.db",
            ".bareed-stage-Ab12Cd/app/note.zip", "providers/user.json"];
        for name in paths {
            let path = base.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"personal").unwrap();
        }
        fs::create_dir(p.dir.join("empty")).unwrap();
        for _ in 0..2 {
            let done = run(&p, &AtomicBool::new(false), None, |_,_|{}).unwrap();
            assert!(!executable(&p.dir).exists());
            assert!(!p.dir.join(".bareed-version").exists());
            assert!(p.dir.join("empty").is_dir());
            for name in paths {
                assert_eq!(fs::read(base.join(name)).unwrap(), b"personal");
            }
            assert!(done.kept.contains(&p.dir.join(UNINSTALLER)));
            assert!(done.kept.contains(&base.join("providers")));
        }
    }

    #[test]
    fn maintenance_keeps_unsigned_downloads_and_foreign_links() {
        let tmp = tempfile::tempdir().unwrap();
        let p = isolated_plan(tmp.path());
        let updates = p.profile.join("updates");
        fs::create_dir_all(updates.join("BareedSetup-folder")).unwrap();
        let files = ["BareedSetup-notes.txt", "BareedSetup-backup.exe", "BareedSetup-partial.exe",
            "BareedSetup-folder/personal.pdf"];
        for name in files { fs::write(updates.join(name), b"mine").unwrap(); }
        let menu = p.start_menu.as_ref().unwrap();
        fs::create_dir(menu).unwrap();
        let link = menu.join("Bareed.lnk");
        fs::write(&link, windows_path(&executable(&p.dir))).unwrap();
        let done = run(&p, &AtomicBool::new(false), None, |_,_|{}).unwrap();
        assert!(link.exists() && done.kept.contains(&link));
        for file in files { assert_eq!(fs::read(updates.join(file)).unwrap(), b"mine"); }
    }

    #[test]
    fn maintenance_never_crosses_a_profile_junction() {
        for level in 0..3 {
            let tmp = tempfile::tempdir().unwrap();
            let mut p = isolated_plan(tmp.path());
            let outside = tmp.path().join("outside");
            let link = [p.profile.parent().unwrap().to_owned(), p.profile.clone(), p.profile.join("updates")][level].clone();
            let target = [outside.join("Desktop"), outside.clone(), outside.clone()][level].clone();
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            fs::create_dir_all(&target).unwrap();
            fs::write(target.join("vault"), b"external").unwrap();
            let downloads = if level == 2 { target.clone() } else { target.join("updates") };
            fs::create_dir_all(&downloads).unwrap();
            let f = downloads.join("BareedSetup-backup.exe");
            fs::write(&f, b"mine").unwrap();
            junction(&link, &outside);
            run(&p, &AtomicBool::new(false), None, |_,_|{}).unwrap();
            assert_eq!(fs::read(&f).unwrap(), b"mine");
            p.delete_data = true;
            let done = run(&p, &AtomicBool::new(false), None, |_,_|{}).unwrap();
            assert!(done.links.contains(&link));
            assert!(!link.exists());
            assert_eq!(fs::read(&f).unwrap(), b"mine");
            assert_eq!(fs::read(target.join("vault")).unwrap(), b"external");
        }
    }

    #[test]
    fn maintenance_foreign_entry_survives_the_complete_run() {
        let tmp = tempfile::tempdir().unwrap();
        let mut plan = isolated_plan(tmp.path());
        plan.scope.registry = Some("fake".into());
        let other = tmp.path().join("Other/current");
        registry::write("fake", NAME, &entry(&other, 1)).unwrap();
        let done = run(&plan, &AtomicBool::new(false), None, |_,_|{}).unwrap();
        assert!(registry::read("fake", NAME, "UninstallString").is_some());
        assert!(done.kept.iter().any(|p| p.ends_with("Bareed")));
    }

    #[test]
    fn maintenance_shell_target_is_checked_for_both_shortcuts() {
        let tmp = tempfile::tempdir().unwrap();
        let mut plan = isolated_plan(tmp.path());
        let menu = plan.start_menu.as_ref().unwrap();
        let desktop = tmp.path().join("desktop");
        plan.scope.desktop = Some(desktop.clone());
        fs::create_dir(menu).unwrap();
        fs::create_dir(&desktop).unwrap();
        let ours = menu.join("Bareed.lnk");
        let other = desktop.join("Bareed.lnk");
        let foreign = tmp.path().join("Other.exe");
        fs::write(&foreign, "other").unwrap();
        shortcut::create(&executable(&plan.dir), &ours).unwrap();
        shortcut::create(&foreign, &other).unwrap();
        run(&plan, &AtomicBool::new(false), None, |_,_|{}).unwrap();
        assert!(!ours.exists());
        assert!(other.is_file());
    }

    #[test]
    fn maintenance_short_names_case_and_trailing_separator() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("A long installation path");
        let mut plan = isolated_plan(&root);
        let long = fs::canonicalize(&plan.dir).unwrap();
        let wide = plan.dir.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let mut buf = vec![0; 32768];
        let n = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        assert!(n > 0 && n < buf.len());
        // Volumes with short names disabled return the original spelling.
        let short = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
        let mixed = short.with_file_name("CuRrEnT");
        assert!(same_path(&mixed.join("BAREED.EXE"), &executable(&long), false));
        assert!(!same_path(Path::new("Bareed.exe"), &executable(&long), false));
        assert!(!same_path(&short.join("absent/../Bareed.exe"), &executable(&long), false));
        assert!(!same_path(&short.join("Bareed.exe."), &executable(&long), false));
        assert!(!same_path(&short.join("other.exe"), &executable(&long), false));
        let mut values = entry(&mixed, 1);
        for (key, value) in &mut values {
            if *key == "InstallLocation" {
                *value = Value::Text(format!("{}\\", windows_path(mixed.parent().unwrap())));
            }
        }
        plan.scope.registry = Some("fake".into());
        registry::write("fake", NAME, &values).unwrap();
        let menu = plan.start_menu.as_ref().unwrap();
        fs::create_dir(menu).unwrap();
        let link = menu.join("Bareed.lnk");
        shortcut::create(&executable(&mixed), &link).unwrap();
        plan.dir = long;
        run(&plan, &AtomicBool::new(false), None, |_,_|{}).unwrap();
        assert!(!link.exists());
        assert!(registry::read("fake", NAME, "UninstallString").is_none());
    }

    #[test]
    fn maintenance_missing_target_requires_a_resolved_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let p = isolated_plan(tmp.path());
        let app = executable(&p.dir);
        let long = fs::canonicalize(&app).unwrap();
        fs::remove_file(&app).unwrap();
        assert!(same_path(&long, &app, false));
        assert!(!same_path(&p.dir.join("missing.exe"), &app, false));
        let absent = tmp.path().join("unknown/Bareed.exe");
        assert!(!same_path(&absent, &absent, false));
    }

    #[test]
    fn maintenance_requires_the_exact_registered_command() {
        let tmp = tempfile::tempdir().unwrap();
        let plan = isolated_plan(tmp.path());
        let dir = plan.dir.as_path();
        let values = entry(dir, 0);
        let read = |key: &str| values.iter().find(|(k,_)| *k == key).map(|(_,v)| v.clone());
        assert!(owns_entry(dir, read));
        assert!(!owns_entry(dir, |key| if key == "UninstallString" {
            Some(Value::Text(r#""C:\Programs\Bareed\current\Other.exe""#.into()))
        } else { read(key) }));
        assert!(!owns_entry(dir, |key| if key == "Publisher" { read(key) } else { None }));
        assert!(!owns_entry(&tmp.path().join("Other/current"), read));
    }

    #[test]
    fn maintenance_delete_data_removes_the_whole_folder_only_when_requested() {
        let tmp = tempfile::tempdir().unwrap();
        let mut p = isolated_plan(tmp.path());
        fs::create_dir_all(p.profile.join("nested")).unwrap();
        let note = p.profile.join("nested/note.pdf");
        fs::write(&note, b"mine").unwrap();
        let sibling = p.profile.parent().unwrap().join("other");
        fs::write(&sibling, b"keep").unwrap();
        run(&p, &AtomicBool::new(false), None, |_,_|{}).unwrap();
        assert!(note.is_file());
        p.delete_data = true;
        run(&p, &AtomicBool::new(false), None, |_,_|{}).unwrap();
        assert!(!p.profile.exists() && sibling.is_file());
    }

    #[test]
    fn maintenance_cannot_swap_the_file_after_verification() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        fs::write(&file, "original").unwrap();
        let replacement = tmp.path().join("other");
        fs::write(&replacement, "personal").unwrap();
        assert!(verified(&file, |_| {
            assert!(fs::rename(&replacement, &file).is_err());
            Ok(true)
        }).unwrap());
        assert_eq!(fs::read(&replacement).unwrap(), b"personal");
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

    /// An isolated in-memory registration.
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
        // One an engine process had of its own, left by a Bareed that was
        // ended, and one that only starts with the same words.
        fs::create_dir_all(packages.join("HamzaLabs.Bareed.AttachmentViewer.4242.0123456789abcdef").join("AC")).unwrap();
        fs::create_dir_all(packages.join(format!("{CONTAINER}s"))).unwrap();
        // Registered as install and update do.
        let scope = Scope { registry: Some(parent.clone()), desktop: Some(desktop.clone()), ..Scope::isolated() };
        register(&dir, &scope).unwrap();
        assert_eq!(registry::read(&parent, NAME, "EstimatedSize"), Some(Value::Number(size(&dir))));
        // The uninstaller Settings started is still running from the app
        // folder: here a copy of cmd.exe that waits on its input.
        fs::copy(system_folder().unwrap().join("cmd.exe"), dir.join(UNINSTALLER)).unwrap();
        let _running = Running(
            std::process::Command::new(windows_path(&dir.join(UNINSTALLER)))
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
            worker: env::temp_dir(),
            delete_data: false,
            say: english,
        };
        let mut heard = Vec::new();
        let done = run(&plan, &AtomicBool::new(false), Some(Duration::from_secs(5)), |m, _| heard.push(m.to_owned())).unwrap();
        assert!(done.problems.is_empty() && done.kept.contains(&start_menu.join("Bareed.lnk")), "{done:?}");
        assert_eq!(heard, ["Removing Bareed..."]);
        assert!(!dir.exists());
        assert!(start_menu.join("Bareed.lnk").exists() && desktop.join("Bareed.lnk").exists());
        assert!(profile.join("updates/BareedSetup-a1b2c3.exe").exists() && profile.join("updates/BareedSetup-q1w2e3").exists());
        assert_eq!(fs::read(profile.join("mail.rocks")).unwrap(), b"mail");
        assert_eq!(fs::read(profile.join("updates/release")).unwrap(), b"watermark");
        assert!(packages.join(CONTAINER).exists() && packages.join("someone.else").exists());
        assert!(packages.join("HamzaLabs.Bareed.AttachmentViewer.4242.0123456789abcdef").exists());
        assert!(packages.join(format!("{CONTAINER}s")).exists());
        assert_eq!(registry::read(&parent, NAME, "DisplayName"), None);
        // Its image moved out of the way, to go when it exits.
        let moved: Vec<_> = parked().into_iter().filter(|p| !before.contains(p)).collect();
        assert_eq!(done.parked.as_slice(), moved);
        drop(_running);
        fs::remove_file(&moved[0]).unwrap();

        // Asked to, a second uninstall also takes the mail; nothing else is
        // left to remove and that is no failure.
        fs::write(desktop.join("Bareed.lnk"), b"someone else's").unwrap();
        plan.delete_data = true;
        run(&plan, &AtomicBool::new(false), Some(Duration::from_secs(5)), |_, _| {}).unwrap();
        assert!(!temp.path().join("Local/Bareed/Desktop").exists());
        assert!(desktop.join("Bareed.lnk").exists());
    }

    /// An install, a mail profile and an entry under a throwaway key, all in
    /// a temporary folder.
    #[cfg(windows)]
    struct Sandbox {
        plan: Plan,
        parent: String,
        _key: TestKey,
        temp: tempfile::TempDir,
    }
    #[cfg(windows)]
    impl Sandbox {
        fn new() -> Sandbox {
            let temp = tempfile::tempdir().unwrap();
            let key = test_key();
            let parent = test_parent(&key.0).unwrap();
            let dir = temp.path().join("Local/Programs/Bareed/current");
            fixture(&dir);
            fs::write(dir.join("README.md"), b"read me").unwrap();
            let worker = temp.path().join("worker");
            fs::create_dir(&worker).unwrap();
            let plan = Plan {
                scope: Scope { registry: Some(parent.clone()), ..Scope::isolated() },
                start_menu: None,
                profile: temp.path().join("Local/Bareed/Desktop"),
                packages: None,
                worker,
                delete_data: false,
                say: english,
                dir,
            };
            register(&plan.dir, &plan.scope).unwrap();
            Sandbox { plan, parent, _key: key, temp }
        }
        fn run(&self) -> Result<Done> {
            run(&self.plan, &AtomicBool::new(false), Some(Duration::from_secs(5)), |_, _| {})
        }
        fn gone(&self) -> bool {
            registry::read(&self.parent, NAME, "UninstallString").is_none() && !self.plan.dir.exists()
        }
        /// The entry is there and the program it runs is too.
        fn can_retry(&self) -> bool {
            let exe = self.plan.dir.join(UNINSTALLER);
            registry::read(&self.parent, NAME, "UninstallString") == Some(Value::Text(format!("\"{}\"", windows_path(&exe))))
                && fs::read(exe).is_ok_and(|b| !b.is_empty())
        }
        /// Starts the installed uninstaller, as Settings does: a copy of
        /// cmd.exe that waits on its input.
        fn start_uninstaller(&self) -> Running {
            let exe = self.plan.dir.join(UNINSTALLER);
            fs::copy(system_folder().unwrap().join("cmd.exe"), &exe).unwrap();
            waiting(std::process::Command::new(windows_path(&exe)).arg("/d"))
        }
    }

    #[cfg(windows)]
    fn waiting(command: &mut std::process::Command) -> Running {
        Running(command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap())
    }

    /// Opens a file the way a program that shares nothing does.
    #[cfg(windows)]
    fn hold(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        fs::File::options().read(true).share_mode(0).open(path).unwrap()
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        assert!(std::process::Command::new(system_folder().unwrap().join("cmd.exe"))
            .args(["/d", "/c", "mklink", "/J"])
            .args([windows_path(link), windows_path(target)])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success());
    }

    #[cfg(windows)]
    fn mail(folder: &Path) {
        fs::create_dir_all(folder.join("mail.rocks")).unwrap();
        fs::write(folder.join("mail.rocks/1.sst"), b"mail").unwrap();
        fs::write(folder.join("vault"), b"key").unwrap();
        fs::write(folder.join("theme.txt"), b"Dark").unwrap();
    }

    #[test]
    fn maintenance_parking_keeps_unrelated_worker_files() {
        let temp = tempfile::tempdir().unwrap();
        let worker = temp.path().join("worker");
        fs::create_dir(&worker).unwrap();
        let mine = worker.join("mine.txt");
        fs::write(&mine, b"mine").unwrap();
        let mut plan = isolated_plan(temp.path());
        plan.worker = worker;
        run(&plan, &AtomicBool::new(false), None, |_,_|{}).unwrap();
        assert_eq!(fs::read(mine).unwrap(), b"mine");
    }

    /// %LOCALAPPDATA%\Programs\Bareed is a link to another drive.
    #[cfg(windows)]
    #[test]
    fn finishes_when_the_install_is_a_link_to_another_drive() {
        let build = env::current_exe().unwrap().parent().unwrap().to_owned();
        let drive = |p: &Path| p.canonicalize().unwrap().components().next().unwrap().as_os_str().to_ascii_lowercase();
        if drive(&build) == drive(&env::temp_dir()) {
            eprintln!("The build folder and %TEMP% share a drive; not run.");
            return;
        }
        // A folder of the user's own on that drive comes first; the top of
        // the drive only when there is none.
        for own in [true, false] {
            link_to_another_drive(&build, own);
        }
    }

    #[cfg(windows)]
    fn link_to_another_drive(build: &Path, own: bool) {
        let other = tempfile::tempdir_in(build).unwrap();
        let mut sandbox = Sandbox::new();
        let documents = other.path().join("Documents");
        if own {
            fs::create_dir(&documents).unwrap();
            // Elsewhere, or the folder the link points to: never used.
            sandbox.plan.scope.own = vec![env::temp_dir(), other.path().join("Apps/Bareed"), documents.clone()];
        }
        let base = sandbox.plan.dir.parent().unwrap();
        let moved = other.path().join("Apps/Bareed");
        fs::create_dir(other.path().join("Apps")).unwrap();
        fs::rename(base, &moved).or_else(|_| {
            // Across drives, copy what the sandbox put there.
            fixture(&moved.join("current"));
            fs::remove_dir_all(base)
        }).unwrap();
        fs::write(moved.join("current/README.md"), b"read me").unwrap();
        junction(base, &moved);
        let done = sandbox.run().unwrap();
        assert!(done.links.contains(&base.to_owned()));
        assert!(!base.is_symlink());
        assert!(moved.join("current/README.md").exists());
    }

    #[cfg(windows)]
    #[test]
    fn errors_without_a_windows_code_are_worded_too() {
        let mut plan = Sandbox::new().plan;
        let library = io::Error::other("failed to create temporary directory at C:\\x");
        assert_eq!(plan.reason(&library), library.to_string());
        let denied = io::Error::new(io::ErrorKind::PermissionDenied, "at C:\\x");
        assert_eq!(plan.reason(&denied), "access was denied");
        plan.say = |text, arg| {
            let arabic = [("Windows could not finish this step.", "عربي"), ("access was denied", "مرفوض")];
            arabic.iter().find(|(e, _)| *e == text).map_or(text.replace("{0}", arg), |(_, a)| a.to_string())
        };
        assert_eq!(plan.reason(&library), "عربي");
        assert_eq!(plan.reason(&denied), "مرفوض");
    }

    /// Runs where the build folder and %TEMP% are on different drives, as on
    /// CI. The test above covers the rest of the way everywhere.
    #[cfg(windows)]
    #[test]
    fn finishes_when_temp_is_on_another_drive() {
        let build = env::current_exe().unwrap().parent().unwrap().to_owned();
        let drive = |p: &Path| p.canonicalize().unwrap().components().next().unwrap().as_os_str().to_ascii_lowercase();
        if drive(&build) == drive(&env::temp_dir()) {
            eprintln!("The build folder and %TEMP% share a drive; not run.");
            return;
        }
        let other = tempfile::tempdir_in(build).unwrap();
        let mut sandbox = Sandbox::new();
        sandbox.plan.worker = other.path().to_owned();
        // ERROR_NOT_SAME_DEVICE
        let probe = sandbox.temp.path().join("probe");
        fs::write(&probe, b"x").unwrap();
        assert_eq!(fs::rename(&probe, other.path().join("probe")).unwrap_err().raw_os_error(), Some(17));
        let running = sandbox.start_uninstaller();
        let done = sandbox.run().unwrap();
        assert!(sandbox.gone() && done.parked.unwrap().is_file());
        drop(running);
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_file_keeps_the_entry_and_its_uninstaller() {
        // In the order uninstall reaches them.
        for locked in ["README.md", "Bareed.exe", UNINSTALLER] {
            let mut sandbox = Sandbox::new();
            let tick = locked != UNINSTALLER;
            mail(&sandbox.plan.profile);
            sandbox.plan.delete_data = tick;
            let held = hold(&sandbox.plan.dir.join(locked));
            let error = sandbox.run().unwrap_err().to_string();
            assert!(error.contains(locked) && error.contains("another program is using it"), "{error}");
            drop(held);
            assert!(sandbox.can_retry(), "{locked}");
            if tick {
                // Setup still recognizes the install, so it can repair it.
                managed_version(&sandbox.plan.dir).unwrap();
            }
            assert!(sandbox.plan.profile.join("mail.rocks/1.sst").is_file(), "{locked}");
            let _running = sandbox.start_uninstaller();
            sandbox.run().unwrap();
            assert!(sandbox.gone(), "{locked}");
            assert_eq!(sandbox.plan.profile.exists(), !tick);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_mail_file_keeps_the_entry_too() {
        let mut sandbox = Sandbox::new();
        mail(&sandbox.plan.profile);
        sandbox.plan.delete_data = true;
        let held = hold(&sandbox.plan.profile.join("mail.rocks/1.sst"));
        assert!(sandbox.run().is_err());
        assert!(sandbox.can_retry());
        drop(held);
        sandbox.run().unwrap();
        assert!(sandbox.gone() && !sandbox.temp.path().join("Local/Bareed/Desktop").exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_that_stays_puts_the_uninstaller_back() {
        for missing_worker in [false, true] {
            let mut sandbox = Sandbox::new();
            if missing_worker {
                sandbox.plan.worker = sandbox.temp.path().join("missing");
            }
            // A program with the folder open keeps Windows from removing it.
            let inside = {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE};
                fs::File::options()
                    .read(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                    .open(&sandbox.plan.dir)
                    .unwrap()
            };
            assert!(sandbox.run().is_err());
            assert!(sandbox.can_retry());
            let programs = sandbox.temp.path().join("Local/Programs");
            assert_eq!(fs::read_dir(programs).unwrap().count(), 1, "a parking folder was left");
            drop(inside);
            sandbox.run().unwrap();
            assert!(sandbox.gone());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_linked_profile_keeps_external_mail() {
        let mut sandbox = Sandbox::new();
        let moved = sandbox.temp.path().join("moved");
        mail(&moved);
        fs::create_dir_all(sandbox.plan.profile.parent().unwrap()).unwrap();
        junction(&sandbox.plan.profile, &moved);
        sandbox.plan.delete_data = true;
        assert!(sandbox.run().unwrap().links.contains(&sandbox.plan.profile));
        assert!(moved.join("mail.rocks/1.sst").is_file());
        assert!(!sandbox.plan.profile.exists());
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
            worker: env::temp_dir(),
            delete_data: false,
            say: english,
        };
        let error = run(&plan, &AtomicBool::new(false), Some(Duration::from_millis(400)), |_, _| {}).unwrap_err();
        assert_eq!(error.to_string(), "Timed out waiting for Bareed to close.");
        assert!(executable(&dir).is_file());
        drop(running);
        run(&plan, &AtomicBool::new(false), Some(Duration::from_secs(5)), |_, _| {}).unwrap();
        assert!(!dir.exists());
    }
}
