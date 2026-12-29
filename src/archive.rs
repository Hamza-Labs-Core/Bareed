//! Copy-only mailbox interchange. Preview and confirmation bind to the same
//! logical contents. A new file is published only after rereading every item.
use crate::{
    Result,
    i18n::tr,
    provider::mime,
    store::{Store, val},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    path::Path,
};

mod pst;
#[cfg(test)]
mod tests;

const LIMIT: usize = 256 << 20;
const MAX_MBOX_MESSAGES: usize = 50_000;
const BAD: &str = "Unsupported, incomplete, or damaged archive.";
const CHANGED: &str = "The archive or mailbox changed. Preview again.";
const MISSING: &str = "Download all attachments before exporting.";
const LARGE: &str = "Choose a smaller archive or folder (up to 256 MB).";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
struct File {
    name: String,
    kind: String,
    #[serde(skip)]
    bytes: Vec<u8>,
}
#[derive(Clone, Default, Debug, serde::Serialize)]
struct Mail {
    folder: String,
    subject: String,
    from: String,
    to: String,
    body: String,
    html: String,
    mid: String,
    date: i64,
    files: Vec<File>,
    #[serde(skip)]
    raw: Vec<u8>,
}
fn clean(s: &str) -> String {
    s.replace(['\r', '\n', '\0'], " ")
}
impl Mail {
    fn from_record(folder: String, v: &Value) -> Result<Self> {
        let mut files = vec![];
        if v["attachmentsSkipped"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            return Err(tr(MISSING).into());
        }
        for f in v["attachments"].as_array().into_iter().flatten() {
            let data = f["contentBytes"].as_str().ok_or(tr(MISSING))?;
            files.push(File {
                name: clean(&val(f, "/name")),
                kind: val(f, "/contentType"),
                bytes: B64.decode(data)?,
            });
        }
        if v["hasAttachments"] == true && files.is_empty() {
            return Err(tr(MISSING).into());
        }
        let mut html = val(v, "/html");
        let mut body = val(v, "/body/content");
        if val(v, "/body/contentType").eq_ignore_ascii_case("html") {
            html = body;
            body = crate::rich::plain(&html);
        }
        let to = v["toRecipients"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| val(a, "/emailAddress/address"))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(Self {
            folder,
            subject: clean(&val(v, "/subject")),
            from: clean(&val(v, "/from/emailAddress/address")),
            to: clean(&to),
            body,
            html,
            mid: clean(val(v, "/internetMessageId").trim_matches(['<', '>'])),
            files,
            date: DateTime::parse_from_rfc3339(&val(v, "/receivedDateTime"))
                .map_or(0, |d| d.timestamp()),
            raw: vec![],
        })
    }
    fn mime(&self) -> Result<Vec<u8>> {
        use mail_builder::{MessageBuilder, headers::address::Address, mime::MimePart};
        let mut builder = MessageBuilder::new()
            .from(Address::new_address(None::<String>, self.from.clone()))
            .subject(self.subject.clone())
            .date(self.date);
        if !self.mid.is_empty() {
            builder = builder.message_id(self.mid.clone());
        }
        if !self.to.is_empty() {
            builder = builder.to(mime::recipients(&self.to)?);
        }
        let mut body = MimePart::new("text/plain", self.body.clone());
        if !self.html.is_empty() {
            body = MimePart::new(
                "multipart/alternative",
                vec![body, MimePart::new("text/html", self.html.clone())],
            );
        }
        if !self.files.is_empty() {
            let mut parts = vec![body];
            for f in &self.files {
                let kind = crate::attachments::content_type_or(&f.kind, &f.name).to_owned();
                parts.push(MimePart::new(kind, f.bytes.clone()).attachment(f.name.clone()));
            }
            body = MimePart::new("multipart/mixed", parts);
        }
        Ok(builder.body(body).write_to_vec()?)
    }
    fn record(&self) -> Result<Value> {
        let date = DateTime::<Utc>::from_timestamp(self.date, 0)
            .ok_or(tr(BAD))?
            .fixed_offset();
        let raw = if self.raw.is_empty() {
            self.mime()?
        } else {
            self.raw.clone()
        };
        let mut v = mime::read(&raw, date);
        if v["attachmentsSkipped"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            return Err(tr(BAD).into());
        }
        let decoded = Self::from_record(self.folder.clone(), &v)?;
        if self.files.len() != decoded.files.len()
            || self
                .files
                .iter()
                .zip(&decoded.files)
                .any(|(before, after)| before.bytes != after.bytes)
        {
            return Err(tr(BAD).into());
        }
        v["folder"] = json!(self.folder);
        v["size"] = json!(raw.len());
        v["isRead"] = json!(true);
        Ok(v)
    }
}

fn counts(mail: &[Mail]) -> (usize, usize) {
    (
        mail.len(),
        mail.iter()
            .map(|m| &m.folder)
            .collect::<BTreeSet<_>>()
            .len(),
    )
}
fn verify(before: &[Mail], after: &[Mail]) -> Result<()> {
    let normalize = |s: &str| {
        s.replace("\r\n", "\n")
            .replace('\r', "\n")
            .trim_end_matches('\n')
            .to_owned()
    };
    if counts(before) != counts(after)
        || before.iter().zip(after).any(|(a, b)| {
            a.folder != b.folder
                || a.subject != b.subject
                || a.date != b.date
                || (!a.mid.is_empty() && a.mid != b.mid)
                || !a.from.eq_ignore_ascii_case(&b.from)
                || !a.to.eq_ignore_ascii_case(&b.to)
                || a.files != b.files
                || normalize(&a.body) != normalize(&b.body)
                || normalize(&a.html) != normalize(&b.html)
        })
    {
        return Err(tr(BAD).into());
    }
    Ok(())
}
fn normalize_bare_cr(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\r' && raw.get(i + 1) != Some(&b'\n') {
            out.push(b'\n');
            i += 1;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    out
}

fn encode(items: &[Mail], format: &str) -> Result<Vec<u8>> {
    if matches!(format, "pst" | "ansi") {
        return pst::write(items, format == "pst");
    }
    let mut out = vec![];
    for m in items {
        let at = DateTime::<Utc>::from_timestamp(m.date, 0).ok_or(tr(BAD))?;
        writeln!(out, "From MAILER-DAEMON {}", at.format("%a %b %e %T %Y"))?;
        writeln!(
            out,
            "X-Bareed-Folder: {}\r",
            B64.encode(m.folder.as_bytes())
        )?;
        let normalized = normalize_bare_cr(&m.mime()?);
        for line in normalized.split_inclusive(|b| *b == b'\n') {
            if from_line(line) {
                out.push(b'>')
            }
            out.extend_from_slice(line);
        }
        if !out.ends_with(b"\n") {
            out.push(b'\n')
        }
        out.push(b'\n');
        if out.len() > LIMIT {
            return Err(tr(LARGE).into());
        }
    }
    Ok(out)
}
fn from_line(line: &[u8]) -> bool {
    let start = line.iter().take_while(|&&b| b == b'>').count();
    line[start..].starts_with(b"From ")
}
fn message(raw: Vec<u8>, folder: &str) -> Result<Mail> {
    let parsed = mail_parser::MessageParser::default()
        .parse(&raw)
        .ok_or(tr(BAD))?;
    let date = parsed.date().map_or(0, |d| d.to_timestamp());
    let fallback = parsed
        .header_raw("X-Gmail-Labels")
        .and_then(|l| l.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(folder);
    let folder = parsed
        .header_raw("X-Bareed-Folder")
        .and_then(|s| B64.decode(s.trim()).ok())
        .and_then(|v| String::from_utf8(v).ok())
        .unwrap_or_else(|| fallback.to_owned());
    if folder.is_empty() || folder.len() > 2048 || folder.contains('\0') {
        return Err(tr(BAD).into());
    }
    let record = mime::read(
        &raw,
        DateTime::<Utc>::from_timestamp(date, 0)
            .ok_or(tr(BAD))?
            .fixed_offset(),
    );
    let mut m = Mail::from_record(folder, &record)?;
    // Use MIME's actual alternatives for verification, before reader sanitization.
    if parsed.text_body_count() > 0 {
        m.body = parsed.body_text(0).unwrap_or_default().into_owned();
    }
    if parsed
        .html_part(0)
        .is_some_and(|p| matches!(p.body, mail_parser::PartType::Html(_)))
    {
        m.html = parsed.body_html(0).unwrap_or_default().into_owned();
    }
    m.raw = raw;
    Ok(m)
}
fn decode(bytes: &[u8], folder: &str) -> Result<Vec<Mail>> {
    if bytes.starts_with(b"!BDN") {
        return pst::read(bytes);
    }
    if !bytes.starts_with(b"From ") {
        return Err(tr(BAD).into());
    }
    let mut out = vec![];
    let mut raw = vec![];
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"From ") {
            if !raw.is_empty() {
                if out.len() >= MAX_MBOX_MESSAGES {
                    return Err(tr(LARGE).into());
                }
                out.push(message(std::mem::take(&mut raw), folder)?);
            }
        } else {
            let escaped = line.starts_with(b">") && from_line(line);
            raw.extend_from_slice(&line[usize::from(escaped)..]);
        }
    }
    if !raw.is_empty() {
        if out.len() >= MAX_MBOX_MESSAGES {
            return Err(tr(LARGE).into());
        }
        out.push(message(raw, folder)?);
    }
    if out.is_empty() {
        return Err(tr(BAD).into());
    }
    Ok(out)
}

/// Encodes `(folder_name, mail_record)` pairs into deterministic, injection-safe
/// RFC 4155 `mboxrd` bytes.
#[cfg(test)]
pub(crate) fn encode_mbox_records(records: &[(String, Value)]) -> Result<Vec<u8>> {
    if records.is_empty() {
        return Err(tr(BAD).into());
    }
    let mut items = Vec::with_capacity(records.len());
    for (folder, record) in records {
        items.push(Mail::from_record(folder.clone(), record)?);
    }
    let out = encode(&items, "mbox")?;
    tracing::info!(
        event = "archive.export",
        format = "mbox",
        messages = items.len(),
        bytes = out.len()
    );
    Ok(out)
}

/// Decodes bounded RFC 4155 `mboxrd` bytes into stored Bareed mail records.
#[cfg(test)]
pub(crate) fn decode_mbox_bytes(bytes: &[u8], default_folder: &str) -> Result<Vec<Value>> {
    if bytes.len() > LIMIT {
        return Err(tr(LARGE).into());
    }
    let items = decode(bytes, default_folder)?;
    let mut records = Vec::with_capacity(items.len());
    for item in &items {
        records.push(item.record()?);
    }
    tracing::info!(
        event = "archive.import",
        format = "mbox",
        messages = records.len(),
        bytes = bytes.len()
    );
    Ok(records)
}

fn read_path(path: &Path) -> Result<Vec<Mail>> {
    fn walk(
        p: &Path,
        folder: &str,
        depth: u8,
        budget: &mut usize,
        out: &mut Vec<Mail>,
    ) -> Result<()> {
        let meta = p.symlink_metadata()?;
        #[cfg(windows)]
        if crate::verified_file::reparse(&meta) {
            return Err(tr(BAD).into());
        }
        if depth > 32 || meta.is_symlink() {
            return Err(tr(BAD).into());
        }
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let part = name
            .strip_suffix(".sbd")
            .or_else(|| name.strip_suffix(".mbox"))
            .unwrap_or(&name);
        let nested = if folder.is_empty() {
            part.to_owned()
        } else {
            format!("{folder}/{part}")
        };
        if meta.is_dir() {
            let mut entries = fs::read_dir(p)?.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_by_key(|e| e.file_name());
            let parent = if depth == 0 && !name.ends_with(".mbox") {
                ""
            } else {
                &nested
            };
            for entry in entries {
                walk(&entry.path(), parent, depth + 1, budget, out)?;
            }
            return Ok(());
        }
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !meta.is_file()
            || depth > 0
                && (!matches!(ext.as_str(), "" | "mbox" | "emlx" | "pst") || meta.len() == 0)
        {
            return Ok(());
        }
        if meta.len() > (*budget) as u64 {
            return Err(tr(LARGE).into());
        }
        let mut raw = vec![];
        fs::File::open(p)?
            .take(*budget as u64 + 1)
            .read_to_end(&mut raw)?;
        *budget = budget.checked_sub(raw.len()).ok_or(tr(LARGE))?;
        if ext == "emlx" {
            let pos = raw.iter().position(|b| *b == b'\n').ok_or(tr(BAD))?;
            let n = std::str::from_utf8(&raw[..pos])?.trim().parse::<usize>()?;
            out.push(message(
                raw[pos + 1..].get(..n).ok_or(tr(BAD))?.to_vec(),
                folder,
            )?);
        } else if depth == 0 || !ext.is_empty() || raw.starts_with(b"From ") {
            out.extend(decode(
                &raw,
                if name == "mbox" && !folder.is_empty() {
                    folder
                } else {
                    &nested
                },
            )?);
        }
        Ok(())
    }
    let mut out = vec![];
    let mut budget = LIMIT;
    walk(path, "", 0, &mut budget, &mut out)?;
    if out.is_empty() {
        return Err(tr(BAD).into());
    }
    Ok(out)
}
fn export(path: &Path, items: &[Mail], format: &str) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or(tr(BAD))?)?;
    let bytes = encode(items, format)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    drop(bytes);
    let copy = read_path(temp.path())?;
    verify(items, &copy)?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    tracing::info!(event = "archive.verified", messages = items.len());
    Ok(())
}
pub(crate) fn transfer(s: &Store, a: &str, b: &Value) -> Result<Value> {
    let path = Path::new(b["path"].as_str().ok_or(tr(BAD))?);
    let format = val(b, "/format");
    let importing = format == "import";
    let _span = tracing::info_span!("archive.transfer", format = format.as_str(), importing).entered();
    let selected: Option<std::collections::HashSet<&str>> = b["messages"]
        .as_array()
        .filter(|arr| !arr.is_empty())
        .map(|arr| arr.iter().filter_map(Value::as_str).collect());
    let items = if importing {
        read_path(path)?
    } else {
        let mut items = vec![];
        let mut remaining = LIMIT;
        s.visit_mail(a, |record, name| {
            if let Some(ids) = &selected {
                let id = record["id"].as_str().unwrap_or("");
                if !ids.contains(id) {
                    return Ok(());
                }
            } else if b["folder"]
                .as_str()
                .filter(|id| !id.is_empty())
                .is_some_and(|id| record["folder"] != id)
            {
                return Ok(());
            }
            remaining = remaining
                .checked_sub(record.to_string().len())
                .ok_or(tr(LARGE))?;
            items.push(Mail::from_record(name, record)?);
            Ok(())
        })?;
        items
    };
    let (messages, folders) = counts(&items);
    if messages == 0 {
        return Err(tr(BAD).into());
    }
    let mut digest = Sha256::new();
    for item in &items {
        digest.update(serde_json::to_vec(item)?);
        for file in &item.files {
            digest.update((file.bytes.len() as u64).to_le_bytes());
            digest.update(&file.bytes);
        }
        digest.update((item.raw.len() as u64).to_le_bytes());
        digest.update(&item.raw);
    }
    let fingerprint = format!("{:x}", digest.finalize());
    if b["preview"].is_null() {
        tracing::info!(event = "archive.preview", messages, folders, importing);
        let mut request = b.clone();
        request["preview"] = json!(fingerprint);
        return Ok(
            json!({"panel":"transfer","request":request,"messages":messages,"folders":folders}),
        );
    }
    if b["preview"] != fingerprint {
        return Err(tr(CHANGED).into());
    }
    if importing {
        let mut records = Vec::new();
        for (i, m) in items.iter().enumerate() {
            let mut record = m.record()?;
            record["id"] = json!(format!("copy-{i}"));
            records.push(record);
        }
        s.import_archive(&fingerprint, &records)?;
    } else {
        export(path, &items, &format)?;
    }
    tracing::info!(event = "archive.completed", messages, folders, importing);
    Ok(json!({"note":tr("Transfer complete. Originals kept.")}))
}
