//! Files that arrive with mail or go out with it: safe names on disk, file
//! types that must never be launched, size limits and opening with the
//! system's default app. Nothing here runs on the UI thread.
use crate::{store::val, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The most Bareed sends with one message, counting every attachment, like Outlook.com.
pub const SEND_LIMIT: u64 = 25 << 20;
/// The largest single file Bareed downloads from Microsoft Graph.
pub const DOWNLOAD_LIMIT: u64 = 50 << 20;

/// Extensions Windows, macOS or Linux may run as a program or script when
/// opened. Opening one from mail is refused; saving it stays possible.
const RISKY: &[&str] = &[
    "ade", "adp", "app", "appimage", "appinstaller", "application", "appref-ms", "appx", "appxbundle", "apk",
    "action", "bas", "bat", "cab", "chm", "cmd", "com", "command", "cpl", "crt", "csh", "deb", "der",
    "desktop", "diagcab", "dll", "dmg", "exe", "fxp", "gadget", "hlp", "hta", "img", "inf", "ins", "iso",
    "isp", "its", "jar", "jnlp", "js", "jse", "ksh", "lnk", "mad", "maf", "mag", "mam", "maq", "mar", "mas",
    "mat", "mau", "mav", "maw", "mcf", "mda", "mdb", "mde", "mdt", "mdw", "mdz", "msc", "msh", "msh1", "msh2",
    "mshxml", "msh1xml", "msh2xml", "msi", "msix", "msixbundle", "msp", "mst", "msu", "ocx", "ops", "osd",
    "pcd", "pif", "pkg", "pl", "plg", "prf", "prg", "ps1", "ps1xml", "ps2", "ps2xml", "psc1", "psc2", "psd1",
    "psm1", "py", "pyc", "pyo", "pyw", "rb", "reg", "rpm", "run", "scf", "scr", "sct", "settingcontent-ms",
    "sh", "shb", "shs", "sys", "terminal", "url", "vb", "vbe", "vbp", "vbs", "vhd", "vhdx", "vsmacros", "vsw",
    "webloc", "workflow", "ws", "wsc", "wsf", "wsh", "xbap", "xll", "xnk",
];

/// A name safe to create in any folder on Windows, macOS and Linux: no
/// folders, no reserved device names, no hidden or trailing-dot names and
/// no more than 120 characters, keeping the extension.
pub fn safe_name(name: &str) -> String {
    // Only the last component: "..\\..\\evil.exe" and "a/b.txt" lose their folders.
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut clean: String = last
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            // Bidirectional overrides can disguise "exe.pdf" as "fdp.exe".
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    clean = clean.trim_matches(|c: char| c.is_whitespace() || c == '.').to_owned();
    if clean.is_empty() {
        clean = "attachment".into();
    }
    let (stem, ext) = split(&clean);
    let device = stem.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (device.len() == 4
            && (device.starts_with("COM") || device.starts_with("LPT"))
            && device[3..].chars().all(|c| c.is_ascii_digit() || "¹²³".contains(c)));
    let stem = if reserved { format!("_{stem}") } else { stem.to_owned() };
    let ext: String = ext.chars().take(20).collect();
    let room = if ext.is_empty() { 120 } else { 120usize.saturating_sub(ext.chars().count() + 1) };
    let stem: String = stem.chars().take(room).collect();
    let stem = stem.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    let stem = if stem.is_empty() { "attachment" } else { stem };
    if ext.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}.{ext}")
    }
}

fn split(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}

/// The lowercase extension Windows would use to decide how to open a file.
fn extension(name: &str) -> String {
    let safe = safe_name(name);
    split(&safe).1.to_ascii_lowercase()
}

/// True for files that could run code when opened.
pub fn risky(name: &str) -> bool {
    let ext = extension(name);
    !ext.is_empty() && RISKY.contains(&ext.as_str())
}

/// A content type for an outgoing file, from its extension.
pub fn content_type(name: &str) -> &'static str {
    match extension(name).as_str() {
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "md" => "text/markdown",
        "rtf" => "application/rtf",
        "xml" => "application/xml",
        "json" => "application/json",
        "ics" => "text/calendar",
        "vcf" => "text/vcard",
        "eml" => "message/rfc822",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "tif" | "tiff" => "image/tiff",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "gz" => "application/gzip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        _ => "application/octet-stream",
    }
}

/// The size of a base64 file without decoding it.
pub fn decoded_size(b64: &str) -> u64 {
    let len = b64.trim_end().len() as u64;
    let pad = b64.trim_end().bytes().rev().take_while(|b| *b == b'=').count() as u64;
    (len / 4 * 3 + (len % 4).saturating_sub(1)).saturating_sub(pad.min(2))
}

/// "12 KB", "3.4 MB": how Outlook shows sizes.
pub fn size_label(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} bytes"),
        b if b < 1 << 20 => format!("{} KB", b.div_ceil(1024)),
        b => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
    }
}

/// What the reading pane shows for each stored file: never the bytes.
pub fn summary(files: &Value) -> Value {
    json!(files
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let name = val(a, "/name");
            json!({"name":safe_name(&name),"size":decoded_size(&val(a, "/contentBytes")),
                   "contentType":val(a, "/contentType"),"risky":risky(&name)})
        })
        .collect::<Vec<_>>())
}

/// The total size of a list of base64 files.
pub fn total(files: &[Value]) -> u64 {
    files.iter().map(|a| decoded_size(&val(a, "/contentBytes"))).sum()
}

/// Refuses a message whose files exceed what Bareed sends.
pub fn check_send_size(files: &[Value]) -> Result<()> {
    let total = total(files);
    if total > SEND_LIMIT {
        return Err(format!(
            "Attachments total {}. The limit is {} per message.",
            size_label(total),
            size_label(SEND_LIMIT)
        )
        .into());
    }
    Ok(())
}

/// One stored file, decoded, with the name it is saved under.
pub fn decode(file: &Value) -> Result<(String, Vec<u8>)> {
    let bytes = B64
        .decode(val(file, "/contentBytes").trim())
        .map_err(|_| "This attachment is damaged.")?;
    Ok((safe_name(&val(file, "/name")), bytes))
}

/// Writes a downloaded file. On Windows the file is marked as coming from
/// the internet, so Office and SmartScreen treat it with the same care as a
/// browser download.
pub fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        // Not every file system has alternate streams (FAT, network shares).
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    Ok(())
}

/// Saves a file into a new private folder under the system temp folder and
/// opens it with the default app. Programs and scripts are never launched.
pub fn open(file: &Value) -> Result<PathBuf> {
    let (name, bytes) = decode(file)?;
    if risky(&name) {
        return Err(format!(
            "{name} could run a program on this computer, so Bareed won't open it. Use Save if you trust the sender."
        )
        .into());
    }
    let base = std::env::temp_dir().join("Bareed attachments");
    std::fs::create_dir_all(&base)?;
    // A new folder per open: two files with one name never overwrite each other.
    let folder = tempfile::Builder::new().prefix("open-").tempdir_in(&base)?.keep();
    let path = folder.join(&name);
    write(&path, &bytes)?;
    launch(&path)?;
    Ok(path)
}

/// Opens a file with the system's default app for its type.
pub fn launch(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        use std::os::windows::ffi::OsStrExt;
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide("open".as_ref()).as_ptr(),
                wide(path.as_os_str()).as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result as isize <= 32 {
            return Err("No app on this computer opens this kind of file. Use Save instead.".into());
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::process::{Command, Stdio};
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let mut child = Command::new(opener)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // Reap the opener so it does not linger as a zombie.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

/// Reads files the user picked to attach, refusing any that would take the
/// message past the send limit. `used` is what the message already carries.
pub fn read_picked(paths: &[PathBuf], mut used: u64) -> (Vec<Value>, Vec<String>) {
    let mut files = vec![];
    let mut problems = vec![];
    for path in paths {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = safe_name(&name);
        let size = match std::fs::metadata(path) {
            Ok(m) if m.is_file() => m.len(),
            Ok(_) => {
                problems.push(format!("{name} isn't a file."));
                continue;
            }
            Err(e) => {
                problems.push(format!("Couldn't read {name}: {e}"));
                continue;
            }
        };
        if used + size > SEND_LIMIT {
            problems.push(format!(
                "{name} ({}) would take this message past the {} limit.",
                size_label(size),
                size_label(SEND_LIMIT)
            ));
            continue;
        }
        match std::fs::read(path) {
            Ok(bytes) if bytes.len() as u64 + used <= SEND_LIMIT => {
                used += bytes.len() as u64;
                files.push(json!({"name":name,"contentType":content_type(&name),
                    "contentBytes":B64.encode(&bytes),"size":bytes.len()}));
            }
            Ok(_) => problems.push(format!("{name} grew past the {} limit while attaching.", size_label(SEND_LIMIT))),
            Err(e) => problems.push(format!("Couldn't read {name}: {e}")),
        }
    }
    (files, problems)
}

/// Resolves the attachments of a message being saved or sent from the
/// compose form. `plan` lists the files in order: `{"keep":i}` keeps file i
/// of `base` (the forwarded message's files, or the draft's own), anything
/// else is a new file the user attached.
pub fn resolve(plan: &[Value], base: &[Value]) -> Result<Vec<Value>> {
    let mut out = vec![];
    for entry in plan {
        if let Some(i) = entry.get("keep") {
            let file = i
                .as_u64()
                .and_then(|i| base.get(i as usize))
                .ok_or("An attachment is no longer available. Attach it again.")?;
            out.push(file.clone());
        } else {
            let name = val(entry, "/name");
            let bytes = val(entry, "/contentBytes");
            B64.decode(bytes.trim()).map_err(|_| format!("{} is damaged. Attach it again.", safe_name(&name)))?;
            let kind = val(entry, "/contentType");
            out.push(json!({"name":safe_name(&name),
                "contentType":content_type_or(&kind, &name),
                "contentBytes":bytes}));
        }
    }
    check_send_size(&out)?;
    Ok(out)
}

/// A content type only if it looks like one; otherwise a guess from the name.
pub fn content_type_or<'a>(kind: &'a str, name: &str) -> &'a str {
    let valid = kind.split_once('/').is_some_and(|(a, b)| {
        let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "!#$&-^_.+".contains(c));
        ok(a) && ok(b)
    });
    if valid {
        kind
    } else {
        content_type(name)
    }
}

/// Blocks a thread on a future, such as a native file dialog started on the
/// UI thread. Never call it on the UI thread.
pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::{
        sync::Arc,
        task::{Context, Poll, Wake},
    };
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let mut future = std::pin::pin!(future);
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(v) = future.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_lose_folders_devices_hidden_dots_and_length() {
        assert_eq!(safe_name("..\\..\\Windows\\evil.exe"), "evil.exe");
        assert_eq!(safe_name("/etc/passwd"), "passwd");
        assert_eq!(safe_name("a/b\\c.txt"), "c.txt");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name("...hidden.pdf"), "hidden.pdf");
        assert_eq!(safe_name("report.pdf.  ..."), "report.pdf");
        assert_eq!(safe_name("CON"), "_CON");
        assert_eq!(safe_name("con.txt"), "_con.txt");
        assert_eq!(safe_name("Nul.tar.gz"), "_Nul.tar.gz");
        assert_eq!(safe_name("lpt9.doc"), "_lpt9.doc");
        assert_eq!(safe_name("com1"), "_com1");
        assert_eq!(safe_name("console.txt"), "console.txt", "only exact device names");
        assert_eq!(safe_name("what?<is>:this|\"*.txt"), "what__is__this___.txt");
        assert_eq!(safe_name("tab\there\u{0}.txt"), "tab_here_.txt");
        assert_eq!(safe_name("invoice\u{202e}fdp.exe"), "invoice_fdp.exe");
        for empty in ["", "   ", "...", "/", "C:\\folder\\"] {
            assert_eq!(safe_name(empty), "attachment", "{empty:?}");
        }
        let long = format!("{}.docx", "x".repeat(400));
        let safe = safe_name(&long);
        assert_eq!(safe.chars().count(), 120);
        assert!(safe.ends_with("x.docx"));
        let wide = "é".repeat(300);
        assert_eq!(safe_name(&wide).chars().count(), 120, "counted in characters, not bytes");
    }

    #[test]
    fn programs_and_scripts_are_risky_documents_are_not() {
        for name in ["setup.exe", "RUN.BAT", "x.cmd", "a.com", "screen.scr", "s.ps1", "v.vbs", "w.js", "p.msi",
            "shortcut.lnk", "k.reg", "app.jar", "Thing.app", "install.sh", "invoice.pdf.exe", "evil.exe.",
            "evil.exe   ", "page.hta", "x.hTa", "c:\\temp\\y.wsf"]
        {
            assert!(risky(name), "{name}");
        }
        for name in ["report.pdf", "photo.JPG", "notes.txt", "sheet.xlsx", "archive.zip", "exe", "README", "a.exe.pdf"] {
            assert!(!risky(name), "{name}");
        }
    }

    #[test]
    fn types_sizes_and_plans() {
        assert_eq!(content_type("Report.PDF"), "application/pdf");
        assert_eq!(content_type("x.docx"), "application/vnd.openxmlformats-officedocument.wordprocessingml.document");
        assert_eq!(content_type("unknown.blob"), "application/octet-stream");
        assert_eq!(content_type_or("image/png", "a.bin"), "image/png");
        assert_eq!(content_type_or("bad type\r\nX: y", "a.txt"), "text/plain");
        for data in [&b""[..], b"a", b"ab", b"abc", b"abcd", &[0u8; 1000]] {
            assert_eq!(decoded_size(&B64.encode(data)), data.len() as u64);
        }
        assert_eq!(size_label(10), "10 bytes");
        assert_eq!(size_label(2048), "2 KB");
        assert_eq!(size_label(5 << 20), "5.0 MB");
        let base = [json!({"name":"a.pdf","contentType":"application/pdf","contentBytes":"JVBERi0="})];
        let plan = [json!({"keep":0}), json!({"name":"../n.txt","contentBytes":"aGk="})];
        let out = resolve(&plan, &base).unwrap();
        assert_eq!(out[0], base[0]);
        assert_eq!(out[1], json!({"name":"n.txt","contentType":"text/plain","contentBytes":"aGk="}));
        assert!(resolve(&[json!({"keep":3})], &base).is_err());
        assert!(resolve(&[json!({"name":"x","contentBytes":"!!"})], &[]).is_err());
        let big = B64.encode(vec![0u8; (SEND_LIMIT + 1) as usize]);
        let err = resolve(&[json!({"name":"big.bin","contentBytes":big})], &[]).unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");
    }

    #[test]
    fn picked_files_respect_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.txt");
        std::fs::write(&small, b"hello").unwrap();
        let (files, problems) = read_picked(&[small.clone(), dir.path().join("missing.txt"), dir.path().to_owned()], 0);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["name"], "small.txt");
        assert_eq!(files[0]["contentType"], "text/plain");
        assert_eq!(files[0]["contentBytes"], "aGVsbG8=");
        assert_eq!(problems.len(), 2, "{problems:?}");
        let (files, problems) = read_picked(&[small], SEND_LIMIT - 2);
        assert!(files.is_empty());
        assert!(problems[0].contains("limit"), "{problems:?}");
    }

    #[test]
    fn opening_a_program_is_refused_before_anything_is_written() {
        let err = open(&json!({"name":"invoice.pdf.exe","contentBytes":"TVo="})).unwrap_err();
        assert!(err.to_string().contains("won't open"), "{err}");
        assert!(open(&json!({"name":"x.txt","contentBytes":"%%"})).unwrap_err().to_string().contains("damaged"));
    }
}
