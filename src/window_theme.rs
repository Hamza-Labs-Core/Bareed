#[cfg(windows)]
pub fn system_dark() -> bool {
    #[cfg(test)]
    if let Ok(theme) = std::env::var("BAREED_FRAME_HOST") {
        return theme == "Dark";
    }
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let mut value = 1u32;
    let mut size = 4;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize").as_ptr(),
            wide("AppsUseLightTheme").as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        ) == 0
            && value == 0
    }
}
#[cfg(target_os = "macos")]
pub fn system_dark() -> bool {
    std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleInterfaceStyle"]).output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "Dark")
}

#[cfg(target_os = "linux")]
pub fn system_dark() -> bool {
    if let Ok(out) = std::process::Command::new("gdbus").args([
        "call", "--session", "--timeout", "1", "--dest", "org.freedesktop.portal.Desktop",
        "--object-path", "/org/freedesktop/portal/desktop", "--method",
        "org.freedesktop.portal.Settings.Read", "org.freedesktop.appearance", "color-scheme"
    ]).output() {
        let reply = String::from_utf8_lossy(&out.stdout);
        if out.status.success() {
            if reply.contains("uint32 1>") { return true; }
            if reply.contains("uint32 2>") { return false; }
        }
    }
    std::env::var("GTK_THEME").is_ok_and(|s| s.to_ascii_lowercase().contains("dark"))
        || std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"]).output()
            .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("prefer-dark"))
}

fn theme(dark: bool) -> slint::winit_030::winit::window::Theme {
    use slint::winit_030::winit::window::Theme;
    if dark {
        Theme::Dark
    } else {
        Theme::Light
    }
}

pub fn select(dark: bool) -> Result<(), slint::PlatformError> {
    let selector = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into());
    // winit applies DWMWA_USE_IMMERSIVE_DARK_MODE at creation. Slint
    // pre-renders the opaque Window background before mapping the HWND.
    let selector = selector.with_winit_window_attributes_hook(move |attrs| {
        attrs.with_visible(false).with_theme(Some(theme(dark)))
    });
    #[cfg(all(test, windows))]
    let selector = {
        use slint::winit_030::winit::{event_loop::EventLoop, platform::windows::EventLoopBuilderExtWindows};
        let mut builder = EventLoop::with_user_event();
        builder.with_any_thread(true);
        selector.with_winit_event_loop_builder(builder)
    };
    selector.select()
}

#[cfg(windows)]
pub fn apply(window: &slint::Window, dark: bool) {
    use slint::winit_030::WinitWindowAccessor;
    window.with_winit_window(|w| w.set_theme(Some(theme(dark))));
}

pub fn register_arabic() -> bool {
    use std::sync::Arc;
    use slint::fontique_012::fontique;
    static NOTO_ARABIC: &[u8] = include_bytes!("../assets/fonts/NotoSansArabic-Variable.ttf");
    let blob = fontique::Blob::new(Arc::new(NOTO_ARABIC));
    let mut collection = slint::fontique_012::shared_collection();
    let fonts = collection.register_fonts(blob, None);
    if fonts.is_empty() {
        return false;
    }
    let arabic = fontique::Script::from_bytes(*b"Arab");
    collection.append_fallbacks(
        fontique::FallbackKey::new(arabic, None),
        fonts.iter().map(|(id, _)| *id),
    );
    true
}
