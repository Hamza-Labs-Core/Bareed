//! Files that arrive with mail or go out with it: safe names on disk, file
//! types Bareed is willing to open, size limits, stable file ids, files the
//! user picked to attach and opening with the system's default app. Nothing
//! here runs on the UI thread.
use crate::{store::val, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

/// The most Bareed sends with one message, counting every attachment, like Outlook.com.
pub const SEND_LIMIT: u64 = 25 << 20;
/// The largest single file Bareed downloads from Microsoft Graph.
pub const DOWNLOAD_LIMIT: u64 = 50 << 20;
/// The most Bareed downloads for one message, counting every file.
pub const MESSAGE_DOWNLOAD_LIMIT: u64 = 100 << 20;
/// Opened copies older than this are removed before the next file opens.
const OPENED_LIFETIME: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
/// At most this many old opened copies are looked at per open.
const SWEEP_BATCH: usize = 256;
/// The longest file name Bareed writes, in UTF-8 bytes (file systems count bytes).
const NAME_BYTES: usize = 200;

/// Extensions Windows, macOS or Linux may run as a program or script when
/// opened. Only used to explain why Open is refused.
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

/// The only kinds of file Bareed opens: documents, pictures and media that
/// the default apps show without running anything. Macro-enabled Office
/// files, web pages, archives and everything else can only be saved.
const OPENABLE: &[&str] = &[
    "pdf", "txt", "csv", "log", "rtf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp",
    "png", "jpg", "jpeg", "gif", "bmp", "webp", "heic", "tif", "tiff", "mp3", "mp4", "wav", "m4a",
];

/// A name safe to create in any folder on Windows, macOS and Linux: no
/// folders, no reserved device names, no hidden or trailing-dot names and
/// no more than 120 characters or 200 UTF-8 bytes, keeping the extension.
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
    let stem = if reserved(stem) { format!("_{stem}") } else { stem.to_owned() };
    let ext: String = ext.chars().take(20).collect();
    let room = if ext.is_empty() { 120 } else { 120usize.saturating_sub(ext.chars().count() + 1) };
    let byte_room = if ext.is_empty() { NAME_BYTES } else { NAME_BYTES.saturating_sub(ext.len() + 1) };
    let mut stem: String = stem.chars().take(room).collect();
    while stem.len() > byte_room {
        stem.pop();
    }
    let stem = stem.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    let stem = if stem.is_empty() { "attachment" } else { stem };
    if ext.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}.{ext}")
    }
}

/// Windows device names, which open the device instead of a file even with
/// an extension: CON, NUL, COM1, LPT² and so on.
fn reserved(stem: &str) -> bool {
    let device = stem.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let chars: Vec<char> = device.chars().collect();
    matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (chars.len() == 4
            && (device.starts_with("COM") || device.starts_with("LPT"))
            && (chars[3].is_ascii_digit() || "¹²³".contains(chars[3])))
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

/// True for the passive kinds of file Bareed opens; everything else can only be saved.
pub fn openable(name: &str) -> bool {
    OPENABLE.contains(&extension(name).as_str())
}

/// A new random id for a file.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// The stable id of file `index` of a stored list. Files saved since ids
/// were added carry their own; older records get one from the file's place,
/// name and contents, so a different file in that place never matches.
pub fn file_id(file: &Value, index: usize) -> String {
    let id = val(file, "/fileId");
    if !id.is_empty() {
        return id;
    }
    use sha2::{Digest, Sha256};
    let bytes = file["contentBytes"].as_str().unwrap_or("");
    let mut h = Sha256::new();
    h.update(val(file, "/name").as_bytes());
    h.update([0]);
    h.update((bytes.len() as u64).to_le_bytes());
    // The ends of the file are enough to tell files apart without hashing megabytes.
    let raw = bytes.as_bytes();
    h.update(&raw[..raw.len().min(4096)]);
    h.update(&raw[raw.len().saturating_sub(4096)..]);
    let digest = h.finalize();
    let hex: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
    format!("legacy-{index}-{hex}")
}

/// Gives every file of a list that has none its stable id, so the id stays
/// the same once stored.
pub fn ensure_ids(files: &mut [Value]) {
    for (i, f) in files.iter_mut().enumerate() {
        if val(f, "/fileId").is_empty() && f.is_object() {
            f["fileId"] = json!(file_id(f, i));
        }
    }
}

/// A file the user picked to attach. Its bytes stay here, off the UI
/// thread; the compose form and a pending save or send hold the `Arc`, and
/// the job that stores the message finds it by id.
pub struct Picked {
    pub id: String,
    pub name: String,
    pub bytes: Vec<u8>,
}
static PICKED: Mutex<Vec<Weak<Picked>>> = Mutex::new(Vec::new());

/// Keeps a picked file's bytes for as long as someone holds the result.
pub fn stage(name: &str, bytes: Vec<u8>) -> Arc<Picked> {
    let file = Arc::new(Picked { id: new_id(), name: safe_name(name), bytes });
    let mut list = PICKED.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|w| w.strong_count() > 0);
    list.push(Arc::downgrade(&file));
    file
}

/// A picked file still held by the compose form or a pending job.
pub fn staged(id: &str) -> Option<Arc<Picked>> {
    let list = PICKED.lock().unwrap_or_else(|e| e.into_inner());
    list.iter().filter_map(Weak::upgrade).find(|p| p.id == id)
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
        .enumerate()
        .map(|(i, a)| {
            let name = val(a, "/name");
            json!({"id":file_id(a, i),"name":safe_name(&name),"size":decoded_size(&val(a, "/contentBytes")),
                   "contentType":val(a, "/contentType"),"risky":!openable(&name)})
        })
        .collect::<Vec<_>>())
}

/// The total size of a list of base64 files.
pub fn total(files: &[Value]) -> u64 {
    files.iter().map(|a| decoded_size(a["contentBytes"].as_str().unwrap_or(""))).sum()
}

/// Refuses a message whose files exceed what Bareed sends.
pub fn check_send_size(files: &[Value]) -> Result<()> {
    check_total(total(files))
}

fn check_total(total: u64) -> Result<()> {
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

/// The file of a stored list with this id.
pub fn find<'a>(files: &'a Value, id: &str) -> Option<&'a Value> {
    files.as_array()?.iter().enumerate().find(|(i, f)| file_id(f, *i) == id).map(|(_, f)| f)
}

/// One stored file, decoded, with the name it is saved under.
pub fn decode(file: &Value) -> Result<(String, Vec<u8>)> {
    let bytes = B64
        .decode(val(file, "/contentBytes").trim())
        .map_err(|_| "This attachment is damaged.")?;
    Ok((safe_name(&val(file, "/name")), bytes))
}

/// Writes a file the user saved. On Windows the file is marked as coming
/// from the internet where the disk allows it, so Office and SmartScreen
/// treat it with the same care as a browser download.
pub fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes)?;
    // Not every file system keeps the mark (FAT, network shares); a saved file is still saved.
    let _ = mark_downloaded(path);
    Ok(())
}

/// Marks a file as downloaded from the internet: the Mark of the Web on
/// Windows, the quarantine flag on macOS. Linux has no such mark.
pub fn mark_downloaded(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n")?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let value = format!("0081;{seconds:x};Bareed;");
        let result = unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = path;
    Ok(())
}

/// The folder for opened copies under `root`: created private to this
/// user (0700 on Unix), refused if it is a link or belongs to anyone else.
pub fn opened_folder(root: &Path) -> Result<PathBuf> {
    let base = root.join("Opened attachments");
    std::fs::create_dir_all(root)?;
    match std::fs::symlink_metadata(&base) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => private_dir(&base)?,
        Err(e) => return Err(e.into()),
    }
    let meta = std::fs::symlink_metadata(&base)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("The folder for opened attachments isn't a plain folder. Use Save instead.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err("The folder for opened attachments belongs to someone else. Use Save instead.".into());
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(base)
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Removes opened copies older than `age`, looking at no more than
/// `SWEEP_BATCH` entries so an open never waits on a large cleanup.
pub fn sweep(base: &Path, age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(base) else { return };
    let now = std::time::SystemTime::now();
    for entry in entries.take(SWEEP_BATCH).flatten() {
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
        let old = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|d| d >= age);
        if !old {
            continue;
        }
        let _ = if meta.is_dir() && !meta.file_type().is_symlink() {
            std::fs::remove_dir_all(entry.path())
        } else {
            std::fs::remove_file(entry.path())
        };
    }
}

/// Saves a file into a new private folder under `root` and opens it with
/// the default app. Only documents, pictures and media are opened, and
/// only once marked as downloaded; anything else can be saved instead.
pub fn open(file: &Value, root: &Path) -> Result<PathBuf> {
    let name = safe_name(&val(file, "/name"));
    if risky(&name) {
        return Err(format!(
            "{name} could run a program on this computer, so Bareed won't open it. Use Save if you trust the sender."
        )
        .into());
    }
    if !openable(&name) {
        return Err(format!(
            "Bareed opens only documents, pictures and media, so it won't open {name}. Use Save if you trust the sender."
        )
        .into());
    }
    let (_, bytes) = decode(file)?;
    let base = opened_folder(root)?;
    sweep(&base, OPENED_LIFETIME);
    // A new folder per open: two files with one name never overwrite each other.
    let folder = base.join(new_id());
    private_dir(&folder)?;
    let path = folder.join(&name);
    private_file(&path, &bytes)?;
    if mark_downloaded(&path).is_err() {
        let _ = std::fs::remove_dir_all(&folder);
        return Err(format!(
            "Bareed couldn't mark {name} as downloaded from the internet, so it won't open it. Use Save instead."
        )
        .into());
    }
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
/// Each file is read through a bounded reader, so a file that is larger
/// than it claimed (or grows) is never read past the limit.
pub fn read_picked(paths: &[PathBuf], mut used: u64) -> (Vec<Arc<Picked>>, Vec<String>) {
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
        let allowance = SEND_LIMIT.saturating_sub(used);
        if size > allowance {
            problems.push(format!(
                "{name} ({}) would take this message past the {} limit.",
                size_label(size),
                size_label(SEND_LIMIT)
            ));
            continue;
        }
        let mut bytes = Vec::with_capacity(size as usize);
        let read = std::fs::File::open(path).and_then(|f| f.take(allowance + 1).read_to_end(&mut bytes));
        match read {
            Ok(_) if bytes.len() as u64 <= allowance => {
                used += bytes.len() as u64;
                files.push(stage(&name, bytes));
            }
            Ok(_) => problems.push(format!("{name} grew past the {} limit while attaching.", size_label(SEND_LIMIT))),
            Err(e) => problems.push(format!("Couldn't read {name}: {e}")),
        }
    }
    (files, problems)
}

/// Resolves the attachments of a message being saved or sent from the
/// compose form. `plan` lists the files in order by id: `{"keep":id}` keeps
/// the file of `base` (the forwarded message's files, or the draft's own)
/// with that id, `{"new":id}` is a file the user picked, held by
/// [`stage`]. A plan naming any file that is not there is refused whole, so
/// a stale form never sends or saves a different file than it shows.
/// The base64 for new files is made here, on the worker thread.
pub fn resolve(plan: &[Value], base: Vec<Value>) -> Result<Vec<Value>> {
    const GONE: &str = "An attachment is no longer available. Close the message and attach it again.";
    let mut base: Vec<Option<(String, Value)>> =
        base.into_iter().enumerate().map(|(i, f)| Some((file_id(&f, i), f))).collect();
    let mut seen = std::collections::HashSet::new();
    let mut total = 0u64;
    let mut out = vec![];
    for entry in plan {
        if let Some(keep) = entry.get("keep") {
            let id = keep.as_str().ok_or(GONE)?;
            if !seen.insert(id.to_owned()) {
                return Err("Malformed attachment list.".into());
            }
            let (id, mut file) = base
                .iter_mut()
                .find(|slot| slot.as_ref().is_some_and(|(i, _)| i == id))
                .and_then(Option::take)
                .ok_or(GONE)?;
            total += decoded_size(file["contentBytes"].as_str().unwrap_or(""));
            check_total(total)?;
            file["fileId"] = json!(id);
            out.push(file);
        } else if let Some(new) = entry.get("new") {
            let id = new.as_str().ok_or(GONE)?;
            if !seen.insert(id.to_owned()) {
                return Err("Malformed attachment list.".into());
            }
            let picked = staged(id).ok_or("A file you attached is no longer available. Attach it again.")?;
            total += picked.bytes.len() as u64;
            check_total(total)?;
            out.push(json!({"fileId":picked.id,"name":picked.name,"contentType":content_type(&picked.name),
                "contentBytes":B64.encode(&picked.bytes)}));
        } else {
            return Err("Malformed attachment list.".into());
        }
    }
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
        // Superscript digits are device numbers too, though they take two bytes each.
        assert_eq!(safe_name("COM¹"), "_COM¹");
        assert_eq!(safe_name("com².txt"), "_com².txt");
        assert_eq!(safe_name("LPT³.pdf"), "_LPT³.pdf");
        assert_eq!(safe_name("lpt¹"), "_lpt¹");
        assert_eq!(safe_name("COM¹0.txt"), "COM¹0.txt", "five characters is not a device");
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
        // Two-byte characters: the byte limit binds before the character limit.
        let wide = safe_name(&"é".repeat(300));
        assert!(wide.len() <= 200 && wide.chars().count() == 100, "{} bytes", wide.len());
        // Four-byte characters keep the extension and never split a character.
        let emoji = safe_name(&format!("{}.pdf", "😀".repeat(100)));
        assert!(emoji.len() <= 200, "{} bytes", emoji.len());
        assert!(emoji.ends_with("😀.pdf"), "{emoji}");
        assert_eq!(emoji.chars().count(), 49 + 4);
    }

    #[test]
    fn only_passive_documents_pictures_and_media_open() {
        for name in ["setup.exe", "RUN.BAT", "x.cmd", "a.com", "screen.scr", "s.ps1", "v.vbs", "w.js", "p.msi",
            "shortcut.lnk", "k.reg", "app.jar", "Thing.app", "install.sh", "invoice.pdf.exe", "evil.exe.",
            "evil.exe   ", "page.hta", "x.hTa", "c:\\temp\\y.wsf"]
        {
            assert!(risky(name), "{name}");
            assert!(!openable(name), "{name}");
        }
        for name in ["report.pdf", "photo.JPG", "notes.txt", "sheet.xlsx", "deck.pptx", "letter.odt", "memo.rtf",
            "song.mp3", "clip.mp4", "data.csv", "a.exe.pdf", "scan.TIFF", "voice.m4a"]
        {
            assert!(openable(name), "{name}");
            assert!(!risky(name), "{name}");
        }
        // Not programs, but not passive either: saved, never opened.
        for name in ["archive.zip", "page.html", "image.svg", "macro.docm", "book.xlsm", "README", "exe", "x.eml",
            "invite.ics", "unknown.blob"]
        {
            assert!(!openable(name), "{name}");
        }
        let list = summary(&json!([{"name":"archive.zip","contentBytes":"aGk="},{"name":"a.pdf","contentBytes":"aGk="}]));
        assert_eq!(list[0]["risky"], true, "only Save is offered for a zip");
        assert_eq!(list[1]["risky"], false);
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
        let base = vec![json!({"fileId":"f1","name":"a.pdf","contentType":"application/pdf","contentBytes":"JVBERi0="})];
        let picked = stage("../n.txt", b"hi".to_vec());
        let plan = [json!({"keep":"f1"}), json!({"new":picked.id})];
        let out = resolve(&plan, base.clone()).unwrap();
        assert_eq!(out[0], base[0]);
        assert_eq!(out[1], json!({"fileId":picked.id,"name":"n.txt","contentType":"text/plain","contentBytes":"aGk="}));
        // Ids, not places: an index, an unknown id or a repeated id is refused.
        assert!(resolve(&[json!({"keep":0})], base.clone()).is_err());
        assert!(resolve(&[json!({"keep":"other"})], base.clone()).is_err());
        assert!(resolve(&[json!({"keep":"f1"}), json!({"keep":"f1"})], base.clone()).is_err());
        assert!(resolve(&[json!({"name":"x","contentBytes":"aGk="})], vec![]).is_err(), "bytes never ride in the plan");
        // A picked file nobody holds any more is gone.
        let gone = stage("gone.txt", b"x".to_vec());
        let gone_id = gone.id.clone();
        drop(gone);
        let err = resolve(&[json!({"new":gone_id})], vec![]).unwrap_err();
        assert!(err.to_string().contains("Attach it again"), "{err}");
        let big = stage("big.bin", vec![0u8; (SEND_LIMIT + 1) as usize]);
        let err = resolve(&[json!({"new":big.id})], vec![]).unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");
    }

    #[test]
    fn stored_files_without_ids_get_stable_ones_that_change_with_the_file() {
        let a = json!({"name":"a.pdf","contentBytes":"JVBERi0="});
        let b = json!({"name":"b.pdf","contentBytes":"JVBERi0="});
        assert_eq!(file_id(&a, 0), file_id(&a.clone(), 0), "the same file keeps its id");
        assert_ne!(file_id(&a, 0), file_id(&b, 0), "another file in that place does not match");
        assert_ne!(file_id(&a, 0), file_id(&a, 1), "two copies of one file stay apart");
        let mut files = vec![a.clone(), json!({"fileId":"mine","name":"c.txt","contentBytes":""})];
        ensure_ids(&mut files);
        assert_eq!(files[0]["fileId"], json!(file_id(&a, 0)));
        assert_eq!(files[1]["fileId"], "mine");
        let list = json!(files);
        assert_eq!(find(&list, "mine").unwrap()["name"], "c.txt");
        assert!(find(&list, "nope").is_none());
        // The summary the form plans with names the same ids the job resolves.
        let shown = summary(&json!([a.clone()]));
        assert_eq!(resolve(&[json!({"keep":shown[0]["id"]})], vec![a.clone()]).unwrap()[0]["name"], "a.pdf");
    }

    #[test]
    fn picked_files_respect_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.txt");
        std::fs::write(&small, b"hello").unwrap();
        let (files, problems) = read_picked(&[small.clone(), dir.path().join("missing.txt"), dir.path().to_owned()], 0);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "small.txt");
        assert_eq!(files[0].bytes, b"hello");
        assert!(staged(&files[0].id).is_some(), "held while the form holds it");
        assert_eq!(problems.len(), 2, "{problems:?}");
        let (files, problems) = read_picked(&[small.clone()], SEND_LIMIT - 2);
        assert!(files.is_empty());
        assert!(problems[0].contains("limit"), "{problems:?}");
        // Exactly the allowance fits.
        let (files, _) = read_picked(&[small], SEND_LIMIT - 5);
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn opening_a_program_or_unknown_type_is_refused_before_anything_is_written() {
        let root = tempfile::tempdir().unwrap();
        let err = open(&json!({"name":"invoice.pdf.exe","contentBytes":"TVo="}), root.path()).unwrap_err();
        assert!(err.to_string().contains("won't open"), "{err}");
        let err = open(&json!({"name":"bundle.zip","contentBytes":"UEs="}), root.path()).unwrap_err();
        assert!(err.to_string().contains("Use Save"), "{err}");
        assert!(open(&json!({"name":"x.txt","contentBytes":"%%"}), root.path()).unwrap_err().to_string().contains("damaged"));
        assert!(!root.path().join("Opened attachments").exists(), "nothing written");
    }

    #[test]
    fn opened_copies_live_in_a_private_folder_that_is_swept() {
        let root = tempfile::tempdir().unwrap();
        let base = opened_folder(root.path()).unwrap();
        assert_eq!(base, root.path().join("Opened attachments"));
        assert_eq!(opened_folder(root.path()).unwrap(), base, "an existing folder is reused");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&base).unwrap().permissions().mode() & 0o777, 0o700);
            // A folder someone loosened is made private again.
            std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
            opened_folder(root.path()).unwrap();
            assert_eq!(std::fs::metadata(&base).unwrap().permissions().mode() & 0o777, 0o700);
            let folder = base.join("f");
            private_dir(&folder).unwrap();
            private_file(&folder.join("a.txt"), b"x").unwrap();
            assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(folder.join("a.txt")).unwrap().permissions().mode() & 0o777, 0o600);
            // A link planted where the folder goes is refused.
            let other = tempfile::tempdir().unwrap();
            let planted = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(other.path(), planted.path().join("Opened attachments")).unwrap();
            assert!(opened_folder(planted.path()).is_err());
        }
        // A file where the folder goes is refused too.
        let blocked = tempfile::tempdir().unwrap();
        std::fs::write(blocked.path().join("Opened attachments"), b"x").unwrap();
        assert!(opened_folder(blocked.path()).is_err());
        // Copies opened more than a day ago go; recent ones stay.
        let old = base.join("old");
        private_dir(&old).unwrap();
        std::fs::write(old.join("a.pdf"), b"x").unwrap();
        let recent = base.join("recent");
        private_dir(&recent).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        sweep(&base, std::time::Duration::from_secs(3600));
        assert!(old.exists() && recent.exists());
        sweep(&base, std::time::Duration::from_millis(10));
        assert!(!old.exists() && !recent.exists());
        assert!(base.exists());
    }

    #[test]
    fn saved_and_marked_files_carry_the_mark_of_the_web() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        write(&path, b"%PDF-").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"%PDF-");
        #[cfg(windows)]
        {
            let mut stream = path.as_os_str().to_owned();
            stream.push(":Zone.Identifier");
            assert!(std::fs::read_to_string(stream).unwrap().contains("ZoneId=3"));
        }
    }
}
