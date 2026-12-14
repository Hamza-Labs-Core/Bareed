use crate::{apply_theme, Desktop, Result, SYSTEM_DARK};
use slint::{
    winit_030::{
        winit::window::{ResizeDirection, Theme},
        WinitWindowAccessor,
    },
    ComponentHandle, Timer, TimerMode,
};
use std::{env, path::PathBuf, time::Duration};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    TrayIcon, TrayIconBuilder,
};

pub fn profile() -> Result<PathBuf> {
    let home = PathBuf::from(env::var_os("HOME").ok_or("Missing home directory")?);
    #[cfg(target_os = "macos")]
    let base = home.join("Library/Application Support");
    #[cfg(target_os = "linux")]
    let base = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    Ok(base.join("Bareed/Desktop"))
}

pub fn chrome(ui: &Desktop, action: &str) {
    use ResizeDirection::*;
    match action {
        "close" => {
            if !ui.get_form().is_empty() && !ui.get_busy() {
                ui.set_status(crate::i18n::tr("Save or cancel the open editor before closing Bareed.").into());
            } else {
                let _ = ui.hide();
            }
        }
        "minimize" => ui.window().set_minimized(true),
        "maximize" => ui.window().set_maximized(!ui.window().is_maximized()),
        _ => {
            ui.window().with_winit_window(|w| {
                if action == "drag" {
                    let _ = w.drag_window();
                } else if let Some(edge) = action
                    .strip_prefix("resize")
                    .and_then(|n| n.parse::<usize>().ok())
                    .and_then(|i| {
                        [
                            North, South, West, East, NorthWest, NorthEast, SouthWest, SouthEast,
                        ]
                        .get(i)
                        .copied()
                    })
                {
                    let _ = w.drag_resize_window(edge);
                }
            });
        }
    }
}

fn build_tray(weak: slint::Weak<Desktop>) -> Result<TrayIcon> {
    let mut decoder = png::Decoder::new(&include_bytes!("../website/logo.png")[..]).read_info()?;
    let mut bytes = vec![0; decoder.output_buffer_size()];
    let frame = decoder.next_frame(&mut bytes)?;
    let icon = tray_icon::Icon::from_rgba(bytes, frame.width, frame.height)?;
    let menu = Menu::new();
    let open = MenuItem::new(crate::i18n::tr("Open Bareed"), true, None);
    let exit = MenuItem::new(crate::i18n::tr("Quit Bareed"), true, None);
    menu.append_items(&[&open, &exit])?;
    let quit = exit.id().clone();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
        let close = event.id == quit;
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if close {
                chrome(&ui, "close");
            } else {
                ui.window().set_minimized(false);
                ui.window().with_winit_window(|w| w.focus_window());
            }
        });
    })));
    Ok(TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip(crate::i18n::tr("Bareed"))
        .with_menu(Box::new(menu))
        .build()?)
}

#[cfg(target_os = "linux")]
pub static GTK_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn install(ui: &Desktop) -> Timer {
    let weak = ui.as_weak();
    #[cfg(target_os = "linux")]
    {
        let handle = weak.clone();
        std::thread::spawn(move || {
            if gtk::init().is_ok() {
                let _tray = build_tray(handle).ok();
                GTK_RUNNING.store(true, std::sync::atomic::Ordering::Release);
                gtk::main();
                GTK_RUNNING.store(false, std::sync::atomic::Ordering::Release);
            }
        });
    }
    #[cfg(target_os = "macos")]
    let mut tray = None;
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(750), move || {
        let Some(ui) = weak.upgrade() else { return };
        #[cfg(target_os = "macos")]
        if tray.is_none() {
            tray = Some(build_tray(ui.as_weak()).ok());
        }
        if let Some(Some(theme)) = ui.window().with_winit_window(|w| w.theme()) {
            let dark = theme == Theme::Dark;
            SYSTEM_DARK.with(|c| c.set(dark));
            if ui.get_theme_mode() == "System" && ui.get_dark() != dark {
                apply_theme(&ui, "System");
            }
        }
    });
    timer
}

/// Shows a desktop notification and returns whether the system took it.
/// The system call can block (a stalled notification daemon), so reminders
/// call it through `reminders::Courier`, which waits a bounded time; never
/// call it on the UI thread.
pub fn notify(title: &str, text: &str) -> bool {
    #[cfg(target_os = "macos")]
    let _ = notify_rust::set_application("dev.hamzalabs.bareed");
    notify_rust::Notification::new().appname("Bareed").summary(title).body(text).show().is_ok()
}
