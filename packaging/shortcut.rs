use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path, ptr};
use windows_sys::{
    core::{GUID, HRESULT},
    Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    },
};
const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
const IID_SHELL_LINK_W: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
const IID_PERSIST_FILE: GUID = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);
type Call = unsafe extern "system" fn(*mut c_void) -> u32;
type SetText = unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT;
type Query = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type Save = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT;
fn wide(p: &Path) -> Vec<u16> {
    // Windows paths for the shell: no forward slashes from joined parts.
    let slash = u16::from(b'/');
    p.as_os_str()
        .encode_wide()
        .map(|c| if c == slash { u16::from(b'\\') } else { c })
        .chain([0])
        .collect()
}
/// The method at `index` in a COM object's vtable.
unsafe fn method<T: Copy>(object: *mut c_void, index: usize) -> T {
    let table = *(object as *const *const usize);
    std::mem::transmute_copy(&*table.add(index))
}
fn check(hr: HRESULT, what: &str) -> Result<(), String> {
    if hr < 0 {
        return Err(format!("{what} failed (0x{:08X}).", hr as u32));
    }
    Ok(())
}
pub fn create(target: &Path, link: &Path) -> Result<(), String> {
    unsafe {
        let init = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        check(init, "Starting the Windows shell")?;
        let result = (|| {
            let mut shell: *mut c_void = ptr::null_mut();
            check(
                CoCreateInstance(
                    &CLSID_SHELL_LINK,
                    ptr::null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IID_SHELL_LINK_W,
                    &mut shell,
                ),
                "Opening the shortcut writer",
            )?;
            let release = |o: *mut c_void| {
                method::<Call>(o, 2)(o);
            };
            let folder = target.parent().unwrap_or(target);
            let steps = (|| {
                // IShellLinkW: SetWorkingDirectory = 9, SetPath = 20.
                check(
                    method::<SetText>(shell, 20)(shell, wide(target).as_ptr()),
                    "Setting the shortcut target",
                )?;
                check(
                    method::<SetText>(shell, 9)(shell, wide(folder).as_ptr()),
                    "Setting the shortcut folder",
                )?;
                let mut file: *mut c_void = ptr::null_mut();
                check(
                    method::<Query>(shell, 0)(shell, &IID_PERSIST_FILE, &mut file),
                    "Preparing the shortcut file",
                )?;
                // IPersistFile::Save = 6.
                let saved = check(
                    method::<Save>(file, 6)(file, wide(link).as_ptr(), 1),
                    "Saving the shortcut",
                );
                release(file);
                saved
            })();
            release(shell);
            steps
        })();
        CoUninitialize();
        result
    }
}

type Load = unsafe extern "system" fn(*mut c_void, *const u16, u32) -> HRESULT;
type GetPath = unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> HRESULT;

// Ask the shell for the stored target, without resolving, searching for or
// launching anything. A relative path or an icon string alone is not proof.
pub fn target(link: &Path) -> Option<std::path::PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    unsafe {
        if CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) < 0 {
            return None;
        }
        let mut shell = ptr::null_mut();
        let mut file = ptr::null_mut();
        let result = (|| {
            if CoCreateInstance(
                &CLSID_SHELL_LINK,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_SHELL_LINK_W,
                &mut shell,
            ) != 0
                || method::<Query>(shell, 0)(shell, &IID_PERSIST_FILE, &mut file) != 0
                || method::<Load>(file, 5)(file, wide(link).as_ptr(), 0) != 0
            {
                return None;
            }
            let mut path = vec![0u16; 32768];
            // IShellLinkW::GetPath, SLGP_RAWPATH.
            if method::<GetPath>(shell, 3)(
                shell,
                path.as_mut_ptr(),
                path.len() as i32,
                ptr::null_mut(),
                4,
            ) != 0
            {
                return None;
            }
            let end = path.iter().position(|c| *c == 0)?;
            Some(OsString::from_wide(&path[..end]).into())
        })();
        if !file.is_null() {
            method::<Call>(file, 2)(file);
        }
        if !shell.is_null() {
            method::<Call>(shell, 2)(shell);
        }
        CoUninitialize();
        result
    }
}

// ShellLink can recover a partial shortcut. Refuse truncated records even
// when the shell was able to recover a path from an earlier field.
pub fn complete(bytes: &[u8]) -> bool {
    fn parse(mut data: &[u8]) -> Option<()> {
        fn take<'a>(data: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
            let (head, tail) = data.split_at_checked(len)?;
            *data = tail;
            Some(head)
        }
        fn short(data: &mut &[u8]) -> Option<usize> {
            Some(u16::from_le_bytes(take(data, 2)?.try_into().ok()?) as usize)
        }
        fn long(data: &mut &[u8]) -> Option<usize> {
            Some(u32::from_le_bytes(take(data, 4)?.try_into().ok()?) as usize)
        }
        if take(&mut data, 20)?
            != [
                76, 0, 0, 0, 1, 20, 2, 0, 0, 0, 0, 0, 192, 0, 0, 0, 0, 0, 0, 70,
            ]
        {
            return None;
        }
        let flags = long(&mut data)?;
        take(&mut data, 52)?;
        if flags & 1 != 0 {
            let len = short(&mut data)?;
            take(&mut data, len)?;
        }
        if flags & 2 != 0 {
            let len = long(&mut data)?;
            if len < 28 {
                return None;
            }
            take(&mut data, len - 4)?;
        }
        for flag in [4, 8, 16, 32, 64] {
            if flags & flag != 0 {
                let count = short(&mut data)?;
                take(&mut data, count * if flags & 128 != 0 { 2 } else { 1 })?;
            }
        }
        loop {
            let len = long(&mut data)?;
            if len == 0 {
                return data.is_empty().then_some(());
            }
            if len < 8 {
                return None;
            }
            take(&mut data, len - 4)?;
        }
    }
    bytes.len() <= 65536 && parse(bytes).is_some()
}
