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
fn system_tool(name: &str, dirs: &[&std::path::Path]) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if name.contains('/') { return None; }
    dirs.iter().map(|dir| dir.join(name)).find(|path| {
        path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

#[cfg(target_os = "linux")]
fn probe(program: &str, args: &[&str]) -> Option<String> {
    use std::path::Path;
    let dirs = [Path::new("/usr/bin"), Path::new("/bin")];
    let out = std::process::Command::new(system_tool("timeout", &dirs)?)
        .arg("2s").arg(system_tool(program, &dirs)?).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(target_os = "linux")]
#[test]
fn theme_probe_uses_fixed_directories_and_bounds_wait() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let dirs = [temp.path().join("usr/bin"), temp.path().join("bin")];
    let search = [dirs[0].as_path(), dirs[1].as_path()];
    for dir in search.into_iter().rev() {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("gsettings");
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(system_tool("gsettings", &search), Some(path));
    }
    assert!(system_tool("../gsettings", &search).is_none());
    assert!(probe("true", &[]).is_some());
    let start = std::time::Instant::now();
    assert!(probe("sleep", &["10"]).is_none());
    assert!(start.elapsed() < std::time::Duration::from_secs(6));
}

#[cfg(target_os = "linux")]
pub fn system_dark() -> bool {
    if let Some(reply) = probe("gdbus", &[
        "call", "--session", "--timeout", "1", "--dest", "org.freedesktop.portal.Desktop",
        "--object-path", "/org/freedesktop/portal/desktop", "--method",
        "org.freedesktop.portal.Settings.Read", "org.freedesktop.appearance", "color-scheme"
    ]) {
        if reply.contains("uint32 1>") { return true; }
        if reply.contains("uint32 2>") { return false; }
    }
    std::env::var("GTK_THEME").is_ok_and(|s| s.to_ascii_lowercase().contains("dark"))
        || probe("gsettings", &["get", "org.gnome.desktop.interface", "color-scheme"])
            .is_some_and(|s| s.contains("prefer-dark"))
}

#[cfg(windows)]
static CREATION_DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
fn creation_theme() -> slint::winit_030::winit::window::Theme {
    theme(CREATION_DARK.load(std::sync::atomic::Ordering::Acquire))
}

#[cfg(windows)]
#[test]
fn deferred_window_uses_resolved_theme() {
    CREATION_DARK.store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(creation_theme(), theme(false));
    CREATION_DARK.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(creation_theme(), theme(true));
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
    #[cfg(windows)]
    CREATION_DARK.store(dark, std::sync::atomic::Ordering::Release);
    let selector = selector.with_winit_window_attributes_hook(move |attrs| {
        #[cfg(windows)]
        let desired = creation_theme();
        #[cfg(unix)]
        let desired = theme(dark);
        attrs.with_visible(false).with_theme(Some(desired))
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
    CREATION_DARK.store(dark, std::sync::atomic::Ordering::Release);
    use slint::winit_030::WinitWindowAccessor;
    window.with_winit_window(|w| w.set_theme(Some(theme(dark))));
}

/// The kit's copy: the same file its `.slint` half imports.
pub(crate) static ALEXANDRIA: &[u8] = include_bytes!(concat!(
    env!("MAKTAB_KIT_UI_DIR"),
    "/fonts/Alexandria-UI.ttf"
));
pub(crate) static NOTO_ARABIC: &[u8] =
    include_bytes!("../assets/fonts/NotoSansArabic-Variable.ttf");

/// Registers Alexandria, the typeface of Bareed's own interface in every
/// language, so it never depends on the fonts installed on the machine.
pub fn register_ui_font() -> bool {
    use std::sync::Arc;
    use slint::fontique_012::fontique;
    let mut collection = slint::fontique_012::shared_collection();
    !collection.register_fonts(fontique::Blob::new(Arc::new(ALEXANDRIA)), None).is_empty()
}

pub fn register_arabic() -> bool {
    use std::sync::Arc;
    use slint::fontique_012::fontique;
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

/// The fonts the windows draw with, for the threads that have none.
static FONTS: std::sync::Mutex<Option<slint::fontique_012::fontique::Collection>> =
    std::sync::Mutex::new(None);

/// Shares the fonts of the windows with every other thread. Called on the
/// thread of the windows, once its fonts are registered: Slint gives them to
/// that thread alone, and panics when any other asks.
pub fn share_fonts() {
    let fonts = slint::fontique_012::shared_collection();
    *FONTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(fonts);
}

/// The fonts text is measured with on any thread: those of the windows, or
/// those of the system where no window has shared its own.
pub(crate) fn fonts() -> slint::fontique_012::fontique::Collection {
    use slint::fontique_012::fontique::{Collection, CollectionOptions};
    FONTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(|| {
            Collection::new(CollectionOptions {
                shared: true,
                system_fonts: true,
            })
        })
        .clone()
}

#[cfg(test)]
#[test]
fn a_worker_measures_text_with_the_fonts_of_the_windows() {
    const TEST: &str = "window_theme::a_worker_measures_text_with_the_fonts_of_the_windows";
    let _ = crate::diagnostics::logged_in_child(TEST, || {
        i_slint_backend_testing::init_integration_test_with_mock_time();
        crate::i18n::register_bundled_fonts();
        share_fonts();
        std::thread::spawn(|| assert!(fonts().family_id("Alexandria").is_some()))
            .join()
            .expect("the worker has the fonts");
    });
}

#[cfg(test)]
#[test]
fn contrast_palette_preserves_windows_channel_order_and_polarity() {
    assert_eq!(colorref(0x00332211), slint::Color::from_rgb_u8(17, 34, 51));
    assert!(contrast_dark(0x000000, 0xffffff));
    assert!(!contrast_dark(0xffffff, 0x000000));
    assert!(contrast_dark(0xff0000, 0x00ff00));
}

#[cfg(any(windows, test))]
fn colorref(rgb: u32) -> slint::Color {
    let [r, g, b, _] = rgb.to_le_bytes();
    slint::Color::from_rgb_u8(r, g, b)
}

#[cfg(any(windows, test))]
fn contrast_dark(background: u32, foreground: u32) -> bool {
    let brightness = |rgb: u32| {
        let [r, g, b, _] = rgb.to_le_bytes();
        299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)
    };
    brightness(background) < brightness(foreground)
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Contrast {
    window: u32,
    text: u32,
    highlight: u32,
    selected_text: u32,
}

#[cfg(windows)]
pub fn system_contrast() -> Option<Contrast> {
    use windows_sys::Win32::{
        Graphics::Gdi::{GetSysColor, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT},
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            WindowsAndMessaging::{SystemParametersInfoW, SPI_GETHIGHCONTRAST},
        },
    };
    let mut info = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: cbSize describes the writable buffer. No scheme pointer is retained.
    unsafe {
        if SystemParametersInfoW(SPI_GETHIGHCONTRAST, info.cbSize, (&raw mut info).cast(), 0) == 0
            || info.dwFlags & HCF_HIGHCONTRASTON == 0
        {
            return None;
        }
        Some(Contrast {
            window: GetSysColor(COLOR_WINDOW),
            text: GetSysColor(COLOR_WINDOWTEXT),
            highlight: GetSysColor(COLOR_HIGHLIGHT),
            selected_text: GetSysColor(COLOR_HIGHLIGHTTEXT),
        })
    }
}

#[cfg(windows)]
pub fn apply_contrast(ui: &crate::Desktop, palette: Option<Contrast>) {
    use slint::ComponentHandle;
    let colors = ui.global::<crate::Colors>();
    if let Some(p) = palette {
        colors.set_window(colorref(p.window));
        colors.set_foreground(colorref(p.text));
        colors.set_highlight(colorref(p.highlight));
        colors.set_highlighted_text(colorref(p.selected_text));
        ui.set_dark(contrast_dark(p.window, p.text));
    }
    colors.set_high_contrast(palette.is_some());
    tracing::debug!(event = "a11y.contrast", enabled = palette.is_some());
}
