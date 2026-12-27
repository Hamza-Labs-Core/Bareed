use crate::{Desktop, Result, SYSTEM_DARK};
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
            // Asks the same as the close button of the system, a moment later: the
            // click or the menu that chose this is not done yet.
            let weak = ui.as_weak();
            Timer::single_shot(Duration::ZERO, move || {
                if let Some(ui) = weak.upgrade() {
                    crate::leaving::user_closes();
                    ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
                }
            });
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

struct TrayHandles {
    tray: TrayIcon,
    open: MenuItem,
    exit: MenuItem,
    lang: crate::i18n::Lang,
}

impl TrayHandles {
    fn sync_lang(&mut self) {
        let now = crate::i18n::current_lang();
        if now != self.lang {
            self.lang = now;
            self.open.set_text(crate::i18n::tr("Open Bareed"));
            self.exit.set_text(crate::i18n::tr("Quit Bareed"));
            let _ = self.tray.set_tooltip(Some(crate::i18n::tr("Bareed")));
        }
    }
}

fn build_tray(weak: slint::Weak<Desktop>) -> Result<TrayHandles> {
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
                ui.invoke_ask_to_quit();
            } else {
                ui.set_in_tray(false);
                ui.window().with_winit_window(|w| w.set_visible(true));
                ui.window().set_minimized(false);
                ui.window().with_winit_window(|w| w.focus_window());
            }
        });
    })));
    let tray = TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip(crate::i18n::tr("Bareed"))
        .with_menu(Box::new(menu))
        .build()?;
    Ok(TrayHandles {
        tray,
        open,
        exit,
        lang: crate::i18n::current_lang(),
    })
}

#[cfg(target_os = "linux")]
pub static GTK_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn native_theme(mode: &str) -> Option<Theme> {
    match mode {
        "Dark" => Some(Theme::Dark),
        "Light" => Some(Theme::Light),
        _ => None,
    }
}

#[test]
fn explicit_theme_survives_native_sync() {
    assert_eq!(native_theme("Dark"), Some(Theme::Dark));
    assert_eq!(native_theme("Light"), Some(Theme::Light));
    assert_eq!(native_theme("System"), None);
}

pub fn sync_theme(ui: &Desktop) {
    let preferred = native_theme(&ui.get_theme_mode());
    ui.window().with_winit_window(|w| w.set_theme(preferred));
    if preferred.is_none() { poll_theme(ui); }
}

/// macOS tells its windows about a new system theme at once; asking the window
/// starts no program. Elsewhere only the Kit's answer counts (`show_look`).
fn poll_theme(ui: &Desktop) {
    if !cfg!(target_os = "macos") || ui.get_theme_mode() != "System" { return; }
    if let Some(Some(theme)) = ui.window().with_winit_window(|w| w.theme()) {
        let dark = theme == Theme::Dark;
        SYSTEM_DARK.with(|c| c.set(dark));
        if ui.get_dark() != dark {
            ui.set_dark(dark);
            crate::compose_pane::sync_theme(dark, ui.get_rtl());
            crate::viewer_pane::sync_look();
        }
    }
}

pub static TRAY_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn install(ui: &Desktop) -> Timer {
    let weak = ui.as_weak();
    #[cfg(target_os = "linux")]
    {
        let handle = weak.clone();
        std::thread::spawn(move || {
            if gtk::init().is_ok() {
                let mut tray = build_tray(handle).ok();
                // AppIndicator creation can succeed on a desktop with no tray host.
                let _watch = tray.as_ref().map(|_| gtk::gio::bus_watch_name(
                    gtk::gio::BusType::Session,
                    "org.kde.StatusNotifierWatcher",
                    gtk::gio::BusNameWatcherFlags::NONE,
                    |_, _, _| TRAY_READY.store(true, std::sync::atomic::Ordering::Release),
                    |_, _| TRAY_READY.store(false, std::sync::atomic::Ordering::Release),
                ));
                let _lang_poll = gtk::glib::timeout_add_local(Duration::from_millis(750), move || {
                    if let Some(t) = tray.as_mut() {
                        t.sync_lang();
                    }
                    gtk::glib::ControlFlow::Continue
                });
                GTK_RUNNING.store(true, std::sync::atomic::Ordering::Release);
                gtk::main();
                TRAY_READY.store(false, std::sync::atomic::Ordering::Release);
                GTK_RUNNING.store(false, std::sync::atomic::Ordering::Release);
            }
        });
    }
    #[cfg(target_os = "macos")]
    let mut tray: Option<Option<TrayHandles>> = None;
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(750), move || {
        let Some(ui) = weak.upgrade() else { return };
        #[cfg(target_os = "macos")]
        {
            if tray.is_none() {
                tray = Some(build_tray(ui.as_weak()).ok());
                TRAY_READY.store(
                    matches!(tray, Some(Some(_))),
                    std::sync::atomic::Ordering::Release,
                );
            }
            if let Some(Some(t)) = tray.as_mut() {
                t.sync_lang();
            }
        }
        poll_theme(&ui);
    });
    timer
}

fn tone(sound: u8) -> &'static str {
    #[cfg(target_os = "macos")]
    let sounds = ["Glass", "Ping", "Sosumi"];
    #[cfg(not(target_os = "macos"))]
    let sounds = ["message-new-email", "dialog-information", "dialog-warning"];
    sounds.get(sound as usize).copied().unwrap_or_default()
}
pub fn play(sound: u8) {
    if !tone(sound).is_empty() {
        std::thread::spawn(move || {
            #[cfg(target_os = "macos")]
            let _ = std::process::Command::new("/usr/bin/afplay")
                .arg(format!("/System/Library/Sounds/{}.aiff", tone(sound)))
                .status();
            #[cfg(not(target_os = "macos"))]
            let _ = std::process::Command::new("canberra-gtk-play")
                .args(["-i", tone(sound)])
                .status();
        });
    }
}
fn set_sound(n: &mut notify_rust::Notification, sound: u8) {
    if sound == 3 {
        #[cfg(not(target_os = "macos"))]
        n.hint(notify_rust::Hint::SuppressSound(true));
    } else {
        n.sound_name(tone(sound));
    }
}
pub fn mail(title: &str, text: &str, sound: u8, activate: impl Fn(String) + Send + 'static) {
    #[cfg(target_os = "macos")]
    let _ = notify_rust::set_application("dev.hamzalabs.bareed");
    let mut n = notify_rust::Notification::new();
    n.appname("Bareed")
        .summary(title)
        .body(text)
        .action("default", crate::i18n::tr("Open"));
    for (key, label) in crate::alerts::actions() {
        n.action(key, label);
    }
    set_sound(&mut n, sound);
    std::thread::spawn(move || {
        if let Ok(handle) = n.show() {
            handle.wait_for_action(|key| {
                if key != "__closed" {
                    activate(if key == "default" {
                        "open".into()
                    } else {
                        key.into()
                    })
                }
            });
        }
    });
}

/// Shows a desktop notification and returns whether the system took it.
/// The system call can block (a stalled notification daemon), so reminders
/// call it through `reminders::Courier`, which waits a bounded time; never
/// call it on the UI thread.
pub fn notify(title: &str, text: &str) -> bool {
    #[cfg(target_os = "macos")]
    let _ = notify_rust::set_application("dev.hamzalabs.bareed");
    let mut n = notify_rust::Notification::new();
    n.appname("Bareed").summary(title).body(text);
    let sound = crate::alerts::PREFS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .reminder_sound();
    set_sound(&mut n, sound);
    n.show().is_ok()
}

/// After several crashes macOS asks at the next start whether to reopen the
/// windows. Until someone answers, Bareed cannot hear a setup that asks it to
/// close, and the update stops. Bareed opens its own window every time, so
/// there is nothing to ask. Only this process sees the value; none is saved.
#[cfg(target_os = "macos")]
pub fn start_without_reopen_question() {
    use objc2_foundation::{NSDictionary, NSNumber, NSString, NSUserDefaults};
    let key = NSString::from_str("ApplePersistenceIgnoreState");
    let yes = NSNumber::new_bool(true);
    // SAFETY: the keys are strings and the value is a property-list number.
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .registerDefaults(&NSDictionary::from_slices(&[&*key], &[(*yes).as_ref()]));
    }
}

/// Desired soft file-descriptor ceiling on Unix.
const NOFILE_TARGET: u64 = 4096;

/// macOS `setrlimit(RLIMIT_NOFILE)` rejects values above `OPEN_MAX` (10240)
/// or `RLIM_INFINITY` with `EINVAL`.
#[cfg(any(target_os = "macos", test))]
const MACOS_OPEN_MAX: u64 = 10240;

#[cfg(target_os = "macos")]
fn macos_nofile_cap() -> u64 {
    let mut mib = [libc::CTL_KERN, libc::KERN_MAXFILESPERPROC];
    let mut max: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            (&mut max as *mut libc::c_int).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 && max > 0 {
        MACOS_OPEN_MAX.min(max as u64)
    } else {
        MACOS_OPEN_MAX
    }
}

/// Computes the finite soft `RLIMIT_NOFILE` value to request, or `None` when
/// the current soft limit is already unlimited or at/above the target.
fn target_nofile_limit(
    cur: Option<u64>,
    max: Option<u64>,
    platform_cap: Option<u64>,
) -> Option<u64> {
    let cur = cur?;
    let mut target = NOFILE_TARGET;
    if let Some(cap) = platform_cap {
        target = target.min(cap);
    }
    if let Some(hard) = max {
        target = target.min(hard);
    }
    (cur < target).then_some(target)
}

/// Returns the live soft `RLIMIT_NOFILE` limit, distinguishing `RLIM_INFINITY`
/// from a failed `getrlimit` call.
pub fn current_nofile_limit() -> crate::store::NofileLimit {
    let mut rl = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } != 0 {
        return crate::store::NofileLimit::Unknown;
    }
    if rl.rlim_cur == libc::RLIM_INFINITY {
        crate::store::NofileLimit::Unlimited
    } else {
        crate::store::NofileLimit::Finite(u64::from(rl.rlim_cur))
    }
}

/// Raises the soft `RLIMIT_NOFILE` limit toward the hard limit (capped at 4096,
/// and on macOS also capped at `OPEN_MAX` and `kern.maxfilesperproc`) once per
/// process, then returns the live soft limit.
pub fn raise_nofile_limit() -> crate::store::NofileLimit {
    static RAISED: std::sync::Once = std::sync::Once::new();
    RAISED.call_once(|| {
        let mut rl = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } != 0 {
            return;
        }
        let cur = (rl.rlim_cur != libc::RLIM_INFINITY).then_some(u64::from(rl.rlim_cur));
        let max = (rl.rlim_max != libc::RLIM_INFINITY).then_some(u64::from(rl.rlim_max));
        #[cfg(target_os = "macos")]
        let cap = Some(macos_nofile_cap());
        #[cfg(not(target_os = "macos"))]
        let cap = None;
        if let Some(target) = target_nofile_limit(cur, max, cap) {
            let next = libc::rlimit {
                rlim_cur: target as libc::rlim_t,
                rlim_max: rl.rlim_max,
            };
            let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &next) };
        }
    });
    current_nofile_limit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nofile_target_clamps_to_hard_limit_and_macos_cap() {
        // Default macOS soft limit with unlimited hard limit raises to 4096, never RLIM_INFINITY.
        assert_eq!(
            target_nofile_limit(Some(256), None, Some(MACOS_OPEN_MAX)),
            Some(4096)
        );
        // Lower kern.maxfilesperproc cap is respected.
        assert_eq!(
            target_nofile_limit(Some(256), None, Some(2048)),
            Some(2048)
        );
        // Container hard limit caps the target; no raise when already at hard limit.
        assert_eq!(
            target_nofile_limit(Some(128), Some(256), Some(MACOS_OPEN_MAX)),
            Some(256)
        );
        assert_eq!(
            target_nofile_limit(Some(256), Some(256), Some(MACOS_OPEN_MAX)),
            None
        );
        // Higher existing soft limits and unlimited soft limits are left untouched.
        assert_eq!(target_nofile_limit(Some(8192), None, None), None);
        assert_eq!(target_nofile_limit(None, None, Some(MACOS_OPEN_MAX)), None);
    }
}
