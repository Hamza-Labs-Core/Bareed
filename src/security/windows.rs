
use crate::Result;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    AclSizeInformation, AddAccessAllowedAceEx, CopySid, EqualSid, GetAce, GetAclInformation,
    GetLengthSid, GetSecurityDescriptorControl, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, IsValidSid, SetSecurityDescriptorControl,
    SetSecurityDescriptorDacl, SetSecurityDescriptorOwner, TokenUser, ACCESS_ALLOWED_ACE,
    ACE_HEADER, ACL, ACL_REVISION, ACL_SIZE_INFORMATION, CONTAINER_INHERIT_ACE,
    DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn token_sid() -> Result<Vec<u8>> {
    let mut raw_token: HANDLE = ptr::null_mut();
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let token = HandleGuard(raw_token);
    let mut needed = 0u32;
    unsafe {
        GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let sid: PSID = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
    if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
        return Err("Invalid Windows user SID.".into());
    }
    let len = unsafe { GetLengthSid(sid) };
    let mut out = vec![0u8; len as usize];
    if unsafe { CopySid(len, out.as_mut_ptr().cast(), sid) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(out)
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

use std::{
    fs::{File, OpenOptions},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT},
        PROTECTED_DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::*,
};

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn open(path: &Path, directory: bool) -> Result<File> {
    // MAXIMUM_ALLOWED prevents SetSecurityInfo propagating to arbitrary descendants.
    let file = OpenOptions::new()
        .access_mode(0x02000000)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.is_dir() != directory || super::is_reparse_point(&meta) {
        return Err("Unsafe storage path".into());
    }
    if !directory {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
        {
            return Err("Unverifiable storage file".into());
        }
    }
    Ok(file)
}

fn check(file: &File, directory: bool) -> Result<bool> {
    let mut sd = Descriptor(ptr::null_mut());
    let mut owner = ptr::null_mut();
    let mut dacl = ptr::null_mut();
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd.0,
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32).into());
    }
    let user_sid = token_sid()?;
    if owner.is_null() || unsafe { EqualSid(owner, user_sid.as_ptr() as PSID) } == 0 {
        return Err("Foreign storage owner".into());
    }
    let mut control = 0;
    let mut revision = 0;
    if unsafe { GetSecurityDescriptorControl(sd.0, &mut control, &mut revision) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if dacl.is_null() || (directory && control & SE_DACL_PROTECTED == 0) {
        return Ok(false);
    }
    let mut size_info = ACL_SIZE_INFORMATION::default();
    if unsafe {
        GetAclInformation(
            dacl,
            (&mut size_info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    if size_info.AceCount != 1 {
        return Ok(false);
    }
    for i in 0..size_info.AceCount {
        let mut ace_ptr: *mut c_void = ptr::null_mut();
        if unsafe { GetAce(dacl, i, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            return Ok(false);
        }
        let header = unsafe { &*(ace_ptr as *const ACE_HEADER) };
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
            return Ok(false);
        }
        let ace = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
        if ace.Mask != FILE_ALL_ACCESS
            || (directory
                && u32::from(header.AceFlags) != OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE)
        {
            return Ok(false);
        }
        let ace_sid = (&raw const ace.SidStart) as PSID;
        if unsafe { EqualSid(ace_sid, user_sid.as_ptr() as PSID) } == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn with_acl<T>(directory: bool, apply: impl FnOnce(*mut ACL, PSID) -> Result<T>) -> Result<T> {
    let user_sid = token_sid()?;
    let ace_size = size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>() + user_sid.len();
    let acl_bytes = ((size_of::<ACL>() + ace_size + 3) & !3) as u32;
    let mut acl_buf = vec![0u32; (acl_bytes as usize).div_ceil(4)];
    let acl = acl_buf.as_mut_ptr().cast::<ACL>();
    if unsafe { InitializeAcl(acl, acl_bytes, ACL_REVISION) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if unsafe {
        AddAccessAllowedAceEx(
            acl,
            ACL_REVISION,
            if directory {
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
            } else {
                0
            },
            FILE_ALL_ACCESS,
            user_sid.as_ptr() as PSID,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    apply(acl, user_sid.as_ptr() as PSID)
}
pub(super) fn create(path: &Path) -> Result<()> {
    with_acl(true, |acl, sid| {
        let mut sd: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
        let sd_ptr: PSECURITY_DESCRIPTOR = (&mut sd as *mut SECURITY_DESCRIPTOR).cast();
        if unsafe { InitializeSecurityDescriptor(sd_ptr, SECURITY_DESCRIPTOR_REVISION) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if unsafe { SetSecurityDescriptorDacl(sd_ptr, 1, acl, 0) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if unsafe { SetSecurityDescriptorControl(sd_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED) }
            == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let wide = wide_path(path);

        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd_ptr,
            bInheritHandle: 0,
        };
        if unsafe { SetSecurityDescriptorOwner(sd_ptr, sid, 0) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if unsafe { CreateDirectoryW(wide.as_ptr(), &attrs) } == 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e.into());
            }
        }
        Ok(())
    })
}

pub(super) fn secure(path: &Path, directory: bool) -> Result<()> {
    let file = open(path, directory)?;
    if !check(&file, directory)? {
        with_acl(directory, |acl, _| {
            let status = unsafe {
                SetSecurityInfo(
                    file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    acl,
                    ptr::null(),
                )
            };
            if status != 0 {
                return Err(std::io::Error::from_raw_os_error(status as i32).into());
            }
            Ok(())
        })?;
        if !check(&file, directory)? {
            return Err("Cannot verify private permissions".into());
        }
    }
    if directory {
        use std::os::windows::fs::MetadataExt;
        let flags = file.metadata()?.file_attributes();
        if flags & FILE_ATTRIBUTE_NOT_CONTENT_INDEXED == 0
            && unsafe {
                SetFileAttributesW(
                    wide_path(path).as_ptr(),
                    flags | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED,
                )
            } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub(crate) fn private(path: &Path, directory: bool) -> Result<bool> {
    check(&open(path, directory)?, directory)
}

#[test]
fn creates_and_repairs_protected_owner_only_directories() {
    use std::os::windows::fs::MetadataExt;
    let temp = tempfile::tempdir().unwrap();
    for name in ["new", "existing"] {
        let path = temp.path().join(name);
        if name == "existing" {
            std::fs::create_dir(&path).unwrap();
            assert!(!private(&path, true).unwrap());
        }
        super::directory(&path).unwrap();
        assert!(private(&path, true).unwrap());
        assert_ne!(
            path.metadata().unwrap().file_attributes() & FILE_ATTRIBUTE_NOT_CONTENT_INDEXED,
            0
        );
        let child = path.join("child");
        std::fs::write(&child, b"test").unwrap();
        assert!(private(&child, false).unwrap());
    }
}
