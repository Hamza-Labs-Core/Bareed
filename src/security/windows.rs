use crate::Result;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    AclSizeInformation, AddAccessAllowedAceEx, CopySid, EqualSid, GetAce, GetAclInformation,
    GetLengthSid, GetSecurityDescriptorControl, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, IsValidSid, IsWellKnownSid, SetKernelObjectSecurity,
    SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
    SetTokenInformation, TokenElevationType, TokenElevationTypeFull, TokenElevationTypeLimited,
    TokenGroups, TokenOwner, TokenUser, WinBuiltinAdministratorsSid, ACCESS_ALLOWED_ACE,
    ACE_HEADER, ACL, ACL_REVISION, ACL_SIZE_INFORMATION, CONTAINER_INHERIT_ACE,
    DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_ADJUST_DEFAULT,
    TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

/// Bareed's own folder is as safe as Bareed is: both are written by its setup.
pub(crate) fn system_libraries_only() {
    crate::system_libraries::only_from_windows(true);
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn token_info(class: TOKEN_INFORMATION_CLASS) -> Result<Vec<u64>> {
    let mut raw_token: HANDLE = ptr::null_mut();
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let token = HandleGuard(raw_token);
    let mut needed = 0u32;
    unsafe {
        GetTokenInformation(token.0, class, ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    let ok = unsafe {
        GetTokenInformation(token.0, class, buf.as_mut_ptr().cast(), needed, &mut needed)
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(buf)
}

fn user_sid() -> Result<Vec<u8>> {
    let buf = token_info(TokenUser)?;
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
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
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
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

fn validate_tag(tag: u32) -> Result<()> {
    const APPEXECLINK: u32 = 0x8000001b;
    if tag == 0 || tag & 0x20000000 != 0 || tag == APPEXECLINK {
        return Err("Unsafe storage path".into());
    }
    if tag & !0xf000 == 0x9000001a {
        static WARNING: std::sync::Once = std::sync::Once::new();
        WARNING.call_once(|| eprintln!("Bareed W_CLOUD: Cloud storage may sync mailbox files. Use a local profile for privacy."));
    }
    Ok(())
}

pub(super) fn check_path_tag(path: &Path) -> Result<()> {
    let mut data = WIN32_FIND_DATAW::default();
    unsafe {
        let handle = FindFirstFileW(wide_path(path).as_ptr(), &mut data);
        if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error().into());
        }
        FindClose(handle);
    }
    validate_tag(data.dwReserved0)
}

#[test]
fn redirects_are_unsafe_but_storage_filters_are_allowed() {
    for tag in [0, 0xa000000c, 0xa0000003, 0xa000001d, 0x8000001b] {
        assert!(validate_tag(tag).is_err());
    }
    for tag in [0x80000017, 0x80000013, 0x9000001a, 0x9000f01a] {
        validate_tag(tag).unwrap();
    }
}

fn open(path: &Path, directory: bool, extra: u32) -> Result<File> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES | extra)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)?;
    if !directory {
        super::meanwhile(super::Moment::Opened, path);
    }
    validate(&file, directory)?;
    Ok(file)
}
fn validate(file: &File, directory: bool) -> Result<()> {
    let meta = file.metadata()?;
    if super::is_reparse_point(&meta) {
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileAttributeTagInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        validate_tag(info.ReparseTag)?;
    }
    if meta.is_dir() != directory {
        return Err("Unsafe storage path".into());
    }
    if !directory {
        match links(file) {
            Some(1) => {}
            Some(0) => return Err(super::deleted()),
            _ => return Err("Unverifiable storage file".into()),
        }
    }
    Ok(())
}
/// How many names an open file has.
fn links(file: &File) -> Option<u32> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let told = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0;
    told.then_some(info.nNumberOfLinks)
}

fn is_admin(sid: PSID) -> bool {
    unsafe { IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 }
}

fn admin_token() -> Result<bool> {
    admin_membership(token_info(TokenElevationType)?[0] as i32, admin_group)
}

fn admin_membership(elevation: i32, groups: impl FnOnce() -> Result<bool>) -> Result<bool> {
    Ok(elevation == TokenElevationTypeLimited || groups()?)
}

fn admin_group() -> Result<bool> {
    // A filtered token retains Administrators as a deny-only group.
    let buf = token_info(TokenGroups)?;
    let groups = buf.as_ptr().cast::<TOKEN_GROUPS>();
    unsafe {
        let first = ptr::addr_of!((*groups).Groups)
            .cast::<windows_sys::Win32::Security::SID_AND_ATTRIBUTES>();
        Ok((0..(*groups).GroupCount as usize).any(|i| is_admin((*first.add(i)).Sid)))
    }
}

// Advisory only. secure() still verifies and normalizes each existing object.
pub(crate) fn prefer_user_owner() -> Result<()> {
    if token_info(TokenElevationType)?[0] as i32 != TokenElevationTypeFull {
        return Ok(());
    }
    let mut user = user_sid()?;
    let owner = TOKEN_OWNER {
        Owner: user.as_mut_ptr().cast(),
    };
    let mut raw = ptr::null_mut();
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_DEFAULT, &mut raw) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let token = HandleGuard(raw);
        if SetTokenInformation(
            token.0,
            TokenOwner,
            (&raw const owner).cast(),
            size_of::<TOKEN_OWNER>() as u32,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

fn default_owner(owner: PSID, user: &[u8], admin: impl FnOnce() -> Result<bool>) -> Result<bool> {
    if !owner.is_null() {
        if unsafe { EqualSid(owner, user.as_ptr() as PSID) } != 0 {
            return Ok(false);
        }
        if is_admin(owner) && admin()? {
            return Ok(true);
        }
    }
    Err("Foreign storage owner".into())
}

fn check(file: &File, directory: bool, normalize: &mut bool) -> Result<bool> {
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
    let user_sid = user_sid()?;
    *normalize = default_owner(owner, &user_sid, admin_token)?;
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
    let user_sid = user_sid()?;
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
    let mut file = open(path, directory, 0)?;
    if !directory {
        super::meanwhile(super::Moment::Checked, path);
    }
    let result = secure_open(&mut file, path, directory);
    // Windows refuses much of the above on a file deleted since.
    if result.is_err() && !directory && links(&file) == Some(0) {
        return Err(super::deleted());
    }
    result
}
fn secure_open(file: &mut File, path: &Path, directory: bool) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    let mut normalize = false;
    if !check(file, directory, &mut normalize)? || normalize {
        let rights = WRITE_DAC | if normalize { WRITE_OWNER } else { 0 };
        *file = open(path, directory, rights)?;
        check(file, directory, &mut normalize)?;
        // Set only this handle's descriptor. Each descendant is checked separately.
        with_acl(directory, |acl, sid| {
            let mut descriptor = SECURITY_DESCRIPTOR::default();
            let sd = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast();
            let mut info = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
            if normalize {
                info |= OWNER_SECURITY_INFORMATION;
            }
            unsafe {
                if InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION) == 0
                    || SetSecurityDescriptorDacl(sd, 1, acl, 0) == 0
                    || SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
                    || (normalize && SetSecurityDescriptorOwner(sd, sid, 0) == 0)
                    || SetKernelObjectSecurity(file.as_raw_handle(), info, sd) == 0
                {
                    return Err("Private permissions unavailable".into());
                }
            }
            Ok(())
        })?;
        if !check(file, directory, &mut normalize)? || normalize {
            return Err("Cannot verify private permissions".into());
        }
    }
    // Indexing is advisory. Redirected filesystems may not implement FileBasicInfo.
    if file
        .metadata()
        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_NOT_CONTENT_INDEXED == 0)
    {
        if let Ok(handle) = open(path, directory, FILE_WRITE_ATTRIBUTES) {
            if matches!(check(&handle, directory, &mut false), Ok(true)) {
                let _ = attributes(&handle, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, 0);
            }
        }
    }
    Ok(())
}

pub(super) fn attributes(file: &File, set: u32, clear: u32) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    let mask = FILE_ATTRIBUTE_ARCHIVE
        | FILE_ATTRIBUTE_HIDDEN
        | FILE_ATTRIBUTE_SYSTEM
        | FILE_ATTRIBUTE_READONLY
        | FILE_ATTRIBUTE_TEMPORARY
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
    let flags = (file.metadata()?.file_attributes() & mask & !clear) | set;
    let basic = FILE_BASIC_INFO {
        FileAttributes: if flags == 0 {
            FILE_ATTRIBUTE_NORMAL
        } else {
            flags
        },
        ..Default::default()
    };
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw const basic).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub(super) fn verify_handle(file: &File) -> Result<()> {
    validate(file, false)?;
    if !check(file, false, &mut false)? {
        return Err("Private permissions unavailable".into());
    }
    Ok(())
}

pub(crate) fn private(path: &Path, directory: bool) -> Result<bool> {
    check(&open(path, directory, 0)?, directory, &mut false)
}

#[test]
fn accepts_administrator_token_owner_but_rejects_foreign_sid() {
    assert!(admin_membership(TokenElevationTypeLimited, || unreachable!()).unwrap());
    let default = windows_sys::Win32::Security::TokenElevationTypeDefault;
    assert!(!admin_membership(default, || Ok(false)).unwrap());
    assert!(admin_membership(default, || Ok(true)).unwrap());
    // S-1-5-32-544 and S-1-5-18
    let mut admins = [0x201u32, 0x05000000, 32, 544];
    let mut system = [0x101u32, 0x05000000, 18];
    let user = user_sid().unwrap();
    let mut foreign = [0x201u32, 0x05000000, 32, 545];
    assert!(default_owner(admins.as_mut_ptr().cast(), &user, || Ok(true)).unwrap());
    assert!(default_owner(admins.as_mut_ptr().cast(), &user, || Ok(false)).is_err());
    assert!(default_owner(system.as_mut_ptr().cast(), &user, || Ok(true)).is_err());
    assert!(default_owner(foreign.as_mut_ptr().cast(), &user, || Ok(true)).is_err());
    assert!(!default_owner(user.as_ptr() as PSID, &user, || Ok(false)).unwrap());
}

#[test]
fn readonly_shared_files_are_private() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("profile");
    super::directory(&dir).unwrap();
    let path = dir.join("mail");
    let file = File::create(&path).unwrap();
    attributes(&file, FILE_ATTRIBUTE_READONLY, 0).unwrap();
    drop(file);
    let _viewer = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)
        .unwrap();
    assert!(private(&path, false).unwrap());
    secure(&path, false).unwrap();
    assert!(path.metadata().unwrap().permissions().readonly());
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

/// Changes the whole process, so it runs in one of its own.
#[test]
fn a_library_in_the_working_folder_or_path_is_not_loaded() {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    const NAME: &str = "bareed-decoy.dll";
    if std::env::var_os("BAREED_DLL_TEST").is_some() {
        let load = |name: &str| {
            let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            !unsafe { LoadLibraryW(name.as_ptr()) }.is_null()
        };
        system_libraries_only();
        assert!(!load(NAME), "loaded from the working folder or the PATH");
        assert!(load("version.dll"), "Windows' own libraries still load");
        // By its whole path, as Windows loads file dialogs and the browser view.
        assert!(load(std::env::current_dir().unwrap().join(NAME).to_str().unwrap()));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let windows = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    std::fs::copy(windows.join("System32").join("version.dll"), dir.path().join(NAME)).unwrap();
    let path = std::env::join_paths([dir.path().to_owned(), windows.join("System32")]).unwrap();
    let output = maktab_kit::update::command_without_console(std::env::current_exe().unwrap())
        .args(["--exact", "security::windows::a_library_in_the_working_folder_or_path_is_not_loaded"])
        .env("BAREED_DLL_TEST", "1")
        .env("PATH", path)
        .current_dir(dir.path())
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && shown.contains("1 passed"), "{shown}");
}
