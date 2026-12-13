//! One leased, disposable directory per profile in this process. Only workers
//! access the registry. Serializing publication and cleanup prevents late writes
//! after shutdown, and the OS drops the lease even after a crash.
use super::{directory, plain, Result};
use crate::attachments;
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::Duration,
};
use uuid::Uuid;

struct Session {
    path: PathBuf,
    lease: File,
}
#[derive(Default)]
struct Registry {
    sessions: HashMap<PathBuf, Session>,
    closed: bool,
}
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);
const MARKER: &str = ".bareed-session-v1";
const PREFIX: &str = "bareed-session-";

fn base(root: &Path) -> Result<PathBuf> {
    #[cfg(test)]
    let parent = {
        static TEMP: LazyLock<tempfile::TempDir> = LazyLock::new(|| tempfile::tempdir().unwrap());
        TEMP.path().to_owned()
    };
    #[cfg(all(not(test), windows))]
    let parent = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Missing local storage")?)
        .join("Temp");
    #[cfg(all(not(test), unix))]
    let parent = PathBuf::from("/tmp");
    #[cfg(unix)]
    let name = format!("bareed-handoffs-{}", unsafe { libc::geteuid() });
    #[cfg(windows)]
    let name = "Bareed-handoffs";
    let path = super::checked(&parent.join(name))?;
    if path.starts_with(super::checked(root)?) {
        return Err("Handoffs require separate local storage".into());
    }
    directory(&path)?;
    Ok(path)
}

fn exclusive(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.create_new(true).read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(path)?;
    Ok(file)
}

fn random(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')))
}

impl Session {
    fn new(base: &Path) -> Result<Self> {
        let path = base.join(format!("{PREFIX}{}", Uuid::new_v4().simple()));
        if plain(&path, true)? {
            return Err("Session already exists".into());
        }
        directory(&path)?;
        let mut lease = exclusive(&path.join(MARKER))?;
        lease.try_lock()?;
        lease.write_all(b"Bareed/1")?;
        lease.sync_all()?;
        Ok(Self { path, lease })
    }
    fn abandoned(path: PathBuf) -> Result<Self> {
        if !path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| random(s, PREFIX))
            || !plain(&path, true)?
        {
            return Err("Unknown session".into());
        }
        super::verify_private(&path, true)?;
        let marker = path.join(MARKER);
        super::verify_private(&marker, false)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
        let mut lease = options.open(marker)?;
        lease.try_lock()?;
        let mut bytes = [0; 8];
        std::io::Read::read_exact(&mut lease, &mut bytes)?;
        if &bytes != b"Bareed/1" || lease.metadata()?.len() != 8 {
            return Err("Unknown session".into());
        }
        Ok(Self { path, lease })
    }
    fn clean(&self, age: Duration) -> Result<bool> {
        super::verify_private(&self.path, true)?;
        let mut empty = true;
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == MARKER {
                continue;
            }
            let path = entry.path();
            let Some((stem, ext)) = name.to_str().and_then(|n| n.rsplit_once('.')) else {
                continue;
            };
            let expiry = if ext == "html" && random(stem, "bareed-print-") {
                age
            } else if random(stem, "bareed-open-") && attachments::openable(&name.to_string_lossy())
            {
                if age.is_zero() {
                    age
                } else {
                    Duration::from_secs(86400)
                }
            } else {
                continue;
            };
            if !plain(&path, false).unwrap_or(false) {
                continue;
            }
            if !expiry.is_zero()
                && !entry
                    .metadata()?
                    .modified()?
                    .elapsed()
                    .is_ok_and(|elapsed| elapsed >= expiry)
            {
                continue;
            }
            if fs::remove_file(&path).is_err() {
                empty = false;
            }
        }
        Ok(empty)
    }
    fn finish(self) {
        if matches!(self.clean(Duration::ZERO), Ok(true)) {
            drop(self.lease);
            let _ = fs::remove_file(self.path.join(MARKER));
            let _ = fs::remove_dir(self.path);
        }
    }
}

fn reclaim(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        if let Ok(session) = Session::abandoned(entry.path()) {
            session.finish();
        }
    }
}

pub fn sweep(root: &Path, age: Duration) {
    let Ok(mut registry) = REGISTRY.lock() else {
        return;
    };
    if registry.closed {
        return;
    }
    if age.is_zero() {
        if let Some(session) = registry.sessions.remove(root) {
            session.finish();
        }
    } else if let Some(session) = registry.sessions.get(root) {
        let _ = session.clean(age);
    }
    if let Ok(base) = base(root) {
        reclaim(&base);
    }
}

pub fn shutdown() {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).close();
}
impl Registry {
    fn close(&mut self) {
        self.closed = true;
        for (_, session) in self.sessions.drain() {
            session.finish();
        }
    }
}

pub fn write(root: &Path, ext: &str, bytes: &[u8]) -> Result<PathBuf> {
    let prefix = if ext == "html" {
        "bareed-print-"
    } else if ext.bytes().all(|c| c.is_ascii_alphanumeric())
        && attachments::openable(&format!("x.{ext}"))
    {
        "bareed-open-"
    } else {
        return Err("Invalid handoff extension".into());
    };
    let mut registry = REGISTRY.lock().map_err(|_| "Handoff unavailable")?;
    if registry.closed {
        return Err("Closing session".into());
    }
    if !registry.sessions.contains_key(root) {
        registry
            .sessions
            .insert(root.to_owned(), Session::new(&base(root)?)?);
    }
    let session = &registry.sessions[root];
    super::verify_private(&session.path, true)?;
    let path = session
        .path
        .join(format!("{prefix}{}.{ext}", Uuid::new_v4().simple()));
    let mut file = exclusive(&path)?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        super::verify_private(&path, false)?;
        attachments::mark_downloaded(&path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

#[test]
fn sweeps_abandoned_but_never_live_sessions_or_unrelated_files() {
    let base = tempfile::tempdir().unwrap();
    let session = Session::new(base.path()).unwrap();
    let file = session
        .path
        .join(format!("bareed-open-{}.pdf", Uuid::new_v4().simple()));
    let other = session.path.join("important.pdf");
    fs::write(&file, b"mail").unwrap();
    fs::write(&other, b"keep").unwrap();
    reclaim(base.path());
    assert!(file.exists());
    drop(session);
    reclaim(base.path());
    assert!(!file.exists());
    assert!(other.exists());
}

#[test]
fn exit_removes_both_kinds_of_handoff() {
    let root = tempfile::tempdir().unwrap();
    let opened = write(root.path(), "pdf", b"x").unwrap();
    let print = write(root.path(), "html", b"y").unwrap();
    assert_eq!(opened.parent(), print.parent());
    assert!(!opened.starts_with(root.path()));
    assert!(write(root.path(), "../exe", b"x").is_err());
    let mut isolated = Registry::default();
    isolated.sessions.insert(
        root.path().to_owned(),
        REGISTRY
            .lock()
            .unwrap()
            .sessions
            .remove(root.path())
            .unwrap(),
    );
    isolated.close();
    assert!(isolated.closed);
    assert!(!opened.exists() && !print.exists());
}

#[cfg(all(test, windows))]
#[test]
fn retries_busy_viewer_files_after_release() {
    use std::os::windows::fs::OpenOptionsExt;
    let base = tempfile::tempdir().unwrap();
    let session = Session::new(base.path()).unwrap();
    let file = session
        .path
        .join(format!("bareed-open-{}.pdf", Uuid::new_v4().simple()));
    fs::write(&file, b"mail").unwrap();
    let viewer = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&file)
        .unwrap();
    session.finish();
    reclaim(base.path());
    assert!(file.exists());
    drop(viewer);
    reclaim(base.path());
    assert!(!file.exists());
}

#[test]
fn account_removal_cleans_copies_without_affecting_other_profiles() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let a = write(first.path(), "pdf", b"a").unwrap();
    let b = write(second.path(), "html", b"b").unwrap();
    sweep(first.path(), Duration::ZERO);
    assert!(!a.exists());
    assert!(b.exists());
    sweep(second.path(), Duration::ZERO);
}
