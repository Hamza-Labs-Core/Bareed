//! Per-user sign-in registration. Read the actual registration on each launch.
use crate::{i18n, Result};

#[cfg(windows)]
fn registration(change: Option<bool>) -> Result<bool> {
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
    };
    let key = crate::wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = crate::wide("Bareed");
    let command = crate::wide(&format!("\"{}\"", std::env::current_exe()?.display()));
    let size = std::mem::size_of_val(command.as_slice()) as u32;
    // SAFETY: all strings are NUL-terminated and buffers live through each call.
    let status = unsafe {
        match change {
            Some(true) => RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                command.as_ptr().cast(),
                size,
            ),
            Some(false) => RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()),
            None => {
                let mut actual = vec![0u16; command.len()];
                let mut bytes = size;
                return Ok(RegGetValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    actual.as_mut_ptr().cast(),
                    &mut bytes,
                ) == ERROR_SUCCESS
                    && actual == command);
            }
        }
    };
    if status != ERROR_SUCCESS && !(change == Some(false) && status == ERROR_FILE_NOT_FOUND) {
        return Err(std::io::Error::from_raw_os_error(status as i32).into());
    }
    Ok(change == Some(true))
}

#[cfg(target_os = "linux")]
fn entry(exe: &str) -> String {
    let path = exe
        .replace('\\', r"\\\\")
        .replace('"', r#"\\""#)
        .replace('$', r"\\$")
        .replace('\x60', "\\\\\x60")
        .replace('%', "%%");
    format!("[Desktop Entry]\nType=Application\nName=Bareed\nExec=\"{path}\"\n")
}

#[cfg(target_os = "macos")]
fn entry(exe: &str) -> String {
    let path = exe
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>dev.hamzalabs.bareed</string>
<key>ProgramArguments</key><array><string>{path}</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>"#
    )
}

#[cfg(unix)]
fn registration(change: Option<bool>) -> Result<bool> {
    use std::{env, fs, path::PathBuf};
    let home =
        PathBuf::from(env::var_os("HOME").ok_or(i18n::tr("Could not change launch at sign-in."))?);
    #[cfg(target_os = "linux")]
    let dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("autostart");
    #[cfg(target_os = "macos")]
    let dir = home.join("Library/LaunchAgents");
    let file = dir.join(if cfg!(target_os = "linux") {
        "bareed.desktop"
    } else {
        "dev.hamzalabs.bareed.plist"
    });
    match change {
        None => return Ok(file.is_file()),
        Some(false) => match fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        },
        Some(true) => {
            let exe = env::current_exe()?;
            let path = exe
                .to_str()
                .filter(|s| !s.contains(['\n', '\r']))
                .ok_or(i18n::tr("Could not change launch at sign-in."))?;
            fs::create_dir_all(dir)?;
            fs::write(file, entry(path))?;
        }
    }
    Ok(change == Some(true))
}

pub fn enabled() -> bool {
    registration(None).unwrap_or(false)
}

pub fn set(on: bool) -> Result<()> {
    registration(Some(on)).map(|_| ()).map_err(|_| {
        tracing::warn!(enabled = on, "sign-in registration failed");
        i18n::tr("Could not change launch at sign-in.").into()
    })
}
