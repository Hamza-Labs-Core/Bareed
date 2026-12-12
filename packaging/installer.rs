#![windows_subsystem = "windows"]
mod install;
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
    let mode = env::args_os().nth(1).unwrap_or_default();
    let cancel = Arc::new(AtomicBool::new(false));
    if mode == "--quiet" {
        return install::run(&dir, PAYLOAD, &cancel, false, |_, _| {});
    }
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()?;
    let ui = Setup::new()?;
    ui.set_version(VERSION.into());
    ui.set_location(dir.display().to_string().into());
    ui.set_updating(dir.exists() || mode == "--update");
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
        if ui.get_finished(){
            match Command::new(paths::executable(&dir)).spawn(){
                Ok(_)=>{let _=slint::quit_event_loop();},
                Err(e)=>ui.set_message(format!("Unable to launch Bareed. {e}").into())
            }
            return
        }
        ui.set_busy(true);
        let dir=dir.clone();
        let weak=weak.clone();
        let cancel=cancel.clone();
        std::thread::spawn(move||{
            let mut previous=String::new();
            let result=install::run(&dir,PAYLOAD,&cancel,true,|message,can_cancel|{
                if previous==message {return}
                previous=message.to_owned();
                let text=previous.clone();
                let _=weak.upgrade_in_event_loop(move|ui|{
                    ui.set_message(text.into());
                    ui.set_can_cancel(can_cancel);
                });
            }).map_err(|e|e.to_string());
            let _=weak.upgrade_in_event_loop(move|ui|{
                ui.set_busy(false);ui.set_can_cancel(true);
                match result{
                    Ok(())=>{
                        ui.set_finished(true);
                        ui.set_message("Installed for this user. Your existing mail and settings were left untouched.".into());
                    },
                    Err(_) if cancel.load(Ordering::Acquire)=>{let _=slint::quit_event_loop();},
                    Err(e)=>ui.set_message(format!("Setup failed. {e}").into())
                }
            });
        });
    });
    if mode == "--update" {
        ui.invoke_go();
    }
    ui.run()?;
    Ok(())
}
fn main() {
    if let Err(e) = start() {
        eprintln!("Bareed Setup failed. {e}");
        std::process::exit(1);
    }
}
