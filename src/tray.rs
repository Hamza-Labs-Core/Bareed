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
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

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
    let tip = wide(crate::i18n::tr("Bareed"));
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
            WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT | NIN_BALLOONUSERCLICK => OPEN,
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                let menu = CreatePopupMenu();
                if menu.is_null() {
                    return 0;
                }
                AppendMenuW(menu, MF_STRING, OPEN, wide(crate::i18n::tr("Open Bareed")).as_ptr());
                AppendMenuW(menu, MF_STRING, EXIT, wide(crate::i18n::tr("Exit")).as_ptr());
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
            if let Some(ui) = crate::compose_pane::main_ui() {
                ui.set_in_tray(false);
            }
            ShowWindow(hwnd, SW_SHOW);
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        } else if command == EXIT {
            if let Some(ui) = crate::compose_pane::main_ui() {
                ui.invoke_ask_to_quit();
            }
        }
        return 0;
    }
    if restart != 0 && msg as usize == restart && WANTED.load(Ordering::Acquire) {
        ICON.store(std::ptr::null_mut(), Ordering::Release);
        // Explorer restarted: put the icon back, off this thread.
        shell().send(Call::Add(hwnd as usize), None);
    }
    DefSubclassProc(hwnd, msg, w, l)
}

/// The window the tray icon belongs to, while Windows shows it. Set by the
/// notification worker once the icon is added; read from any thread.
static ICON: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Whether Bareed wants its icon shown: false once the window is closing, so
/// a late add (or Explorer restart) never brings it back.
static WANTED: AtomicBool = AtomicBool::new(false);

/// One request for the notification area. Windows are passed as numbers:
/// the worker only needs the handle Explorer knows the icon by.
pub(crate) enum Call {
    Add(usize),
    UpdateTip(usize),
    Notify(usize, String, String),
    Delete(usize),
}
/// The thread that makes every Shell_NotifyIconW call. Explorer can keep
/// such a call waiting, so neither the UI thread nor shutdown ever makes one
/// itself: each request is queued here and its caller waits a bounded time.
pub(crate) struct Shell {
    tx: std::sync::mpsc::Sender<(Call, Option<std::sync::mpsc::SyncSender<bool>>)>,
}
impl Shell {
    /// Starts a worker that runs each call through `run`.
    pub(crate) fn spawn(run: impl Fn(&Call) -> bool + Send + 'static) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<(Call, Option<std::sync::mpsc::SyncSender<bool>>)>();
        std::thread::spawn(move || {
            for (call, reply) in rx {
                let done = run(&call);
                if let Some(reply) = reply {
                    let _ = reply.try_send(done);
                }
            }
        });
        Self { tx }
    }
    /// Queues a call. With `wait`, waits at most that long for its result;
    /// None when it did not finish in time (it may still run later).
    pub(crate) fn send(&self, call: Call, wait: Option<std::time::Duration>) -> Option<bool> {
        let Some(wait) = wait else {
            let _ = self.tx.send((call, None));
            return None;
        };
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        self.tx.send((call, Some(reply))).ok()?;
        answer.recv_timeout(wait).ok()
    }
}
/// How long closing Bareed waits for Explorer to remove the icon.
const DELETE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
/// How long a notification waits for Explorer to take it.
const NOTIFY_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// Tries to add the icon this many times, a little apart, before giving up.
const ADD_TRIES: u32 = 10;

fn shell() -> &'static Shell {
    static SHELL: std::sync::OnceLock<Shell> = std::sync::OnceLock::new();
    SHELL.get_or_init(|| Shell::spawn(|call| unsafe { system(call) }))
}
/// The Shell_NotifyIconW call behind each request. Runs on the worker only.
unsafe fn system(call: &Call) -> bool {
    match call {
        Call::Add(hwnd) => {
            let hwnd = *hwnd as HWND;
            for attempt in 0..ADD_TRIES {
                if !WANTED.load(Ordering::Acquire) {
                    return false;
                }
                // After an Explorer restart the icon is gone; a stale one is replaced.
                if Shell_NotifyIconW(NIM_ADD, &icon_data(hwnd)) != 0
                    || Shell_NotifyIconW(NIM_MODIFY, &icon_data(hwnd)) != 0
                {
                    if WANTED.load(Ordering::Acquire) {
                        ICON.store(hwnd as _, Ordering::Release);
                    }
                    return true;
                }
                if attempt + 1 < ADD_TRIES {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            }
            // Reminders still show inside the window without an icon.
            false
        }
        Call::UpdateTip(hwnd) => {
            if !WANTED.load(Ordering::Acquire) {
                return false;
            }
            let mut data = icon_data(*hwnd as HWND);
            data.uFlags = NIF_TIP;
            Shell_NotifyIconW(NIM_MODIFY, &data) != 0
        }
        Call::Notify(hwnd, title, text) => {
            let mut data = icon_data(*hwnd as HWND);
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
            Shell_NotifyIconW(NIM_MODIFY, &data) != 0
        }
        Call::Delete(hwnd) => {
            ICON.store(std::ptr::null_mut(), Ordering::Release);
            Shell_NotifyIconW(NIM_DELETE, &icon_data(*hwnd as HWND)) != 0
        }
    }
}

pub fn ready() -> bool {
    !ICON.load(Ordering::Acquire).is_null()
}

/// Refreshes the Windows tray tooltip in the active UI language (off the UI thread).
pub fn refresh_lang() {
    let hwnd = ICON.load(Ordering::Acquire);
    if !hwnd.is_null() {
        shell().send(Call::UpdateTip(hwnd as usize), None);
    }
}

/// Shows a notification from the tray icon; clicking it opens Bareed.
/// Blocks the calling thread until Windows takes it (for at most a few
/// seconds), so call it from a background thread. Returns whether Windows
/// took the notification; without a tray icon it returns false at once.
pub fn notify(title: &str, text: &str) -> bool {
    let hwnd = ICON.load(Ordering::Acquire);
    if hwnd.is_null() {
        return false;
    }
    shell().send(Call::Notify(hwnd as usize, title.to_owned(), text.to_owned()), Some(NOTIFY_WAIT)) == Some(true)
}

// The window and its subclass belong to the Slint thread; the icon itself is
// added and removed by the notification worker. Windows owns the shared resource icon.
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
        }
        WANTED.store(true, Ordering::Release);
        // Explorer may be slow or missing: the worker adds the icon, retrying a while.
        shell().send(Call::Add(hwnd as usize), None);
        Ok(Self(hwnd))
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        WANTED.store(false, Ordering::Release);
        ICON.store(std::ptr::null_mut(), Ordering::Release);
        // Bounded: a stalled Explorer never holds up closing Bareed.
        shell().send(Call::Delete(self.0 as usize), Some(DELETE_WAIT));
        unsafe {
            RemoveWindowSubclass(self.0, Some(callback), 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Call, Shell};
    use std::time::{Duration, Instant};

    #[test]
    fn a_stalled_shell_call_never_holds_its_caller_past_the_wait() {
        let (release, stalled) = std::sync::mpsc::channel::<()>();
        let stalled = std::sync::Mutex::new(stalled);
        let shell = Shell::spawn(move |call| match call {
            Call::Add(_) => {
                // Explorer hangs on the first call.
                let _ = stalled.lock().unwrap().recv_timeout(Duration::from_secs(30));
                true
            }
            Call::UpdateTip(_) | Call::Notify(..) => true,
            Call::Delete(_) => false,
        });
        assert_eq!(shell.send(Call::Add(1), None), None, "queued without waiting");
        let started = Instant::now();
        assert_eq!(shell.send(Call::Delete(1), Some(Duration::from_millis(300))), None);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        // Once Explorer answers, later calls run in order and report their result.
        release.send(()).unwrap();
        assert_eq!(shell.send(Call::Notify(1, "t".into(), "x".into()), Some(Duration::from_secs(5))), Some(true));
        assert_eq!(shell.send(Call::Delete(1), Some(Duration::from_secs(5))), Some(false));
    }
}
