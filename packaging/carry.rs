//! Transfer unrecognized entries only after the swap has committed. A receipt
//! supplies hashes for paths also present in the embedded package. Its text
//! never supplies a filesystem path to open, rename or delete.
use crate::paths::{executable, plain};
#[cfg(windows)]
use crate::uninstall::{
    rename_new,
    verified_file::{pin, same_publisher, verified},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

type Files = BTreeMap<PathBuf, String>;
fn digest(mut file: &File) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
fn parse(text: &str) -> Files {
    text.split_terminator(';')
        .filter_map(|line| {
            let (name, hash) = line.split_once(':')?;
            (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| (PathBuf::from(name), hash.to_owned()))
        })
        .collect()
}

pub struct Package {
    text: String,
    files: Files,
}
impl Package {
    pub fn new(_next: &Path) -> Self {
        #[cfg(not(test))]
        let text = option_env!("BAREED_RECEIPT").unwrap_or("").to_owned();
        #[cfg(test)]
        let text = {
            let mut text = String::new();
            let mut dirs = vec![_next.to_owned()];
            while let Some(dir) = dirs.pop() {
                for item in fs::read_dir(dir).unwrap() {
                    let path = item.unwrap().path();
                    if plain(&path, true) {
                        dirs.push(path);
                    } else if plain(&path, false) {
                        text.push_str(&format!(
                            "{}:{};",
                            path.strip_prefix(_next).unwrap().display(),
                            digest(&File::open(&path).unwrap()).unwrap()
                        ));
                    }
                }
            }
            text
        };
        Self {
            files: parse(&text),
            text,
        }
    }

    pub fn record(&self, current: &Path) -> io::Result<()> {
        let Some(hash) = self.files.get(&executable(Path::new(""))) else {
            return Ok(());
        };
        let base = current.parent().unwrap();
        let name = base.join(format!(".bareed-files-{hash}"));
        let mut file = tempfile::NamedTempFile::new_in(base)?;
        writeln!(file, "{:x}", Sha256::digest(self.text.as_bytes()))?;
        file.write_all(self.text.as_bytes())?;
        file.persist_noclobber(name)?;
        Ok(())
    }

    pub fn previous(&self, current: &Path) -> Old {
        let mut old = Old {
            files: Files::new(),
            receipt: None,
        };
        if let Ok((path, text)) = receipt(current) {
            let Some((checksum, body)) = text.split_once('\n') else {
                return old;
            };
            if checksum != format!("{:x}", Sha256::digest(body.as_bytes())) {
                return old;
            }
            let files = parse(body);
            if files.len() != body.split_terminator(';').count() {
                return old;
            }
            if files
                .get(&executable(Path::new("")))
                .is_some_and(|hash| path == current.with_file_name(format!(".bareed-files-{hash}")))
            {
                old.files = files;
                old.receipt = Some((path, format!("{:x}", Sha256::digest(text.as_bytes()))));
            }
        }
        old
    }

    pub fn transfer(&self, from: &Path, to: &Path, old: Old) {
        let mut dirs = vec![(from.to_owned(), to.to_owned())];
        let mut visited = vec![];
        while let Some((src, dst)) = dirs.pop() {
            if !plain(&src, true) || !plain(&dst, true) {
                continue;
            }
            #[cfg(windows)]
            let (Ok(_src), Ok(_dst)) = (pin(&src), pin(&dst)) else {
                continue;
            };
            let Ok(entries) = fs::read_dir(&src) else {
                continue;
            };
            visited.push(src.clone());
            // Reserve the original names first, including any previously
            // suffixed copies. A new collision must not displace one of them.
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_cached_key(|e| fs::symlink_metadata(dst.join(e.file_name())).is_ok());
            for entry in entries {
                let path = entry.path();
                let rel = path.strip_prefix(from).unwrap();
                let target = dst.join(entry.file_name());
                if plain(&path, true)
                    && plain(&target, true)
                    && self.files.keys().any(|name| name.starts_with(rel))
                {
                    dirs.push((path, target));
                    continue;
                }
                if let Some(expected) = self.files.get(rel) {
                    if plain(&path, false)
                        && verified(&path, |file| {
                            let hash = digest(file)?;
                            if hash == *expected || old.files.get(rel) == Some(&hash) {
                                return Ok(true);
                            }
                            #[cfg(windows)]
                            if rel == Path::new("Bareed.exe")
                                || rel == Path::new(crate::uninstall::UNINSTALLER)
                            {
                                return same_publisher(&path, file);
                            }
                            Ok(false)
                        })
                        .unwrap_or(false)
                    {
                        continue;
                    }
                }
                if let Err(err) = keep(&path, &target) {
                    eprintln!("Bareed kept {} ({err})", path.display());
                }
            }
        }
        for dir in visited.into_iter().rev() {
            let _ = fs::remove_dir(dir);
        }
        if let Some((path, hash)) = old.receipt {
            let _ = verified(&path, |file| Ok(digest(file)? == hash));
        }
    }
}

pub struct Old {
    files: Files,
    receipt: Option<(PathBuf, String)>,
}
fn receipt(current: &Path) -> io::Result<(PathBuf, String)> {
    #[cfg(windows)]
    let _guard = pin(current)?;
    let app = executable(current);
    if !plain(&app, false) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let hash = digest(&File::open(app)?)?;
    let path = current.with_file_name(format!(".bareed-files-{hash}"));
    if !plain(&path, false) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut text = String::new();
    File::open(&path)?.take(65537).read_to_string(&mut text)?;
    if text.len() > 65536 || !text.ends_with(';') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((path, text))
}

fn keep(from: &Path, to: &Path) -> io::Result<()> {
    let mut candidate = to.to_owned();
    for n in 1..=1000 {
        match rename_new(from, &candidate) {
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    || fs::symlink_metadata(&candidate).is_ok() => {}
            result => return result,
        }
        let mut name = to.file_stem().unwrap().to_owned();
        name.push(if n == 1 {
            " (kept by Bareed)".to_owned()
        } else {
            format!(" (kept by Bareed {n})")
        });
        if let Some(ext) = to.extension() {
            name.push(".");
            name.push(ext);
        }
        candidate = to.with_file_name(name);
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(unix)]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let a = CString::new(from.as_os_str().as_bytes())?;
    let b = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let rc = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn verified(path: &Path, check: impl FnOnce(&File) -> io::Result<bool>) -> io::Result<bool> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    // Move out of the public name before checking. A replacement at the
    // original path must never be the file we unlink.
    let private = tempfile::Builder::new()
        .prefix(".bareed-check-")
        .tempdir_in(path.parent().unwrap())?
        .keep();
    let parked = private.join("file");
    let result = (|| {
        rename_new(path, &parked)?;
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&parked)?;
        let meta = file.metadata()?;
        if !meta.is_file() || !check(&file)? {
            return Ok(false);
        }
        let now = fs::symlink_metadata(&parked)?;
        if (meta.dev(), meta.ino()) != (now.dev(), now.ino()) {
            return Ok(false);
        }
        fs::remove_file(&parked)?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) && fs::symlink_metadata(&parked).is_ok() {
        keep(&parked, path)?;
    }
    let _ = fs::remove_dir(private);
    result
}

// An open personal document can prevent Windows from renaming its parent.
// The Windows payload is flat. Swap only those entries, leaving everything
// else in place. Reverse completed moves in reverse order on any failure.
#[cfg(windows)]
pub fn in_place(
    current: &Path,
    next: &Path,
    backup: &Path,
    register: impl FnOnce() -> crate::Result<()>,
    hold: crate::closing::Hold,
) -> crate::Result<()> {
    let _current = pin(current)?;
    let _new = pin(next)?;
    fs::create_dir(backup)?;
    let _old = pin(backup)?;
    let mut moves = Vec::new();
    let result = (|| -> crate::Result<()> {
        let mut entries = fs::read_dir(next)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name() != "Bareed.exe");
        for entry in entries {
            let path = current.join(entry.file_name());
            let saved = backup.join(entry.file_name());
            if fs::symlink_metadata(&path).is_ok() {
                let critical = ["Bareed.exe", "BareedUninstall.exe", ".bareed-version"]
                    .iter()
                    .any(|name| entry.file_name().eq_ignore_ascii_case(name));
                if critical {
                    crate::closing::settle(&path, moves.is_empty(), hold, || {
                        rename_new(&path, &saved)
                    })?;
                } else if rename_new(&path, &saved).is_err() {
                    // A locked personal document may even occupy a shipped
                    // documentation name. Leave both it and the staged copy.
                    eprintln!("Bareed kept {}", path.display());
                    continue;
                }
                moves.push((path.clone(), saved));
            }
            rename_new(&entry.path(), &path)?;
            moves.push((entry.path(), path));
        }
        hold(current, false, 0);
        register()
    })();
    if let Err(err) = result {
        let mut errors = Vec::new();
        for (src, dst) in moves.into_iter().rev() {
            if let Err(e) = crate::closing::settle(&dst, false, hold, || rename_new(&dst, &src)) {
                errors.push(e.to_string());
            }
        }
        drop(_old);
        let _ = fs::remove_dir(backup);
        if !errors.is_empty() {
            return Err(format!("{err}. Could not restore {}", errors.join(", ")).into());
        }
        return Err(err);
    }
    drop(_new);
    let _ = fs::remove_dir(next);
    Ok(())
}
