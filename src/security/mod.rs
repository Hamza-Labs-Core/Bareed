use crate::Result;
use std::{
    fs,
    path::{Path, PathBuf},
};
pub mod handoff;
#[cfg(windows)]
pub(crate) mod windows;
#[cfg(windows)]
pub(crate) fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
pub(crate) fn is_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

pub fn plain(path: &Path, directory: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
        Ok(m) if (directory && m.is_dir()) || (!directory && m.is_file()) => {
            #[cfg(windows)]
            if is_reparse_point(&m) {
                windows::check_path_tag(path)?;
            }
            Ok(true)
        }
        _ => Err("Unsafe storage object".into()),
    }
}

#[cfg(target_os = "linux")]
fn no_acl(file: &fs::File, repair: bool) -> Result<()> {
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    for name in [c"system.posix_acl_access", c"system.posix_acl_default"] {
        let absent = || {
            (unsafe { libc::fgetxattr(fd, name.as_ptr(), std::ptr::null_mut(), 0) }) < 0
                && matches!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::ENODATA | libc::ENOTSUP)
                )
        };
        if !absent()
            && (!repair || unsafe { libc::fremovexattr(fd, name.as_ptr()) } != 0 || !absent())
        {
            return Err("Cannot clear storage ACL".into());
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn no_acl(file: &fs::File, repair: bool) -> Result<()> {
    use std::os::fd::AsRawFd;
    type Acl = *mut libc::c_void;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: i32, kind: i32) -> Acl;
        fn acl_get_entry(acl: Acl, index: i32, entry: *mut Acl) -> i32;
        fn acl_free(acl: Acl) -> i32;
        fn acl_init(count: i32) -> Acl;
        fn acl_set_fd_np(fd: i32, acl: Acl, kind: i32) -> i32;
    }
    const EXTENDED: i32 = 0x100;
    let fd = file.as_raw_fd();
    let empty = || unsafe {
        let acl = acl_get_fd_np(fd, EXTENDED);
        if acl.is_null() {
            return matches!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ENOENT | libc::ENOTSUP | libc::EOPNOTSUPP)
            );
        }
        let mut entry = std::ptr::null_mut();
        let none = acl_get_entry(acl, 0, &mut entry) == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL);
        acl_free(acl);
        none
    };
    if empty() {
        return Ok(());
    }
    if repair {
        unsafe {
            let acl = acl_init(0);
            if !acl.is_null() {
                let ok = acl_set_fd_np(fd, acl, EXTENDED) == 0;
                acl_free(acl);
                if ok && empty() {
                    return Ok(());
                }
            }
        }
    }
    Err("Cannot clear storage ACL".into())
}

pub(crate) fn nofollow(options: &mut fs::OpenOptions, _path: &Path) -> Result<()> {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    if let Ok(meta) = fs::symlink_metadata(_path) {
        if is_reparse_point(&meta) {
            // Let the storage filter hydrate or decompress verified data files.
            return windows::check_path_tag(_path);
        }
    }
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        options,
        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
    );
    Ok(())
}

pub(crate) fn private_file(file: &fs::File) -> Result<()> {
    #[cfg(windows)]
    windows::verify_handle(file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        if !m.is_file()
            || m.uid() != unsafe { libc::geteuid() }
            || m.nlink() != 1
            || m.mode() & 0o077 != 0
        {
            return Err("Unverified private object".into());
        }
        no_acl(file, false)?;
    }
    Ok(())
}

#[cfg(unix)]
fn secure(path: &Path, directory: bool) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let mode = if directory { 0o700 } else { 0o600 };
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(
            libc::O_NOFOLLOW | libc::O_NONBLOCK | if directory { libc::O_DIRECTORY } else { 0 },
        )
        .open(path)?;
    if !directory {
        meanwhile(Moment::Opened, path);
    }
    let m = file.metadata()?;
    if m.uid() != unsafe { libc::geteuid() } || (!directory && (!m.is_file() || m.nlink() > 1)) {
        return Err("Unverified storage owner or file".into());
    }
    if !directory && m.nlink() == 0 {
        return Err(deleted());
    }
    if !directory {
        meanwhile(Moment::Checked, path);
    }
    no_acl(&file, true)?;
    if file.metadata()?.mode() & 0o7777 != mode {
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        if file.metadata()?.mode() & 0o7777 != mode {
            return Err("Private permissions unavailable".into());
        }
    }
    Ok(())
}
#[cfg(windows)]
use windows::secure;

/// What a check finds when its open file has no name left.
fn deleted() -> Box<dyn std::error::Error> {
    std::io::Error::from(std::io::ErrorKind::NotFound).into()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Moment {
    /// Seen in its folder.
    Listed,
    Opened,
    /// Its links were counted, and its permissions come next.
    Checked,
}
/// For tests: what somebody else does to a file at one moment of its check.
#[cfg(test)]
thread_local! {
    static MEANWHILE: std::cell::Cell<Option<(Moment, fn(&Path))>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
fn meanwhile(now: Moment, path: &Path) {
    if let Some((_, act)) = MEANWHILE.get().filter(|(when, _)| *when == now) {
        MEANWHILE.set(None);
        act(path);
    }
}
#[cfg(not(test))]
fn meanwhile(_now: Moment, _path: &Path) {}

/// Whether there is such a file, which is then private. The database deletes
/// files of its own while they are looked at: one that is gone by now is no
/// foreign one. One that is found foreign, or whose name is taken by
/// something else meanwhile, stays refused.
pub fn existing_file(path: &Path) -> Result<bool> {
    if !plain(path, false)? {
        return Ok(false);
    }
    meanwhile(Moment::Listed, path);
    let Err(error) = secure(path, false) else {
        return Ok(true);
    };
    if error.is::<std::io::Error>() && !plain(path, false)? {
        return Ok(false);
    }
    Err(error)
}

fn create(path: &Path) -> Result<()> {
    #[cfg(windows)]
    windows::create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(path) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e.into());
            }
        }
    }
    secure(path, true)
}

// OS-managed ancestors may be mounts, redirected folders or aliases.
// Resolve only the parent, so the selected root itself cannot be a link.
pub fn checked(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err("Invalid storage path".into());
    }
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let name = absolute.file_name().ok_or("Invalid storage root")?;
    let out = crate::attachments::canonical_path(absolute.parent().ok_or("Invalid storage root")?)?
        .join(name);
    plain(&out, true)?;
    Ok(out)
}

pub fn directory(path: &Path) -> Result<()> {
    // Internal callers pass resolved roots. Check the managed parent again.
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        plain(parent, true)?;
    }
    let path = checked(path)?;
    let mut missing = Vec::new();
    for component in path.ancestors() {
        if plain(component, true)? {
            break;
        }
        missing.push(component);
    }
    for component in missing.into_iter().rev() {
        create(component)?;
    }
    secure(&path, true)
}

pub fn profile(root: &Path, custom: bool) -> Result<()> {
    let path = checked(root)?;
    // Avoid applying profile permissions to an unrelated --data-dir.
    if plain(&path, true)?
        && !plain(&path.join("vault"), false)?
        && !plain(&path.join("mail.rocks"), true)?
    {
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let name = entry.file_name();
            if name != "vault.lock"
                && !(name == "theme.txt" && plain(&entry.path(), false)?)
                && !crate::vault::temporary(&name)
                && (custom
                    || (name != ".DS_Store"
                        && name != "updates"
                        && !name.as_encoded_bytes().starts_with(b".tmp")))
            {
                // Another process may have published the vault during enumeration.
                if plain(&path.join("vault"), false)? {
                    break;
                }

                return Err("Choose a dedicated empty profile directory".into());
            }
        }
    }
    directory(&path)?;
    Ok(())
}

pub fn database(path: &Path) -> Result<()> {
    directory(path)?;
    // RocksDB uses a flat directory. Never recurse through arbitrary entries.
    for entry in fs::read_dir(path)? {
        existing_file(&entry?.path())?;
    }
    Ok(())
}

fn verify_private(path: &Path, directory: bool) -> Result<()> {
    if !plain(path, directory)? {
        return Err("Missing private object".into());
    }
    #[cfg(windows)]
    let valid = windows::private(path, directory)?;
    #[cfg(unix)]
    let valid = {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let m = file.metadata()?;
        no_acl(&file, false)?;
        (if directory { m.is_dir() } else { m.is_file() })
            && m.uid() == unsafe { libc::geteuid() }
            && (directory || m.nlink() == 1)
            && m.mode() & 0o077 == 0
    };
    if !valid {
        return Err("Unverified private object".into());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_unverifiable_and_unrelated_roots() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("unrelated");
        fs::write(&file, b"keep").unwrap();
        assert!(profile(&file, true).is_err());
        assert!(profile(temp.path(), true).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"keep");
    }
    #[test]
    fn rejects_hardlinks() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        fs::write(&a, b"mail").unwrap();
        fs::hard_link(&a, dir.path().join("b")).unwrap();
        assert!(existing_file(&a).is_err());
    }
    fn act_meanwhile(when: Moment, act: fn(&Path)) {
        MEANWHILE.set(Some((when, act)));
    }
    /// As the database does right after it was opened, while its folder is checked.
    #[test]
    fn a_file_deleted_while_it_is_checked_is_gone_and_not_foreign() {
        for when in [Moment::Listed, Moment::Opened] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("mail.rocks");
            directory(&root).unwrap();
            let file = root.join("000012.sst");
            fs::write(&file, b"mail").unwrap();
            act_meanwhile(when, |path| fs::remove_file(path).unwrap());
            assert!(!existing_file(&file).unwrap(), "{when:?}");
            assert!(MEANWHILE.get().is_none() && !file.exists(), "{when:?}");
            fs::write(&file, b"mail").unwrap();
            act_meanwhile(when, |path| fs::remove_file(path).unwrap());
            database(&root).unwrap();
            assert!(MEANWHILE.get().is_none() && !file.exists(), "{when:?}");
        }
    }
    #[test]
    fn a_file_with_other_names_stays_refused_when_one_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        fs::write(&a, b"mail").unwrap();
        for other in ["b", "c"] {
            fs::hard_link(&a, dir.path().join(other)).unwrap();
        }
        act_meanwhile(Moment::Opened, |path| fs::remove_file(path).unwrap());
        assert!(existing_file(&a).is_err());
        assert!(MEANWHILE.get().is_none() && !a.exists());
    }
    /// Later than its links were counted, whether or not its permissions have
    /// to be changed: outside a private folder, Windows opens it once more.
    #[test]
    fn a_file_deleted_late_in_its_check_is_no_error() {
        for private in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("mail.rocks");
            fs::create_dir(&root).unwrap();
            if private {
                directory(&root).unwrap();
            }
            let file = root.join("000012.sst");
            fs::write(&file, b"mail").unwrap();
            act_meanwhile(Moment::Checked, |path| fs::remove_file(path).unwrap());
            existing_file(&file).unwrap();
            assert!(MEANWHILE.get().is_none() && !file.exists(), "{private}");
        }
    }
    #[test]
    fn a_file_replaced_while_it_is_checked_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let replaced: &[fn(&Path)] = &[
            |path| {
                fs::remove_file(path).unwrap();
                fs::write(path, b"other").unwrap();
            },
            #[cfg(unix)]
            |path| {
                fs::remove_file(path).unwrap();
                std::os::unix::fs::symlink("/etc/hosts", path).unwrap();
            },
        ];
        for by in replaced {
            fs::write(&a, b"mail").unwrap();
            act_meanwhile(Moment::Opened, *by);
            assert!(existing_file(&a).is_err());
            assert!(MEANWHILE.get().is_none());
            fs::remove_file(&a).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detects_and_removes_default_acl() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let file = fs::File::open(dir.path()).unwrap();
        let acl = [
            2u32,
            0x70001,
            u32::MAX,
            0x50004,
            u32::MAX,
            0x50020,
            u32::MAX,
        ];
        assert_eq!(
            unsafe {
                libc::fsetxattr(
                    file.as_raw_fd(),
                    c"system.posix_acl_default".as_ptr(),
                    acl.as_ptr().cast(),
                    size_of_val(&acl),
                    0,
                )
            },
            0
        );
        assert!(no_acl(&file, false).is_err());
        directory(dir.path()).unwrap();
        no_acl(&file, false).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clears_access_acl_and_restores_private_mode() {
        use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail");
        let file = fs::File::create(&path).unwrap();
        // Owner rw, named user r, group none, mask r, other none.
        let acl = [
            2u32,
            0x60001,
            u32::MAX,
            0x40002,
            12345,
            4,
            u32::MAX,
            0x40010,
            u32::MAX,
            0x20,
            u32::MAX,
        ];
        assert_eq!(
            unsafe {
                libc::fsetxattr(
                    file.as_raw_fd(),
                    c"system.posix_acl_access".as_ptr(),
                    acl.as_ptr().cast(),
                    size_of_val(&acl),
                    0,
                )
            },
            0
        );
        assert!(no_acl(&file, false).is_err());
        existing_file(&path).unwrap();
        no_acl(&file, false).unwrap();
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn clears_extended_acl() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail");
        let file = fs::File::create(&path).unwrap();
        assert!(std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone allow read"])
            .arg(&path)
            .status()
            .unwrap()
            .success());
        assert!(no_acl(&file, false).is_err());
        existing_file(&path).unwrap();
        no_acl(&file, false).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn repairs_modes_and_rejects_links() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("profile");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        profile(&root, true).unwrap();
        assert_eq!(root.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        let vault = root.join("vault");
        fs::write(&vault, b"x").unwrap();
        fs::set_permissions(&vault, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(existing_file(&vault).unwrap());
        assert_eq!(
            vault.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        let link = temp.path().join("link");
        symlink(&root, &link).unwrap();
        assert!(directory(&link.join("sub")).is_err());
        assert_eq!(
            checked(&link.join("profile")).unwrap(),
            root.canonicalize().unwrap().join("profile")
        );
        symlink(temp.path(), root.join("mail.rocks")).unwrap();
        assert!(database(&root.join("mail.rocks")).is_err());
        assert!(!root.join("sub").exists());
    }
}
