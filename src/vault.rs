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
fn dpapi(bytes: &[u8], protect: bool, context: bool) -> Result<Zeroizing<Vec<u8>>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    const CONTEXT: &[u8] = b"dev.hamzalabs.bareed/vault/dpapi/v1";
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: CONTEXT.len() as u32,
        pbData: CONTEXT.as_ptr().cast_mut(),
    };
    let optional = if context {
        &entropy as *const _
    } else {
        ptr::null()
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // The input is borrowed for this call. DPAPI allocates the output with LocalAlloc.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                ptr::null(),
                optional,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                optional,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 && !protect {
            return Err("Invalid mailbox key".into());
        }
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
    dpapi(bytes, false, false)
}
#[cfg(windows)]
pub fn protect(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    dpapi(bytes, true, false)
}

const TEMP_PREFIX: &str = ".bareed-vault-tmp-";
pub(crate) fn temporary(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .and_then(|s| s.strip_prefix(TEMP_PREFIX))
        .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}
fn lock(root: &Path) -> Result<fs::File> {
    let path = root.join("vault.lock");
    crate::security::existing_file(&path)?;
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    crate::security::nofollow(&mut options, &path)?;
    let lock = options
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)?;
    crate::security::existing_file(&path)?;
    crate::security::private_file(&lock)?;
    lock.lock()?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if temporary(&entry.file_name()) && crate::security::existing_file(&entry.path())? {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(lock)
}

fn fresh(root: &Path) -> Result<bool> {
    let missing = !crate::security::existing_file(&root.join("vault"))?;
    if crate::security::plain(&root.join("mail.rocks"), true)? && missing {
        return Err("Missing mailbox encryption key".into());
    }
    Ok(missing)
}

#[cfg(windows)]
fn publish(root: &Path, key: &[u8], replace: bool) -> Result<()> {
    use std::io::Write;
    let mut tmp = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempfile_in(root)?;
    crate::security::existing_file(tmp.path())?;
    tmp.write_all(&dpapi(key, true, true)?)?;
    tmp.as_file().sync_all()?;
    if dpapi(&fs::read(tmp.path())?, false, true)?.as_slice() != key {
        return Err("Cannot verify mailbox key".into());
    }
    let path = root.join("vault");
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}

#[cfg(windows)]
pub fn open(root: &Path) -> Result<Fernet> {
    let _lock = lock(root)?;
    if fresh(root)? {
        publish(
            root,
            Zeroizing::new(Fernet::generate_key()).as_bytes(),
            false,
        )?;
    }
    let blob = fs::read(root.join("vault"))?;
    let (key, legacy) = match dpapi(&blob, false, true) {
        Ok(key) => (key, false),
        Err(_) => (unprotect(&blob)?, true),
    };
    let cipher = Fernet::new(std::str::from_utf8(&key).map_err(|_| "Invalid mailbox key")?)
        .ok_or("Invalid mailbox key")?;
    if legacy {
        publish(root, &key, true)?;
    }
    Ok(cipher)
}

#[cfg(unix)]
pub fn open(root: &Path) -> Result<Fernet> {
    use std::io::Write;
    let _lock = lock(root)?;
    let path = root.join("vault");
    let fresh = fresh(root)?;
    let identifier = if fresh {
        uuid::Uuid::new_v4()
    } else {
        uuid::Uuid::parse_str(&fs::read_to_string(&path)?).map_err(|_| "Invalid mailbox key")?
    };
    // The Secret Service can stall when one process makes several calls at
    // once, so a process talks to it one call at a time.
    static KEYRING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = KEYRING.lock().unwrap_or_else(|e| e.into_inner());
    let entry = keyring::Entry::new("dev.hamzalabs.bareed", &identifier.to_string())?;
    if fresh {
        let secret = Zeroizing::new(Fernet::generate_key());
        let mut tmp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(root)?;
        crate::security::existing_file(tmp.path())?;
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

// Test profiles can be reopened on another thread. Persist only an opaque
// identifier, and never fall back to the system store for an unknown one.
#[cfg(test)]
pub(crate) fn open_memory(root: &Path) -> Result<Fernet> {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use uuid::Uuid;

    static KEYS: LazyLock<Mutex<HashMap<Uuid, Zeroizing<String>>>> =
        LazyLock::new(Default::default);
    // For a test that opens the profile again in another program.
    let given = std::env::var("BAREED_TEST_MAILBOX_KEY").ok().map(Zeroizing::new);
    let _lock = lock(root)?;
    let path = root.join("vault");
    let id = if fresh(root)? {
        let id = Uuid::new_v4();
        let mut file = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(root)?;
        crate::security::private_file(file.as_file())?;
        std::io::Write::write_all(&mut file, id.as_bytes())?;
        file.persist_noclobber(path)?;
        KEYS.lock()
            .unwrap()
            .insert(id, given.clone().unwrap_or_else(|| Zeroizing::new(Fernet::generate_key())));
        id
    } else {
        Uuid::from_slice(&fs::read(path)?)?
    };
    let keys = KEYS.lock().unwrap();
    let key = keys.get(&id).or(given.as_ref()).ok_or("Unknown test mailbox key")?;
    Fernet::new(key).ok_or_else(|| "Invalid test mailbox key".into())
}

#[test]
fn memory_keys_follow_the_profile_across_threads() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    crate::security::profile(a.path(), true).unwrap();
    crate::security::profile(b.path(), true).unwrap();
    let message = open_memory(a.path()).unwrap().encrypt(b"fixture");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let key = open_memory(a.path()).unwrap();
            assert_eq!(key.decrypt(&message).unwrap(), b"fixture");
        });
    });
    assert!(open_memory(b.path()).unwrap().decrypt(&message).is_err());
    fs::write(a.path().join("vault"), uuid::Uuid::new_v4().as_bytes()).unwrap();
    assert!(open_memory(a.path()).is_err());
}

#[test]
fn missing_vault_never_rekeys_existing_mail() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("mail.rocks")).unwrap();
    assert!(open(dir.path()).is_err());
    assert!(!dir.path().join("vault").exists());
}

#[cfg(windows)]
#[test]
fn legacy_vault_is_rewrapped_once_without_changing_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let key = Fernet::generate_key();
    let message = Fernet::new(&key).unwrap().encrypt(b"existing mail");
    fs::write(&path, protect(key.as_bytes()).unwrap().as_slice()).unwrap();
    assert_eq!(
        open(dir.path()).unwrap().decrypt(&message).unwrap(),
        b"existing mail"
    );
    let blob = fs::read(&path).unwrap();
    assert!(unprotect(&blob).is_err());
    assert_eq!(
        dpapi(&blob, false, true).unwrap().as_slice(),
        key.as_bytes()
    );
    assert_eq!(
        open(dir.path()).unwrap().decrypt(&message).unwrap(),
        b"existing mail"
    );
    assert_eq!(fs::read(&path).unwrap(), blob);
    fs::write(&path, b"bad key").unwrap();
    assert!(open(dir.path()).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"bad key");
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires system keyring"]
fn opens_existing_keyring_three_mailbox_without_changing_its_key() {
    use dbus_secret_service::{Collection, EncryptionType, SecretService};
    use std::collections::HashMap;

    // Only the randomly named test mailbox belongs to this fixture. Clean up
    // even if reopening it produced a duplicate or an assertion failed.
    struct Mailbox<'a> {
        collection: Collection<'a>,
        attributes: HashMap<&'a str, &'a str>,
    }
    impl Drop for Mailbox<'_> {
        fn drop(&mut self) {
            if let Ok(items) = self.collection.search_items(self.attributes.clone()) {
                for item in items {
                    let _ = item.delete();
                }
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let key = Zeroizing::new(Fernet::generate_key());
    let ciphertext = Fernet::new(&key).unwrap().encrypt(b"existing mailbox");
    let path = dir.path().join("vault");
    fs::write(&path, &id).unwrap();
    let service = SecretService::connect(EncryptionType::Dh).unwrap();
    let collection = service.get_default_collection().unwrap();
    let mailbox = Mailbox {
        collection,
        attributes: HashMap::from([
            ("service", "dev.hamzalabs.bareed"),
            ("username", id.as_str()),
        ]),
    };
    let mut legacy = mailbox.attributes.clone();
    legacy.insert("target", "default");
    legacy.insert("application", "rust-keyring");
    let item = mailbox
        .collection
        .create_item(
            "Bareed compatibility test",
            legacy,
            key.as_bytes(),
            false,
            "text/plain",
        )
        .unwrap();
    let reopened = open(dir.path()).unwrap();
    let matches = mailbox
        .collection
        .search_items(mailbox.attributes.clone())
        .unwrap();
    assert_eq!(matches.len(), 1);
    assert!(item.get_secret().unwrap() == key.as_bytes());
    assert_eq!(fs::read_to_string(path).unwrap(), id);
    assert_eq!(reopened.decrypt(&ciphertext).unwrap(), b"existing mailbox");
}

#[test]
#[cfg_attr(unix, ignore = "requires system keyring")]
fn interrupted_creation_and_concurrent_open_share_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let orphan = dir.path().join(".bareed-vault-tmp-Abcd12");
    fs::write(&orphan, b"partial").unwrap();
    crate::security::profile(dir.path(), true).unwrap();
    let barrier = std::sync::Barrier::new(4);
    let messages = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    open(dir.path()).unwrap().encrypt(b"same key")
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(!orphan.exists());
    let key = open(dir.path()).unwrap();
    for message in messages {
        assert_eq!(key.decrypt(&message).unwrap(), b"same key");
    }
    #[cfg(unix)]
    {
        let id = fs::read_to_string(dir.path().join("vault")).unwrap();
        keyring::Entry::new("dev.hamzalabs.bareed", &id)
            .unwrap()
            .delete_credential()
            .unwrap();
    }
}
