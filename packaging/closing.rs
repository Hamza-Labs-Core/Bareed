//! Waiting for Bareed and for Windows to let go of its files: shared by
//! setup and the uninstaller.
use crate::{paths::*, Result};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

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
pub fn busy(e: &std::io::Error) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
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
