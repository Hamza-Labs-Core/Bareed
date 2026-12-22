use std::{
    fs::{self, File},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

pub fn reparse(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

// Open parents in order, without FILE_SHARE_DELETE. A checked directory cannot
// be renamed out from under us and replaced with a junction during the walk.
pub fn pin(dir: &Path) -> io::Result<Vec<File>> {
    let mut guards = Vec::new();
    for p in dir
        .ancestors()
        .filter(|p| p.parent().is_some())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let f = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(p)?;
        let m = f.metadata()?;
        if reparse(&m) || !m.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                p.display().to_string(),
            ));
        }
        guards.push(f);
    }
    Ok(guards)
}

pub fn first_link(path: &Path) -> io::Result<Option<PathBuf>> {
    for p in path
        .ancestors()
        .filter(|p| p.parent().is_some())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        match fs::symlink_metadata(p) {
            Ok(m) if reparse(&m) => return Ok(Some(p.to_owned())),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

fn dispose(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&info as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// Verify bytes and mark for deletion on one handle. Don't allow a writer or
// another delete/rename while the proof is in use.
pub fn verified(path: &Path, check: impl FnOnce(&File) -> io::Result<bool>) -> io::Result<bool> {
    let _parents = pin(path.parent().unwrap())?;
    let file = File::options()
        .access_mode(windows_sys::Win32::Foundation::GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || reparse(&meta) || !check(&file)? {
        return Ok(false);
    }
    dispose(&file)?;
    Ok(true)
}

pub fn unlink(path: &Path) -> io::Result<()> {
    let _parents = pin(path.parent().unwrap())?;
    let file = File::options()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if !reparse(&file.metadata()?) {
        return Err(io::Error::other("link changed"));
    }
    dispose(&file)
}

pub fn update_name(name: &str) -> bool {
    name == "BareedSetup-partial"
        || name
            .strip_prefix("BareedSetup-")
            .and_then(|s| s.strip_suffix(".exe"))
            .is_some_and(|s| {
                s == "partial" || (s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            })
}

// Require a trusted Authenticode signature and exactly the same leaf certificate
// as this signed Bareed binary. Offline failures and certificate rotation keep
// the download. WinTrust gets the already opened file, never a second lookup.
fn signer(path: &Path, file: &File) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::WinTrust::*;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        hFile: file.as_raw_handle(),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    unsafe {
        let status = WinVerifyTrustEx(std::ptr::null_mut(), &mut action, &mut data);
        let leaf = (|| {
            if status != 0 || data.hWVTStateData.is_null() {
                return None;
            }
            let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
            if provider.is_null() {
                return None;
            }
            let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
            if signer.is_null() {
                return None;
            }
            let cert = WTHelperGetProvCertFromChain(signer, 0)
                .as_ref()?
                .pCert
                .as_ref()?;
            if cert.pbCertEncoded.is_null() || cert.cbCertEncoded == 0 {
                return None;
            }
            Some(
                std::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize)
                    .to_vec(),
            )
        })();
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrustEx(std::ptr::null_mut(), &mut action, &mut data);
        leaf
    }
}

pub fn same_publisher(path: &Path, file: &File) -> io::Result<bool> {
    let me = std::env::current_exe()?;
    Ok(signer(path, file)
        .is_some_and(|cert| File::open(&me).ok().and_then(|f| signer(&me, &f)) == Some(cert)))
}

pub fn remove_download(path: &Path) -> io::Result<bool> {
    if !path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(update_name)
    {
        return Ok(false);
    }
    verified(path, |file| same_publisher(path, file))
}
