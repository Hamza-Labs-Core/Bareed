//! Untrusted shell requests. Never log a URI, path, message or recipient.
use crate::{viewers, Result};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    path::Path,
};

const LIMIT: usize = 64 * 1024;

pub fn is_link(s: &str) -> bool {
    s.get(..7).is_some_and(|v| v.eq_ignore_ascii_case("mailto:"))
}

fn decode(s: &str, body: bool) -> Option<String> {
    for (i, _) in s.match_indices('%') {
        if !s.as_bytes().get(i + 1..i + 3)?.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
    }
    let v = percent_encoding::percent_decode_str(s).decode_utf8().ok()?;
    if v.chars()
        .any(|c| c.is_control() && !(body && matches!(c, '\r' | '\n' | '\t')))
        || crate::bidi::strip_bidi_controls(&v) != v
    {
        return None;
    }
    Some(v.replace("\r\n", "\n").replace('\r', "\n"))
}

pub fn parse(s: &str) -> Option<Value> {
    if !is_link(s) || s.len() > LIMIT || s.contains('#') || s.chars().any(char::is_control) {
        return None;
    }
    let (path, query) = s[7..].split_once('?').unwrap_or((&s[7..], ""));
    if path.starts_with("//") {
        return None;
    }
    let mut draft = json!({"to":"","cc":"","bcc":"","subject":"","body":""});
    let mut seen = std::collections::HashSet::new();
    let mut count = 0;
    for (key, value) in std::iter::once(("to", path)).chain(
        query
            .split('&')
            .filter(|v| !v.is_empty())
            .map(|v| v.split_once('=').unwrap_or((v, ""))),
    ) {
        let key = decode(key, false)?.to_ascii_lowercase();
        let value = decode(value, key == "body")?;
        match key.as_str() {
            "to" | "cc" | "bcc" => {
                if value.is_empty() {
                    continue;
                }
                let mut list = draft[&key].as_str()?.to_owned();
                for item in value.split(',').map(str::trim) {
                    count += 1;
                    if count > 100
                        || item.contains([';', '<', '>', '(', ')'])
                        || !crate::compose_recipients::is_valid_recipient_entry(item)
                    {
                        return None;
                    }
                    if !list.is_empty() {
                        list.push_str("; ")
                    }
                    list.push_str(item);
                }
                draft[&key] = json!(list);
            }
            "subject" | "body" => {
                if !seen.insert(key.clone()) {
                    return None;
                }
                draft[&key] = json!(value);
            }
            _ => {} // No arbitrary headers, attachment paths or send commands.
        }
    }
    Some(draft)
}

pub fn read(path: &Path) -> Result<Vec<u8>> {
    if !path.is_file()
        || !matches!(
            crate::attachments::extension(&path.to_string_lossy()).as_str(),
            "eml" | "msg"
        )
    {
        return Err(crate::i18n::tr("Invalid mail file").into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(viewers::MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > viewers::MAX_BYTES {
        return Err(crate::i18n::tr("Mail file too large").into());
    }
    Ok(bytes)
}

// The private profile contains only the endpoint and two random challenges.
// A stale port must prove it is our listener before receiving any user data.
pub struct Inbox {
    _lock: std::fs::File,
    pub requests: std::sync::mpsc::Receiver<String>,
}
pub fn connect(root: &Path, custom: bool, target: Option<&str>) -> Result<Option<Inbox>> {
    use std::{
        fs,
        net::{Ipv4Addr, TcpListener, TcpStream},
        time::Duration,
    };
    if !custom {
        crate::security::checked(root.parent().ok_or(crate::i18n::tr("Missing profile"))?)?;
    }
    crate::security::profile(root, custom)?;
    let dir = crate::security::checked(root)?;
    crate::security::plain(&dir.join("mail-instance"), false)?;
    crate::security::plain(&dir.join("mail-endpoint"), false)?;
    let path = dir.join("mail-endpoint");
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("mail-instance"))?;
    let timeout = Some(Duration::from_secs(2));
    if lock.try_lock().is_err() {
        let Some(target) = target else { return Ok(None) };
        let (port, client, server): (u16, String, String) = serde_json::from_slice(&fs::read(path)?)?;
        let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(2))?;
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        stream.write_all(client.as_bytes())?;
        let mut reply = [0; 36];
        stream.read_exact(&mut reply)?;
        if reply != server.as_bytes() {
            return Err(crate::i18n::tr("Mail handoff unavailable").into());
        }
        stream.write_all(&(target.len() as u32).to_be_bytes())?;
        stream.write_all(target.as_bytes())?;
        let mut ack = [0];
        stream.read_exact(&mut ack)?;
        if ack != [1] {
            return Err(crate::i18n::tr("Mail handoff unavailable").into());
        }
        return Ok(None);
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let client = uuid::Uuid::new_v4().to_string();
    let server = uuid::Uuid::new_v4().to_string();
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, &(listener.local_addr()?.port(), &client, &server))?;
    tmp.persist(path)?;
    let (tx, requests) = std::sync::mpsc::sync_channel(16);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut receive = || -> Result<()> {
                stream.set_read_timeout(timeout)?;
                stream.set_write_timeout(timeout)?;
                let mut proof = [0; 36];
                stream.read_exact(&mut proof)?;
                if proof != client.as_bytes() {
                    return Ok(());
                }
                stream.write_all(server.as_bytes())?;
                let mut len = [0; 4];
                stream.read_exact(&mut len)?;
                let n = u32::from_be_bytes(len) as usize;
                if n > LIMIT {
                    return Ok(());
                }
                let mut data = vec![0; n];
                stream.read_exact(&mut data)?;
                if tx.try_send(String::from_utf8(data)?).is_ok() {
                    stream.write_all(&[1])?
                }
                Ok(())
            };
            let _ = receive();
        }
    });
    Ok(Some(Inbox { _lock: lock, requests }))
}

// MSG property entries are fixed-width. Variable-size values live in sibling streams.
struct Properties<'a> {
    file: &'a mut cfb::CompoundFile<std::io::Cursor<Vec<u8>>>,
    dir: String,
    table: Vec<u8>,
}
impl Properties<'_> {
    fn fixed(&mut self, tag: u32, value: u64) {
        self.table.extend(tag.to_le_bytes());
        self.table.extend(6u32.to_le_bytes());
        self.table.extend(value.to_le_bytes());
    }
    fn stream(&mut self, tag: u32, data: &[u8]) -> Result<()> {
        self.fixed(tag, data.len() as u64 + if tag as u16 == 31 { 2 } else { 0 });
        self.file
            .create_stream(format!("{}/__substg1.0_{tag:08X}", self.dir))?
            .write_all(data)?;
        Ok(())
    }
    fn text(&mut self, id: u32, value: &str) -> Result<()> {
        self.stream(
            id << 16 | 31,
            &value.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>(),
        )
    }
    fn finish(self) -> Result<()> {
        self.file
            .create_stream(format!("{}/__properties_version1.0", self.dir))?
            .write_all(&self.table)?;
        Ok(())
    }
}
fn outlook(m: &mail_parser::Message<'_>) -> Result<Vec<u8>> {
    use mail_parser::MimeHeaders;
    use viewers::text::people;
    let mut file = cfb::CompoundFile::create(std::io::Cursor::new(Vec::new()))?;
    file.set_storage_clsid("/", uuid::Uuid::from_u128(0x00020d0b_0000_0000_c000_000000000046))?;
    let mut recipients = 0u32;
    for (kind, list) in [(1, m.to()), (2, m.cc()), (3, m.bcc())] {
        for addr in list.into_iter().flat_map(|l| l.iter()) {
            let Some(email) = addr.address() else { continue };
            if recipients >= 1000 {
                return Err(crate::i18n::tr("Too many recipients").into());
            }
            let dir = format!("/__recip_version1.0_#{recipients:08X}");
            file.create_storage(&dir)?;
            let mut p = Properties {
                file: &mut file,
                dir,
                table: vec![0; 8],
            };
            p.fixed(0x30000003, recipients.into());
            p.fixed(0x0c150003, kind);
            p.text(0x3001, addr.name().unwrap_or(email))?;
            p.text(0x3002, "SMTP")?;
            p.text(0x3003, email)?;
            p.text(0x39fe, email)?;
            p.finish()?;
            recipients += 1;
        }
    }
    let mut files = 0u32;
    for part in m.attachments() {
        if files >= 200 {
            return Err(crate::i18n::tr("Too many files").into());
        }
        let dir = format!("/__attach_version1.0_#{files:08X}");
        file.create_storage(&dir)?;
        let mut p = Properties {
            file: &mut file,
            dir,
            table: vec![0; 8],
        };
        p.fixed(0x0e210003, files.into());
        p.fixed(0x37050003, 1);
        p.fixed(0x370b0003, u32::MAX.into());
        p.text(0x3707, part.attachment_name().unwrap_or("attachment"))?;
        p.stream(0x37010102, part.contents())?;
        p.finish()?;
        files += 1;
    }
    let mut table = vec![0; 8];
    for count in [recipients, files, recipients, files, 0, 0] {
        table.extend(count.to_le_bytes())
    }
    let mut p = Properties {
        file: &mut file,
        dir: String::new(),
        table,
    };
    p.text(0x001a, "IPM.Note")?;
    p.fixed(0x0e070003, if files > 0 { 17 } else { 1 });
    p.text(0x0037, m.subject().unwrap_or_default())?;
    p.text(0x1000, &m.body_text(0).unwrap_or_default())?;
    if let Some(from) = m.from().and_then(|l| l.iter().next()) {
        p.text(0x0c1a, from.name().or_else(|| from.address()).unwrap_or_default())?;
        p.text(0x0c1e, "SMTP")?;
        p.text(0x0c1f, from.address().unwrap_or_default())?;
    }
    if let Some(date) = m.date() {
        p.fixed(
            0x00390040,
            ((date.to_timestamp() + 11644473600).max(0) as u64).saturating_mul(10000000),
        )
    }
    p.text(0x0e04, &people(m.to()))?;
    p.text(0x0e03, &people(m.cc()))?;
    p.text(0x0e02, &people(m.bcc()))?;
    p.finish()?;
    file.flush()?;
    Ok(file.into_inner().into_inner())
}

pub fn convert(raw: &[u8], extension: &str) -> Result<Vec<u8>> {
    use mail_parser::MimeHeaders;
    use viewers::text::people;
    if raw.len() as u64 > viewers::MAX_BYTES {
        return Err(crate::i18n::tr("Message too large").into());
    }
    if extension == "pdf" {
        let (pages, partial) =
            viewers::print_pictures(viewers::Kind::Text, "message.eml", raw.to_vec()).map_err(|e| e.message())?;
        if partial || pages.is_empty() {
            return Err(crate::i18n::tr("Incomplete print").into());
        }
        let mut pdf = crate::spool::Pdf::new(Vec::new())?;
        for frame in pages {
            pdf.page(
                frame.width,
                frame.height,
                &crate::spool::jpeg(&frame).ok_or(crate::i18n::tr("Cannot encode page"))?,
            )?;
        }
        return Ok(pdf.finish()?);
    }
    let m = mail_parser::MessageParser::default()
        .parse(raw)
        .ok_or(crate::i18n::tr("Invalid message"))?;
    if extension == "msg" {
        return outlook(&m);
    }
    let mut text = String::new();
    for (name, value) in [
        (crate::i18n::tr("From"), people(m.from())),
        (crate::i18n::tr("To"), people(m.to())),
        (crate::i18n::tr("Cc"), people(m.cc())),
        (
            crate::i18n::tr("Date"),
            m.date().map(|d| d.to_rfc822()).unwrap_or_default(),
        ),
        (crate::i18n::tr("Subject"), m.subject().unwrap_or_default().to_string()),
        (
            crate::i18n::tr("Attachments"),
            m.attachments()
                .filter_map(|a| a.attachment_name())
                .collect::<Vec<_>>()
                .join(", "),
        ),
    ] {
        if !value.is_empty() {
            text.push_str(&format!("{name}: {value}\n"))
        }
    }
    text.push('\n');
    text.push_str(&m.body_text(0).unwrap_or_default());
    match extension{
        "txt"=>Ok(text.into_bytes()),
        "html"=>Ok(format!("<!doctype html><meta charset=utf-8><pre dir=auto style=\"white-space:pre-wrap;unicode-bidi:plaintext\">{}</pre>",crate::print::escape_html(&text)).into_bytes()),
        _=>Err(crate::i18n::tr("Invalid format").into())
    }
}

#[cfg(windows)]
pub fn drag(paths: &[std::path::PathBuf]) -> Result<()> {
    use std::{
        os::windows::ffi::OsStrExt,
        ptr::{null, null_mut},
    };
    use windows_sys::{
        core::GUID,
        Win32::{
            System::{
                Com::CoTaskMemFree,
                Ole::{OleInitialize, OleUninitialize, DROPEFFECT_COPY},
            },
            UI::Shell::{Common::ITEMIDLIST, ILFindLastID, SHCreateDataObject, SHDoDragDrop, SHParseDisplayName},
        },
    };
    struct Items(Vec<*mut ITEMIDLIST>);
    impl Drop for Items {
        fn drop(&mut self) {
            // SAFETY: each successful parse returned one owned task allocation.
            unsafe {
                for p in self.0.drain(..) {
                    CoTaskMemFree(p.cast())
                }
                OleUninitialize()
            }
        }
    }
    let parent = paths
        .first()
        .and_then(|p| p.parent())
        .ok_or(crate::i18n::tr("No message"))?;
    // SAFETY: all shell calls are on the UI apartment. Keep the PIDLs alive through
    // the modal drag and release the one IDataObject reference before leaving it.
    unsafe {
        if OleInitialize(null()) < 0 {
            return Err(crate::i18n::tr("OLE unavailable").into());
        }
        let mut items = Items(Vec::new());
        for path in std::iter::once(parent).chain(paths.iter().map(|p| p.as_path())) {
            let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut pidl = null_mut();
            if SHParseDisplayName(name.as_ptr(), null_mut(), &mut pidl, 0, null_mut()) < 0 {
                return Err(crate::i18n::tr("Unknown shell item").into());
            }
            items.0.push(pidl);
        }
        let children: Vec<_> = items.0[1..].iter().map(|p| ILFindLastID(*p).cast_const()).collect();
        let iid = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);
        let mut data = null_mut();
        if SHCreateDataObject(
            items.0[0],
            children.len() as u32,
            children.as_ptr(),
            null_mut(),
            &iid,
            &mut data,
        ) < 0
        {
            return Err(crate::i18n::tr("Cannot drag message").into());
        }
        let mut effect = 0;
        let result = SHDoDragDrop(null_mut(), data, null_mut(), DROPEFFECT_COPY, &mut effect);
        type Release = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
        let vtable = *(data as *const *const Release);
        (*vtable.add(2))(data);
        if result < 0 {
            return Err(crate::i18n::tr("Drag failed").into());
        }
    }
    Ok(())
}

#[cfg(windows)]
pub fn register() -> Result<()> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe()?;
    let program = Path::new(&std::env::var_os("SystemRoot").ok_or(crate::i18n::tr("Missing system directory"))?)
        .join("System32/reg.exe");
    let set = |key: &str, name: &str, value: &str| -> Result<()> {
        let mut cmd = std::process::Command::new(&program);
        cmd.creation_flags(0x08000000)
            .args(["add", &format!(r"HKCU\Software\{key}")]);
        if name.is_empty() {
            cmd.arg("/ve");
        } else {
            cmd.args(["/v", name]);
        }
        if !cmd.args(["/d", value, "/f"]).output()?.status.success() {
            return Err(crate::i18n::tr("Registration failed").into());
        }
        Ok(())
    };
    let command = format!("\"{}\" --open-mail \"%1\"", exe.display());
    for (id, label) in [("Bareed.Message", "Bareed"), ("Bareed.Mailto", "URL:Bareed")] {
        set(&format!(r"Classes\{id}"), "", label)?;
        set(&format!(r"Classes\{id}\shell\open\command"), "", &command)?;
    }
    set(r"Classes\Bareed.Mailto", "URL Protocol", "")?;
    set(r"Bareed\Capabilities", "ApplicationName", "Bareed")?;
    set(r"Bareed\Capabilities", "ApplicationDescription", "Bareed")?;
    set(r"Bareed\Capabilities\URLAssociations", "mailto", "Bareed.Mailto")?;
    for ext in [".eml", ".msg"] {
        set(r"Bareed\Capabilities\FileAssociations", ext, "Bareed.Message")?;
    }
    set("RegisteredApplications", "Bareed", r"Software\Bareed\Capabilities")
}

#[cfg(target_os = "linux")]
pub fn register() -> Result<()> {
    use std::{env, fs, path::PathBuf};
    let data = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or(crate::i18n::tr("No data directory"))?;
    let apps = data.join("applications");
    fs::create_dir_all(&apps)?;
    let exe = env::current_exe()?;
    let exe = exe.to_str().ok_or(crate::i18n::tr("Invalid executable"))?;
    if exe.contains(['\n', '\r', '"', '\x60', '$', '\\', '%']) {
        return Err(crate::i18n::tr("Unsupported path").into());
    }
    // Use separate URL and file field codes. Never write mimeapps.list.
    for (name, types, code) in [
        ("link", "x-scheme-handler/mailto;", "%u"),
        ("message", "message/rfc822;application/vnd.ms-outlook;", "%f"),
    ] {
        let path = apps.join(format!("dev.hamzalabs.bareed.{name}.desktop"));
        let entry=format!("[Desktop Entry]\nType=Application\nName=Bareed\nNoDisplay=true\nExec=\"{exe}\" --open-mail {code}\nMimeType={types}\n");
        if fs::read_to_string(&path).is_ok_and(|s| s == entry) {
            continue;
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&apps)?;
        tmp.write_all(entry.as_bytes())?;
        tmp.persist(path)?;
    }
    let _ = std::process::Command::new("update-desktop-database")
        .arg(&apps)
        .output();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const MIME:&[u8]=b"From: Pat <p@example.org>\r\nTo: a@example.org\r\nCc: c@example.org\r\nSubject: <script>hello</script>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=abc\r\n\r\n--abc\r\nContent-Type: text/plain\r\n\r\nHello\r\n--abc\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=test.bin\r\n\r\nAAEC/w==\r\n--abc--\r\n";
    #[test]
    fn second_launch_delivers_only_to_the_same_profile() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = connect(dir.path(), true, None).unwrap().unwrap();
        let target = "mailto:private@example.org?subject=secret";
        assert!(connect(dir.path(), true, Some(target)).unwrap().is_none());
        assert_eq!(
            inbox.requests.recv_timeout(std::time::Duration::from_secs(3)).unwrap(),
            target
        );
        let endpoint = std::fs::read_to_string(dir.path().join("mail-endpoint")).unwrap();
        assert!(!endpoint.contains("private") && !endpoint.contains("secret"));
    }

    #[test]
    fn safe_link_fields() {
        let d=parse("MAILTO:a+tag@example.org,b@example.org?to=c%40example.org&cc=d@example.org&bcc=e@example.org&subject=%D9%85%26%3D&body=a%0D%0Ab+%2526&attach=file:///x&send=true").unwrap();
        assert_eq!(
            d,
            json!({"to":"a+tag@example.org; b@example.org; c@example.org","cc":"d@example.org","bcc":"e@example.org","subject":"\u{645}&=","body":"a\nb+%26"})
        );
        assert!(parse("mailto:?subject=hello").is_some());
    }
    #[test]
    fn reject_ambiguous_or_unsafe_links() {
        for s in [
            "https://example.org",
            "mailto://a@example.org",
            "mailto:a@example.org%0abcc:x@example.org",
            "mailto:?subject=x%0d%0aBcc:y",
            "mailto:?subject=x&Subject=y",
            "mailto:?body=%ff",
            "mailto:?cc=%",
            "mailto:?body=%00",
            "mailto:?subject=%E2%80%AE",
            "mailto:bad",
            "mailto:a@example.org#x",
        ] {
            assert!(parse(s).is_none(), "{s}")
        }
        assert!(parse(&format!("mailto:?body={}", "x".repeat(LIMIT))).is_none());
    }
    #[test]
    fn export_headers_and_binary_attachment() {
        let bytes = convert(MIME, "msg").unwrap();
        let m = viewers::msg::read(&bytes).unwrap();
        assert_eq!(m.subject, "<script>hello</script>");
        assert_eq!(m.address, "p@example.org");
        assert_eq!(m.to, "a@example.org");
        assert_eq!(m.cc, "c@example.org");
        assert!(m.body.contains("Hello"));
        assert_eq!(m.files, ["test.bin"]);
        let mut file = cfb::CompoundFile::open(std::io::Cursor::new(bytes)).unwrap();
        let mut data = vec![];
        file.open_stream("/__attach_version1.0_#00000000/__substg1.0_37010102")
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, [0, 1, 2, 255]);
        let html = String::from_utf8(convert(MIME, "html").unwrap()).unwrap();
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(String::from_utf8(convert(MIME, "txt").unwrap())
            .unwrap()
            .contains("test.bin"));
        assert!(convert(MIME, "exe").is_err());
    }
    #[test]
    fn import_preserves_source_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("message.EML");
        std::fs::write(&path, MIME).unwrap();
        let root = dir.path().join("profile");
        let store = crate::store::Store::open(&root).unwrap();
        store.save_config("a",&json!({"id":"a","provider":"imap","email":"me@example.org","folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]})).unwrap();
        crate::jobs::import_mail(&store, "a", "Inbox", &path).unwrap();
        drop(store);
        let store = crate::store::Store::open(&root).unwrap();
        let ids = store.folder_message_ids("a", "Inbox").unwrap();
        assert_eq!(ids.len(), 1);
        let record = store.record("a", "Mail", &ids[0]).unwrap();
        assert_eq!(record["attachments"][0]["name"], "test.bin");
        use base64::Engine as _;
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(record["importedSource"].as_str().unwrap())
                .unwrap(),
            MIME
        );
    }

    #[test]
    fn markdown_export_sanitizes_headers_strips_bidi_and_formats_single_and_thread() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = crate::diagnostics::RedactedFileSubscriber::for_profile(tmp.path()).unwrap();
        let raw = concat!(
            "From: Alice \u{202E}Spoof <canary.alice@example.test>\r\n",
            "To: Bob <canary.bob@example.test>\r\n",
            "Subject: Canary Plan\u{202E}2026\r\n",
            "Date: Sun, 20 Dec 2026 09:00:00 +0000\r\n",
            "Message-ID: <canary-msg-1@example.test>\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<h1>مرحبا\u{202E}</h1><p>See <a href=\"https://example.test/doc\">docs</a> and <a href=\"javascript:steal()\">trap</a>.</p><script>evil()</script>"
        );
        let md = tracing::subscriber::with_default(sub, || {
            let single = String::from_utf8(convert(raw.as_bytes(), "md").unwrap()).unwrap();
            let thread = export_thread_markdown(&[
                json!({
                    "id": "m2",
                    "subject": "Re: Canary Thread\u{202E}",
                    "receivedDateTime": "2026-12-20T10:00:00Z",
                    "from": {"emailAddress": {"name": "Bob", "address": "canary.bob@example.test"}},
                    "toRecipients": [{"emailAddress": {"name": "Alice", "address": "canary.alice@example.test"}}],
                    "body": {"contentType": "text", "content": "Second reply\u{202E} line"}
                }),
                json!({
                    "id": "m1",
                    "subject": "Canary Thread\u{202E}",
                    "receivedDateTime": "2026-12-20T09:00:00Z",
                    "from": {"emailAddress": {"name": "Alice\u{202E}", "address": "canary.alice@example.test"}},
                    "toRecipients": [{"emailAddress": {"name": "Bob", "address": "canary.bob@example.test"}}],
                    "body": {"contentType": "html", "content": "<p>First <b>message</b></p><script>bad()</script>"}
                }),
            ])
            .unwrap();
            (single, thread)
        });
        assert!(md.0.starts_with("---\n"), "{}", md.0);
        assert!(!md.0.chars().any(crate::bidi::is_bidi_control));
        assert!(md.0.contains("Canary Plan2026"), "{}", md.0);
        assert!(md.0.contains("مرحبا"), "{}", md.0);
        assert!(md.0.contains("[docs](https://example.test/doc)"), "{}", md.0);
        assert!(!md.0.contains("javascript:") && !md.0.contains("evil()"), "{}", md.0);

        // Thread is ordered chronologically (m1 before m2) with zero RLO controls or scripts.
        assert!(!md.1.chars().any(crate::bidi::is_bidi_control));
        let first_pos = md.1.find("First **message**").expect("first message body");
        let second_pos = md.1.find("Second reply line").expect("second message body");
        assert!(first_pos < second_pos, "thread must be chronological");
        assert!(!md.1.contains("bad()"));

        let log = std::fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap();
        assert!(log.contains("event=export.markdown"), "{log}");
        for leaked in ["canary.alice@example.test", "canary.bob@example.test", "Canary Plan", "Canary Thread"] {
            assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
        }
    }

    #[test]
    fn mbox_single_export_escapes_from_lines_and_normalizes_cr() {
        let raw = b"From: Pat <p@example.test>\r\nTo: a@example.test\r\nDate: Sun, 20 Dec 2026 09:00:00 +0000\r\nSubject: Injection test\r\n\r\nLine 1\r\nFrom fake@attacker\r\n>From nested\r\nLone\rFrom cr-injected\r\n";
        let mbox = convert(raw, "mbox").unwrap();
        let text = String::from_utf8(mbox.clone()).unwrap();
        assert!(text.starts_with("From MAILER-DAEMON "), "{text}");
        assert!(text.contains("\n>From fake@attacker"), "{text}");
        assert!(text.contains("\n>>From nested"), "{text}");
        assert!(text.contains("\n>From cr-injected"), "{text}");
        let decoded = crate::archive::decode_mbox_bytes(&mbox, "Inbox").unwrap();
        assert_eq!(decoded.len(), 1);
    }
}
