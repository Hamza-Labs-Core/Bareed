//! Files that arrive with mail or go out with it: safe names on disk, file
//! types Bareed is willing to open, size limits, stable file ids, files the
//! user picked to attach and opening with the system's default app. Nothing
//! here runs on the UI thread.
use crate::{store::val, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use std::io::Read;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

/// The most Bareed sends with one message, counting every attachment, like Outlook.com.
pub const SEND_LIMIT: u64 = 25 << 20;

/// Keep the reviewed handle open, so changing the path cannot swap in
/// another file between confirmation and the upload worker.
pub struct Oversize {
    pub file: std::fs::File,
    pub name: String,
    pub size: u64,
}

impl Oversize {
    pub fn open(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() <= SEND_LIMIT { return None; }
        let file = std::fs::File::open(path).ok()?;
        let size = file.metadata().ok()?.len();
        (size > SEND_LIMIT).then(|| Self {
            file, size, name: safe_name(&path.file_name().unwrap_or_default().to_string_lossy()),
        })
    }
}
/// The most files one message carries.
pub const MAX_FILES: usize = 100;
/// The largest single file Bareed downloads from Microsoft Graph.
pub const DOWNLOAD_LIMIT: u64 = 50 << 20;
/// The most Bareed downloads for one message, counting every file.
pub const MESSAGE_DOWNLOAD_LIMIT: u64 = 100 << 20;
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
    "library-ms", "search-ms", "searchconnector-ms", "theme", "themepack", "website",
    "sh", "shb", "shs", "sys", "terminal", "url", "vb", "vbe", "vbp", "vbs", "vhd", "vhdx", "vsmacros", "vsw",
    "webloc", "workflow", "ws", "wsc", "wsf", "wsh", "xbap", "xll", "xnk",
];

/// Files that point somewhere else: shortcuts, library and search files.
/// Windows may read the place they point to as soon as a folder holding one
/// is shown, which can hand the user's sign-in to a stranger's server. The
/// mark of a downloaded file does not stop that, so Bareed never saves one;
/// Outlook blocks them too.
const LEAKY: &[&str] = &[
    "appref-ms", "desktop", "library-ms", "lnk", "scf", "search-ms", "searchconnector-ms", "settingcontent-ms",
    "theme", "themepack", "url", "webloc", "website",
];

/// The only kinds of file Bareed opens: documents, pictures and media that
/// the default apps show without running anything. Files that can carry
/// macros (legacy Office formats such as .doc, .xls and .ppt and their
/// templates, macro-enabled Office files, OpenDocument files), web pages,
/// archives and everything else can only be saved.
const OPENABLE: &[&str] = &[
    "pdf", "txt", "csv", "log", "rtf", "docx", "xlsx", "pptx",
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
            // Bidirectional overrides and marks (including ALM U+061C) can disguise "exe.pdf" as "fdp.exe".
            c if crate::bidi::is_bidi_control(c) => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    loop {
        clean = clean.trim_matches(|c: char| c.is_whitespace() || c == '.').to_owned();
        if clean.is_empty() {
            clean = "attachment".into();
        }
        let (raw_stem, raw_ext) = split(&clean);
        let ext: String = raw_ext.chars().take(20).collect();
        // Cut here, an extension can end in spaces that Windows drops again:
        // "a.lnk" and spaces and more would be written as "a.lnk".
        let trimmed = ext.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        if trimmed.is_empty() && !ext.is_empty() {
            clean = raw_stem.to_owned();
            continue;
        }
        let ext = trimmed;
        let room = if ext.is_empty() { 120 } else { 120usize.saturating_sub(ext.chars().count() + 1) };
        let byte_room = if ext.is_empty() { NAME_BYTES } else { NAME_BYTES.saturating_sub(ext.len() + 1) };
        let mut stem: String = raw_stem.chars().take(room).collect();
        while stem.len() > byte_room {
            stem.pop();
        }
        let stem = stem.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        let stem = if stem.is_empty() { "attachment" } else { stem };
        let stem = if reserved(stem) {
            let mut s = format!("_{stem}");
            if s.chars().count() > room {
                s = s.chars().take(room).collect();
            }
            while s.len() > byte_room {
                s.pop();
            }
            s.trim_end_matches(|c: char| c.is_whitespace() || c == '.').to_owned()
        } else {
            stem.to_owned()
        };
        return if ext.is_empty() {
            stem
        } else {
            format!("{stem}.{ext}")
        };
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
pub(crate) fn extension(name: &str) -> String {
    let safe = safe_name(name);
    split(&safe).1.to_ascii_lowercase()
}

/// True for files that could run code when opened.
pub fn risky(name: &str) -> bool {
    let ext = extension(name);
    !ext.is_empty() && RISKY.contains(&ext.as_str())
}

/// True for files that can act from a folder that is only looked at. A folder's
/// own settings file does it by its name, not its ending.
pub fn leaky(name: &str) -> bool {
    LEAKY.contains(&extension(name).as_str())
        || matches!(safe_name(name).to_ascii_lowercase().as_str(), "desktop.ini" | "autorun.inf")
}

/// Why a file is not saved, if it is one Bareed never saves.
pub fn unsafe_to_save(name: &str) -> Option<String> {
    leaky(name).then(|| {
        crate::i18n::tr1(
            "Bareed won't save {}. A file of this kind can send your Windows sign-in to a stranger as soon as you open its folder.",
            &crate::bidi::isolate_auto(&safe_name(name)),
        )
    })
}

/// What a save adds to its message when the disk could not keep the mark of
/// a downloaded file.
pub fn unmarked_note() -> &'static str {
    crate::i18n::tr("This drive can't mark files as downloaded from the internet, so take care when you open it.")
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
/// name and whole contents, so a different file in that place never
/// matches. Hashing a large file takes a moment: only the reader and worker
/// threads call this.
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
    h.update(bytes.as_bytes());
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
/// Picked files by id. Entries nobody holds any more are dropped in bulk
/// once the map has doubled since the last cleanup, so staging stays cheap.
struct Registry {
    files: HashMap<String, Weak<Picked>>,
    clean_at: usize,
}
static PICKED: Mutex<Option<Registry>> = Mutex::new(None);
const FIRST_CLEANUP: usize = 64;

/// Keeps a picked file's bytes for as long as someone holds the result.
pub fn stage(name: &str, bytes: Vec<u8>) -> Arc<Picked> {
    stage_with_id(&new_id(), name, bytes)
}

/// Registers a picked file under a specific existing `id` (e.g. when Undo restores
/// a previously removed inline picture in compose).
pub fn stage_with_id(id: &str, name: &str, bytes: Vec<u8>) -> Arc<Picked> {
    let file = Arc::new(Picked { id: id.to_owned(), name: safe_name(name), bytes });
    let mut guard = PICKED.lock().unwrap_or_else(|e| e.into_inner());
    let registry = guard.get_or_insert_with(|| Registry { files: HashMap::new(), clean_at: FIRST_CLEANUP });
    if registry.files.len() >= registry.clean_at {
        registry.files.retain(|_, w| w.strong_count() > 0);
        registry.clean_at = (registry.files.len() * 2).max(FIRST_CLEANUP);
    }
    registry.files.insert(file.id.clone(), Arc::downgrade(&file));
    file
}

/// A picked file still held by the compose form or a pending job.
pub fn staged(id: &str) -> Option<Arc<Picked>> {
    let guard = PICKED.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref()?.files.get(id)?.upgrade()
}

/// How many picked files the registry tracks, held or not yet cleaned up.
#[cfg(test)]
fn registry_len() -> usize {
    PICKED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |r| r.files.len())
}

/// Broad attachment category used for icons, badges, and open-format handling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Document,
    Spreadsheet,
    Presentation,
    Drawing,
    Publication,
    Data,
    Mail,
    Calendar,
    Contact,
    Pdf,
    Image,
    Audio,
    Video,
    Archive,
    Other,
}

impl Category {
    /// Stable lowercase tag for UI badges and serialized attachment summaries.
    pub const fn as_str(self) -> &'static str {
        match self {
            Category::Document => "document",
            Category::Spreadsheet => "spreadsheet",
            Category::Presentation => "presentation",
            Category::Drawing => "drawing",
            Category::Publication => "publication",
            Category::Data => "data",
            Category::Mail => "mail",
            Category::Calendar => "calendar",
            Category::Contact => "contact",
            Category::Pdf => "pdf",
            Category::Image => "image",
            Category::Audio => "audio",
            Category::Video => "video",
            Category::Archive => "archive",
            Category::Other => "other",
        }
    }
}

/// Normalizes a MIME media type by stripping parameters (e.g. `; charset=utf-8`).
fn normalized_mime(mime: &str) -> String {
    mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

/// Classifies an attachment from its MIME type (when recognized) or file extension.
pub fn category(name: &str, mime: Option<&str>) -> Category {
    if let Some(raw) = mime {
        match normalized_mime(raw).as_str() {
            "application/pdf" => return Category::Pdf,
            "application/vnd.oasis.opendocument.text"
            | "application/vnd.oasis.opendocument.text-template"
            | "application/vnd.oasis.opendocument.text-flat-xml"
            | "application/msword"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/rtf"
            | "text/markdown"
            | "text/x-markdown"
            | "text/plain" => return Category::Document,
            "application/vnd.oasis.opendocument.spreadsheet"
            | "application/vnd.oasis.opendocument.spreadsheet-template"
            | "application/vnd.oasis.opendocument.spreadsheet-flat-xml"
            | "application/vnd.ms-excel"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "text/csv"
            | "text/tab-separated-values" => return Category::Spreadsheet,
            "application/vnd.oasis.opendocument.presentation"
            | "application/vnd.oasis.opendocument.presentation-template"
            | "application/vnd.oasis.opendocument.presentation-flat-xml"
            | "application/vnd.ms-powerpoint"
            | "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
                return Category::Presentation;
            }
            "application/vnd.oasis.opendocument.graphics"
            | "application/vnd.oasis.opendocument.graphics-template"
            | "application/vnd.oasis.opendocument.graphics-flat-xml"
            | "application/vnd.jgraph.mxfile"
            | "image/svg+xml" => return Category::Drawing,
            "application/epub+zip" => return Category::Publication,
            "application/vnd.adobe.xfdf" | "application/xfdf" | "application/xml" | "application/json" => {
                return Category::Data;
            }
            "application/mbox" | "message/rfc822" | "application/vnd.ms-outlook" => return Category::Mail,
            "text/calendar" | "application/ics" | "text/x-vcalendar" => return Category::Calendar,
            "text/vcard" | "text/x-vcard" => return Category::Contact,
            m if m.starts_with("image/") => return Category::Image,
            m if m.starts_with("audio/") => return Category::Audio,
            m if m.starts_with("video/") => return Category::Video,
            "application/zip" | "application/x-7z-compressed" | "application/gzip" => return Category::Archive,
            _ => {}
        }
    }
    match extension(name).as_str() {
        "pdf" => Category::Pdf,
        "odt" | "ott" | "fodt" | "doc" | "docx" | "docm" | "rtf" | "md" | "markdown" | "txt" | "log" => {
            Category::Document
        }
        "ods" | "ots" | "fods" | "xls" | "xlsx" | "xlsm" | "csv" | "tsv" => Category::Spreadsheet,
        "odp" | "otp" | "fodp" | "ppt" | "pptx" | "pptm" => Category::Presentation,
        "odg" | "otg" | "fodg" | "drawio" | "svg" | "vsdx" => Category::Drawing,
        "epub" => Category::Publication,
        "xfdf" | "xml" | "json" => Category::Data,
        "mbox" | "eml" | "msg" => Category::Mail,
        "ics" => Category::Calendar,
        "vcf" => Category::Contact,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "heic" | "tif" | "tiff" => Category::Image,
        "mp3" | "wav" | "m4a" => Category::Audio,
        "mp4" | "mov" => Category::Video,
        "zip" | "7z" | "gz" => Category::Archive,
        _ => Category::Other,
    }
}

/// True when the attachment belongs to the open-source document, publication,
/// diagram, data, mail, calendar, or contact format ecosystem.
pub fn is_open_document_format(name: &str, mime: Option<&str>) -> bool {
    if let Some(raw) = mime {
        let m = normalized_mime(raw);
        if m.starts_with("application/vnd.oasis.opendocument.")
            || matches!(
                m.as_str(),
                "application/epub+zip"
                    | "application/vnd.jgraph.mxfile"
                    | "image/svg+xml"
                    | "text/markdown"
                    | "text/x-markdown"
                    | "text/csv"
                    | "text/tab-separated-values"
                    | "application/vnd.adobe.xfdf"
                    | "application/xfdf"
                    | "application/mbox"
                    | "message/rfc822"
                    | "text/calendar"
                    | "application/ics"
                    | "text/vcard"
                    | "text/x-vcard"
            )
        {
            return true;
        }
    }
    matches!(
        extension(name).as_str(),
        "odt"
            | "ott"
            | "fodt"
            | "ods"
            | "ots"
            | "fods"
            | "odp"
            | "otp"
            | "fodp"
            | "odg"
            | "otg"
            | "fodg"
            | "epub"
            | "drawio"
            | "svg"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "xfdf"
            | "mbox"
            | "eml"
            | "ics"
            | "vcf"
    )
}

/// A content type for an outgoing file, from its extension.
pub fn content_type(name: &str) -> &'static str {
    match extension(name).as_str() {
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "htm" | "html" => "text/html",
        "md" | "markdown" => "text/markdown",
        "rtf" => "application/rtf",
        "xml" => "application/xml",
        "xfdf" => "application/vnd.adobe.xfdf",
        "json" => "application/json",
        "ics" => "text/calendar",
        "vcf" => "text/vcard",
        "eml" => "message/rfc822",
        "mbox" => "application/mbox",
        "epub" => "application/epub+zip",
        "drawio" => "application/vnd.jgraph.mxfile",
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
        "ott" => "application/vnd.oasis.opendocument.text-template",
        "fodt" => "application/vnd.oasis.opendocument.text-flat-xml",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "ots" => "application/vnd.oasis.opendocument.spreadsheet-template",
        "fods" => "application/vnd.oasis.opendocument.spreadsheet-flat-xml",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "otp" => "application/vnd.oasis.opendocument.presentation-template",
        "fodp" => "application/vnd.oasis.opendocument.presentation-flat-xml",
        "odg" => "application/vnd.oasis.opendocument.graphics",
        "otg" => "application/vnd.oasis.opendocument.graphics-template",
        "fodg" => "application/vnd.oasis.opendocument.graphics-flat-xml",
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
        b if b < 1024 => crate::i18n::tr1("{} bytes", &b),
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
            let mime = val(a, "/contentType");
            let opt_mime = (!mime.is_empty()).then_some(mime.as_str());
            let cat = category(&name, opt_mime);
            json!({
                "id": file_id(a, i),
                "protonSignature": a["protonSignature"],
                "name": safe_name(&name),
                "inline": crate::pictures::inline_id(a).is_some(),
                "size": decoded_size(&val(a, "/contentBytes")),
                "contentType": mime,
                "category": cat.as_str(),
                "openFormat": is_open_document_format(&name, opt_mime),
                "risky": !openable(&name),
            })
        })
        .collect::<Vec<_>>())
}

/// The total size of a list of base64 files.
pub fn total(files: &[Value]) -> u64 {
    files.iter().map(|a| decoded_size(a["contentBytes"].as_str().unwrap_or(""))).sum()
}

/// Refuses a message whose files exceed what Bareed sends.
pub fn check_send_size(files: &[Value]) -> Result<()> {
    check_count(files.len())?;
    check_total(total(files))
}

/// Refuses a message with more files than Bareed sends.
pub fn check_count(count: usize) -> Result<()> {
    if count > MAX_FILES {
        return Err(too_many().into());
    }
    Ok(())
}

/// Why a file was not attached: the message has as many as it can carry.
pub fn too_many() -> String {
    crate::i18n::tr1("A message can carry at most {} attachments.", &MAX_FILES)
}

fn check_total(total: u64) -> Result<()> {
    if total > SEND_LIMIT {
        return Err(crate::i18n::tr2(
            "Attachments total {}. The limit is {} per message.",
            &size_label(total),
            &size_label(SEND_LIMIT),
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
        .map_err(|_| crate::i18n::tr("This attachment is damaged."))?;
    Ok((safe_name(&val(file, "/name")), bytes))
}

/// Writes a file the user saved. On Windows the file is marked as coming
/// from the internet where the disk allows it, so Office and SmartScreen
/// treat it with the same care as a browser download. True if it was
/// marked: not every file system keeps the mark (FAT, network shares), and a
/// saved file is still saved.
pub fn write(path: &Path, bytes: &[u8]) -> Result<bool> {
    if let Some(why) = path.file_name().and_then(|name| unsafe_to_save(&name.to_string_lossy())) {
        return Err(why.into());
    }
    std::fs::write(path, bytes)?;
    Ok(mark_downloaded(path).is_ok())
}

/// Writes a file into a folder the user chose, under its own name. A file
/// already there is never replaced: the new one gets a number, as a browser
/// download does. Gives the file's place, and whether it was marked as
/// downloaded.
pub fn write_new(folder: &Path, name: &str, bytes: &[u8]) -> Result<(PathBuf, bool)> {
    use std::io::Write;
    if let Some(why) = unsafe_to_save(name) {
        return Err(why.into());
    }
    let name = safe_name(name);
    let (stem, ext) = split(&name);
    // Written whole under a name of its own first, in the same folder, so
    // that a crash or a full disk never leaves half a file under the
    // file's name.
    let part = folder.join(format!(".{}.bareed-part", new_id()));
    let mut created = std::fs::OpenOptions::new().write(true).create_new(true).open(&part)?;
    if let Err(e) = created.write_all(bytes).and_then(|()| created.sync_all()) {
        drop(created);
        let _ = std::fs::remove_file(&part);
        return Err(e.into());
    }
    drop(created);
    for copy in 1..1000 {
        let file = match (copy, ext.is_empty()) {
            (1, _) => name.clone(),
            (_, true) => format!("{stem} ({copy})"),
            (_, false) => format!("{stem} ({copy}).{ext}"),
        };
        let path = folder.join(file);
        match place(&part, &path) {
            Ok(()) => {
                let marked = mark_downloaded(&path).is_ok();
                return Ok((path, marked));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                return Err(e.into());
            }
        }
    }
    let _ = std::fs::remove_file(&part);
    Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into())
}

/// Gives the finished file `part` the name `path`, in the same folder,
/// never replacing a file that is already there. `AlreadyExists` if one
/// is, with `part` left for the next name to try.
fn place(part: &Path, path: &Path) -> std::io::Result<()> {
    place_with(part, path, |part, path| std::fs::hard_link(part, path))
}

/// As [`place`], with the call that gives a file a second name: tests put
/// in one that fails, as it does on a disk without second names.
fn place_with(part: &Path, path: &Path, link: impl FnOnce(&Path, &Path) -> std::io::Result<()>) -> std::io::Result<()> {
    // A second name for the same file exists only if nothing has that name.
    match link(part, path) {
        Ok(()) => {
            let _ = std::fs::remove_file(part);
            return Ok(());
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
        // A disk without second names (FAT, some network shares): below.
        Err(_) => {}
    }
    // Take the name with an empty file of our own, then move the finished
    // file onto it: the name never holds half a file.
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(e) = std::fs::rename(part, path) {
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Marks a file as downloaded from the internet: the Mark of the Web on
/// Windows, the quarantine flag on macOS. Linux has no such mark.
pub fn mark_downloaded(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=about:internet\r\n")?;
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
                libc::XATTR_NOFOLLOW,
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

/// Resolve existing links before applying parent components. A missing tail
/// may walk back into an existing directory, where link resolution resumes.
pub fn canonical_path(path: &Path) -> Result<PathBuf> {
    use std::path::Component;
    let abs = std::path::absolute(path)?;
    let resolved = if let Ok(real) = std::fs::canonicalize(&abs) {
        real
    } else {
        let mut base = PathBuf::new();
        for part in abs.components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => { base.pop(); }
                Component::Normal(name) => {
                    base.push(name);
                    match std::fs::canonicalize(&base) {
                        Ok(real) => base = real,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                _ => base.push(part.as_os_str()),
            }
        }
        base
    };
    let clean = strip_windows_verbatim(resolved);
    if !clean.is_absolute() {
        return Err("Expected an absolute file path.".into());
    }
    Ok(clean)
}

#[cfg(windows)]
fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            let unc = format!(r"\\{rest}");
            if unc.len() < 260 {
                return PathBuf::from(unc);
            }
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
                && rest.len() < 260
            {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

#[cfg(not(windows))]
fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    path
}

/// Writes a marked, randomly named copy outside the profile for the default viewer.
pub fn open(file: &Value, root: &Path, account: &str) -> Result<PathBuf> {
    let name = safe_name(&val(file, "/name"));
    if risky(&name) {
        return Err(crate::i18n::tr1(
            "{} could run a program on this computer, so Bareed won't open it. Use Save if you trust the sender.",
            &name,
        )
        .into());
    }
    if !openable(&name) {
        return Err(crate::i18n::tr1(
            "Bareed opens only documents, pictures and media, so it won't open {}. Use Save if you trust the sender.",
            &name,
        )
        .into());
    }
    let (_, bytes) = decode(file)?;
    let path = crate::security::handoff::write(root, account, &extension(&name), &bytes)?;
    launch(&path)?;
    Ok(path)
}

/// Opens a file with the system's default app for its type.
/// Always resolves `path` to an absolute path so leading `-` or URL-like
/// relative names cannot be misread as flags or schemes by the OS opener.
pub fn launch(path: &Path) -> Result<()> {
    let abs = canonical_path(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        // ShellExecuteW can invoke COM shell extensions; initialize COM on this worker thread.
        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe {
                        CoUninitialize();
                    }
                }
            }
        }
        let hr = unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        // S_OK (0) or S_FALSE (1) must be paired with CoUninitialize; RPC_E_CHANGED_MODE must not.
        let _com = ComGuard(hr == 0 || hr == 1);
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide("open".as_ref()).as_ptr(),
                wide(abs.as_os_str()).as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result as isize <= 32 {
            return Err(crate::i18n::tr("No app on this computer opens this kind of file. Use Save instead.").into());
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::process::{Command, Stdio};
        let mut cmd = if cfg!(target_os = "macos") {
            let mut c = Command::new("open");
            c.arg("--");
            c
        } else {
            // xdg-open does not accept `--` on all distros, so the guaranteed
            // leading `/` of the canonicalized absolute path prevents option
            // injection and URL-scheme confusion.
            Command::new("xdg-open")
        };
        let mut child = cmd
            .arg(&abs)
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
/// message past the send limit or past MAX_FILES. `used` is the bytes and
/// `count` the files the message already carries. Each file is read
/// through a bounded reader, so a file that is larger than it claimed (or
/// grows) is never read past the limit.
pub fn read_picked(paths: &[PathBuf], mut used: u64, count: usize) -> (Vec<Arc<Picked>>, Vec<String>) {
    let mut files = vec![];
    let mut problems = vec![];
    for (i, path) in paths.iter().enumerate() {
        if count + files.len() >= MAX_FILES {
            problems.push(crate::i18n::tr2("{} {} not attached.", &too_many(), &(paths.len() - i)));
            break;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = safe_name(&name);
        let safe_name = crate::bidi::isolate_auto(&crate::bidi::strip_bidi_controls(&name));
        let size = match std::fs::metadata(path) {
            Ok(m) if m.is_file() => m.len(),
            Ok(_) => {
                problems.push(crate::i18n::tr1("{} isn't a file.", &safe_name));
                continue;
            }
            Err(e) => {
                problems.push(crate::i18n::tr2("Couldn't read {}: {}", &safe_name, &e));
                continue;
            }
        };
        let allowance = SEND_LIMIT.saturating_sub(used);
        if size > allowance {
            problems.push(crate::i18n::tr_fmt(
                "{} ({}) would take this message past the {} limit.",
                &[&safe_name, &size_label(size), &size_label(SEND_LIMIT)],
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
            Ok(_) => problems.push(crate::i18n::tr2(
                "{} grew past the {} limit while attaching.",
                &safe_name,
                &size_label(SEND_LIMIT),
            )),
            Err(e) => problems.push(crate::i18n::tr2("Couldn't read {}: {}", &safe_name, &e)),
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
    check_count(plan.len())?;
    // By id: each kept file is found at once, whatever the list's length.
    let mut base: HashMap<String, Value> =
        base.into_iter().enumerate().map(|(i, f)| (file_id(&f, i), f)).collect();
    let mut seen = std::collections::HashSet::new();
    let mut total = 0u64;
    let mut out = vec![];
    for entry in plan {
        if let Some(keep) = entry.get("keep") {
            let id = keep.as_str().ok_or(GONE)?;
            if !seen.insert(id.to_owned()) {
                return Err(crate::i18n::tr("Malformed attachment list.").into());
            }
            let (id, mut file) = base.remove_entry(id).ok_or(GONE)?;
            total += decoded_size(file["contentBytes"].as_str().unwrap_or(""));
            check_total(total)?;
            file["fileId"] = json!(id);
            out.push(file);
        } else if let Some(new) = entry.get("new") {
            let id = new.as_str().ok_or(GONE)?;
            if !seen.insert(id.to_owned()) {
                return Err(crate::i18n::tr("Malformed attachment list.").into());
            }
            let picked = staged(id).ok_or(crate::i18n::tr("A file you attached is no longer available. Attach it again."))?;
            total += picked.bytes.len() as u64;
            check_total(total)?;
            out.push(json!({"fileId":picked.id,"name":picked.name,"contentType":content_type(&picked.name),
                "contentBytes":B64.encode(&picked.bytes)}));
        } else {
            return Err(crate::i18n::tr("Malformed attachment list.").into());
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

    fn write_new(folder: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
        super::write_new(folder, name, bytes).map(|(path, _)| path)
    }

    #[test]
    fn files_that_act_from_a_folder_are_never_saved() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["evil.library-ms", "EVIL.URL", "a.scf", "a.lnk", "a.search-ms .", "a.searchconnector-ms",
            "a.settingcontent-ms", "a.appref-ms", "a.desktop", "a.theme", "\u{2067}report.lnk", "report.pdf.lnk",
            "a\u{202E}fdp.url", "..\\a.url", "Desktop.ini", "AUTORUN.INF",
            // The end of a long extension is cut off, and spaces before the cut with it.
            &format!("a.lnk{}x", " ".repeat(17)), &format!("a.lnk{}x", " ".repeat(60)), &format!("a.lnk.{}x", "\u{a0}".repeat(30))]
        {
            assert!(leaky(name), "{name:?}");
            assert!(risky(name) || name == "Desktop.ini", "{name:?}");
            let why = write_new(dir.path(), name, b"x").unwrap_err().to_string();
            assert!(why.contains("won't save"), "{why}");
        }
        for name in ["a.library-ms", "a.url", "a.lnk. ", "desktop.ini"] {
            assert!(write(&dir.path().join(name), b"x").is_err(), "{name:?}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "nothing was written");
        for name in ["report.pdf", "photo.png", "setup.bin", "url", "lnk", "settings.ini", "invite.ics", "desktop.ini.txt"] {
            assert!(!leaky(name), "{name:?}");
            assert!(write_new(dir.path(), name, b"x").is_ok(), "{name:?}");
        }
        // Outlook opens these too.
        assert!(openable("a.rtf") && openable("a.csv"));
    }

    #[test]
    fn names_lose_folders_devices_hidden_dots_and_length() {
        assert_eq!(safe_name("..\\..\\Windows\\evil.exe"), "evil.exe");
        assert_eq!(safe_name("/etc/passwd"), "passwd");
        assert_eq!(safe_name("a/b\\c.txt"), "c.txt");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name("...hidden.pdf"), "hidden.pdf");
        assert_eq!(safe_name("report.pdf.  ..."), "report.pdf");
        assert_eq!(safe_name(&format!("a.lnk{}x", " ".repeat(17))), "a.lnk");
        assert_eq!(safe_name(&format!("con.{}x", " ".repeat(30))), "_con");
        // Truncating and trimming a long stem must not expose a reserved device name.
        assert_eq!(safe_name(&format!("CON{}a.pdf", " ".repeat(120))), "_CON.pdf");
        // Many empty-after-trim trailing extensions stay in O(1) stack space.
        let deep = format!("report{}", format!(".{}x", " ".repeat(25)).repeat(5000));
        assert_eq!(safe_name(&deep), "report");
        assert_eq!(safe_name("a.12345678901234567890xyz"), "a.12345678901234567890");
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
        for name in ["report.pdf", "photo.JPG", "notes.txt", "sheet.xlsx", "deck.pptx", "memo.rtf",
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
        // Formats that can carry macros: saved only.
        for name in ["old.doc", "old.xls", "old.ppt", "t.dot", "t.xlt", "t.pot", "t.dotm", "t.xltm", "t.potm",
            "show.pps", "show.ppsm", "add.xlam", "add.ppam", "letter.odt", "sheet.ods", "deck.odp", "OLD.DOC"]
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
        {
            use crate::i18n::{test_support::ScopedLang, Lang};
            let _ar = ScopedLang::new(Lang::Ar);
            assert_eq!(size_label(10), "10 بايت");
        }
        let _en = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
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
        // Files that differ only in the middle, past what any sample would
        // read, get different ids: the whole file is hashed.
        let mut middle = vec![0u8; 64 << 10];
        let one = json!({"name":"big.bin","contentBytes":B64.encode(&middle)});
        middle[32 << 10] = 1;
        let other = json!({"name":"big.bin","contentBytes":B64.encode(&middle)});
        assert_eq!(one["contentBytes"].as_str().unwrap().len(), other["contentBytes"].as_str().unwrap().len());
        assert_ne!(file_id(&one, 0), file_id(&other, 0));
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
        let (files, problems) = read_picked(&[small.clone(), dir.path().join("missing.txt"), dir.path().to_owned()], 0, 0);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "small.txt");
        assert_eq!(files[0].bytes, b"hello");
        assert!(staged(&files[0].id).is_some(), "held while the form holds it");
        assert_eq!(problems.len(), 2, "{problems:?}");
        let (files, problems) = read_picked(&[small.clone()], SEND_LIMIT - 2, 0);
        assert!(files.is_empty());
        assert!(problems[0].contains("limit"), "{problems:?}");
        // Exactly the allowance fits.
        let (files, _) = read_picked(&[small.clone()], SEND_LIMIT - 5, 0);
        assert_eq!(files.len(), 1);
        // No more than MAX_FILES files: the rest are not even read.
        let (files, problems) = read_picked(&[small.clone(), small.clone(), small], 0, MAX_FILES - 1);
        assert_eq!(files.len(), 1);
        assert_eq!(problems, [format!("{} 2 not attached.", too_many())]);
    }

    #[test]
    fn many_files_stay_cheap_and_within_the_count() {
        // Staged files nobody holds are cleaned up as the registry grows.
        let held: Vec<_> = (0..10).map(|i| stage(&format!("{i}.txt"), vec![])).collect();
        for i in 0..1000 {
            drop(stage(&format!("tmp{i}.txt"), vec![]));
        }
        assert!(registry_len() < 600, "{}", registry_len());
        assert!(held.iter().all(|f| staged(&f.id).is_some_and(|p| Arc::ptr_eq(&p, f))));
        // A plan of 100 files resolves; 101 is refused with a clear message.
        let picked: Vec<_> = (0..=MAX_FILES).map(|i| stage(&format!("{i}.txt"), b"x".to_vec())).collect();
        let plan: Vec<Value> = picked.iter().map(|p| json!({"new":p.id})).collect();
        assert_eq!(resolve(&plan[..MAX_FILES], vec![]).unwrap().len(), MAX_FILES);
        let err = resolve(&plan, vec![]).unwrap_err();
        assert_eq!(err.to_string(), too_many());
        // Files stored without a plan are held to the same count.
        let stored: Vec<Value> = (0..=MAX_FILES).map(|i| json!({"name":format!("{i}.txt"),"contentBytes":"eA=="})).collect();
        assert!(check_send_size(&stored[..MAX_FILES]).is_ok());
        assert_eq!(check_send_size(&stored).unwrap_err().to_string(), too_many());
        // Kept files are found by id, in the plan's order.
        let base: Vec<Value> = (0..MAX_FILES).map(|i| json!({"fileId":format!("f{i}"),"name":"a.txt","contentBytes":"eA=="})).collect();
        let plan: Vec<Value> = (0..MAX_FILES).rev().map(|i| json!({"keep":format!("f{i}")})).collect();
        let out = resolve(&plan, base).unwrap();
        assert_eq!(out[0]["fileId"], format!("f{}", MAX_FILES - 1));
        assert_eq!(out[MAX_FILES - 1]["fileId"], "f0");
    }

    #[test]
    fn opening_a_program_or_unknown_type_is_refused_before_anything_is_written() {
        let root = tempfile::tempdir().unwrap();
        let err = open(&json!({"name":"invoice.pdf.exe","contentBytes":"TVo="}), root.path(), "test").unwrap_err();
        assert!(err.to_string().contains("won't open"), "{err}");
        let err = open(&json!({"name":"bundle.zip","contentBytes":"UEs="}), root.path(), "test").unwrap_err();
        assert!(err.to_string().contains("Use Save"), "{err}");
        assert!(open(&json!({"name":"x.txt","contentBytes":"%%"}), root.path(), "test").unwrap_err().to_string().contains("damaged"));
        assert!(!root.path().join("Opened attachments").exists(), "nothing written");
    }

    #[test]
    fn saved_and_marked_files_carry_the_mark_of_the_web() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        assert!(write(&path, b"%PDF-").unwrap(), "this disk keeps the mark");
        assert_eq!(std::fs::read(&path).unwrap(), b"%PDF-");
        #[cfg(windows)]
        {
            let mut stream = path.as_os_str().to_owned();
            stream.push(":Zone.Identifier");
            assert_eq!(std::fs::read_to_string(stream).unwrap(), "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=about:internet\r\n");
        }
    }

    #[test]
    fn canonical_path_resolves_relative_dash_and_scheme_like_paths() {
        for raw in ["-dash-dir", "http:scheme-like", "nested/new-profile"] {
            let abs = canonical_path(Path::new(raw)).unwrap();
            assert!(abs.is_absolute(), "{raw} -> {}", abs.display());
            let s = abs.to_string_lossy();
            assert!(!s.starts_with('-'), "must not start with dash: {s}");
            assert!(!s.to_ascii_lowercase().starts_with("http:"), "must not look like URL scheme: {s}");
            #[cfg(windows)]
            assert!(!s.starts_with(r"\\?\"), "ordinary Windows drive path should strip verbatim prefix: {s}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn canonical_path_resolves_links_before_parent_even_with_missing_tail() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("real/sub")).unwrap();
        std::os::unix::fs::symlink(root.join("real/sub"), root.join("link")).unwrap();
        let real = std::fs::canonicalize(root.join("real")).unwrap();
        assert_eq!(canonical_path(&root.join("link/..")).unwrap(), real);
        assert_eq!(canonical_path(&root.join("link/../missing")).unwrap(), real.join("missing"));
    }

    #[test]
    fn canonical_path_normalizes_dot_and_parent_in_nonexistent_tail() {
        let dir = tempfile::tempdir().unwrap();
        let base = canonical_path(dir.path()).unwrap();

        let with_parent = dir.path().join(".").join("newdir").join("..").join("profile");
        let resolved = canonical_path(&with_parent).unwrap();
        assert_eq!(
            resolved,
            base.join("profile"),
            "./newdir/../profile must resolve to <base>/profile, not <base>/newdir/profile"
        );

        let nested_parent = dir.path().join("a").join("b").join("..").join("..").join(".").join("c");
        assert_eq!(canonical_path(&nested_parent).unwrap(), base.join("c"));

        // Non-existent intermediate returning to an existing directory.
        let existing = dir.path().join("real");
        std::fs::create_dir(&existing).unwrap();
        let back_to_real = dir.path().join("ghost").join("..").join("real");
        assert_eq!(canonical_path(&back_to_real).unwrap(), base.join("real"));
    }

    #[test]
    fn a_saved_file_never_replaces_one_already_there() {
        let dir = tempfile::tempdir().unwrap();
        let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
        let first = write_new(dir.path(), "report.pdf", b"one").unwrap();
        let second = write_new(dir.path(), "report.pdf", b"two").unwrap();
        let third = write_new(dir.path(), "report.pdf", b"three").unwrap();
        assert_eq!([name(&first), name(&second), name(&third)], ["report.pdf", "report (2).pdf", "report (3).pdf"]);
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        assert_eq!(std::fs::read(&third).unwrap(), b"three");
        // A name with no ending is numbered too.
        write_new(dir.path(), "README", b"a").unwrap();
        assert_eq!(name(&write_new(dir.path(), "README", b"b").unwrap()), "README (2)");
        // Folders in a name are dropped: the file lands in the folder chosen.
        let safe = write_new(dir.path(), "..\\..\\evil.txt", b"x").unwrap();
        assert_eq!((safe.parent().unwrap(), name(&safe).as_str()), (dir.path(), "evil.txt"));
        let safe = write_new(dir.path(), "../../evil.txt", b"x").unwrap();
        assert_eq!((safe.parent().unwrap(), name(&safe).as_str()), (dir.path(), "evil (2).txt"));
        // A folder that is not there: an error, and nothing made on the way.
        let missing = dir.path().join("missing");
        assert!(write_new(&missing, "a.txt", b"x").is_err());
        assert!(!missing.exists());
        // Nothing but the saved files is left: no half-written copies.
        let mut left: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|entry| name(&entry.unwrap().path())).collect();
        left.sort();
        assert_eq!(left, ["README", "README (2)", "evil (2).txt", "evil.txt", "report (2).pdf", "report (3).pdf", "report.pdf"]);
    }

    #[test]
    fn a_disk_without_second_names_still_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let no_links = |_: &Path, _: &Path| -> std::io::Result<()> { Err(std::io::ErrorKind::Unsupported.into()) };
        let (part, path) = (dir.path().join(".x.bareed-part"), dir.path().join("report.pdf"));
        // A free name: taken with an empty file, then the whole file moved onto it.
        std::fs::write(&part, b"ours").unwrap();
        place_with(&part, &path, no_links).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"ours");
        assert!(!part.exists());
        // A taken name: the file there is untouched and ours waits for the next name.
        std::fs::write(&part, b"second").unwrap();
        assert_eq!(place_with(&part, &path, no_links).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"ours");
        assert_eq!(std::fs::read(&part).unwrap(), b"second");
        // The finished file is gone before it could be moved: the name is given back.
        let missing = dir.path().join(".gone.bareed-part");
        let free = dir.path().join("other.pdf");
        assert!(place_with(&missing, &free, no_links).is_err());
        assert!(!free.exists());
        // Only what was saved is in the folder.
        let mut left: Vec<String> =
            std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, [".x.bareed-part", "report.pdf"]);
    }

    #[test]
    fn a_finished_file_takes_its_name_whole_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let (part, path) = (dir.path().join(".x.bareed-part"), dir.path().join("report.pdf"));
        // The name is taken: the file there is untouched, and the finished
        // one is kept for the next name.
        std::fs::write(&path, b"theirs").unwrap();
        std::fs::write(&part, b"ours").unwrap();
        assert_eq!(place(&part, &path).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
        assert_eq!(std::fs::read(&part).unwrap(), b"ours");
        // A free name: the whole file is under it, and only under it.
        let free = dir.path().join("report (2).pdf");
        place(&part, &free).unwrap();
        assert_eq!(std::fs::read(&free).unwrap(), b"ours");
        assert!(!part.exists());
        // Saving is one whole write under a name of its own, then a move:
        // the file's own name is never opened for writing.
        // Read with one kind of line ending: a Windows checkout has the other.
        let source = include_str!("attachments.rs").replace("\r\n", "\n");
        let start = source.find("pub fn write_new(").unwrap();
        let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
        assert!(body.contains(".bareed-part") && body.contains("sync_all") && body.contains("place(&part, &path)"));
        assert_eq!(body.matches("create_new(true).open(&part)").count(), 1);
        assert!(!body.contains(".open(&path)"));
    }

    #[test]
    fn open_document_and_open_source_mime_and_categories() {
        let cases = [
            ("doc.odt", "application/vnd.oasis.opendocument.text", Category::Document),
            ("tpl.ott", "application/vnd.oasis.opendocument.text-template", Category::Document),
            ("flat.fodt", "application/vnd.oasis.opendocument.text-flat-xml", Category::Document),
            ("sheet.ods", "application/vnd.oasis.opendocument.spreadsheet", Category::Spreadsheet),
            ("tpl.ots", "application/vnd.oasis.opendocument.spreadsheet-template", Category::Spreadsheet),
            ("flat.fods", "application/vnd.oasis.opendocument.spreadsheet-flat-xml", Category::Spreadsheet),
            ("deck.odp", "application/vnd.oasis.opendocument.presentation", Category::Presentation),
            ("tpl.otp", "application/vnd.oasis.opendocument.presentation-template", Category::Presentation),
            ("flat.fodp", "application/vnd.oasis.opendocument.presentation-flat-xml", Category::Presentation),
            ("draw.odg", "application/vnd.oasis.opendocument.graphics", Category::Drawing),
            ("tpl.otg", "application/vnd.oasis.opendocument.graphics-template", Category::Drawing),
            ("flat.fodg", "application/vnd.oasis.opendocument.graphics-flat-xml", Category::Drawing),
            ("book.epub", "application/epub+zip", Category::Publication),
            ("flow.drawio", "application/vnd.jgraph.mxfile", Category::Drawing),
            ("icon.svg", "image/svg+xml", Category::Drawing),
            ("notes.md", "text/markdown", Category::Document),
            ("notes.markdown", "text/markdown", Category::Document),
            ("table.csv", "text/csv", Category::Spreadsheet),
            ("table.tsv", "text/tab-separated-values", Category::Spreadsheet),
            ("form.xfdf", "application/vnd.adobe.xfdf", Category::Data),
            ("archive.mbox", "application/mbox", Category::Mail),
            ("mail.eml", "message/rfc822", Category::Mail),
            ("event.ics", "text/calendar", Category::Calendar),
            ("card.vcf", "text/vcard", Category::Contact),
        ];
        for (name, expected_mime, expected_cat) in cases {
            assert_eq!(content_type(name), expected_mime, "{name}");
            assert_eq!(category(name, None), expected_cat, "ext category for {name}");
            assert_eq!(category("unnamed.bin", Some(expected_mime)), expected_cat, "mime category for {expected_mime}");
            assert!(is_open_document_format(name, None), "open format ext: {name}");
            assert!(is_open_document_format("unnamed.bin", Some(expected_mime)), "open format mime: {expected_mime}");
        }
        // Alternate XFDF MIME type recognized too.
        assert_eq!(category("unnamed.bin", Some("application/xfdf")), Category::Data);
        assert!(is_open_document_format("unnamed.bin", Some("application/xfdf; charset=utf-8")));
        assert!(!is_open_document_format("program.exe", Some("application/octet-stream")));
        // Macro-capable OpenDocument formats remain save-only for external OS launchers.
        for name in ["a.odt", "a.ott", "a.fodt", "a.ods", "a.odp", "a.odg", "a.epub", "a.drawio", "a.mbox"] {
            assert!(!openable(name), "{name}");
        }
    }
}
