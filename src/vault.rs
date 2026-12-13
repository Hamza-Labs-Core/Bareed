use fernet::Fernet;
#[cfg(windows)]
use std::ptr;
use std::{fs, path::Path};
#[cfg(windows)]
use windows_sys::Win32::Foundation::LocalFree;
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
#[cfg(windows)]
use zeroize::Zeroize;
use zeroize::Zeroizing;

use crate::Result;

#[cfg(windows)]
fn dpapi(bytes: &[u8], protect: bool) -> Result<Zeroizing<Vec<u8>>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // The input is borrowed for this call. DPAPI allocates the output with LocalAlloc.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let copy = Zeroizing::new(buffer.to_vec());
        buffer.zeroize();
        LocalFree(output.pbData.cast());
        Ok(copy)
    }
}

/// Decrypts a blob protected for this Windows user, such as the token
/// cache the Python provider of Bareed 0.4 and earlier left behind.
#[cfg(windows)]
pub fn unprotect(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    dpapi(bytes, false)
}
#[cfg(windows)]
pub fn protect(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    dpapi(bytes, true)
}

#[cfg(windows)]
pub fn open(root: &Path) -> Result<Fernet> {
    let path = root.join("vault");
    if !path.exists() {
        use std::io::Write;
        if root.join("mail.rocks").exists() {
            return Err("The mailbox encryption key is missing. Restore the profile key to open this mailbox.".into());
        }
        let key = Zeroizing::new(Fernet::generate_key());
        let mut temporary = tempfile::NamedTempFile::new_in(root)?;
        temporary.write_all(&dpapi(key.as_bytes(), true)?)?;
        temporary.as_file().sync_all()?;
        if let Err(error) = temporary.persist_noclobber(&path) {
            if error.error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error.error.into());
            }
        }
    }
    let key = dpapi(&fs::read(path)?, false)?;
    Fernet::new(std::str::from_utf8(&key)?).ok_or_else(|| "Invalid mailbox encryption key.".into())
}

#[cfg(unix)]
pub fn open(root: &Path) -> Result<Fernet> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(root.join("vault.lock"))?;
    lock.lock()?;
    let path = root.join("vault");
    let fresh = !path.try_exists()?;
    if fresh && root.join("mail.rocks").exists() {
        return Err("Missing mailbox key identifier".into());
    }
    let identifier = if fresh {
        uuid::Uuid::new_v4()
    } else {
        uuid::Uuid::parse_str(&fs::read_to_string(&path)?)?
    };
    // The Secret Service can stall when one process makes several calls at
    // once, so a process talks to it one call at a time.
    static KEYRING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = KEYRING.lock().unwrap_or_else(|e| e.into_inner());
    let entry = keyring::Entry::new("dev.hamzalabs.bareed", &identifier.to_string())?;
    if fresh {
        let secret = Zeroizing::new(Fernet::generate_key());
        let mut tmp = tempfile::NamedTempFile::new_in(root)?;
        write!(tmp, "{identifier}")?;
        tmp.as_file().sync_all()?;
        entry.set_password(&secret)?;
        if let Err(e) = tmp.persist_noclobber(&path) {
            let _ = entry.delete_credential();
            return Err(e.into());
        }
    }
    let secret = Zeroizing::new(entry.get_password()?);
    Fernet::new(&secret).ok_or_else(|| "Invalid mailbox key".into())
}
