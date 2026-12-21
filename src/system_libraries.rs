//! Where this process looks for libraries. Shared by Bareed and its setup.
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, SetDllDirectoryW, LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

/// Libraries asked for by name come only from Windows' own folder, and from
/// this program's when `own_folder` says so, never from the folder it was
/// started in or the PATH, where someone else may have put one of the same name.
pub fn only_from_windows(own_folder: bool) {
    let own = if own_folder { LOAD_LIBRARY_SEARCH_APPLICATION_DIR } else { 0 };
    unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | own);
        SetDllDirectoryW([0u16].as_ptr());
    }
}
