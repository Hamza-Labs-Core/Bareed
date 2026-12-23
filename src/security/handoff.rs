//! Workers serialize publication and cleanup per profile. The registry only
//! protects session lookup. An OS lease distinguishes live sessions from crashes.
use super::{directory, plain, Result};
use crate::attachments;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MARKER: &str = ".bareed-session-v2";
const PREFIX: &str = "bareed-session-";
/// How long a copy of an opened attachment stays, in this run or a later one.
const LIFETIME: Duration = Duration::from_secs(60 * 60);
const LIMIT: Duration = Duration::from_millis(250);
#[cfg(windows)]
const RETRY_LIMIT: Duration = Duration::from_millis(80);
const BATCH: usize = 256;
/// A copy made for the clipboard: a folder of this name holding one file
/// under its own name.
const COPY: &str = "bareed-copy-";
type Slot = Arc<Mutex<Option<Session>>>;
#[derive(Default)]
struct Registry {
    sessions: HashMap<PathBuf, Slot>,
    closed: bool,
}
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);
pub fn notice(kept: bool) -> &'static str {
    if kept {
        "Bareed kept a modified or unverified copy in temporary storage. Use Save As to keep your edits."
    } else {
        ""
    }
}

struct Sweep {
    started: Instant,
    /// What copies are aged against.
    now: std::time::SystemTime,
    limit: Duration,
    #[cfg(windows)]
    retry_left: Duration,
    kept: bool,
}
impl Sweep {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            now: std::time::SystemTime::now(),
            limit: LIMIT,
            #[cfg(windows)]
            retry_left: RETRY_LIMIT,
            kept: false,
        }
    }
    fn expired(&self) -> bool {
        self.started.elapsed() >= self.limit
    }

    // Give every copy a first attempt before waiting on scanners or viewers.
    fn remove_batch(
        &mut self,
        copies: impl IntoIterator<Item = (PathBuf, bool)>,
        mut remove: impl FnMut(&Path, bool, &mut Self) -> Result<bool>,
    ) {
        #[cfg(windows)]
        let mut deferred = Vec::new();
        for (path, attachment) in copies {
            let result = remove(&path, attachment, self);
            #[cfg(windows)]
            if result.is_err_and(|e| sharing_violation(e.as_ref())) {
                deferred.push((path, attachment));
            }
            #[cfg(unix)]
            let _ = result;
            if self.expired() {
                return;
            }
        }

        // One backoff for the whole batch. Other sessions share the remaining allowance.
        #[cfg(windows)]
        for ms in [5, 10, 20, 40] {
            let delay = Duration::from_millis(ms);
            if deferred.is_empty()
                || delay > self.retry_left
                || self.started.elapsed() + delay >= self.limit
            {
                break;
            }
            let before = Instant::now();
            std::thread::sleep(delay);
            self.retry_left = self.retry_left.saturating_sub(before.elapsed().max(delay));
            deferred.retain(|(path, attachment)| {
                !self.expired()
                    && remove(path, *attachment, self).is_err_and(|e| sharing_violation(e.as_ref()))
            });
        }
    }

    fn changed(&mut self, path: &Path) {
        static REPORTED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);
        let mut paths = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
        if paths.len() < 4096 && paths.insert(path.to_owned()) {
            self.kept = true;
            eprintln!("Bareed W_COPY: Kept a modified or unverified copy in temporary storage.");
        }
    }

    // Rotate the batch so retained files and live leases cannot monopolize it.
    fn batch(&self, dir: &Path) -> std::io::Result<Vec<fs::DirEntry>> {
        let mut entries = fs::read_dir(dir)?;
        let mut batch = entries
            .by_ref()
            .take(BATCH)
            .collect::<std::io::Result<Vec<_>>>()?;
        if batch.len() == BATCH {
            let mut count = BATCH;
            for entry in entries {
                entry?;
                count += 1;
                if self.expired() {
                    return Ok(Vec::new());
                }
            }
            if count > BATCH {
                let offset = Uuid::new_v4().as_u128() as usize % count;
                let mut rotated = fs::read_dir(dir)?
                    .skip(offset)
                    .take(BATCH)
                    .collect::<std::io::Result<Vec<_>>>()?;
                rotated.extend(batch.into_iter().take(BATCH - rotated.len()));
                batch = rotated;
            }
        }
        Ok(batch)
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
    #[cfg(any(windows, target_os = "macos"))]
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
                if exclude_backup(&resolved).is_err() {
                    break;
                }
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
    super::nofollow(&mut opts, path)?;
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(path)?;
    let verified = (|| -> Result<()> {
        #[cfg(windows)]
        super::existing_file(path)?;
        super::private_file(&file)
    })();
    if let Err(error) = verified {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(file)
}
fn read_private(path: &Path, delete: bool) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    super::nofollow(&mut opts, path)?;
    #[cfg(windows)]
    if delete {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        opts.access_mode(FILE_GENERIC_READ | FILE_WRITE_ATTRIBUTES | DELETE)
            .share_mode(0);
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
        super::nofollow(&mut opts, &path.join(MARKER))?;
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

    /// A copy for the clipboard, under the file's own name: the name is
    /// made safe first, and the copy lies alone in a private folder of its
    /// own so the name can be kept. Read-only and marked as downloaded,
    /// like a copy handed to another app.
    fn write_named(&self, account: &str, name: &str, bytes: &[u8]) -> Result<PathBuf> {
        let name = attachments::safe_name(name);
        if !attachments::openable(&name) {
            return Err("Invalid handoff extension".into());
        }
        super::verify_private(&self.path, true)?;
        let id = format!("{COPY}{}", Uuid::new_v4().simple());
        let dir = self.path.join(&id);
        let record = self.path.join(format!("{id}.sha256"));
        directory(&dir)?;
        let path = dir.join(&name);
        let result = (|| -> Result<()> {
            let mut meta = exclusive(&record)?;
            meta.write_all(&Sha256::digest(account))?;
            meta.write_all(&(bytes.len() as u64).to_le_bytes())?;
            meta.write_all(&Sha256::digest(bytes))?;
            meta.sync_all()?;
            let mut file = exclusive(&path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            attachments::mark_downloaded(&path)?;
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
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(record);
            let _ = fs::remove_dir(dir);
            return Err(e);
        }
        Ok(path)
    }

    /// The clipboard copies in this session, oldest name first.
    fn copies(&self) -> Result<Vec<PathBuf>> {
        super::verify_private(&self.path, true)?;
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(|n| random(n, COPY)) {
                found.push(entry.path());
            }
            if found.len() >= BATCH {
                break;
            }
        }
        Ok(found)
    }

    /// Removes the clipboard copies `policy` lets go of.
    fn drop_copies(&self, policy: Policy, sweep: &mut Sweep) {
        for dir in self.copies().unwrap_or_default() {
            if sweep.expired() {
                return;
            }
            let _ = remove_named(&dir, policy, sweep);
        }
    }

    fn clean(&self, policy: Policy, sweep: &mut Sweep) -> Result<bool> {
        super::verify_private(&self.path, true)?;
        // A clipboard copy outlives the sweeps by age and at exit: it goes
        // when the next copy is made, or with its account.
        if matches!(policy, Policy::Account(_)) {
            self.drop_copies(policy, sweep);
        }
        let entries = sweep.batch(&self.path)?;
        if sweep.expired() {
            return Ok(false);
        }
        let copies = entries.into_iter().filter_map(|entry| {
            let name = entry.file_name();
            let (stem, ext) = name.to_str()?.rsplit_once('.')?;
            if ext == "sha256" {
                return None;
            }
            let attachment =
                random(stem, "bareed-open-") && attachments::openable(&name.to_string_lossy());
            (attachment || ext == "html" && random(stem, "bareed-print-"))
                .then(|| (entry.path(), attachment))
        });
        sweep.remove_batch(copies, |path, attachment, sweep| {
            remove_copy(path, attachment, policy, sweep)
        });
        // The lease serializes writers. Only discard orphan records when
        // there are no copies (or unrecognized entries) left in the directory.
        let mut records = Vec::new();
        for item in fs::read_dir(&self.path)? {
            if sweep.expired() {
                return Ok(false);
            }
            let entry = item?;
            let name = entry.file_name();
            if name == MARKER {
                continue;
            }
            if !name
                .to_str()
                .and_then(|n| n.strip_suffix(".sha256"))
                .is_some_and(|stem| random(stem, "bareed-open-") || random(stem, "bareed-print-"))
            {
                return Ok(false);
            }
            if records.len() < BATCH {
                records.push(entry.path());
            }
        }
        for record in records {
            if sweep.expired() {
                return Ok(false);
            }
            super::verify_private(&record, false)?;
            fs::remove_file(record)?;
        }
        for entry in fs::read_dir(&self.path)? {
            if entry?.file_name() != MARKER {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn finish(self, policy: Policy, sweep: &mut Sweep) {
        if matches!(self.clean(policy, sweep), Ok(true)) {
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
    /// A new clipboard copy takes the place of the ones before it.
    Copies,
}
#[cfg(windows)]
fn sharing_violation(error: &(dyn std::error::Error + 'static)) -> bool {
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    error
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.raw_os_error())
        == Some(ERROR_SHARING_VIOLATION as i32)
}

/// Removes one clipboard copy: its file, if it is still the file Bareed
/// wrote, then its folder and its record.
fn remove_named(dir: &Path, policy: Policy, sweep: &mut Sweep) -> Result<bool> {
    if !matches!(policy, Policy::Account(_) | Policy::Copies) {
        return Ok(false);
    }
    super::verify_private(dir, true)?;
    let record = dir.with_extension("sha256");
    let mut items = fs::read_dir(dir)?;
    let Some(item) = items.next() else {
        // Never finished, or its file is already gone.
        let _ = fs::remove_file(&record);
        fs::remove_dir(dir)?;
        return Ok(true);
    };
    let path = item?.path();
    if items.next().is_some() {
        sweep.changed(dir);
        return Ok(false);
    }
    if !remove_copy_at(&path, &record, true, policy, sweep)? {
        return Ok(false);
    }
    fs::remove_dir(dir)?;
    Ok(true)
}

fn remove_copy(path: &Path, attachment: bool, policy: Policy, sweep: &mut Sweep) -> Result<bool> {
    remove_copy_at(path, &path.with_extension("sha256"), attachment, policy, sweep)
}

fn remove_copy_at(
    path: &Path,
    record: &Path,
    attachment: bool,
    policy: Policy,
    sweep: &mut Sweep,
) -> Result<bool> {
    let mut bytes = [0; 72];
    if let Err(_error) =
        read_private(record, false).and_then(|mut f| Ok(f.read_exact(&mut bytes)?))
    {
        #[cfg(windows)]
        if sharing_violation(_error.as_ref()) {
            return Err(_error);
        }
        sweep.changed(path);
        return Ok(false);
    }
    if let Policy::Account(id) = policy {
        if bytes[..32] != Sha256::digest(id)[..] {
            return Ok(false);
        }
    }
    let age = match policy {
        // An app may still show it when Bareed closes, so it goes by age only.
        Policy::Live(_) | Policy::Exit | Policy::Abandoned if attachment => LIFETIME,
        Policy::Live(age) => age,
        Policy::Abandoned => crate::print::PRINT_LIFETIME,
        _ => Duration::ZERO,
    };
    let mut file = read_private(path, true)?;
    let meta = file.metadata()?;
    if !age.is_zero() && !sweep.now.duration_since(meta.modified()?).is_ok_and(|d| d >= age) {
        return Ok(false);
    }
    if bytes[32..40] != meta.len().to_le_bytes() {
        sweep.changed(path);
        return Ok(false);
    }
    let mut hash = Sha256::new();
    let mut buf = [0; 32768];
    loop {
        if sweep.expired() {
            return Ok(false);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if bytes[40..] != hash.finalize()[..] {
        sweep.changed(path);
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
    delete_windows(&file, attachment)?;
    drop(file);
    let _ = fs::remove_file(record);
    Ok(true)
}

#[cfg(windows)]
fn delete_windows(file: &File, attachment: bool) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::*;
    if attachment {
        super::windows::attributes(file, 0, FILE_ATTRIBUTE_READONLY)?;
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
        let error = std::io::Error::last_os_error();
        if attachment {
            let _ = super::windows::attributes(file, FILE_ATTRIBUTE_READONLY, 0);
        }
        return Err(error.into());
    }
    Ok(())
}

fn reclaim(root: &Path, policy: Policy, sweep: &mut Sweep) {
    let Ok(bases) = bases(root, false) else {
        return;
    };
    for base in bases {
        let Ok(entries) = sweep.batch(&base) else {
            continue;
        };
        for entry in entries {
            if sweep.expired() {
                return;
            }
            if let Ok(session) = Session::abandoned(entry.path(), root) {
                session.finish(policy, sweep)
            }
        }
    }
}

// Legacy copies have no digest. Only consider the original single file when
// its modification time still matches creation of the generated folder entry.
fn legacy_at(root: &Path, sweep: &mut Sweep, now: std::time::SystemTime) {
    let base = root.join("Opened attachments");
    if !matches!(plain(&base, true), Ok(true)) || directory(&base).is_err() {
        return;
    }
    let Ok(entries) = sweep.batch(&base) else {
        return;
    };
    for entry in entries {
        if sweep.expired() {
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
        if !now
            .duration_since(modified)
            .is_ok_and(|age| age >= LIFETIME)
        {
            continue;
        }
        const SKEW: Duration = Duration::from_secs(3);
        let Ok(folder_time) = dir.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        let later = |time| modified.duration_since(time).is_ok_and(|d| d > SKEW);
        let created = meta.created();
        if later(folder_time) || created.as_ref().is_ok_and(|t| later(*t)) {
            sweep.changed(&path);
            continue;
        }
        // Missing birth time or a timestamp predating creation is inconclusive.
        let Ok(created) = created else { continue };
        if [created, folder_time]
            .iter()
            .any(|t| t.duration_since(modified).is_ok_and(|d| d > SKEW))
        {
            continue;
        }
        #[cfg(windows)]
        let removed = matches!(super::existing_file(&path), Ok(true))
            && read_private(&path, true).is_ok_and(|file| {
                file.metadata().and_then(|m| m.modified()).ok() == Some(modified)
                    && delete_windows(&file, false).is_ok()
            });
        #[cfg(unix)]
        let removed = fs::remove_file(path).is_ok();
        if removed {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn current(root: &Path, policy: Policy, sweep: &mut Sweep) {
    let slot = REGISTRY
        .lock()
        .ok()
        .and_then(|r| r.sessions.get(root).cloned());
    if let Some(slot) = slot {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(policy, Policy::Exit) {
            if let Some(s) = guard.take() {
                s.finish(policy, sweep)
            }
        } else if let Some(s) = guard.as_ref() {
            let _ = s.clean(policy, sweep);
        }
    }
}
pub fn sweep(root: &Path, age: Duration) -> bool {
    let mut sweep = Sweep::new();
    current(
        root,
        if age.is_zero() {
            Policy::Exit
        } else {
            Policy::Live(age)
        },
        &mut sweep,
    );
    reclaim(root, Policy::Abandoned, &mut sweep);
    legacy_at(root, &mut sweep, std::time::SystemTime::now());
    sweep.kept
}
pub fn remove_account(root: &Path, account: &str) -> bool {
    let mut sweep = Sweep::new();
    current(root, Policy::Account(account), &mut sweep);
    reclaim(root, Policy::Account(account), &mut sweep);
    sweep.kept
}
pub fn shutdown() {
    let slots = {
        let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        registry.closed = true;
        std::mem::take(&mut registry.sessions)
    };
    let mut sweep = Sweep::new();
    for slot in slots.into_values() {
        if let Some(session) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            session.finish(Policy::Exit, &mut sweep)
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

/// Writes a copy of a file for the clipboard under its own name (made safe:
/// no folders, no reserved names, no characters that hide its ending), alone
/// in a private folder. Only kinds of file Bareed hands to other apps. The
/// copies made before it are removed first, here and in sessions Bareed left
/// behind: one copy is on the clipboard at a time. It is kept past Bareed's
/// exit so that it can still be pasted.
pub fn write_named(root: &Path, account: &str, name: &str, bytes: &[u8]) -> Result<PathBuf> {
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
    let current = session.as_ref().unwrap();
    let mut sweep = Sweep::new();
    current.drop_copies(Policy::Copies, &mut sweep);
    for base in bases(root, false).unwrap_or_default() {
        let Ok(entries) = sweep.batch(&base) else {
            continue;
        };
        for entry in entries {
            if sweep.expired() {
                break;
            }
            if let Ok(old) = Session::abandoned(entry.path(), root) {
                old.drop_copies(Policy::Copies, &mut sweep);
            }
        }
    }
    current.write_named(account, name, bytes)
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
            #[cfg(any(windows, target_os = "macos"))]
            assert!(overlaps(
                &base,
                &PathBuf::from(base.to_string_lossy().to_uppercase())
            ));
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let mut cmd = maktab_kit::update::command_without_console(std::env::current_exe().unwrap());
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
    fn legacy_skew_and_edits() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("Opened attachments");
        directory(&base).unwrap();
        for edited in [false, true] {
            let dir = base.join(format!("bareed-open-{}", Uuid::new_v4().simple()));
            fs::create_dir(&dir).unwrap();
            let path = dir.join("mail.pdf");
            let file = File::create(&path).unwrap();
            let created = file.metadata().unwrap().created().ok();
            let time =
                std::time::SystemTime::now() + Duration::from_secs(if edited { 10 } else { 1 });
            file.set_modified(time).unwrap();
            drop(file);
            let mut sweep = policy_sweep();
            legacy_at(
                root.path(),
                &mut sweep,
                time + LIFETIME + Duration::from_secs(1),
            );
            assert_eq!(path.exists(), edited || created.is_none());
            assert_eq!(sweep.kept, edited);
            let mut repeat = policy_sweep();
            legacy_at(
                root.path(),
                &mut repeat,
                time + LIFETIME + Duration::from_secs(1),
            );
            assert!(!repeat.kept);
        }
    }

    #[test]
    fn orphan_records_are_removed_but_bystanders_keep_the_lease_marker() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("profile");
        let session = Session::new(base.path(), &root).unwrap();
        let path = session.path.clone();
        let copy = session.write("a", "html", b"mail").unwrap();
        fs::remove_file(copy).unwrap();
        let other = path.join("keep");
        fs::write(&other, b"keep").unwrap();
        session.finish(Policy::Exit, &mut policy_sweep());
        assert!(path.join(MARKER).exists());
        fs::remove_file(other).unwrap();
        let abandoned = abandoned_soon(&path, &root);
        abandoned.finish(Policy::Abandoned, &mut policy_sweep());
        assert!(!path.exists());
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
        assert!(remove_account(root.path(), "a"));
        assert!(!remove_account(root.path(), "a"));
        assert_eq!(fs::read(&a).unwrap(), b"edit");
        assert!(!print.exists() && b.exists());
        remove_account(root.path(), "b");
        assert!(!b.exists());
    }

    /// A process another test spawns can briefly inherit the lease between
    /// fork and exec on Unix, so the lock may need a moment to come free.
    fn abandoned_soon(path: &Path, root: &Path) -> Session {
        (0..100)
            .find_map(|_| {
                Session::abandoned(path.to_path_buf(), root)
                    .ok()
                    .or_else(|| {
                        std::thread::sleep(Duration::from_millis(20));
                        None
                    })
            })
            .expect("the lease comes free")
    }

    // Policy assertions must not depend on scheduling within the worker's 250 ms slice.
    fn policy_sweep() -> Sweep {
        Sweep {
            limit: Duration::MAX,
            #[cfg(windows)]
            retry_left: Duration::MAX,
            ..Sweep::new()
        }
    }

    #[cfg(windows)]
    #[test]
    fn viewers_keep_their_copy_while_closed_siblings_are_deleted() {
        for (policy, ext) in [(Policy::Account("acct"), "pdf"), (Policy::Exit, "html")] {
            let base = tempfile::tempdir().unwrap();
            let session = Session::new(base.path(), &base.path().join("profile")).unwrap();
            let held = session.write("acct", ext, b"held").unwrap();
            let viewer = File::open(&held).unwrap();
            let sibling = session.write("acct", ext, b"closed").unwrap();
            let print = session.write("acct", "html", b"print").unwrap();
            session.finish(policy, &mut policy_sweep());
            assert!(held.try_exists().unwrap());
            assert!(!sibling.try_exists().unwrap());
            assert!(!print.try_exists().unwrap());
            drop(viewer);
        }
    }

    #[cfg(windows)]
    #[test]
    fn retries_follow_first_pass_and_share_one_budget_across_batches() {
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
        let mut sweep = policy_sweep();
        sweep.retry_left = Duration::from_millis(5);
        let mut attempts = Vec::new();
        for names in [["a", "b", "closed"], ["c", "d", "closed"]] {
            sweep.remove_batch(names.map(|n| (PathBuf::from(n), false)), |path, _, _| {
                attempts.push(path.to_owned());
                if path == Path::new("closed") {
                    Ok(true)
                } else {
                    Err(std::io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION as i32).into())
                }
            });
        }
        assert_eq!(
            attempts,
            ["a", "b", "closed", "a", "b", "c", "d", "closed"].map(PathBuf::from)
        );
    }

    #[cfg(windows)]
    #[test]
    fn expired_sweep_and_non_sharing_errors_stop_after_one_attempt() {
        use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION};
        for (limit, error) in [
            (Duration::ZERO, ERROR_SHARING_VIOLATION),
            (Duration::MAX, ERROR_FILE_NOT_FOUND),
        ] {
            let mut sweep = Sweep {
                limit,
                ..policy_sweep()
            };
            let mut attempts = 0;
            sweep.remove_batch([(PathBuf::from("copy"), false)], |_, _, _| {
                attempts += 1;
                Err(std::io::Error::from_raw_os_error(error as i32).into())
            });
            assert_eq!(attempts, 1);
        }
    }

    #[cfg(windows)]
    #[test]
    fn transient_reader_releases_print_or_record_before_retry() {
        use std::os::windows::fs::OpenOptionsExt;
        for lock_record in [false, true] {
            let base = tempfile::tempdir().unwrap();
            let session = Session::new(base.path(), &base.path().join("profile")).unwrap();
            let print = session.write("acct", "html", b"mail").unwrap();
            let locked = if lock_record {
                print.with_extension("sha256")
            } else {
                print.clone()
            };
            let mut reader = Some(
                OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(locked)
                    .unwrap(),
            );
            let mut attempts = 0;
            let mut sweep = policy_sweep();
            sweep.remove_batch([(print.clone(), false)], |path, attachment, sweep| {
                attempts += 1;
                let result = remove_copy(path, attachment, Policy::Exit, sweep);
                drop(reader.take());
                result
            });
            assert!(attempts > 1);
            assert!(!sweep.kept);
            assert!(!print.try_exists().unwrap());
        }
    }

    #[test]
    fn a_clipboard_copy_keeps_its_name_and_goes_with_the_next_copy() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("profile");
        let session = Session::new(base.path(), &root).unwrap();
        // The name is the file's own, made safe: no folders, no hidden ending.
        let copy = session.write_named("acct", "..\\..\\Quarterly report.pdf", b"mail").unwrap();
        assert_eq!(copy.file_name().unwrap(), "Quarterly report.pdf");
        let folder = copy.parent().unwrap().to_owned();
        assert_eq!(folder.parent().unwrap(), session.path);
        assert!(random(folder.file_name().unwrap().to_str().unwrap(), COPY));
        assert_eq!(fs::read(&copy).unwrap(), b"mail");
        assert!(fs::metadata(&copy).unwrap().permissions().readonly());
        let disguised = session.write_named("acct", "invoice\u{202e}fdp.exe.pdf", b"x").unwrap();
        assert!(!disguised.file_name().unwrap().to_str().unwrap().contains('\u{202e}'));
        let reserved = session.write_named("acct", "CON.pdf", b"x").unwrap();
        assert_eq!(reserved.file_name().unwrap(), "_CON.pdf");
        // A program is never copied, whatever it is called on the way in.
        assert!(session.write_named("acct", "run.exe", b"MZ").is_err());
        assert!(session.write_named("acct", "run.pdf.exe", b"MZ").is_err());

        // Age and exit sweeps leave it: it may still be on the clipboard.
        assert!(!session.clean(Policy::Live(Duration::ZERO), &mut policy_sweep()).unwrap());
        assert!(!session.clean(Policy::Exit, &mut policy_sweep()).unwrap());
        assert!(!session.clean(Policy::Abandoned, &mut policy_sweep()).unwrap());
        assert!(copy.try_exists().unwrap());

        // Another account's removal leaves it; the next copy takes its place.
        session.drop_copies(Policy::Account("other"), &mut policy_sweep());
        assert!(copy.try_exists().unwrap());
        session.drop_copies(Policy::Copies, &mut policy_sweep());
        assert!(!copy.try_exists().unwrap());
        assert!(!folder.try_exists().unwrap());
        assert!(!disguised.try_exists().unwrap());

        // A copy somebody changed is kept and reported, not deleted.
        let edited = session.write_named("acct", "notes.pdf", b"mail").unwrap();
        let mut perms = fs::metadata(&edited).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&edited, perms).unwrap();
        fs::write(&edited, b"changed by the reader").unwrap();
        session.drop_copies(Policy::Copies, &mut policy_sweep());
        assert!(edited.try_exists().unwrap());

        // Removing the account removes its untouched copies.
        let last = session.write_named("acct", "last.pdf", b"mail").unwrap();
        assert!(!session.clean(Policy::Account("acct"), &mut policy_sweep()).unwrap());
        assert!(!last.try_exists().unwrap());
        assert!(edited.try_exists().unwrap());
    }

    #[test]
    fn an_opened_attachment_goes_after_an_hour_while_bareed_runs() {
        let base = tempfile::tempdir().unwrap();
        let session = Session::new(base.path(), &base.path().join("profile")).unwrap();
        let file = session.write("acct", "pdf", b"mail").unwrap();
        let written = fs::metadata(&file).unwrap().modified().unwrap();
        let minutes = |minutes: u64| Sweep {
            now: written + Duration::from_secs(minutes * 60),
            ..policy_sweep()
        };
        for policy in [Policy::Live(Duration::ZERO), Policy::Exit, Policy::Abandoned] {
            session.clean(policy, &mut minutes(59)).unwrap();
            assert!(file.try_exists().unwrap());
        }
        // Still open in a viewer: kept, and tried again by the next sweep.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let viewer = OpenOptions::new().read(true).share_mode(7).open(&file).unwrap();
            let mut busy = Sweep { retry_left: Duration::ZERO, ..minutes(61) };
            session.clean(Policy::Live(Duration::ZERO), &mut busy).unwrap();
            assert!(file.try_exists().unwrap() && !busy.kept);
            drop(viewer);
        }
        session.clean(Policy::Live(Duration::ZERO), &mut minutes(61)).unwrap();
        assert!(!file.try_exists().unwrap());

        // One the reader changed is theirs, however old.
        let edited = session.write("acct", "pdf", b"mail").unwrap();
        let mut perms = fs::metadata(&edited).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&edited, perms).unwrap();
        fs::write(&edited, b"changed").unwrap();
        session.clean(Policy::Live(Duration::ZERO), &mut minutes(6000)).unwrap();
        assert!(edited.try_exists().unwrap());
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
                .share_mode(7)
                .open(&file)
                .unwrap()
        };
        #[cfg(windows)]
        assert!(read_private(&file, true).is_err());
        session.finish(Policy::Exit, &mut policy_sweep());
        assert!(!print.try_exists().unwrap());
        assert!(file.try_exists().unwrap());
        #[cfg(windows)]
        drop(viewer);
        let abandoned = abandoned_soon(&path, &root);
        assert!(!abandoned
            .clean(Policy::Abandoned, &mut policy_sweep())
            .unwrap());
        assert!(file.exists());

        abandoned.finish(Policy::Account("acct"), &mut policy_sweep());
        assert!(!file.try_exists().unwrap());
    }
}
