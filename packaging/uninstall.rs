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

/// A path for the command prompt, without the `\\?\` a resolved one starts
/// with, which some of its commands don't take.
#[cfg(windows)]
fn prompt_path(path: &Path) -> String {
    let path = windows_path(path);
    match path.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
        _ => path,
    }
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

    /// The key whose commands Windows runs once as this user next signs in:
    /// RunOnce, beside the Uninstall key.
    pub fn run_once(&self) -> Option<String> {
        let (parent, _) = self.registry.as_ref()?.rsplit_once('\\')?;
        Some(format!(r"{parent}\RunOnce"))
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

/// The program files in the install folder's parent `base`: the app, its
/// backup, unfinished stages, setup's own notes and the
/// Python providers 0.4 and earlier installed. Not the install lock, which
/// goes last, and nothing setup did not put there.
pub fn program_files(base: &Path) -> Vec<PathBuf> {
    let fixed = ["current", ".bareed-previous", ".bareed-unfinished-uninstall", ".bareed-quit", ".bareed-update-failed", ".bareed-recover", "providers"];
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
    /// The folder this copy runs from, cleared as it exits.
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
    /// Mail data the user asked to delete that stayed, because only a link
    /// led to it and it may not be Bareed's alone.
    pub kept: Vec<PathBuf>,
    /// Where the running uninstaller was moved, for `leave` to delete.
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

/// Whether a shell link names `target`. Links keep the target as ANSI and
/// as UTF-16 text; either will do.
fn opens(link: &Path, target: &Path) -> bool {
    let Ok(bytes) = fs::read(link) else { return false };
    let wanted = windows_path(target).to_lowercase();
    let narrow = String::from_utf8_lossy(&bytes).to_lowercase();
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    narrow.contains(&wanted) || String::from_utf16_lossy(&units).to_lowercase().contains(&wanted)
}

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

/// Whether this is a junction or a symbolic link to a folder.
fn folder_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    return std::os::windows::fs::FileTypeExt::is_symlink_dir(&meta.file_type());
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Deletes a file, a folder with everything in it, or a link. Links, also
/// those inside the folder, go without what they point to.
fn remove(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    match patient(|| {
        if folder_link(&meta) {
            fs::remove_dir(path)
        } else if meta.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
    }) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// A path as people write it, without the `\\?\` Windows resolves links to.
pub fn shown(path: &Path) -> String {
    let text = windows_path(path);
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

/// Whether Bareed puts something of this name in a mail profile.
fn profile_name(name: &str) -> bool {
    ["vault", "vault.lock", "mail.rocks", "updates", "theme.txt", "Print", "Opened attachments"].contains(&name)
        || name.starts_with(".bareed-vault-tmp-")
}

/// Deletes the mail profile, as the ticked box asks. When the profile folder
/// is itself a link, what it points to goes only if it is a Bareed profile
/// with nothing else in it; otherwise both stay. Links inside the profile are
/// never followed. Returns the folders whose data stayed.
fn remove_mail(profile: &Path) -> std::result::Result<Vec<PathBuf>, (PathBuf, io::Error)> {
    let at = |path: &Path| {
        let path = path.to_owned();
        move |e| (path, e)
    };
    let meta = match fs::symlink_metadata(profile) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other.map_err(at(profile))?,
    };
    let linked = meta.file_type().is_symlink();
    let folder = if linked {
        match fs::canonicalize(profile) {
            // The link leads nowhere, so there is only the link to remove.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return remove(profile).map(|()| Vec::new()).map_err(at(profile));
            }
            other => other.map_err(at(profile))?,
        }
    } else {
        profile.to_owned()
    };
    if linked && (!folder.is_dir() || folder.parent().is_none()) {
        return Ok(vec![folder]);
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(&folder).map_err(at(&folder))? {
        names.push(entry.map_err(at(&folder))?.file_name());
    }
    if linked && !names.is_empty() {
        let ours = plain(&folder.join("vault"), false) || plain(&folder.join("mail.rocks"), true);
        if !ours || !names.iter().all(|n| n.to_str().is_some_and(profile_name)) {
            return Ok(vec![folder]);
        }
    }
    let kept = names
        .iter()
        .map(|n| folder.join(n))
        .filter(|p| p.is_symlink())
        .filter_map(|p| fs::canonicalize(p).ok())
        .collect();
    // The mailbox and then its key go last, so after a failure the folder
    // still shows it is a Bareed profile.
    names.sort_by_key(|n| (n == "vault", n == "mail.rocks"));
    for name in &names {
        let path = folder.join(name);
        remove(&path).map_err(at(&path))?;
    }
    // A folder that was already empty behind the link may be wanted.
    if linked && !names.is_empty() {
        let _ = fs::remove_dir(&folder);
    }
    remove(profile).map_err(at(profile))?;
    Ok(kept)
}

/// Removes the folder around the profile if nothing is left in it. A link is
/// removed only together with the empty folder it points to.
fn remove_empty_parent(parent: &Path) {
    if plain(parent, true) {
        let _ = fs::remove_dir(parent);
    } else if let Ok(folder) = fs::canonicalize(parent) {
        if fs::remove_dir(folder).is_ok() {
            let _ = remove(parent);
        }
    }
}

/// Empties the app's folder except for the uninstaller, stopping at the
/// first file that stays. The app and its version marker go last: while they
/// are there, Bareed still opens and setup can repair it.
fn remove_app(dir: &Path) -> std::result::Result<(), (PathBuf, io::Error)> {
    if !plain(dir, true) {
        return Ok(());
    }
    let entries = fs::read_dir(dir).map_err(|e| (dir.to_owned(), e))?;
    let (app, marker) = (executable(dir), dir.join(".bareed-version"));
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| (dir.to_owned(), e))?.path();
        if !path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(UNINSTALLER)) {
            paths.push(path);
        }
    }
    paths.sort_by_key(|p| (*p == marker, *p == app));
    for path in paths {
        remove(&path).map_err(|e| (path, e))?;
    }
    Ok(())
}

/// The last steps: the uninstaller, the app's folder and the entry in
/// Settings > Apps. If one fails, the others are put back, so the entry
/// always runs an uninstaller that is there.
fn finish(plan: &Plan) -> Result<Option<PathBuf>> {
    let dir = &plan.dir;
    let running = dir.join(UNINSTALLER);
    let failed = |path: &Path, e: &io::Error| plan.unfinished(&[plan.item(path, e)]);
    let parked = if running.is_file() {
        // The uninstaller Settings started waits for the copy this is, so
        // its image is still in use: it can be moved but not deleted.
        Some(park(&running, &plan.worker, &plan.scope.own).map_err(|e| failed(&running, &e))?)
    } else {
        None
    };
    let restore = || {
        if let Some(parked) = &parked {
            let _ = fs::create_dir(dir);
            if patient(|| fs::rename(parked, &running)).is_ok() {
                unpark(parked, &plan.worker);
            }
        }
    };
    // Only an empty folder or a link is left here.
    if let Err(e) = match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => patient(|| fs::remove_dir(dir)),
    } {
        restore();
        return Err(failed(dir, &e));
    }
    #[cfg(windows)]
    if let Some(parent) = &plan.scope.registry {
        if let Err(e) = registry::delete(parent, NAME) {
            restore();
            // Part of the entry may be gone already.
            let _ = register(dir, &plan.scope);
            let reason = plan.reason(&e);
            return Err((plan.say)("Bareed could not be taken off the list of installed apps. {0}", &reason).into());
        }
    }
    Ok(parked.filter(|parked| {
        let gone = fs::remove_file(parked).is_ok();
        if gone {
            unpark(parked, &plan.worker);
        }
        #[cfg(windows)]
        if !gone {
            if let Some(folder) = parked.parent().filter(|f| *f != plan.worker) {
                remove_at_sign_in(&plan.scope, folder);
            }
        }
        !gone
    }))
}

/// Removes Bareed and says what could be left behind without harm. Fails,
/// and keeps the Settings > Apps entry and its uninstaller so the user can
/// try again, if any program file stays.
pub fn run(
    plan: &Plan,
    cancel: &AtomicBool,
    limit: Option<Duration>,
    mut notify: impl FnMut(&str, bool),
) -> Result<Done> {
    let dir = &plan.dir;
    let base = dir.parent().unwrap();
    let mut done = Done::default();
    let lock = if base.is_dir() {
        Some(closing::close(dir, cancel, true, limit, &mut notify).map_err(|e| plan.explain(e))?)
    } else {
        None
    };
    notify("Removing Bareed...", false);
    let mut left = Vec::new();
    for path in program_files(base).into_iter().filter(|p| p != dir) {
        if let Err(e) = remove(&path) {
            left.push(plan.item(&path, &e));
        }
    }
    if left.is_empty() {
        if let Err((path, e)) = remove_app(dir) {
            left.push(plan.item(&path, &e));
        }
    }
    if !left.is_empty() {
        return Err(plan.unfinished(&left));
    }
    let updates = plan.profile.join("updates");
    for path in plan.shortcuts().into_iter().chain(staged_updates(&updates)) {
        if let Err(e) = remove(&path) {
            done.problems.push(plan.item(&path, &e));
        }
    }
    if plain(&updates, true) {
        let _ = fs::remove_dir(&updates);
    }
    if plan.delete_data {
        done.kept = remove_mail(&plan.profile).map_err(|(path, e)| plan.unfinished(&[plan.item(&path, &e)]))?;
        if let Some(parent) = plan.profile.parent() {
            remove_empty_parent(parent);
        }
    }
    let containers = containers(plan.packages.as_deref());
    #[cfg(windows)]
    if plan.scope.container {
        for name in &containers {
            if let Err(hr) = delete_container(name) {
                let answer = (plan.say)("Windows answered {0}.", &format!("0x{hr:08X}"));
                done.problems.push((plan.say)("Unable to delete the attachment viewer's container. {0}", &answer));
            }
        }
    }
    if let Some(packages) = &plan.packages {
        for name in &containers {
            let leftover = packages.join(name);
            if plain(&leftover, true) {
                if let Err(e) = remove(&leftover) {
                    done.problems.push(plan.item(&leftover, &e));
                }
            }
        }
    }
    done.parked = finish(plan)?;
    if let Some(lock) = lock {
        drop(lock);
        let _ = fs::remove_file(base.join(".bareed-install.lock"));
        remove_empty_parent(base);
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_FLUSH, SHCNF_IDLIST};
        SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST | SHCNF_FLUSH, std::ptr::null(), std::ptr::null());
    }
    for problem in &done.problems {
        eprintln!("Bareed uninstall: {problem}");
    }
    Ok(done)
}

/// Moves a running image out of the install folder, which Windows allows only
/// on the same drive: into the folder this copy runs from, so it goes with
/// it, or, when that is on another drive, into a new folder next to the
/// install, in one of the user's own folders, or at the top of the drive.
/// Returns where it went.
fn park(path: &Path, worker: &Path, own: &[PathBuf]) -> io::Result<PathBuf> {
    let name = format!("{WORKER}{}.exe", uuid::Uuid::new_v4().simple());
    let beside = worker.join(&name);
    if fs::rename(path, &beside).is_ok() {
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
        let folder = place.join(format!("{WORKER}{}", uuid::Uuid::new_v4().simple()));
        if let Err(e) = fs::create_dir(&folder) {
            last = e;
            continue;
        }
        let parked = folder.join(&name);
        match patient(|| fs::rename(path, &parked)) {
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
    // Made here rather than by a library, so a failure keeps Windows' own
    // wording, in the user's language.
    let folder = env::temp_dir().join(format!("{WORKER}{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&folder)?;
    let copy = folder.join(UNINSTALLER);
    fs::copy(&exe, &copy)?;
    let status = std::process::Command::new(&copy)
        .args(env::args_os().skip(1))
        .current_dir(env::temp_dir())
        .status()?;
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

/// Formats the HKCU `RunOnce` cleanup command, disabling delayed expansion
/// (`/v:off`) to match `cleanup` and enforcing Windows' 260 UTF-16 code-unit
/// limit.
#[cfg(windows)]
fn run_once_command(system: &Path, folder: &Path) -> Option<String> {
    let line = format!(
        "\"{}\" /d /q /v:off /c rd /s /q \"{}\"",
        windows_path(&system.join("cmd.exe")),
        prompt_path(folder)
    );
    if line.contains('%') || line.encode_utf16().count() > 260 {
        return None;
    }
    Some(line)
}

/// Asks Windows to remove a folder `park` made outside %TEMP% when this user
/// next signs in, in case the clean-up as uninstall exits cannot. That
/// clean-up takes the request back once the folder is gone.
#[cfg(windows)]
fn remove_at_sign_in(scope: &Scope, folder: &Path) {
    let (Some(key), Some(system), Some(name)) = (scope.run_once(), system_folder(), folder.file_name()) else {
        return;
    };
    let Some(line) = run_once_command(&system, folder) else {
        return;
    };
    let (parent, key) = key.rsplit_once('\\').unwrap();
    let _ = registry::write(parent, key, &[(&name.to_string_lossy(), Value::Text(line))]);
}

/// The hidden command prompt that removes `folders` after a few seconds, and
/// for each one that went, the request `remove_at_sign_in` left under
/// `run_once`. It names programs by their full path and starts in System32:
/// a command prompt looks for a bare name in its working folder first, and
/// anything running as this user can put a ping.exe in %TEMP%.
#[cfg(windows)]
fn cleanup(system: &Path, folders: &[PathBuf], run_once: Option<&str>) -> Option<std::process::Command> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut line = format!("\"{}\" -n 6 127.0.0.1 >nul", windows_path(&system.join("ping.exe")));
    for folder in folders {
        let folder = prompt_path(folder);
        line.push_str(&format!(" & rd /s /q \"{folder}\""));
        if let (Some(key), Some((_, name))) = (run_once, folder.rsplit_once('\\')) {
            line.push_str(&format!(
                " & (if not exist \"{folder}\" \"{}\" delete \"HKCU\\{key}\" /v \"{name}\" /f >nul 2>nul)",
                windows_path(&system.join("reg.exe"))
            ));
        }
    }
    if line.contains('%') {
        return None;
    }
    let mut command = std::process::Command::new(system.join("cmd.exe"));
    command
        .raw_arg(format!("/d /q /v:off /s /c \"{line}\""))
        .current_dir(system)
        .creation_flags(CREATE_NO_WINDOW);
    Some(command)
}

/// Run by the copy in %TEMP% as it exits: removes its folder, and the one
/// holding the uninstaller that started it if that had to be moved elsewhere,
/// once both programs are gone. `run_once` is `Scope::run_once`.
#[cfg(windows)]
pub fn leave(parked: Option<&Path>, run_once: Option<&str>) {
    let mut folders: Vec<_> = worker().into_iter().collect();
    if let Some(folder) = parked.and_then(Path::parent) {
        let ours = folder.file_name().is_some_and(|n| n.to_string_lossy().starts_with(WORKER));
        if ours && !folders.iter().any(|f| f == folder) {
            folders.push(folder.to_owned());
        }
    }
    for folder in &folders {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            delete_at_restart(&entry.path());
        }
        delete_at_restart(folder);
    }
    if !folders.is_empty() {
        if let Some(mut command) = system_folder().and_then(|system| cleanup(&system, &folders, run_once)) {
            let _ = command.spawn();
        }
    }
}

/// The attachment viewer's containers: the one older versions used, and
/// those found in `packages` that each engine process now has of its own
/// (`CONTAINER`, a dot, and more), left by a Bareed that was ended.
pub fn containers(packages: Option<&Path>) -> Vec<String> {
    let mut found = vec![CONTAINER.to_owned()];
    if let Some(Ok(entries)) = packages.map(fs::read_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.strip_prefix(CONTAINER).and_then(|rest| rest.strip_prefix('.')).is_some_and(|rest| !rest.is_empty()) {
                found.push(name);
            }
        }
    }
    found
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
        assert!(done.problems.is_empty() && done.kept.is_empty(), "{done:?}");
        assert_eq!(heard, ["Removing Bareed..."]);
        assert!(!base.exists(), "install folder left: {:?}", fs::read_dir(&base).map(|d| d.count()));
        assert!(!start_menu.join("Bareed.lnk").exists() && !desktop.join("Bareed.lnk").exists());
        assert!(!profile.join("updates/BareedSetup-a1b2c3.exe").exists() && !profile.join("updates/BareedSetup-q1w2e3").exists());
        assert_eq!(fs::read(profile.join("mail.rocks")).unwrap(), b"mail");
        assert_eq!(fs::read(profile.join("updates/release")).unwrap(), b"watermark");
        assert!(!packages.join(CONTAINER).exists() && packages.join("someone.else").exists());
        assert!(!packages.join("HamzaLabs.Bareed.AttachmentViewer.4242.0123456789abcdef").exists());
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
        assert!(!temp.path().join("Local/Bareed").exists());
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
            registry::read(&self.parent, NAME, "UninstallString").is_none() && !self.plan.dir.parent().unwrap().exists()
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

    #[cfg(windows)]
    #[test]
    fn cleanup_never_runs_a_planted_ping() {
        let temp = tempfile::tempdir().unwrap();
        let planted = temp.path().join("planted");
        fs::create_dir(&planted).unwrap();
        let ran = temp.path().join("ran.txt");
        fs::write(planted.join("ping.bat"), format!("@echo x>\"{}\"\r\n", windows_path(&ran))).unwrap();
        let folders = [temp.path().join("one & two"), temp.path().join("three")];
        for folder in &folders {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join(UNINSTALLER), b"x").unwrap();
        }
        let system = system_folder().unwrap();
        // A bare name does reach the planted file, so this test can fail.
        std::process::Command::new(system.join("cmd.exe"))
            .args(["/d", "/c", "ping"])
            .current_dir(&planted)
            .env("PATH", &planted)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        fs::remove_file(&ran).unwrap();
        let mut command = cleanup(&system, &folders, None).unwrap();
        assert_eq!(command.get_current_dir(), Some(system.as_path()));
        assert!(command.env("PATH", &planted).status().unwrap().success());
        assert!(!ran.exists(), "the planted ping ran");
        assert!(!folders[0].exists() && !folders[1].exists());
        assert!(cleanup(&system, &[temp.path().join("%PATH%")], None).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn finishes_when_the_worker_folder_cannot_take_the_uninstaller() {
        let mut sandbox = Sandbox::new();
        sandbox.plan.worker = sandbox.temp.path().join("missing");
        let running = sandbox.start_uninstaller();
        let done = sandbox.run().unwrap();
        assert!(sandbox.gone());
        let parked = done.parked.unwrap();
        let folder = parked.parent().unwrap();
        assert_eq!(folder.parent().unwrap(), sandbox.temp.path().join("Local/Programs"));
        let name = folder.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with(WORKER));
        // Windows removes it at the next sign-in, unless the clean-up as
        // uninstall exits does first. That one tries while the uninstaller
        // still runs, and again after.
        let run_once = sandbox.plan.scope.run_once().unwrap();
        let (key, value) = (run_once.rsplit_once('\\').unwrap(), name.as_ref());
        let asked = || registry::read(key.0, key.1, value);
        assert_eq!(
            asked(),
            Some(Value::Text(format!(
                "\"{}\" /d /q /v:off /c rd /s /q \"{}\"",
                windows_path(&system_folder().unwrap().join("cmd.exe")),
                windows_path(folder)
            )))
        );
        let clean = || cleanup(&system_folder().unwrap(), &[folder.to_owned()], Some(&run_once)).unwrap().status().unwrap();
        assert!(clean().success());
        assert!(folder.exists() && asked().is_some());
        drop(running);
        assert!(clean().success());
        assert!(!folder.exists() && asked().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn run_once_command_disables_delayed_expansion_and_counts_utf16_units() {
        let system = Path::new(r"C:\Windows\System32");
        let bang = Path::new(r"C:\Users\me!here\AppData\Local\Programs\.bareed-uninstaller-1");
        let cmd = run_once_command(system, bang).unwrap();
        assert!(cmd.contains(" /v:off "));
        assert!(cmd.contains("me!here"));

        // Construct a Unicode path whose UTF-8 byte length exceeds 260 while
        // its UTF-16 code-unit length stays within Windows' 260-char limit.
        let prefix = r"C:\Users\";
        let arabic = "مجلد".repeat(30); // 120 UTF-16 units, 240 UTF-8 bytes
        let unicode_path = PathBuf::from(format!("{prefix}{arabic}"));
        let unicode_cmd = run_once_command(system, &unicode_path)
            .expect("UTF-16 <= 260 must be accepted even when UTF-8 bytes > 260");
        assert!(unicode_cmd.len() > 260);
        assert!(unicode_cmd.encode_utf16().count() <= 260);

        // Exceeding 260 UTF-16 code units must still be rejected.
        let too_long = PathBuf::from(format!("{prefix}{}", "a".repeat(240)));
        assert!(run_once_command(system, &too_long).is_none());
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
        let running = sandbox.start_uninstaller();
        let done = sandbox.run().unwrap();
        let parked = done.parked.unwrap();
        let folder = parked.parent().unwrap().to_owned();
        let top = other.path().canonicalize().unwrap().ancestors().last().unwrap().to_owned();
        let place = if own { documents.canonicalize().unwrap() } else { top };
        assert_eq!(folder.parent(), Some(place.as_path()), "{parked:?}");
        // The folder the link pointed to and the link are gone.
        assert!(sandbox.gone() && !moved.exists() && !base.is_symlink());
        drop(running);
        let run_once = sandbox.plan.scope.run_once().unwrap();
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        let (parent, key) = run_once.rsplit_once('\\').unwrap();
        assert!(registry::read(parent, key, &name).is_some());
        assert!(cleanup(&system_folder().unwrap(), &[folder.clone()], Some(&run_once)).unwrap().status().unwrap().success());
        assert!(!folder.exists() && registry::read(parent, key, &name).is_none());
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
        assert!(sandbox.gone() && !sandbox.temp.path().join("Local/Bareed").exists());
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
    fn a_linked_profile_goes_only_when_it_is_all_bareeds() {
        // A moved Bareed profile: the link and its data both go.
        let mut sandbox = Sandbox::new();
        let moved = sandbox.temp.path().join("moved");
        mail(&moved);
        fs::create_dir_all(sandbox.plan.profile.parent().unwrap()).unwrap();
        junction(&sandbox.plan.profile, &moved);
        // Without the tick everything stays.
        sandbox.run().unwrap();
        assert!(moved.join("mail.rocks/1.sst").is_file() && sandbox.plan.profile.is_symlink());
        sandbox.plan.delete_data = true;
        assert!(sandbox.run().unwrap().kept.is_empty());
        assert!(!moved.exists() && !sandbox.temp.path().join("Local/Bareed").exists());

        // A folder with anything else in it, or with no mailbox, stays whole
        // and is named. Bareed itself still goes.
        for stranger in [true, false] {
            let mut sandbox = Sandbox::new();
            let shared = sandbox.temp.path().join("shared");
            if stranger {
                mail(&shared);
                fs::write(shared.join("taxes.xlsx"), b"mine").unwrap();
            } else {
                fs::create_dir_all(shared.join("Print")).unwrap();
            }
            let before = fs::read_dir(&shared).unwrap().count();
            fs::create_dir_all(sandbox.plan.profile.parent().unwrap()).unwrap();
            junction(&sandbox.plan.profile, &shared);
            sandbox.plan.delete_data = true;
            let done = sandbox.run().unwrap();
            assert_eq!(done.kept, [shared.canonicalize().unwrap()]);
            assert!(!shown(&done.kept[0]).starts_with(r"\\?"));
            assert_eq!(fs::read_dir(&shared).unwrap().count(), before);
            assert!(sandbox.plan.profile.is_symlink() && sandbox.gone());
        }
    }

    #[cfg(windows)]
    #[test]
    fn links_inside_or_above_the_profile_are_never_followed() {
        let mut sandbox = Sandbox::new();
        let (outside, deep) = (sandbox.temp.path().join("outside"), sandbox.temp.path().join("deep"));
        for folder in [&outside, &deep] {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join("keep.txt"), b"mine").unwrap();
        }
        fs::write(outside.join("BareedSetup-x.exe"), b"mine").unwrap();
        // %LOCALAPPDATA%\Bareed is a link to a folder with other things in it.
        let root = sandbox.temp.path().join("root");
        mail(&root.join("Desktop"));
        fs::write(root.join("keep.txt"), b"mine").unwrap();
        junction(sandbox.plan.profile.parent().unwrap(), &root);
        junction(&sandbox.plan.profile.join("updates"), &outside);
        junction(&sandbox.plan.profile.join("mail.rocks/link"), &deep);
        sandbox.run().unwrap();
        assert!(sandbox.plan.profile.join("updates").is_symlink());
        sandbox.plan.delete_data = true;
        assert_eq!(sandbox.run().unwrap().kept, [outside.canonicalize().unwrap()]);
        assert!(!root.join("Desktop").exists());
        assert!(root.join("keep.txt").is_file() && sandbox.plan.profile.parent().unwrap().is_symlink());
        assert!(outside.join("keep.txt").is_file() && outside.join("BareedSetup-x.exe").is_file());
        assert!(deep.join("keep.txt").is_file());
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
