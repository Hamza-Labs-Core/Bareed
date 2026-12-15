#![windows_subsystem = "windows"]
mod install;
#[path = "../src/install_paths.rs"]
mod paths;
#[path = "../src/window_theme.rs"]
mod window_theme;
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

struct Relaunch {
    dir: std::path::PathBuf,
    armed: bool,
}
impl Relaunch {
    fn launch(&mut self, failure: Option<&str>) -> Result<()> {
        install::recover(&self.dir)?;
        let mut command = Command::new(paths::executable(&self.dir));
        if let Some(reason) = failure {
            let _ = paths::write_failure(&self.dir, reason);
            command.arg(paths::UPDATE_FAILED);
        }
        command.spawn()?;
        self.armed = false;
        Ok(())
    }
}
impl Drop for Relaunch {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.launch(Some("Setup stopped unexpectedly."));
        }
    }
}

#[cfg(windows)]
#[test]
fn detached_worker_detects_lost_supervisor() {
    struct Disconnected;
    impl std::io::Write for Disconnected {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    assert!(!supervisor_present(Disconnected));
    assert!(supervisor_present(Vec::new()));
}

fn apply_update(dir: &std::path::Path) -> Result<()> {
    install::run_bounded(
        dir,
        PAYLOAD,
        &AtomicBool::new(false),
        true,
        Some(std::time::Duration::from_secs(90)),
        |_, _| {},
    )?;
    Ok(())
}

#[cfg(windows)]
fn supervisor_present(mut pipe: impl std::io::Write) -> bool {
    pipe.write_all(b"finished\n").and_then(|_| pipe.flush()).is_ok()
}

fn supervise(dir: &std::path::Path) -> Result<()> {
    #[cfg(windows)]
    {
        // Keep the window and recovery guard outside the process doing the swap.
        let output = Command::new(env::current_exe()?)
            .arg("--apply-update")
            .output()?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            let message = message.trim().trim_start_matches("Bareed Setup failed. ");
            return Err(if message.is_empty() {
                "Setup stopped unexpectedly."
            } else {
                message
            }
            .to_owned()
            .into());
        }
        let _ = dir;
        Ok(())
    }
    #[cfg(not(windows))]
    apply_update(dir)
}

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
    #[cfg(windows)]
    if mode == "--apply-update" {
        let result = apply_update(&dir);
        // The progress window normally owns relaunch. If it exited during
        // the swap, the worker is the only process left to bring Bareed back.
        if !supervisor_present(std::io::stdout().lock()) {
            let reason = result.as_ref().err().map(ToString::to_string);
            Relaunch { dir, armed: true }.launch(reason.as_deref())?;
        }
        return result;
    }
    let automatic = mode == "--update";
    let mut guard = Relaunch {
        dir: dir.clone(),
        armed: automatic,
    };
    let dark = if automatic {
        match env::args_os().nth(3).as_deref().and_then(|s| s.to_str()) {
            Some("Dark") => true,
            Some("Light") => false,
            _ => window_theme::system_dark(),
        }
    } else {
        window_theme::system_dark()
    };
    window_theme::select(dark)?;
    let ui = Setup::new()?;
    ui.set_dark(dark);
    #[cfg(windows)]
    window_theme::apply(ui.window(), dark);
    ui.set_version(VERSION.into());
    ui.set_location(dir.display().to_string().into());
    ui.set_updating(dir.exists());
    if automatic {
        ui.set_compact(true);
        ui.set_arabic(env::args_os().nth(2).is_some_and(|lang| lang == "ar"));
        ui.window()
            .on_close_requested(|| slint::CloseRequestResponse::KeepWindowShown);
        #[cfg(windows)]
        center(&ui);
        ui.show()?;
        let target = dir.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let result = std::panic::catch_unwind(|| supervise(&target).map_err(|e| e.to_string()))
                .unwrap_or_else(|_| Err("Setup stopped unexpectedly.".into()));
            let _ = tx.send(result);
            let _ = slint::quit_event_loop();
        })?;
        slint::run_event_loop()?;
        let result = rx.recv()?;
        match guard.launch(result.as_ref().err().map(String::as_str)) {
            Ok(()) => return result.map_err(Into::into),
            Err(error) => {
                guard.armed = false;
                ui.set_compact(false);
                ui.set_failed(true);
                ui.set_message(
                    format!(
                        "Setup failed. {}",
                        result.err().unwrap_or_else(|| error.to_string())
                    )
                    .into(),
                );
            }
        }
    }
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
    let size = if ui.get_compact() {
        (340.0, 112.0)
    } else {
        (540.0, 380.0)
    };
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
        let (width, height) = (
            (size.0 * scale).round() as i32,
            (size.1 * scale).round() as i32,
        );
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
