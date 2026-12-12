use crate::{wide, Desktop, Result};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Shell::*, WindowsAndMessaging::*},
};

pub(crate) const TRAY: u32 = WM_APP + 81;
const OPEN: usize = 1;
const EXIT: usize = 2;

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
        uCallbackMessage: TRAY,
        hIcon: unsafe { LoadIconW(GetModuleHandleW(std::ptr::null()), 101usize as _) },
        ..Default::default()
    };
    let tip = wide("Bareed");
    data.szTip[..tip.len()].copy_from_slice(&tip);
    data
}

unsafe extern "system" fn callback(
    hwnd: HWND,
    msg: u32,
    w: usize,
    l: isize,
    _: usize,
    restart: usize,
) -> isize {
    if msg == TRAY {
        let command = match l as u32 {
            WM_LBUTTONUP | NIN_BALLOONUSERCLICK => OPEN,
            WM_RBUTTONUP => {
                let menu = CreatePopupMenu();
                if menu.is_null() {
                    return 0;
                }
                AppendMenuW(menu, MF_STRING, OPEN, wide("Open Bareed").as_ptr());
                AppendMenuW(menu, MF_STRING, EXIT, wide("Exit").as_ptr());
                let mut pos = POINT::default();
                GetCursorPos(&mut pos);
                SetForegroundWindow(hwnd);
                let choice = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    pos.x,
                    pos.y,
                    0,
                    hwnd,
                    std::ptr::null(),
                );
                DestroyMenu(menu);
                PostMessageW(hwnd, WM_NULL, 0, 0);
                choice as usize
            }
            _ => return 0,
        };
        if command == OPEN {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        } else if command == EXIT {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
        return 0;
    }
    if restart != 0 && msg as usize == restart {
        Shell_NotifyIconW(NIM_ADD, &icon_data(hwnd));
    }
    DefSubclassProc(hwnd, msg, w, l)
}

/// The window the tray icon belongs to, while it is installed. Set and
/// cleared on the Slint thread; read from any thread to raise notifications.
static ICON: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Set once the tray icon could not be installed at all.
static GAVE_UP: AtomicBool = AtomicBool::new(false);

/// Records that Bareed runs without a tray icon, so callers stop waiting for one.
pub fn gave_up() {
    GAVE_UP.store(true, Ordering::Release);
}
pub fn unavailable() -> bool {
    GAVE_UP.load(Ordering::Acquire)
}

/// Shows a notification from the tray icon; clicking it opens Bareed.
/// Safe on any thread, and meant for background threads: Shell_NotifyIconW
/// can block on Explorer. Returns whether Windows took the notification;
/// without a tray icon it does nothing and returns false. If the icon is
/// removed meanwhile, Windows refuses the update for the stale handle.
pub fn notify(title: &str, text: &str) -> bool {
    let hwnd = ICON.load(Ordering::Acquire) as HWND;
    if hwnd.is_null() {
        return false;
    }
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON;
    data.hBalloonIcon = data.hIcon;
    let copy = |dst: &mut [u16], src: &str| {
        // Leave room for the terminating zero and never split a character.
        let units: Vec<u16> = src.encode_utf16().collect();
        let mut n = units.len().min(dst.len() - 1);
        if n > 0 && n < units.len() && (0xD800..0xDC00).contains(&units[n - 1]) {
            n -= 1;
        }
        dst[..n].copy_from_slice(&units[..n]);
        dst[n] = 0;
    };
    copy(&mut data.szInfoTitle, title);
    copy(&mut data.szInfo, text);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 }
}

// Created and removed on the Slint thread. Windows owns the shared resource icon.
pub struct Tray(HWND);
impl Tray {
    pub fn install(ui: &Desktop) -> Result<Self> {
        let binding = ui.window().window_handle();
        let RawWindowHandle::Win32(handle) = binding.window_handle()?.as_raw() else {
            return Err("Windows window required".into());
        };
        let hwnd = handle.hwnd.get() as HWND;
        let data = icon_data(hwnd);
        unsafe {
            let restart = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            if data.hIcon.is_null()
                || SetWindowSubclass(hwnd, Some(callback), 1, restart as usize) == 0
            {
                return Err("Unable to install tray icon".into());
            }
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, data.hIcon as isize);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, data.hIcon as isize);
            if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
                RemoveWindowSubclass(hwnd, Some(callback), 1);
                return Err("Windows notification area unavailable".into());
            }
        }
        ICON.store(hwnd as _, Ordering::Release);
        Ok(Self(hwnd))
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        ICON.store(std::ptr::null_mut(), Ordering::Release);
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &icon_data(self.0));
            RemoveWindowSubclass(self.0, Some(callback), 1);
        }
    }
}
