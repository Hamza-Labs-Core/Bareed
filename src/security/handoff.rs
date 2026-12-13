//! Workers serialize publication and cleanup per profile. The registry only
//! protects session lookup. An OS lease distinguishes live sessions from crashes.
use super::{directory, plain, Result};
use crate::attachments;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MARKER: &str = ".bareed-session-v2";
const PREFIX: &str = "bareed-session-";
const LIFETIME: Duration = Duration::from_secs(86400);
const LIMIT: Duration = Duration::from_millis(250);
const BATCH: usize = 256;
type Slot = Arc<Mutex<Option<Session>>>;
#[derive(Default)]
struct Registry {
    sessions: HashMap<PathBuf, Slot>,
    closed: bool,
}
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn changed() {
    KEPT.store(true, std::sync::atomic::Ordering::Release);
    eprintln!("Bareed W_COPY: Kept a modified or unverified copy in temporary storage.");
}
pub fn notice() -> &'static str {
    if KEPT.swap(false, std::sync::atomic::Ordering::AcqRel) {
        "Bareed kept a modified copy in temporary storage. Use Save As to keep your edits."
    } else {
        ""
    }
}

fn parents() -> Vec<PathBuf> {
    #[cfg(windows)]
    return std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("Temp"))
        .into_iter()
        .collect();
    #[cfg(unix)]
    {
        #[cfg(target_os = "linux")]
        let preferred = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        #[cfg(target_os = "macos")]
        let preferred = Some(std::env::temp_dir());
        preferred
            .filter(|p| p.is_absolute() && p.is_dir())
            .into_iter()
            .chain([PathBuf::from("/tmp")])
            .collect()
    }
}
fn overlaps(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    let (a, b) = (
        PathBuf::from(a.to_string_lossy().to_lowercase()),
        PathBuf::from(b.to_string_lossy().to_lowercase()),
    );
    a.starts_with(b.as_os_str()) || b.starts_with(a.as_os_str())
}
fn bases(root: &Path, create: bool) -> Result<Vec<PathBuf>> {
    let root = attachments::canonical_path(root)?;
    let mut found = Vec::new();
    let mut locations = parents();
    #[cfg(test)]
    if std::env::var_os("BAREED_BASE_TEST").is_none() {
        static TEMP: LazyLock<tempfile::TempDir> = LazyLock::new(|| tempfile::tempdir().unwrap());
        locations = vec![TEMP.path().to_owned()];
    }
    for parent in locations.drain(..) {
        let Ok(parent) = attachments::canonical_path(&parent) else {
            continue;
        };
        #[cfg(windows)]
        let names = ["Bareed-handoffs".to_owned()];
        #[cfg(unix)]
        let names = {
            let name = format!("bareed-handoffs-{}", unsafe { libc::geteuid() });
            // An unrelated user can reserve a predictable name in shared /tmp.
            std::iter::once(name.clone()).chain((1..=8).map(move |i| format!("{name}-{i}")))
        };
        for name in names {
            let path = parent.join(name);
            let Ok(exists) = plain(&path, true) else {
                continue;
            };
            if !create && !exists {
                continue;
            }
            let Ok(resolved) = attachments::canonical_path(&path) else {
                continue;
            };
            if overlaps(&resolved, &root) {
                continue;
            }
            if create {
                if directory(&resolved).is_err() {
                    continue;
                }
                #[cfg(target_os = "macos")]
                exclude_backup(&resolved)?;
                return Ok(vec![resolved]);
            }
            if super::verify_private(&resolved, true).is_ok() && !found.contains(&resolved) {
                found.push(resolved)
            }
        }
    }
    if create {
        Err("Handoffs require separate local storage".into())
    } else {
        Ok(found)
    }
}

#[cfg(target_os = "macos")]
fn exclude_backup(path: &Path) -> Result<()> {
    use std::{ffi::c_void, os::unix::ffi::OsStrExt, ptr};
    type Ref = *const c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFURLIsExcludedFromBackupKey: Ref;
        static kCFBooleanTrue: Ref;
        fn CFURLCreateFromFileSystemRepresentation(
            alloc: Ref,
            bytes: *const u8,
            len: isize,
            dir: u8,
        ) -> Ref;
        fn CFURLSetResourcePropertyForKey(url: Ref, key: Ref, value: Ref, error: *mut Ref) -> u8;
        fn CFRelease(value: Ref);
    }
    let bytes = path.as_os_str().as_bytes();
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            1,
        );
        if !url.is_null() {
            let ok = CFURLSetResourcePropertyForKey(
                url,
                kCFURLIsExcludedFromBackupKey,
                kCFBooleanTrue,
                ptr::null_mut(),
            );
            CFRelease(url);
            if ok != 0 {
                return Ok(());
            }
        }
    }
    Err("Cannot exclude temporary files from backup".into())
}

fn exclusive(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.create_new(true).read(true).write(true);
    super::nofollow(&mut opts);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(path)?;
    #[cfg(windows)]
    super::existing_file(path)?;
    super::private_file(&file)?;
    Ok(file)
}
fn read_private(path: &Path, delete: bool) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    super::nofollow(&mut opts);
    #[cfg(windows)]
    if delete {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        opts.access_mode(FILE_GENERIC_READ | FILE_WRITE_ATTRIBUTES | DELETE)
            .share_mode(FILE_SHARE_READ);
    }
    #[cfg(unix)]
    let _ = delete;
    let file = opts.open(path)?;
    super::private_file(&file)?;
    Ok(file)
}
fn random(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')))
}

struct Session {
    path: PathBuf,
    lease: File,
}
impl Session {
    fn new(base: &Path, root: &Path) -> Result<Self> {
        let path = base.join(format!("{PREFIX}{}", Uuid::new_v4().simple()));
        if plain(&path, true)? {
            return Err("Session already exists".into());
        }
        let marker = path.join(MARKER);
        let result = (|| -> Result<File> {
            directory(&path)?;
            let mut lease = exclusive(&marker)?;
            for _ in 0..4 {
                if lease.try_lock().is_ok() {
                    lease.write_all(&Sha256::digest(root.as_os_str().as_encoded_bytes()))?;
                    lease.sync_all()?;
                    return Ok(lease);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err("Cannot lock handoff session".into())
        })();
        match result {
            Ok(lease) => Ok(Self { path, lease }),
            Err(e) => {
                let _ = fs::remove_file(marker);
                let _ = fs::remove_dir(path);
                Err(e)
            }
        }
    }
    fn abandoned(path: PathBuf, root: &Path) -> Result<Self> {
        if !path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| random(n, PREFIX))
        {
            return Err("Unknown session".into());
        }
        super::verify_private(&path, true)?;
        let mut opts = OpenOptions::new();
        super::nofollow(&mut opts);
        let mut lease = opts.read(true).write(true).open(path.join(MARKER))?;
        super::private_file(&lease)?;
        lease.try_lock()?;
        let mut id = [0; 32];
        lease.read_exact(&mut id)?;
        if lease.metadata()?.len() != 32
            || id[..] != Sha256::digest(root.as_os_str().as_encoded_bytes())[..]
        {
            return Err("Unknown session".into());
        }
        Ok(Self { path, lease })
    }
    fn write(&self, account: &str, ext: &str, bytes: &[u8]) -> Result<PathBuf> {
        let prefix = if ext == "html" {
            "bareed-print-"
        } else if ext.bytes().all(|c| c.is_ascii_alphanumeric())
            && attachments::openable(&format!("x.{ext}"))
        {
            "bareed-open-"
        } else {
            return Err("Invalid handoff extension".into());
        };
        super::verify_private(&self.path, true)?;
        let path = self
            .path
            .join(format!("{prefix}{}.{ext}", Uuid::new_v4().simple()));
        let record = path.with_extension("sha256");
        let mut file = exclusive(&path)?;
        let result = (|| -> Result<()> {
            // Fixed-size record: account digest, byte length, original content digest.
            let mut meta = exclusive(&record)?;
            meta.write_all(&Sha256::digest(account))?;
            meta.write_all(&(bytes.len() as u64).to_le_bytes())?;
            meta.write_all(&Sha256::digest(bytes))?;
            meta.sync_all()?;
            file.write_all(bytes)?;
            file.sync_all()?;
            attachments::mark_downloaded(&path)?;
            if ext != "html" {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(fs::Permissions::from_mode(0o400))?;
                }
                #[cfg(windows)]
                super::windows::attributes(
                    &file,
                    windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY,
                    0,
                )?;
            }
            Ok(())
        })();
        drop(file);
        if let Err(e) = result {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(record);
            return Err(e);
        }
        Ok(path)
    }

    fn clean(&self, policy: Policy, started: Instant) -> Result<bool> {
        super::verify_private(&self.path, true)?;
        let mut empty = true;
        for (i, item) in fs::read_dir(&self.path)?.enumerate() {
            if i >= BATCH || started.elapsed() >= LIMIT {
                return Ok(false);
            }
            let Ok(entry) = item else {
                empty = false;
                continue;
            };
            let name = entry.file_name();
            let Some((stem, ext)) = name.to_str().and_then(|n| n.rsplit_once('.')) else {
                continue;
            };
            if ext == "sha256" {
                continue;
            }
            let attachment =
                random(stem, "bareed-open-") && attachments::openable(&name.to_string_lossy());
            if !(attachment || ext == "html" && random(stem, "bareed-print-")) {
                continue;
            }
            let path = entry.path();
            let result = remove_copy(&path, attachment, policy, started);
            if !matches!(result, Ok(true)) && !matches!(plain(&path, false), Ok(false)) {
                empty = false
            }
        }
        Ok(empty)
    }
    fn finish(self, policy: Policy, started: Instant) {
        if matches!(self.clean(policy, started), Ok(true)) {
            drop(self.lease);
            let _ = fs::remove_file(self.path.join(MARKER));
            let _ = fs::remove_dir(self.path);
        }
    }
}

#[derive(Clone, Copy)]
enum Policy<'a> {
    Live(Duration),
    Exit,
    Abandoned,
    Account(&'a str),
}
fn remove_copy(path: &Path, attachment: bool, policy: Policy, started: Instant) -> Result<bool> {
    let record = path.with_extension("sha256");
    let mut bytes = [0; 72];
    if read_private(&record, false)
        .and_then(|mut f| Ok(f.read_exact(&mut bytes)?))
        .is_err()
    {
        changed();
        return Ok(false);
    }
    if let Policy::Account(id) = policy {
        if bytes[..32] != Sha256::digest(id)[..] {
            return Ok(false);
        }
    }
    let age = match policy {
        Policy::Live(_) | Policy::Exit if attachment && cfg!(unix) => return Ok(false),
        Policy::Live(_) | Policy::Abandoned if attachment => LIFETIME,
        Policy::Live(age) => age,
        Policy::Abandoned => crate::print::PRINT_LIFETIME,
        _ => Duration::ZERO,
    };
    let mut file = read_private(path, true)?;
    let meta = file.metadata()?;
    if !age.is_zero() && !meta.modified()?.elapsed().is_ok_and(|d| d >= age) {
        return Ok(false);
    }
    if bytes[32..40] != meta.len().to_le_bytes() {
        changed();
        return Ok(false);
    }
    let mut hash = Sha256::new();
    let mut buf = [0; 32768];
    loop {
        if started.elapsed() >= LIMIT {
            return Ok(false);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if bytes[40..] != hash.finalize()[..] {
        changed();
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current = fs::symlink_metadata(path)?;
        if current.ino() != meta.ino()
            || current.dev() != meta.dev()
            || current.modified()? != meta.modified()?
        {
            return Ok(false);
        }
        fs::remove_file(path)?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::*;
        if attachment {
            super::windows::attributes(&file, 0, FILE_ATTRIBUTE_READONLY)?;
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            if attachment {
                let _ = super::windows::attributes(&file, FILE_ATTRIBUTE_READONLY, 0);
            }
            return Ok(false);
        }
    }
    drop(file);
    let _ = fs::remove_file(record);
    Ok(true)
}

fn reclaim(root: &Path, policy: Policy, started: Instant) {
    let Ok(bases) = bases(root, false) else {
        return;
    };
    for base in bases {
        let Ok(entries) = fs::read_dir(base) else {
            continue;
        };
        for entry in entries.take(BATCH).flatten() {
            if started.elapsed() >= LIMIT {
                return;
            }
            if let Ok(session) = Session::abandoned(entry.path(), root) {
                session.finish(policy, started)
            }
        }
    }
}

// Legacy copies have no digest. Only consider the original single file when
// its modification time still matches creation of the generated folder entry.
fn legacy(root: &Path, started: Instant) {
    let base = root.join("Opened attachments");
    if !matches!(plain(&base, true), Ok(true)) || directory(&base).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.take(BATCH).flatten() {
        if started.elapsed() >= LIMIT {
            return;
        }
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|n| random(n, "bareed-open-"))
        {
            continue;
        }
        let dir = entry.path();
        if !matches!(plain(&dir, true), Ok(true)) {
            continue;
        }
        let Ok(mut items) = fs::read_dir(&dir) else {
            continue;
        };
        let Some(Ok(item)) = items.next() else {
            continue;
        };
        if items.next().is_some() {
            continue;
        }
        let path = item.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || super::is_reparse_point(&meta) {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if !modified.elapsed().is_ok_and(|age| age >= LIFETIME) {
            continue;
        }
        if meta.created().ok() != Some(modified)
            || !dir
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|time| time >= modified)
        {
            changed();
            continue;
        }
        if fs::remove_file(path).is_ok() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn current(root: &Path, policy: Policy, started: Instant) {
    let slot = REGISTRY
        .lock()
        .ok()
        .and_then(|r| r.sessions.get(root).cloned());
    if let Some(slot) = slot {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(policy, Policy::Exit) {
            if let Some(s) = guard.take() {
                s.finish(policy, started)
            }
        } else if let Some(s) = guard.as_ref() {
            let _ = s.clean(policy, started);
        }
    }
}
pub fn sweep(root: &Path, age: Duration) {
    let started = Instant::now();
    current(
        root,
        if age.is_zero() {
            Policy::Exit
        } else {
            Policy::Live(age)
        },
        started,
    );
    reclaim(root, Policy::Abandoned, started);
    legacy(root, started);
}
pub fn remove_account(root: &Path, account: &str) {
    let started = Instant::now();
    current(root, Policy::Account(account), started);
    reclaim(root, Policy::Account(account), started);
}
pub fn shutdown() {
    let slots = {
        let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        registry.closed = true;
        std::mem::take(&mut registry.sessions)
    };
    let started = Instant::now();
    for slot in slots.into_values() {
        if let Some(session) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            session.finish(Policy::Exit, started)
        }
    }
}
pub fn write(root: &Path, account: &str, ext: &str, bytes: &[u8]) -> Result<PathBuf> {
    let slot = {
        let mut registry = REGISTRY.lock().map_err(|_| "Handoff unavailable")?;
        if registry.closed {
            return Err("Closing session".into());
        }
        registry
            .sessions
            .entry(root.to_owned())
            .or_default()
            .clone()
    };
    let mut session = slot.lock().map_err(|_| "Handoff unavailable")?;
    if REGISTRY.lock().map_err(|_| "Handoff unavailable")?.closed {
        return Err("Closing session".into());
    }
    if session.is_none() {
        *session = Some(Session::new(&bases(root, true)?[0], root)?);
    }
    session.as_ref().unwrap().write(account, ext, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_base_uses_isolated_os_paths() {
        if let Some(dir) = std::env::var_os("BAREED_BASE_TEST") {
            let dir = PathBuf::from(dir);
            let root = dir.join("profile");
            fs::create_dir(&root).unwrap();
            let parent = parents().remove(0);
            assert!(parent.starts_with(&dir));
            sweep(&root, crate::print::PRINT_LIFETIME);
            assert!(!parent
                .join(if cfg!(windows) {
                    "Bareed-handoffs".to_string()
                } else {
                    format!("bareed-handoffs-{}", user_id())
                })
                .exists());
            let base = bases(&root, true).unwrap().remove(0);
            assert_eq!(
                base.parent().unwrap(),
                attachments::canonical_path(&parent).unwrap()
            );
            assert!(overlaps(&base, &base.join("profile")));
            #[cfg(windows)]
            assert!(overlaps(
                &base,
                &PathBuf::from(base.to_string_lossy().to_uppercase())
            ));
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        for name in [
            "BAREED_BASE_TEST",
            "LOCALAPPDATA",
            "APPDATA",
            "HOME",
            "TMPDIR",
            "XDG_RUNTIME_DIR",
        ] {
            cmd.env(name, temp.path());
        }
        assert!(cmd
            .args([
                "--exact",
                "security::handoff::tests::real_base_uses_isolated_os_paths",
                "--nocapture"
            ])
            .status()
            .unwrap()
            .success());
    }
    fn user_id() -> u32 {
        #[cfg(unix)]
        return unsafe { libc::geteuid() };
        #[cfg(windows)]
        return 0;
    }

    #[test]
    fn changes_survive_even_when_size_is_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let a = write(root.path(), "a", "pdf", b"mail").unwrap();
        let b = write(root.path(), "b", "html", b"other").unwrap();
        assert!(a.metadata().unwrap().permissions().readonly());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(a.metadata().unwrap().permissions().mode() & 0o777, 0o400);
            fs::set_permissions(&a, fs::Permissions::from_mode(0o600)).unwrap();
        }
        #[cfg(windows)]
        {
            super::super::windows::attributes(
                &read_private(&a, true).unwrap(),
                0,
                windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY,
            )
            .unwrap();
        }
        fs::write(&a, b"edit").unwrap();
        let print = write(root.path(), "a", "html", b"print").unwrap();
        remove_account(root.path(), "a");
        assert_eq!(fs::read(&a).unwrap(), b"edit");
        assert!(!print.exists() && b.exists());
        remove_account(root.path(), "b");
        assert!(!b.exists());
    }

    #[test]
    fn live_lease_blocks_reclaim_and_exit_respects_viewers() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("profile");
        let session = Session::new(base.path(), &root).unwrap();
        let path = session.path.clone();
        let file = session.write("acct", "pdf", b"mail").unwrap();
        let print = session.write("acct", "html", b"mail").unwrap();
        assert!(Session::abandoned(path.clone(), &root).is_err());
        #[cfg(windows)]
        let viewer = {
            use std::os::windows::fs::OpenOptionsExt;
            OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&file)
                .unwrap()
        };
        session.finish(Policy::Exit, Instant::now());
        assert!(!print.exists() && file.exists());
        #[cfg(windows)]
        drop(viewer);
        let abandoned = Session::abandoned(path, &root).unwrap();
        assert!(!abandoned.clean(Policy::Abandoned, Instant::now()).unwrap());
        assert!(file.exists());

        abandoned.finish(Policy::Account("acct"), Instant::now());
        assert!(!file.exists());
    }
}
