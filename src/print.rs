//! Printable document generation for messages and calendar schedules.
//!
//! Renders a self-contained, sanitized HTML document into a private folder
//! under the profile directory, sweeps old print files, and hands the file to
//! the system print/viewer off the UI thread.
use crate::{
    attachments,
    calendar::{self, Event},
    provider::mime,
    store::val,
    Result,
};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Print files older than this are removed before the next print.
pub const PRINT_LIFETIME: std::time::Duration = std::time::Duration::from_secs(60 * 60);
/// At most this many old print files are examined per sweep.
const SWEEP_BATCH: usize = 256;
/// The longest one sweep spends removing old print files.
const SWEEP_TIME: std::time::Duration = std::time::Duration::from_millis(250);
/// Every generated print file starts with this prefix, followed by 32 lowercase hex digits and ".html".
const PRINT_PREFIX: &str = "bareed-print-";
const PRINT_SUFFIX: &str = ".html";

const PRINT_CSS: &str = r#"
:root { color-scheme: light; }
* { box-sizing: border-box; }
body {
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
    color: #111;
    background: #fff;
    margin: 0;
    padding: 24px 32px;
    line-height: 1.5;
    font-size: 14px;
}
.page { max-width: 820px; margin: 0 auto; }
.print-bar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 8px 12px;
    margin-bottom: 18px;
    border: 1px solid #ddd;
    border-radius: 6px;
    background: #f6f6f8;
    color: #444;
    font-size: 12px;
}
h1.doc-title {
    font-size: 20px;
    font-weight: 600;
    margin: 0 0 12px 0;
    padding-bottom: 8px;
    border-bottom: 2px solid #222;
}
.sub-title { font-size: 12px; color: #555; margin: -6px 0 14px 0; }
table.headers {
    width: 100%;
    border-collapse: collapse;
    margin-bottom: 16px;
    border-bottom: 1px solid #ccc;
    padding-bottom: 12px;
}
table.headers th {
    text-align: left;
    vertical-align: top;
    width: 90px;
    padding: 3px 8px 3px 0;
    color: #444;
    font-weight: 600;
    white-space: nowrap;
}
table.headers td {
    padding: 3px 0;
    word-break: break-word;
}
.attachments {
    margin: 12px 0 16px 0;
    padding: 10px 12px;
    background: #f8f8fa;
    border: 1px solid #ddd;
    border-radius: 4px;
    font-size: 13px;
}
.attachments strong { display: block; margin-bottom: 4px; color: #333; }
.attachments ul { margin: 0; padding-left: 18px; }
.body-content { margin-top: 14px; word-break: break-word; }
.body-plain { white-space: pre-wrap; font-family: inherit; margin: 0; }
.body-content blockquote {
    border-left: 3px solid #ccc;
    margin: 8px 0;
    padding-left: 12px;
    color: #444;
}
.body-content table { border-collapse: collapse; max-width: 100%; }
.body-content th, .body-content td { border: 1px solid #ddd; padding: 4px 8px; }
.day-block {
    margin-bottom: 18px;
    page-break-inside: avoid;
}
.day-heading {
    font-size: 15px;
    font-weight: 600;
    margin: 0 0 8px 0;
    padding: 4px 8px;
    background: #f2f1f6;
    border-left: 4px solid #3000ff;
}
.empty-day { color: #666; font-style: italic; margin: 4px 0 8px 12px; }
table.schedule {
    width: 100%;
    border-collapse: collapse;
    margin-bottom: 6px;
}
table.schedule th, table.schedule td {
    text-align: left;
    vertical-align: top;
    padding: 6px 8px;
    border-bottom: 1px solid #e5e5e5;
}
table.schedule td.time { width: 140px; white-space: nowrap; font-weight: 600; color: #333; }
.event-title { font-weight: 600; }
.event-meta { font-size: 12px; color: #555; margin-top: 2px; }
.cancelled { text-decoration: line-through; color: #777; }
@page { margin: 16mm; }
@media print {
    body { padding: 0; }
    .print-bar { display: none; }
}
"#;

/// Escapes text for safe inclusion in HTML text nodes and attribute values.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn format_person(v: &Value) -> String {
    let name = val(v, "/emailAddress/name");
    let address = val(v, "/emailAddress/address");
    match (name.trim().is_empty() || name.eq_ignore_ascii_case(&address), address.is_empty()) {
        (true, _) => address,
        (false, true) => name,
        (false, false) => format!("{name} <{address}>"),
    }
}

fn format_recipients(list: &Value) -> String {
    list.as_array()
        .into_iter()
        .flatten()
        .map(format_person)
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

fn format_sent_in<Tz: TimeZone>(tz: &Tz, raw: &str) -> String
where
    Tz::Offset: std::fmt::Display,
{
    if raw.trim().is_empty() {
        return String::new();
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|d| d.with_timezone(tz).format("%A, %B %-d, %Y %H:%M").to_string())
        .unwrap_or_else(|_| raw.to_owned())
}

fn wrap_document(title: &str, body_html: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline';\">\n\
<title>{}</title>\n<style>{PRINT_CSS}</style>\n</head>\n<body>\n<div class=\"page\">\n\
<div class=\"print-bar\"><span>Bareed Print View</span><span>Use Ctrl+P / ⌘P to print or save as PDF</span></div>\n\
{body_html}\n</div>\n</body>\n</html>\n",
        escape_html(title)
    )
}

/// Renders a mail message or local draft into a self-contained sanitized HTML document.
pub fn render_message(msg: &Value, is_draft: bool) -> String {
    render_message_in(&Local, msg, is_draft)
}

pub fn render_message_in<Tz: TimeZone>(tz: &Tz, msg: &Value, is_draft: bool) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let subject = val(msg, "/subject");
    let display_subject = if subject.trim().is_empty() {
        "(No subject)"
    } else {
        subject.as_str()
    };
    let from = if is_draft {
        val(msg, "/from")
    } else {
        format_person(&msg["from"])
    };
    let sent = format_sent_in(tz, &val(msg, "/receivedDateTime"));
    let to = if is_draft {
        val(msg, "/to")
    } else {
        format_recipients(&msg["toRecipients"])
    };
    let cc = if is_draft {
        val(msg, "/cc")
    } else {
        format_recipients(&msg["ccRecipients"])
    };

    let mut out = String::new();
    out.push_str(&format!("<h1 class=\"doc-title\">{}</h1>\n", escape_html(display_subject)));
    out.push_str("<table class=\"headers\">\n");
    for (label, value) in [
        ("From:", from.as_str()),
        ("Sent:", sent.as_str()),
        ("To:", to.as_str()),
        ("Cc:", cc.as_str()),
        ("Subject:", display_subject),
    ] {
        if !value.trim().is_empty() || label == "Subject:" {
            out.push_str(&format!(
                "<tr><th>{}</th><td>{}</td></tr>\n",
                label,
                escape_html(value)
            ));
        }
    }
    out.push_str("</table>\n");

    // Attachment names (and sizes when present).
    let files = msg["attachments"].as_array().cloned().unwrap_or_default();
    if !files.is_empty() {
        out.push_str("<div class=\"attachments\"><strong>Attachments:</strong><ul>");
        for f in &files {
            let name = val(f, "/name");
            let name = if name.trim().is_empty() { "attachment".to_owned() } else { name };
            let b64 = f["contentBytes"].as_str().unwrap_or("");
            if !b64.is_empty() {
                let size = attachments::size_label(attachments::decoded_size(b64));
                out.push_str(&format!(
                    "<li>{} ({})</li>",
                    escape_html(&name),
                    escape_html(&size)
                ));
            } else {
                out.push_str(&format!("<li>{}</li>", escape_html(&name)));
            }
        }
        out.push_str("</ul></div>\n");
    } else if msg["hasAttachments"] == true {
        out.push_str("<div class=\"attachments\"><strong>Attachments:</strong> This message has attachments on the server (not yet downloaded).</div>\n");
    }

    // Body: re-sanitize HTML for defense in depth; fall back to escaped plain text.
    let raw_html = val(msg, "/html");
    let plain = if is_draft {
        val(msg, "/body")
    } else {
        val(msg, "/body/content")
    };
    out.push_str("<div class=\"body-content\">\n");
    if !raw_html.trim().is_empty() {
        let cleaned = mime::safe_html(&raw_html);
        out.push_str(&cleaned);
    } else {
        out.push_str(&format!("<pre class=\"body-plain\">{}</pre>", escape_html(&plain)));
    }
    out.push_str("\n</div>\n");

    wrap_document(display_subject, &out)
}

/// Monday of the ISO week containing `day`.
pub fn week_start(day: NaiveDate) -> NaiveDate {
    day - Duration::days(day.weekday().num_days_from_monday() as i64)
}

/// Renders a single calendar day or a 7-day week (Mon–Sun) into sanitized HTML.
pub fn render_calendar(
    day: NaiveDate,
    week: bool,
    account_label: &str,
    events: &[Event],
) -> String {
    let (start_day, count, title) = if week {
        let monday = week_start(day);
        let sunday = monday + Duration::days(6);
        let title = format!(
            "Calendar — Week of {} – {}",
            monday.format("%B %-d, %Y"),
            sunday.format("%B %-d, %Y")
        );
        (monday, 7i64, title)
    } else {
        let title = format!("Calendar — {}", day.format("%A, %B %-d, %Y"));
        (day, 1i64, title)
    };

    let mut out = String::new();
    out.push_str(&format!("<h1 class=\"doc-title\">{}</h1>\n", escape_html(&title)));
    if !account_label.trim().is_empty() {
        out.push_str(&format!(
            "<div class=\"sub-title\">{}</div>\n",
            escape_html(account_label)
        ));
    }

    for offset in 0..count {
        let d = start_day + Duration::days(offset);
        let lo = d.and_time(chrono::NaiveTime::MIN);
        let hi = lo + Duration::days(1);
        let mut day_events: Vec<&Event> = events
            .iter()
            .filter(|e| {
                if e.end == e.start {
                    e.start >= lo && e.start < hi
                } else {
                    e.start < hi && e.end > lo
                }
            })
            .collect();
        day_events.sort_by(|a, b| a.start.cmp(&b.start).then(a.subject.cmp(&b.subject)));

        out.push_str("<div class=\"day-block\">\n");
        out.push_str(&format!(
            "<h2 class=\"day-heading\">{}</h2>\n",
            escape_html(&d.format("%A, %B %-d, %Y").to_string())
        ));
        if day_events.is_empty() {
            out.push_str("<p class=\"empty-day\">No events scheduled.</p>\n");
        } else {
            out.push_str("<table class=\"schedule\">\n");
            for e in day_events {
                let time = calendar::time_label(e, d);
                let title_text = if e.subject.trim().is_empty() {
                    "(No title)"
                } else {
                    e.subject.as_str()
                };
                let cancelled = e.raw["isCancelled"] == true;
                let cls = if cancelled { "event-title cancelled" } else { "event-title" };
                out.push_str(&format!(
                    "<tr><td class=\"time\">{}</td><td><div class=\"{cls}\">{}{}</div>",
                    escape_html(&time),
                    escape_html(title_text),
                    if cancelled { " (Cancelled)" } else { "" }
                ));
                let mut meta_parts = vec![];
                if !e.location.trim().is_empty() {
                    meta_parts.push(format!("Location: {}", e.location));
                }
                let cal_name = val(&e.raw, "/calendarName");
                if !cal_name.trim().is_empty() {
                    meta_parts.push(format!("Calendar: {cal_name}"));
                }
                if e.raw["organizer"].is_object() {
                    let org = format_person(&e.raw["organizer"]);
                    if !org.trim().is_empty() {
                        meta_parts.push(format!("Organizer: {org}"));
                    }
                }
                if !meta_parts.is_empty() {
                    out.push_str(&format!(
                        "<div class=\"event-meta\">{}</div>",
                        escape_html(&meta_parts.join(" · "))
                    ));
                }
                out.push_str("</td></tr>\n");
            }
            out.push_str("</table>\n");
        }
        out.push_str("</div>\n");
    }

    wrap_document(&title, &out)
}

/// Private folder for print files under `root`: 0700 on Unix, never a symlink.
pub fn print_folder(root: &Path) -> Result<PathBuf> {
    let base = root.join("Print");
    std::fs::create_dir_all(root)?;
    match std::fs::symlink_metadata(&base) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => private_dir(&base)?,
        Err(e) => return Err(e.into()),
    }
    let meta = std::fs::symlink_metadata(&base)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("The print temp folder isn't a plain folder.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err("The print temp folder belongs to someone else.".into());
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

fn is_print_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .and_then(|n| n.strip_prefix(PRINT_PREFIX))
        .and_then(|n| n.strip_suffix(PRINT_SUFFIX))
        .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// Removes print files older than `age`: only regular files (never symlinks)
/// matching `bareed-print-<32-hex>.html`. Bounded by `SWEEP_BATCH` and `SWEEP_TIME`.
pub fn sweep(base: &Path, age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(base) else { return };
    let started = std::time::Instant::now();
    let names: Vec<_> = entries
        .flatten()
        .map(|e| e.file_name())
        .take_while(|_| started.elapsed() < SWEEP_TIME)
        .filter(|n| is_print_name(n))
        .collect();
    if names.is_empty() {
        return;
    }
    let start = (uuid::Uuid::new_v4().as_u128() % names.len() as u128) as usize;
    let now = std::time::SystemTime::now();
    let deleting = std::time::Instant::now();
    for k in 0..names.len().min(SWEEP_BATCH) {
        if k > 0 && deleting.elapsed() >= SWEEP_TIME {
            break;
        }
        let path = base.join(&names[(start + k) % names.len()]);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let old = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|d| d >= age);
        if old {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Writes `html` into a fresh private file in `root/Print`, sweeping old print files first.
pub fn write_document(root: &Path, html: &str) -> Result<PathBuf> {
    let base = print_folder(root)?;
    sweep(&base, PRINT_LIFETIME);
    let name = format!("{PRINT_PREFIX}{}{PRINT_SUFFIX}", uuid::Uuid::new_v4().simple());
    let path = base.join(name);
    private_file(&path, html.as_bytes())?;
    Ok(path)
}

/// Hands a generated print file to the OS printer or default viewer.
/// Never call on the UI thread; never invoked in unit tests.
#[cfg(not(test))]
pub fn launch(path: &Path) -> Result<&'static str> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
        let target = wide(path.as_os_str());
        // Try the "print" verb first; modern browsers only register "open" for .html,
        // so fall back to "open" cleanly when "print" has no association.
        let printed = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide("print".as_ref()).as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if printed as isize > 32 {
            return Ok("Sent to printer.");
        }
        let opened = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide("open".as_ref()).as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if opened as isize <= 32 {
            return Err("Couldn't open the printable document in a browser or printer.".into());
        }
        Ok("Opened print preview.")
    }
    #[cfg(unix)]
    {
        attachments::launch(path)?;
        Ok("Opened print preview.")
    }
}

#[cfg(test)]
pub fn launch(_path: &Path) -> Result<&'static str> {
    Ok("Prepared print document.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use serde_json::json;

    #[test]
    fn message_print_contains_headers_body_attachments_and_escapes_html() {
        let msg = json!({
            "subject": "Q4 <Report> & \"Summary\"",
            "receivedDateTime": "2026-12-10T14:30:00Z",
            "from": {"emailAddress": {"name": "Alice <Admin>", "address": "alice@example.test"}},
            "toRecipients": [{"emailAddress": {"name": "Bob & Co", "address": "bob@example.test"}}],
            "ccRecipients": [{"emailAddress": {"name": "Carol", "address": "carol@example.test"}}],
            "body": {"content": "Line 1 <script>alert(1)</script>\nLine 2 & more"},
            "html": "",
            "attachments": [
                {"name": "budget & <b>plan</b>.pdf", "contentBytes": "JVBERi0="},
                {"name": "notes.txt", "contentBytes": "aGVsbG8="}
            ]
        });
        let html = render_message_in(&Utc, &msg, false);
        assert!(html.contains("Content-Security-Policy"));
        assert!(html.contains("default-src 'none'"));
        assert!(html.contains("From:"));
        assert!(html.contains("Sent:"));
        assert!(html.contains("To:"));
        assert!(html.contains("Cc:"));
        assert!(html.contains("Subject:"));
        assert!(html.contains("Q4 &lt;Report&gt; &amp; &quot;Summary&quot;"));
        assert!(html.contains("Alice &lt;Admin&gt; &lt;alice@example.test&gt;"));
        assert!(html.contains("Bob &amp; Co &lt;bob@example.test&gt;"));
        assert!(html.contains("Carol &lt;carol@example.test&gt;"));
        assert!(html.contains("Thursday, December 10, 2026 14:30"));
        assert!(html.contains("Line 1 &lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("Line 2 &amp; more"));
        assert!(html.contains("budget &amp; &lt;b&gt;plan&lt;/b&gt;.pdf"));
        assert!(html.contains("notes.txt"));
        assert!(!html.contains("<script>alert(1)</script>"));
    }

    #[test]
    fn message_print_resanitizes_html_body() {
        let msg = json!({
            "subject": "Formatted",
            "receivedDateTime": "2026-12-10T09:00:00Z",
            "from": {"emailAddress": {"name": "Ann", "address": "ann@example.test"}},
            "toRecipients": [{"emailAddress": {"address": "me@example.test"}}],
            "body": {"content": "Fallback"},
            "html": "<p onclick=\"evil()\">Hello <b>team</b><script>steal()</script><img src=\"https://track.test/p.gif\"></p>"
        });
        let html = render_message_in(&Utc, &msg, false);
        assert!(html.contains("<p>Hello <b>team</b></p>"));
        for banned in ["<script>", "steal()", "onclick", "<img", "track.test"] {
            assert!(!html.contains(banned), "{banned} leaked into print HTML");
        }
    }

    #[test]
    fn calendar_day_and_week_print_escape_html_and_order_events() {
        let mk = |id: &str, subject: &str, start: &str, end: &str, loc: &str| {
            calendar::event_in(
                &Utc,
                json!({
                    "id": id,
                    "subject": subject,
                    "start": {"dateTime": start, "timeZone": "UTC"},
                    "end": {"dateTime": end, "timeZone": "UTC"},
                    "location": {"displayName": loc},
                    "calendarName": "Work <Main>"
                }),
            )
            .unwrap()
        };
        let events = vec![
            mk("2", "Lunch & <Sync>", "2026-12-16T12:00:00Z", "2026-12-16T13:00:00Z", "Room <A>"),
            mk("1", "Standup", "2026-12-16T09:00:00Z", "2026-12-16T09:30:00Z", ""),
            mk("3", "Friday Demo", "2026-12-18T15:00:00Z", "2026-12-18T16:00:00Z", "Hall"),
        ];
        let wed = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        let day_html = render_calendar(wed, false, "me@example.test", &events);
        assert!(day_html.contains("Wednesday, December 16, 2026"));
        assert!(day_html.contains("Standup"));
        assert!(day_html.contains("Lunch &amp; &lt;Sync&gt;"));
        assert!(day_html.contains("Room &lt;A&gt;"));
        assert!(day_html.contains("Work &lt;Main&gt;"));
        assert!(!day_html.contains("Friday Demo"), "day print excludes other days");
        assert!(day_html.find("Standup").unwrap() < day_html.find("Lunch").unwrap(), "ordered by start time");

        let week_html = render_calendar(wed, true, "me@example.test", &events);
        assert!(week_html.contains("Week of December 14, 2026"));
        assert!(week_html.contains("Monday, December 14, 2026"));
        assert!(week_html.contains("Sunday, December 20, 2026"));
        assert!(week_html.contains("Standup"));
        assert!(week_html.contains("Friday Demo"));
        assert!(week_html.contains("No events scheduled."));
    }

    #[test]
    fn write_and_sweep_clean_up_old_print_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let first = write_document(dir.path(), "<html>1</html>").unwrap();
        assert!(first.is_file());
        let base = print_folder(dir.path()).unwrap();
        // Unrelated file in Print folder must never be deleted by sweep.
        let bystander = base.join("keep-me.txt");
        std::fs::write(&bystander, b"important").unwrap();
        // Sweeping with age=0 removes our print file but leaves the bystander.
        sweep(&base, std::time::Duration::ZERO);
        assert!(!first.exists(), "old print file should be removed");
        assert!(bystander.exists(), "unrelated file must not be touched");
        // Fresh print file survives a sweep with normal lifetime.
        let fresh = write_document(dir.path(), "<html>2</html>").unwrap();
        sweep(&base, PRINT_LIFETIME);
        assert!(fresh.exists());
    }
}
