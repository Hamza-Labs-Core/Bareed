#[cfg(windows)]
pub fn system_dark() -> bool {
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
#[cfg(not(windows))]
pub fn system_dark() -> bool {
    false
}

#[cfg(windows)]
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
    #[cfg(windows)]
    let selector = selector.with_winit_window_attributes_hook(move |attrs| {
        attrs.with_visible(false).with_theme(Some(theme(dark)))
    });
    #[cfg(not(windows))]
    let _ = dark;
    selector.select()
}

#[cfg(windows)]
pub fn apply(window: &slint::Window, dark: bool) {
    use slint::winit_030::WinitWindowAccessor;
    window.with_winit_window(|w| w.set_theme(Some(theme(dark))));
}
