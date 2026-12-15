#![windows_subsystem = "windows"]
mod install;
#[path = "../src/window_theme.rs"]
mod window_theme;
#[path = "../src/install_paths.rs"]
mod paths;
#[cfg(not(windows))]
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;
use std::{
    env,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const PAYLOAD: &[u8] = include_bytes!(env!("BAREED_PAYLOAD"));
slint::slint! { #[edition = "1.19"] export {Setup} from "packaging/setup.slint"; }

fn start() -> Result<()> {
    let dir = paths::destination()?;
    // Bareed starts setup from its own folder (the Start menu shortcut sets
    // it as the working directory), and Windows will not rename a folder that
    // is any program's working directory. Step out of it first.
    let _ = env::set_current_dir(env::temp_dir());
    let mode = env::args_os().nth(1).unwrap_or_default();
    let cancel = Arc::new(AtomicBool::new(false));
    if mode == "--quiet" {
        // `--quiet --close` closes a running Bareed instead of refusing.
        let close = env::args_os().nth(2).is_some_and(|a| a == "--close");
        let notice = install::run(&dir, PAYLOAD, &cancel, close, |_, _| {})?;
        if let Some(notice) = notice {
            eprintln!("Bareed installed. {notice}");
        }
        return Ok(());
    }
    if mode == "--update" {
        let result = install::run(&dir, PAYLOAD, &cancel, true, |_, _| {});
        let mut launch = Command::new(paths::executable(&dir));
        if result.is_err() {
            launch.arg(paths::UPDATE_FAILED);
        }
        launch.spawn()?;
        return result.map(|_| ());
    }
    let dark = window_theme::system_dark();
    window_theme::select(dark)?;
    let ui = Setup::new()?;
    ui.set_dark(dark);
    #[cfg(windows)]
    window_theme::apply(ui.window(), dark);
    ui.set_version(VERSION.into());
    ui.set_location(dir.display().to_string().into());
    ui.set_updating(dir.exists());
    let weak = ui.as_weak();
    ui.on_drag(move || {
        if let Some(ui) = weak.upgrade() {
            #[cfg(windows)]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                use windows_sys::Win32::UI::{
                    Input::KeyboardAndMouse::ReleaseCapture, WindowsAndMessaging::*,
                };
                let handle = ui.window().window_handle();
                let Ok(handle) = handle.window_handle() else {
                    return;
                };
                let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                    return;
                };
                let hwnd = handle.hwnd.get() as _;
                unsafe {
                    // Complete the client press before Windows takes the physical release.
                    let position = GetMessagePos() as isize;
                    PostMessageW(hwnd, WM_LBUTTONUP, 0, 0);
                    ReleaseCapture();
                    PostMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as usize, position);
                }
            }
            #[cfg(not(windows))]
            ui.window().with_winit_window(|w| {
                let _ = w.drag_window();
            });
        }
    });
    let weak = ui.as_weak();
    let cancelled = cancel.clone();
    ui.on_cancel(move || {
        if let Some(ui) = weak.upgrade() {
            if !ui.get_busy() {
                let _ = slint::quit_event_loop();
            } else if ui.get_can_cancel() {
                cancelled.store(true, Ordering::Release);
                ui.set_can_cancel(false);
            }
        }
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_cancel();
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
    let weak = ui.as_weak();
    ui.on_go(move||{
        let Some(ui)=weak.upgrade() else{return};
        if ui.get_busy(){return}
        if !ui.get_finished() && !ui.get_confirm() && running(&dir){
            ui.set_failed(false);
            ui.set_confirm(true);
            ui.set_message("Bareed is open. Setup will close it to finish, so save your work in Bareed first.".into());
            return
        }
        if ui.get_finished(){
            match Command::new(paths::executable(&dir)).spawn(){
                Ok(_)=>{let _=slint::quit_event_loop();},
                Err(e)=>{ui.set_failed(true);ui.set_message(format!("Unable to launch Bareed. {e}").into())}
            }
            return
        }
        ui.set_busy(true);
        ui.set_failed(false);
        ui.set_noted(false);
        let dir=dir.clone();
        let weak=weak.clone();
        let cancel=cancel.clone();
        std::thread::spawn(move||{
            let mut previous=(String::new(),true);
            let result=install::run(&dir,PAYLOAD,&cancel,true,|message,can_cancel|{
                if previous.0==message&&previous.1==can_cancel {return}
                previous=(message.to_owned(),can_cancel);
                let text=previous.0.clone();
                let _=weak.upgrade_in_event_loop(move|ui|{
                    ui.set_message(text.into());
                    ui.set_can_cancel(can_cancel);
                });
            }).map_err(|e|e.to_string());
            let _=weak.upgrade_in_event_loop(move|ui|{
                ui.set_busy(false);ui.set_can_cancel(true);
                match result{
                    Ok(notice)=>{
                        ui.set_finished(true);
                        ui.set_confirm(false);
                        ui.set_noted(notice.is_some());
                        let mut text="Installed for this user. Your existing mail and settings were left untouched.".to_string();
                        if let Some(notice)=notice{
                            text=format!("{text} {notice} Open Bareed from its folder: {}",paths::executable(&dir).display());
                        }
                        ui.set_message(text.into());
                    },
                    // Only a cancel that actually stopped setup closes quietly; a real
                    // failure after a late Cancel is still shown.
                    Err(e) if e=="Installation cancelled"=>{let _=slint::quit_event_loop();},
                    Err(e)=>{
                        ui.set_confirm(false);
                        ui.set_failed(true);
                        ui.set_message(format!("Setup failed. {e}{}",advice(&e)).into())
                    }
                }
            });
        });
    });
    #[cfg(windows)]
    center(&ui);
    ui.run()?;
    Ok(())
}
/// Windows otherwise opens a new window near the top-left corner. Centre
/// setup in the work area of the screen the pointer is on.
#[cfg(windows)]
fn center(ui: &Setup) {
    use windows_sys::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY},
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::GetCursorPos,
        },
    };
    // setup.slint's window size, in logical pixels.
    const SIZE: (f32, f32) = (540.0, 380.0);
    unsafe {
        let mut cursor = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return;
        }
        let (mut dpi, mut unused) = (96, 96);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut unused) != 0 {
            dpi = 96;
        }
        let scale = dpi as f32 / 96.0;
        let (width, height) = ((SIZE.0 * scale).round() as i32, (SIZE.1 * scale).round() as i32);
        let work = info.rcWork;
        let x = work.left + (work.right - work.left - width).max(0) / 2;
        let y = work.top + (work.bottom - work.top - height).max(0) / 2;
        ui.window().set_position(slint::PhysicalPosition::new(x, y));
    }
}
/// Plain next steps for the errors a user can fix themselves.
fn advice(error: &str) -> &'static str {
    if error.contains("(os error 5)") {
        " Windows refused access to that folder. It may belong to another account, if setup was once run as administrator, or Controlled Folder Access may be blocking setup. Allow BareedSetup in Windows Security, or give the folder back to your account, then try again."
    } else if error.contains("(os error 32)") || error.contains("(os error 33)") {
        " A file in that folder is still in use. Close Bareed, wait a moment and try again."
    } else {
        ""
    }
}
/// Whether a copy of Bareed installed here is open: it holds the install lock.
fn running(dir: &std::path::Path) -> bool {
    dir.parent().is_some_and(|p| p.is_dir())
        && paths::lock(dir).is_ok_and(|f| f.try_lock().is_err())
}
fn main() {
    if let Err(e) = start() {
        eprintln!("Bareed Setup failed. {e}");
        std::process::exit(1);
    }
}
