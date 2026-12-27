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
static UNREAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn unread(count: u64) {
    if UNREAD.swap(count, Ordering::AcqRel) != count {
        refresh_lang();
    }
}

// Small pixel numerals stay legible at native tray resolution. The tooltip
// and accessible overlay description always carry the unabridged count.
unsafe fn badge(count: u64) -> HICON {
    if count == 0 {
        return std::ptr::null_mut();
    }
    let digits = [
        0o75557, 0o26227, 0o71747, 0o71717, 0o55711, 0o74717, 0o74757, 0o71111, 0o75757, 0o75717,
        0o02720,
    ];
    let mut pixels = [0xffbd3030u32; 16 * 16];
    let mut draw = |digit: usize, left: usize, scale: usize| {
        for y in 0..5 {
            for x in 0..3 {
                if digits[digit] & (1 << (14 - y * 3 - x)) != 0 {
                    for dy in 0..2 {
                        let offset = (3 + y * 2 + dy) * 16 + left + x * scale;
                        pixels[offset..offset + scale].fill(u32::MAX);
                    }
                }
            }
        }
    };
    match count {
        1..=9 => draw(count as usize, 5, 2),
        10..=99 => {
            draw(count as usize / 10, 1, 2);
            draw(count as usize % 10, 9, 2);
        }
        _ => {
            draw(9, 1, 1);
            draw(9, 6, 1);
            draw(10, 11, 1);
        }
    }
    CreateIcon(
        std::ptr::null_mut(),
        16,
        16,
        1,
        32,
        [0u8; 32].as_ptr(),
        pixels.as_ptr().cast(),
    )
}

unsafe fn update_badge(hwnd: HWND) -> bool {
    use windows::Win32::{
        System::Com::*,
        UI::Shell::{ITaskbarList3, TaskbarList},
    };
    let mut data = icon_data(hwnd);
    let count = UNREAD.load(Ordering::Acquire);
    let icon = badge(count);
    if !icon.is_null() {
        data.hIcon = icon;
    }
    data.uFlags = NIF_ICON | NIF_TIP;
    let done = Shell_NotifyIconW(NIM_MODIFY, &data) != 0;
    if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() {
        let taskbar: windows::core::Result<ITaskbarList3> =
            CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER);
        if let Ok(bar) = taskbar {
            if bar.HrInit().is_ok() {
                let _ = bar.SetOverlayIcon(
                    windows::Win32::Foundation::HWND(hwnd),
                    windows::Win32::UI::WindowsAndMessaging::HICON(icon),
                    windows::core::PCWSTR(data.szTip.as_ptr()),
                );
            }
        }
        CoUninitialize();
    }
    if !icon.is_null() {
        DestroyIcon(icon);
    }
    done
}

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
    let tip = wide(&crate::i18n::tr1(
        "Bareed · {} unread",
        &UNREAD.load(Ordering::Acquire),
    ));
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
                        update_badge(hwnd);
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
            update_badge(*hwnd as HWND)
        }
        Call::Notify(hwnd, title, text) => {
            let mut data = icon_data(*hwnd as HWND);
            data.uFlags = NIF_INFO;
            data.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | NIIF_NOSOUND;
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
    let sound = crate::alerts::PREFS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .reminder_sound();
    play(sound);
    shell().send(Call::Notify(hwnd as usize, title.to_owned(), text.to_owned()), Some(NOTIFY_WAIT)) == Some(true)
}

pub fn play(sound: u8) {
    use windows::{core::w, Win32::Media::Audio::*};
    let alias = match sound {
        0 => w!("MailBeep"),
        1 => w!("SystemAsterisk"),
        2 => w!("SystemExclamation"),
        _ => return,
    };
    unsafe {
        let _ = PlaySoundW(alias, None, SND_ALIAS | SND_ASYNC);
    }
}

// A balloon callback only identifies the tray icon. Each toast instead owns
// its own activation handler, including when opened later from Action Center.
type Toast = Box<dyn FnOnce() + Send>;

pub fn mail(title: String, text: String, sound: u8, activate: impl Fn(String) + Send + 'static) {
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
    static WORKER: std::sync::OnceLock<std::sync::mpsc::Sender<Toast>> = std::sync::OnceLock::new();
    let tx = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Toast>();
        // Keep the activation apartment alive while notifications are in Action Center.
        std::thread::spawn(move || {
            if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
                tracing::warn!("Could not initialize notification worker");
                return;
            }
            for show in rx {
                show();
            }
        });
        tx
    });
    let _ = tx.send(Box::new(move || {
        if show_mail(&title, &text, sound, activate).is_err() {
            tracing::warn!("Could not deliver actionable mail notification");
        }
    }));
}

fn show_mail(
    title: &str,
    text: &str,
    sound: u8,
    activate: impl Fn(String) + Send + 'static,
) -> windows::core::Result<()> {
    use windows::{
        core::{w, IInspectable, Interface, HSTRING},
        Data::Xml::Dom::XmlDocument,
        Foundation::TypedEventHandler,
        Win32::System::Registry::*,
        UI::Notifications::*,
    };
    let app = HSTRING::from("HamzaLabs.Bareed");
    let display = wide(crate::i18n::tr("Bareed"));
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Classes\\AppUserModelId\\HamzaLabs.Bareed"),
            w!("DisplayName"),
            REG_SZ.0,
            Some(display.as_ptr().cast()),
            (display.len() * 2) as u32,
        )
        .ok()?;
    }
    let escape = |s: &str| {
        s.chars()
            .filter(|c| !c.is_control())
            .take(256)
            .collect::<String>()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let mut xml = format!(
        r#"<toast launch="open"><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual><actions>"#,
        escape(title),
        escape(text)
    );
    for (key, label) in crate::alerts::actions() {
        xml.push_str(&format!(
            r#"<action content="{}" arguments="{key}"/>"#,
            escape(label)
        ));
    }
    xml.push_str(r#"</actions><audio silent="true"/></toast>"#);
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
        move |_, args| {
            let event = args.ok()?.cast::<ToastActivatedEventArgs>()?;
            activate(event.Arguments()?.to_string());
            Ok(())
        },
    ))?;
    ToastNotificationManager::CreateToastNotifierWithId(&app)?.Show(&toast)?;
    play(sound);
    Ok(())
}

// The window and its subclass belong to the Slint thread; the icon itself is
// added and removed by the notification worker. Windows owns the shared resource icon.
pub struct Tray(HWND);
impl Tray {
    pub fn install(ui: &Desktop) -> Result<Self> {
        let binding = ui.window().window_handle();
        let RawWindowHandle::Win32(handle) = binding.window_handle()?.as_raw() else {
            return Err(crate::i18n::tr("Windows window required").into());
        };
        let hwnd = handle.hwnd.get() as HWND;
        let data = icon_data(hwnd);
        unsafe {
            let restart = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            if data.hIcon.is_null()
                || SetWindowSubclass(hwnd, Some(callback), 1, restart as usize) == 0
            {
                return Err(crate::i18n::tr("Unable to install tray icon").into());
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
