#![windows_subsystem = "windows"]
mod closing;
mod install;
// Setup lists Bareed in Settings > Apps; the rest is the uninstaller's.
#[cfg(windows)]
#[allow(dead_code)]
mod uninstall;
#[path = "../src/install_paths.rs"]
mod paths;
#[cfg(windows)]
#[path = "../src/system_libraries.rs"]
mod system_libraries;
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
// A `static`, not a `const`: every use of a `const` may get its own copy of
// the bytes, which embedded the payload twice and pushed the 0.6.51 setup past
// the 100 MiB the update feed accepts.
static PAYLOAD: &[u8] = include_bytes!(env!("BAREED_PAYLOAD"));
slint::slint! { #[edition = "1.19"] export {Setup} from "packaging/setup.slint"; }

fn accepts_failure_flag(version: &semver::Version) -> bool {
    version >= &semver::Version::new(0, 6, 35)
}

#[test]
fn legacy_desktop_relaunch_uses_no_unknown_flags() {
    assert!(!accepts_failure_flag(&semver::Version::new(0, 6, 33)));
    assert!(!accepts_failure_flag(&semver::Version::new(0, 6, 34)));
    assert!(accepts_failure_flag(&semver::Version::new(0, 6, 35)));
}

struct Relaunch {
    dir: std::path::PathBuf,
    armed: bool,
}
impl Relaunch {
    fn launch(&mut self, failure: Option<&str>) -> Result<std::process::Child> {
        // This attempt consumes the fallback, including on timeout.
        self.armed = false;
        let _guard = paths::launch_guard(&self.dir, paths::LAUNCH_WAIT)?;
        let installed = install::version(&self.dir)?;
        let mut command = Command::new(paths::executable(&self.dir));
        if let Some(reason) = failure {
            if accepts_failure_flag(&installed) {
                let _ = paths::write_failure(&self.dir, reason);
                command.arg(paths::UPDATE_FAILED);
            }
        }
        Ok(command.spawn()?)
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

fn supervisor_present(mut pipe: impl std::io::Write) -> bool {
    pipe.write_all(b"finished\n").and_then(|_| pipe.flush()).is_ok()
}

fn image_digest(file: &mut std::fs::File) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    let size = std::io::copy(file, &mut digest)?;
    Ok(format!("{:x}:{size}", digest.finalize()))
}

fn with_worker_image<T>(
    exe: &std::path::Path,
    expected: Option<&str>,
    spawn: impl FnOnce(&std::path::Path) -> Result<T>,
) -> Result<T> {
    #[cfg(windows)]
    let (_directory, mut file, exe) = paths::open_image(exe)?;
    #[cfg(unix)]
    let mut file = std::fs::File::open(exe)?;
    if let Some(expected) = expected {
        if image_digest(&mut file)? != expected {
            return Err("Installer verification failed".into());
        }
    }
    spawn(exe.as_ref())
}

fn supervise(_dir: &std::path::Path) -> Result<()> {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let expected = update_digest(&args)?;
    // Only macOS lacks a way to reopen the unlinked legacy image. Windows
    // pins the running setup and Linux re-execs via the kernel image link.
    #[cfg(target_os = "macos")]
    if expected.is_none() {
        return apply_update(_dir);
    }
    // /proc/self/exe still names the sealed image after staging is unlinked.
    #[cfg(target_os = "linux")]
    let exe = std::path::PathBuf::from("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let exe = env::current_exe()?;
    let child = with_worker_image(&exe, expected, |image| {
        Ok(Command::new(image).arg("--apply-update")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()).spawn()?)
    });
    #[cfg(target_os = "macos")]
    remove_private_image(&exe, &env::temp_dir());
    worker_result(child?)
}

// Only bare --update is legacy. Reject partial modern invocations.
fn update_digest(args: &[std::ffi::OsString]) -> Result<Option<&str>> {
    match args {
        [] => Ok(None),
        [_, _, digest] if !digest.is_empty() => digest.to_str().map(Some)
            .ok_or_else(|| "Installer verification failed".into()),
        _ => Err("Installer verification failed".into()),
    }
}

#[test]
fn bare_update_is_the_only_legacy_invocation() {
    assert_eq!(update_digest(&[]).unwrap(), None);
    assert!(update_digest(&["en".into(), "Dark".into()]).is_err());
    assert!(update_digest(&["en".into(), "Dark".into(), "".into()]).is_err());
    assert_eq!(update_digest(&["en".into(), "Dark".into(), "abc:1".into()]).unwrap(), Some("abc:1"));
}

#[cfg(target_os = "macos")]
fn remove_private_image(exe: &std::path::Path, temp: &std::path::Path) {
    let Some(dir) = exe.parent() else { return };
    if !exe.file_name().is_some_and(|n| n == "BareedSetup")
        || !dir.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"BareedSetup-"))
        || !paths::plain(dir, true) { return; }
    let Some(parent) = dir.parent() else { return };
    if let (Ok(parent), Ok(temp)) = (parent.canonicalize(), temp.canonicalize()) {
        if parent == temp {
            let _ = std::fs::remove_file(exe);
            let _ = std::fs::remove_dir(dir);
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn failed_worker_cleans_private_image_through_temp_alias() {
    let temp = tempfile::tempdir().unwrap();
    let alias = temp.path().join("alias");
    std::os::unix::fs::symlink(temp.path(), &alias).unwrap();
    let dir = alias.join("BareedSetup-aBc123");
    std::fs::create_dir(&dir).unwrap();
    let image = dir.join("BareedSetup");
    std::fs::write(&image, b"not executable").unwrap();
    remove_private_image(&image, temp.path());
    assert!(!dir.exists());
}

fn worker_result(child: std::process::Child) -> Result<()> {
    let output = child.wait_with_output()?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        let message = message.trim().trim_start_matches("Bareed Setup failed. ");
        return Err(if message.is_empty() {
            "Setup stopped unexpectedly."
        } else {
            message
        }.to_owned().into());
    }
    Ok(())
}

fn start() -> Result<()> {
    let dir = paths::destination()?;
    // Bareed starts setup from its own folder (the Start menu shortcut sets
    // it as the working directory), and Windows will not rename a folder that
    // is any program's working directory. Step out of it first.
    let _ = env::set_current_dir(env::temp_dir());
    let mode = env::args_os().nth(1).unwrap_or_default();
    if mode == "--uninstall" {
        return uninstall(&dir);
    }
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
    #[cfg(unix)]
    if mode == "--launch" {
        paths::launch_managed(&dir)?;
        return Ok(());
    }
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
    window_theme::register_ui_font();
    window_theme::register_arabic();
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
        let (tx, rx) = std::sync::mpsc::channel();
        let target = dir.clone();
        std::thread::Builder::new().spawn(move || {
            let result = std::panic::catch_unwind(|| supervise(&target).map_err(|e| e.to_string()))
                .unwrap_or_else(|_| Err("Setup stopped unexpectedly.".into()));
            // Keep the progress window responsive while another setup owns
            // the swap. Keep the fallback guard armed until launch is attempted.
            let launch = guard.launch(result.as_ref().err().map(String::as_str))
                .map(|_| ()).map_err(|e| e.to_string());
            let _ = tx.send((result, launch));
            // A direct quit before run_event_loop starts targets the previous
            // winit generation. Queue it on the loop that owns this window.
            let _ = slint::invoke_from_event_loop(|| { let _ = slint::quit_event_loop(); });
        })?;
        slint::run_event_loop()?;
        let (result, launch) = rx.recv()?;
        match launch {
            Ok(()) => return result.map_err(Into::into),
            Err(error) => {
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
/// `--uninstall [--quiet]`: on Windows, the uninstaller the app's folder
/// carries does the work, as from Settings > Apps. Setup on macOS and Linux
/// installs no uninstaller: the app is one folder to delete.
fn uninstall(_dir: &std::path::Path) -> Result<()> {
    #[cfg(windows)]
    {
        let uninstaller = _dir.join(uninstall::UNINSTALLER);
        if !uninstaller.is_file() {
            return Err("Bareed is not installed for this user.".into());
        }
        let status = Command::new(uninstaller).args(env::args_os().skip(2)).status()?;
        std::process::exit(status.code().unwrap_or(1));
    }
    #[cfg(target_os = "macos")]
    return Err("To remove Bareed, quit it and move Bareed from the Applications folder in your home folder to the Trash. Your mail stays in your profile until you delete it.".into());
    #[cfg(target_os = "linux")]
    return Err("To remove Bareed, quit it and delete ~/.local/opt/Bareed and ~/.local/share/applications/dev.hamzalabs.bareed.desktop. Your mail stays in your profile until you delete it.".into());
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
    // Before anything else can load a library. Setup runs from where it was
    // downloaded to, so its own folder is no safer than any other. What
    // Windows loads before this is held to the same by a link option (build.rs).
    #[cfg(windows)]
    system_libraries::only_from_windows(false);
    if let Err(e) = start() {
        eprintln!("Bareed Setup failed. {e}");
        std::process::exit(1);
    }
}

/// Changes the whole process, so it runs in one of its own.
#[cfg(windows)]
#[test]
fn a_library_next_to_the_setup_is_not_loaded() {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    const NAME: &str = "bareed-decoy.dll";
    if env::var_os("BAREED_DLL_TEST").is_some() {
        let load = |name: &str| {
            let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            !unsafe { LoadLibraryW(name.as_ptr()) }.is_null()
        };
        system_libraries::only_from_windows(false);
        assert!(!load(NAME), "loaded from the setup's folder, the working folder or the PATH");
        assert!(load("version.dll"), "Windows' own libraries still load");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let windows = std::path::PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
    std::fs::copy(windows.join("version.dll"), temp.path().join(NAME)).unwrap();
    // This test, not the setup, in a folder with the decoy.
    let copy = temp.path().join("tests.exe");
    std::fs::copy(env::current_exe().unwrap(), &copy).unwrap();
    let output = Command::new(&copy)
        .args(["--exact", "a_library_next_to_the_setup_is_not_loaded"])
        .env("BAREED_DLL_TEST", "1")
        .env("PATH", env::join_paths([temp.path().to_owned(), windows]).unwrap())
        .current_dir(temp.path())
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && shown.contains("1 passed"), "{shown}");
}

#[cfg(windows)]
#[test]
fn worker_rejects_replaced_setup_before_spawn() {
    if let Some(marker) = env::var_os("BAREED_STUB_MARKER") {
        assert!(std::path::Path::new(&marker).starts_with(env::temp_dir()));
        std::fs::write(marker, b"unexpected").unwrap();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let exe = temp.path().join("setup.exe");
    std::fs::write(&exe, b"original").unwrap();
    let expected = image_digest(&mut std::fs::File::open(&exe).unwrap()).unwrap();
    let marker = temp.path().join("started");
    std::fs::rename(&exe, temp.path().join("original")).unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    let result = with_worker_image(&exe, Some(&expected), |image| {
        Ok(Command::new(image)
            .args(["--exact", "worker_rejects_replaced_setup_before_spawn"])
            .env("BAREED_STUB_MARKER", &marker).status()?)
    });
    assert_eq!(result.unwrap_err().to_string(), "Installer verification failed");
    assert!(!marker.exists());
}

#[test]
fn setup_registers_arabic_glyphs() {
    i_slint_backend_testing::init_no_event_loop();
    assert!(window_theme::register_arabic());
}

#[test]
fn setup_registers_alexandria() {
    i_slint_backend_testing::init_no_event_loop();
    assert!(window_theme::register_ui_font());
}

#[cfg(windows)]
#[test]
fn interrupted_update_relaunches_managed_desktop() {
    // Optional integration fixture: use a real, isolated install and exit the
    // worker at the rename checkpoint. No shipping interrupt switch.
    if env::var_os("BAREED_TEST_INTERRUPTED_UPDATE").is_none() { return; }
    let dir = paths::destination().unwrap();
    let temp = env::temp_dir().canonicalize().unwrap();
    assert!(dir.canonicalize().unwrap().starts_with(&temp));
    let before = install::version(&dir).unwrap();
    let original = std::fs::read(paths::executable(&dir)).unwrap();
    let root = dir.parent().unwrap();
    let next = root.join("next");
    std::fs::create_dir(&next).unwrap();
    std::fs::write(install::marker(&next), VERSION).unwrap();
    std::fs::write(paths::executable(&next), b"unused").unwrap();
    let child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "install::tests::abrupt_exit_during_swap_restores_managed_app"])
        .env("BAREED_TEST_SWAP_ROOT", root)
        .stderr(std::process::Stdio::piped()).spawn().unwrap();
    let reason = worker_result(child).unwrap_err().to_string();
    assert_eq!(reason, "Setup stopped unexpectedly.");
    assert!(!dir.exists());
    let mut desktop = Relaunch { dir: dir.clone(), armed: true }.launch(Some(&reason)).unwrap();
    assert_eq!(install::version(&dir).unwrap(), before);
    assert!(std::fs::read(paths::executable(&dir)).unwrap() == original);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        assert!(desktop.try_wait().unwrap().is_none(), "restored desktop exited early");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(matches!(paths::lock(&dir).unwrap().try_lock(), Err(std::fs::TryLockError::WouldBlock)));
}
