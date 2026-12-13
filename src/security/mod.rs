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
        Ok(m) if !is_reparse_point(&m) && (if directory { m.is_dir() } else { m.is_file() }) => {
            Ok(true)
        }
        _ => Err("Unsafe storage object".into()),
    }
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
    let m = file.metadata()?;
    if m.uid() != unsafe { libc::geteuid() } || (!directory && (!m.is_file() || m.nlink() != 1)) {
        return Err("Unverified storage owner or file".into());
    }
    if m.mode() & 0o7777 != mode {
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        if file.metadata()?.mode() & 0o7777 != mode {
            return Err("Private permissions unavailable".into());
        }
    }
    Ok(())
}
#[cfg(windows)]
use windows::secure;

pub fn existing_file(path: &Path) -> Result<bool> {
    if !plain(path, false)? {
        return Ok(false);
    }
    secure(path, false)?;
    Ok(true)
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

// Check each existing component before normalization can hide a link.
pub fn checked(path: &Path) -> Result<PathBuf> {
    use std::path::Component;
    if path.as_os_str().is_empty() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err("Invalid storage path".into());
    }
    let absolute = std::env::current_dir()?.join(path);
    let mut out = PathBuf::new();
    for c in absolute.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => {
                // Darwin's system temp paths use these fixed aliases.
                #[cfg(target_os = "macos")]
                if out == Path::new("/") && (name == "var" || name == "tmp") {
                    out.push("private");
                }
                out.push(name);
                plain(&out, true)?;
            }
            _ => out.push(c),
        }
    }
    if out.file_name().is_none() || !out.is_absolute() {
        return Err("Invalid storage root".into());
    }
    Ok(out)
}

pub fn directory(path: &Path) -> Result<()> {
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

pub fn profile(root: &Path) -> Result<()> {
    let path = checked(root)?;
    // Avoid applying profile permissions to an unrelated --data-dir.
    if plain(&path, true)?
        && !plain(&path.join("vault"), false)?
        && !plain(&path.join("mail.rocks"), true)?
    {
        for entry in fs::read_dir(&path)? {
            if entry?.file_name() != "vault.lock" {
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
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path)?;
        m.uid() == unsafe { libc::geteuid() }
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
        assert!(profile(&file).is_err());
        assert!(profile(temp.path()).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"keep");
    }
    #[cfg(unix)]
    #[test]
    fn repairs_modes_and_rejects_links() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("profile");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        profile(&root).unwrap();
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
        assert!(!root.join("sub").exists());
    }
}
