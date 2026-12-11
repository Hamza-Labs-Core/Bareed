use fernet::Fernet;
use std::{fs, path::Path, ptr};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use zeroize::{Zeroize, Zeroizing};

use crate::Result;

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
