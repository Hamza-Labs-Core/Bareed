//! Printable document generation for messages and calendar schedules.
//!
//! Renders a self-contained, sanitized HTML document into a private folder
//! outside the profile directory, sweeps old print files, and hands the file to
//! the system print/viewer off the UI thread.
use crate::{
    attachments,
    security::{handoff, is_reparse_point},
    calendar::{self, Event},
    provider::mime,
    store::val,
    Result,
};
use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Expiration for generated print files at startup and on periodic cleanup.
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
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "Noto Sans Arabic", Tahoma, Roboto, Helvetica, Arial, sans-serif;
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
    text-align: start;
    vertical-align: top;
    width: 90px;
    padding-block: 3px;
    padding-inline: 0 8px;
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
.attachments ul { margin: 0; padding-inline-start: 18px; }
.body-content { margin-top: 14px; word-break: break-word; }
.body-plain { white-space: pre-wrap; font-family: inherit; margin: 0; }
.body-content blockquote {
    border-inline-start: 3px solid #ccc;
    margin: 8px 0;
    padding-inline-start: 12px;
    color: #444;
}
.body-content table { border-collapse: collapse; max-width: 100%; }
.body-content th, .body-content td { border: 1px solid #ddd; padding: 4px 8px; }
.conversation-message {
    margin: 20px 0 24px 0;
    padding: 14px 16px;
    border: 1px solid #ccc;
    border-top: 3px solid #222;
    border-radius: 4px;
}
.message-boundary {
    font-size: 12px;
    font-weight: 600;
    color: #444;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    margin-bottom: 10px;
    padding-bottom: 6px;
    border-bottom: 1px solid #e0e0e0;
}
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
    border-inline-start: 4px solid #3000ff;
}
.empty-day { color: #666; font-style: italic; margin-block: 4px 8px; margin-inline: 12px 0; }
table.schedule {
    width: 100%;
    border-collapse: collapse;
    margin-bottom: 6px;
}
table.schedule th, table.schedule td {
    text-align: start;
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
    crate::bidi::format_person(&name, &address, crate::i18n::is_rtl())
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
        .map(|d| crate::i18n::format_sent_datetime(&d.with_timezone(tz)))
        .unwrap_or_else(|_| raw.to_owned())
}

fn wrap_document(title: &str, body_html: &str) -> String {
    let lang = crate::i18n::current_lang();
    let print_title = crate::i18n::tr("Bareed Print View");
    let print_hint = crate::i18n::tr("Use Ctrl+P / ⌘P to print or save as PDF");
    format!(
        "<!DOCTYPE html>\n<html lang=\"{}\" dir=\"{}\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none';\">\n\
<title>{}</title>\n<style>{PRINT_CSS}</style>\n</head>\n<body>\n<div class=\"page\">\n\
<div class=\"print-bar\"><span>{}</span><span>{}</span></div>\n\
{body_html}\n</div>\n</body>\n</html>\n",
        lang.code(),
        lang.html_dir(),
        escape_html(title),
        escape_html(print_title),
        escape_html(print_hint),
    )
}

/// Renders a mail message or local draft into a self-contained sanitized HTML document.
pub fn render_message(msg: &Value, is_draft: bool) -> String {
    render_message_in(&Local, msg, is_draft)
}

fn render_message_section<Tz: TimeZone>(tz: &Tz, msg: &Value, is_draft: bool) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let subject = crate::bidi::strip_bidi_controls(&val(msg, "/subject"));
    let display_subject = if subject.trim().is_empty() {
        crate::i18n::tr("(No subject)")
    } else {
        subject.as_str()
    };
    let from = if is_draft {
        crate::bidi::safe_recipient_list(&val(msg, "/from"))
    } else {
        format_person(&msg["from"])
    };
    let sent = format_sent_in(tz, &val(msg, "/receivedDateTime"));
    let to = if is_draft {
        crate::bidi::safe_recipient_list(&val(msg, "/to"))
    } else {
        format_recipients(&msg["toRecipients"])
    };
    let cc = if is_draft {
        crate::bidi::safe_recipient_list(&val(msg, "/cc"))
    } else {
        format_recipients(&msg["ccRecipients"])
    };
    let bcc = if is_draft {
        crate::bidi::safe_recipient_list(&val(msg, "/bcc"))
    } else {
        format_recipients(&msg["bccRecipients"])
    };

    let mut out = String::new();
    out.push_str("<table class=\"headers\">\n");
    for (key, label, value) in [
        ("From:", crate::i18n::tr("From:"), from.as_str()),
        ("Sent:", crate::i18n::tr("Sent:"), sent.as_str()),
        ("To:", crate::i18n::tr("To:"), to.as_str()),
        ("Cc:", crate::i18n::tr("Cc:"), cc.as_str()),
        ("Bcc:", crate::i18n::tr("Bcc:"), bcc.as_str()),
        ("Subject:", crate::i18n::tr("Subject:"), display_subject),
    ] {
        if !value.trim().is_empty() || key == "Subject:" {
            let td = if crate::i18n::is_rtl() || crate::bidi::has_rtl(value) {
                "<td dir=\"auto\">"
            } else {
                "<td>"
            };
            out.push_str(&format!(
                "<tr><th>{}</th>{}{}</td></tr>\n",
                escape_html(label),
                td,
                escape_html(value)
            ));
        }
    }
    out.push_str("</table>\n");

    // Attachment names (and sizes when present).
    let files = msg["attachments"].as_array().map(Vec::as_slice).unwrap_or_default();
    if !files.is_empty() {
        out.push_str(&format!(
            "<div class=\"attachments\"><strong>{}</strong><ul>",
            escape_html(crate::i18n::tr("Attachments:"))
        ));
        for f in files {
            let name = crate::bidi::strip_bidi_controls(&val(f, "/name"));
            let name = if name.trim().is_empty() { crate::i18n::tr("attachment").to_owned() } else { name };
            let b64 = f["contentBytes"].as_str().unwrap_or("");
            if !b64.is_empty() {
                let size = attachments::size_label(attachments::decoded_size(b64));
                out.push_str(&format!(
                    "<li dir=\"auto\">{} ({})</li>",
                    escape_html(&name),
                    escape_html(&size)
                ));
            } else {
                out.push_str(&format!("<li dir=\"auto\">{}</li>", escape_html(&name)));
            }
        }
        out.push_str("</ul></div>\n");
    } else if msg["hasAttachments"] == true {
        out.push_str(&format!(
            "<div class=\"attachments\"><strong>{}</strong> {}</div>\n",
            escape_html(crate::i18n::tr("Attachments:")),
            escape_html(crate::i18n::tr("This message has attachments on the server (not yet downloaded)."))
        ));
    }

    // Body: re-sanitize HTML for defense in depth; fall back to escaped plain text.
    let raw_html = val(msg, "/html");
    let plain = if is_draft {
        val(msg, "/body")
    } else {
        val(msg, "/body/content")
    };
    out.push_str("<div class=\"body-content\" dir=\"auto\">\n");
    let cleaned = if !raw_html.trim().is_empty() {
        // Cleaning turns a mark written as a code into the mark itself. Those
        // are taken out, and what is left is cleaned last: nothing changes
        // the copy after that.
        mime::safe_html(&crate::bidi::strip_bidi_controls(&mime::safe_html(&raw_html)))
    } else {
        String::new()
    };
    let has_html_text = !cleaned.trim().is_empty()
        && (!crate::rich::plain(&cleaned).trim().is_empty() || plain.trim().is_empty());
    if has_html_text {
        out.push_str(&cleaned);
    } else {
        out.push_str(&format!(
            "<pre class=\"body-plain\" dir=\"auto\">{}</pre>",
            escape_html(&crate::bidi::strip_bidi_controls(&plain))
        ));
    }
    out.push_str("\n</div>\n");
    out
}

pub fn render_message_in<Tz: TimeZone>(tz: &Tz, msg: &Value, is_draft: bool) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let subject = crate::bidi::strip_bidi_controls(&val(msg, "/subject"));
    let display_subject = if subject.trim().is_empty() {
        crate::i18n::tr("(No subject)")
    } else {
        subject.as_str()
    };
    let mut out = format!("<h1 class=\"doc-title\" dir=\"auto\">{}</h1>\n", escape_html(display_subject));
    out.push_str(&render_message_section(tz, msg, is_draft));
    wrap_document(display_subject, &out)
}

pub const MAX_CONVERSATION_MESSAGES: usize = 500;
pub const MAX_CONVERSATION_BYTES: usize = 16 * 1024 * 1024;

/// Consume one record at a time. Only bounded, sanitized sections survive sorting.
pub fn render_conversation_in<Tz: TimeZone>(
    tz: &Tz,
    messages: impl Iterator<Item = Result<Value>>,
    limit: usize,
) -> Result<String>
where
    Tz::Offset: std::fmt::Display,
{
    let too_large = crate::i18n::tr("Conversation too large to print. Select fewer messages (16 MiB limit).");
    let mut sections = Vec::new();
    let mut remaining = limit;
    for (idx, message) in messages.enumerate() {
        let msg = message.map_err(|_| crate::i18n::tr("A conversation message could not be loaded. Printing cancelled."))?;
        let ts = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime"))
            .ok().map(|d| d.timestamp_micros());
        let section = render_message_section(tz, &msg, false);
        remaining = remaining.checked_sub(section.len()).ok_or(too_large)?;
        sections.push((ts, std::cmp::Reverse(idx), crate::bidi::strip_bidi_controls(&val(&msg, "/subject")), section));
    }
    if sections.is_empty() {
        return Err(crate::i18n::tr("No messages available to print.").into());
    }
    // Member IDs arrive newest first, including for equal timestamps.
    sections.sort_unstable_by_key(|s| (s.0, s.1));
    let title = sections.iter().map(|s| s.2.as_str())
        .find(|s| !s.trim().is_empty()).unwrap_or(crate::i18n::tr("(No subject)"));
    let total = sections.len();
    let count_label = crate::i18n::tr_n("Conversation · {} message", "Conversation · {} messages", total as i64);
    let mut out = format!(
        "<h1 class=\"doc-title\" dir=\"auto\">{}</h1>\n<div class=\"sub-title\">{}</div>\n",
        escape_html(&title),
        escape_html(&count_label)
    );
    for (idx, (_, _, _, section)) in sections.iter().enumerate() {
        out.push_str(&format!(
            "<article class=\"conversation-message\">\n\
             <div class=\"message-boundary\">{}</div>\n",
            escape_html(&crate::i18n::tr2("Message {} of {}", &(idx + 1), &total))
        ));
        out.push_str(section);
        out.push_str("</article>\n");
    }
    let document = wrap_document(title, &out);
    if document.len() > limit {
        return Err(too_large.into());
    }
    Ok(document)
}

/// First day of the week containing `day` (Monday in English, Sunday in Arabic).
pub fn week_start(day: NaiveDate) -> NaiveDate {
    crate::calendar::week_start(day)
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
        let title = crate::i18n::tr2(
            "Calendar — Week of {} – {}",
            &crate::i18n::format_month_day_year_long(monday),
            &crate::i18n::format_month_day_year_long(sunday),
        );
        (monday, 7i64, title)
    } else {
        let title = crate::i18n::tr1("Calendar — {}", &crate::i18n::format_long_date(day));
        (day, 1i64, title)
    };

    let mut out = String::new();
    out.push_str(&format!("<h1 class=\"doc-title\">{}</h1>\n", escape_html(&title)));
    let clean_account = crate::bidi::strip_bidi_controls(account_label);
    if !clean_account.trim().is_empty() {
        out.push_str(&format!(
            "<div class=\"sub-title\" dir=\"auto\">{}</div>\n",
            escape_html(&clean_account)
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
            escape_html(&crate::i18n::format_long_date(d))
        ));
        if day_events.is_empty() {
            out.push_str(&format!(
                "<p class=\"empty-day\">{}</p>\n",
                escape_html(crate::i18n::tr("No events scheduled."))
            ));
        } else {
            out.push_str("<table class=\"schedule\">\n");
            for e in day_events {
                let time = calendar::time_label(e, d);
                let clean_subject = crate::bidi::strip_bidi_controls(&e.subject);
                let title_text = if clean_subject.trim().is_empty() {
                    crate::i18n::tr("(No title)")
                } else {
                    clean_subject.as_str()
                };
                let cancelled = e.raw["isCancelled"] == true;
                let cls = if cancelled { "event-title cancelled" } else { "event-title" };
                out.push_str(&format!(
                    "<tr><td class=\"time\">{}</td><td><div class=\"{cls}\" dir=\"auto\">{}{}</div>",
                    escape_html(&time),
                    escape_html(title_text),
                    if cancelled { crate::i18n::tr(" (Cancelled)") } else { "" }
                ));
                let mut meta_parts = vec![];
                let clean_location = crate::bidi::strip_bidi_controls(&e.location);
                if !clean_location.trim().is_empty() {
                    meta_parts.push(crate::i18n::tr1("Location: {}", &clean_location));
                }
                let cal_name = crate::bidi::strip_bidi_controls(&val(&e.raw, "/calendarName"));
                if !cal_name.trim().is_empty() {
                    meta_parts.push(crate::i18n::tr1("Calendar: {}", &cal_name));
                }
                if e.raw["organizer"].is_object() {
                    let org = format_person(&e.raw["organizer"]);
                    if !org.trim().is_empty() {
                        meta_parts.push(crate::i18n::tr1("Organizer: {}", &org));
                    }
                }
                if !meta_parts.is_empty() {
                    out.push_str(&format!(
                        "<div class=\"event-meta\" dir=\"auto\">{}</div>",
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

fn is_print_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .and_then(|n| n.strip_prefix(PRINT_PREFIX))
        .and_then(|n| n.strip_suffix(PRINT_SUFFIX))
        .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// Removes print files older than `age`: only regular files (never symlinks or
/// reparse points) matching `bareed-print-<32-hex>.html`. Bounded by
/// `SWEEP_BATCH` and `SWEEP_TIME`.
pub fn sweep(base: &Path, age: std::time::Duration) {
    let Ok(base_meta) = std::fs::symlink_metadata(base) else { return };
    if !base_meta.is_dir() || base_meta.file_type().is_symlink() || is_reparse_point(&base_meta) {
        return;
    }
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
        if !meta.is_file() || meta.file_type().is_symlink() || is_reparse_point(&meta) {
            continue;
        }
        let old = age.is_zero()
            || meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|d| d >= age);
        if old {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Sweeps `root/Print` if it exists and is a plain, user-owned directory
/// (never creating it, never following symlinks or reparse points/junctions).
/// When `age` is zero (e.g. account removal), purges all generated print files.
pub fn sweep_root(root: &Path, age: std::time::Duration) -> bool {
    let kept = handoff::sweep(root, age);
    sweep_legacy(root, age);
    kept
}

fn sweep_legacy(root: &Path, age: std::time::Duration) {
    let base = root.join("Print");
    let Ok(meta) = std::fs::symlink_metadata(&base) else { return };
    if !meta.is_dir() || meta.file_type().is_symlink() || is_reparse_point(&meta) {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } {
            return;
        }
    }
    #[cfg(windows)]
    {
        if !matches!(crate::security::windows::private(&base, true), Ok(true)) {
            return;
        }
    }
    if age.is_zero() {
        let Ok(entries) = std::fs::read_dir(&base) else { return };
        for entry in entries.flatten() {
            if !is_print_name(&entry.file_name()) {
                continue;
            }
            let path = base.join(entry.file_name());
            let Ok(fmeta) = std::fs::symlink_metadata(&path) else { continue };
            if !fmeta.is_file() || fmeta.file_type().is_symlink() || is_reparse_point(&fmeta) {
                continue;
            }
            let _ = std::fs::remove_file(&path);
        }
        return;
    }
    sweep(&base, age);
}

pub fn write_document(root: &Path, account: &str, html: &str) -> Result<PathBuf> {
    handoff::write(root, account, "html", html.as_bytes())
}

/// Hands a generated print file to the default browser using "open" only
/// (never the Windows "print" verb, which can invoke legacy mshtml.dll
/// ignoring CSP). Never call on the UI thread; never invoked in unit tests.
#[cfg(not(test))]
pub fn launch(path: &Path) -> Result<&'static str> {
    attachments::launch(path).map_err(|_| {
        crate::i18n::tr("Couldn't open the printable document in a browser.")
    })?;
    Ok(crate::i18n::tr("Opened print preview."))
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
    fn nothing_changes_the_copy_after_it_is_cleaned() {
        let body = |html: &str| {
            let page = render_message(&json!({"subject":"s","html":html,"body":{"content":""}}), false);
            let at = page.find("<div class=\"body-content\" dir=\"auto\">\n").unwrap();
            page[at..].split_once('\n').unwrap().1.split_once("\n</div>").unwrap().0.to_owned()
        };
        // A mark that turns text around, as itself and as a code.
        for mark in ["\u{202E}", "&#x202E;", "&#8238;"] {
            let html = format!("<a href=\"https://a.test/{mark}x\">t{mark}u</a>");
            assert_eq!(body(&html), mime::safe_html("<a href=\"https://a.test/x\">tu</a>"), "{mark}");
        }
        // Taking marks out never puts a tag together.
        for html in ["<scr\u{202E}ipt>alert(1)</script>", "&lt;scr&#x202E;ipt&gt;alert(1)", "<a hr\u{202E}ef=\"javascript:x\">t</a>"] {
            let copy = body(html);
            assert!(!copy.contains("<script") && !copy.contains("javascript"), "{copy}");
            assert_eq!(copy, mime::safe_html(&copy), "{html}");
        }
        // Nor anything else: a mark taken out after cleaning used to leave a
        // line break that a browser drops, so the page was not what was cleaned.
        let html = "<pre>\u{202E}\nkept</pre>";
        let copy = body(html);
        assert_eq!(copy, mime::safe_html(&copy));
        let before = crate::bidi::strip_bidi_controls(&mime::safe_html(html));
        assert_ne!(before, mime::safe_html(&before));
    }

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
        assert!(html.contains("base-uri 'none'"));
        assert!(html.contains("form-action 'none'"));
        assert!(html.contains("From:"));
        assert!(html.contains("Sent:"));
        assert!(html.contains("To:"));
        assert!(html.contains("Cc:"));
        assert!(html.contains("Subject:"));
        assert!(html.contains("Q4 &lt;Report&gt; &amp; &quot;Summary&quot;"));
        assert!(html.contains(&format!("{}Alice &lt;Admin&gt;{} &lt;{}alice@example.test{}&gt;", crate::bidi::FSI, crate::bidi::PDI, crate::bidi::LRI, crate::bidi::PDI)));
        assert!(html.contains(&format!("{}Bob &amp; Co{} &lt;{}bob@example.test{}&gt;", crate::bidi::FSI, crate::bidi::PDI, crate::bidi::LRI, crate::bidi::PDI)));
        assert!(html.contains(&format!("{}Carol{} &lt;{}carol@example.test{}&gt;", crate::bidi::FSI, crate::bidi::PDI, crate::bidi::LRI, crate::bidi::PDI)));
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
    fn conversation_stops_loading_at_output_limit_and_omits_attachment_data() {
        let msg = json!({"attachments":[{"name":"note.txt","contentBytes":"c2VjcmV0"}]});
        let html = render_conversation_in(&Utc, std::iter::once(Ok(msg.clone())), MAX_CONVERSATION_BYTES).unwrap();
        assert!(html.contains("note.txt") && !html.contains("c2VjcmV0"));
        let mut loaded = 0;
        let messages = (0..3).map(|_| { loaded += 1; Ok(msg.clone()) });
        assert!(render_conversation_in(&Utc, messages, 32).unwrap_err().to_string().contains("too large"));
        assert_eq!(loaded, 1);
    }

    #[test]
    fn conversation_print_renders_every_member_independently_sanitized_with_boundaries() {
        let messages = vec![
            json!({
                "subject": "Project <Alpha>",
                "receivedDateTime": "2026-12-10T09:00:00Z",
                "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
                "toRecipients": [{"emailAddress": {"address": "bob@example.test"}}],
                "body": {"content": "First fallback"},
                "html": "<div><b>First message<script>evil1()</script>"
            }),
            json!({
                "subject": "Re: Project <Alpha>",
                "receivedDateTime": "2026-12-10T10:00:00Z",
                "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
                "toRecipients": [{"emailAddress": {"address": "alice@example.test"}}],
                "body": {"content": "Second fallback"},
                "html": "<p onclick=\"evil2()\">Second <i>reply</i><img src=\"https://track.test/p.gif\"></p>",
                "attachments": [{"name": "spec & <v2>.pdf", "contentBytes": "JVBERi0="}]
            }),
            json!({
                "subject": "Re: Project <Alpha>",
                "receivedDateTime": "2026-12-10T11:00:00Z",
                "from": {"emailAddress": {"name": "Carol", "address": "carol@example.test"}},
                "toRecipients": [{"emailAddress": {"address": "alice@example.test"}}],
                "body": {"content": "Third plain <script>evil3()</script> & wrap"},
                "html": ""
            }),
        ];
        let html = render_conversation_in(&Utc, messages.into_iter().map(Ok), MAX_CONVERSATION_BYTES).unwrap();
        assert!(html.contains("Content-Security-Policy"));
        assert!(html.contains("Conversation · 3 messages"));
        assert_eq!(html.matches("<article class=\"conversation-message\">").count(), 3);
        assert!(html.contains("Message 1 of 3"));
        assert!(html.contains("Message 2 of 3"));
        assert!(html.contains("Message 3 of 3"));
        assert!(html.contains(&format!("{}Alice{} &lt;{}alice@example.test{}&gt;", crate::bidi::FSI, crate::bidi::PDI, crate::bidi::LRI, crate::bidi::PDI)));
        assert!(html.contains(&format!("{}Bob{} &lt;{}bob@example.test{}&gt;", crate::bidi::FSI, crate::bidi::PDI, crate::bidi::LRI, crate::bidi::PDI)));
        assert!(html.contains(&format!("{}Carol{} &lt;{}carol@example.test{}&gt;", crate::bidi::FSI, crate::bidi::PDI, crate::bidi::LRI, crate::bidi::PDI)));
        assert!(html.contains("First message"));
        assert!(html.contains("Second <i>reply</i>"));
        assert!(html.contains("spec &amp; &lt;v2&gt;.pdf"));
        assert!(html.contains("Third plain &lt;script&gt;evil3()&lt;/script&gt; &amp; wrap"));
        // Message 1's unclosed tags are closed inside its own sanitized block, not leaking into Message 2.
        assert!(html.find("Message 1 of 3").unwrap() < html.find("Message 2 of 3").unwrap());
        assert!(html.find("Message 2 of 3").unwrap() < html.find("Message 3 of 3").unwrap());
        for banned in ["<script>", "evil1()", "evil2()", "onclick", "<img", "track.test"] {
            assert!(!html.contains(banned), "{banned} leaked into conversation print HTML");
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
        let first = write_document(dir.path(), "test", "<html>1</html>").unwrap();
        assert!(first.is_file());
        let base = first.parent().unwrap().to_owned();
        // Unrelated file in Print folder must never be deleted by sweep.
        let bystander = base.join("keep-me.txt");
        std::fs::write(&bystander, b"important").unwrap();
        // Sweeping with age=0 removes our print file but leaves the bystander.
        sweep(&base, std::time::Duration::ZERO);
        assert!(!first.exists(), "old print file should be removed");
        assert!(bystander.exists(), "unrelated file must not be touched");
        // Fresh print file survives a sweep with normal lifetime.
        let fresh = write_document(dir.path(), "test", "<html>2</html>").unwrap();
        sweep(&base, PRINT_LIFETIME);
        assert!(fresh.exists());
    }

    #[test]
    fn sweep_root_cleans_expired_files_without_creating_missing_folder() {
        let empty = tempfile::tempdir().unwrap();
        sweep_root(empty.path(), PRINT_LIFETIME);
        assert!(!empty.path().join("Print").exists(), "sweep_root must not create Print/");

        let dir = tempfile::tempdir().unwrap();
        let old = write_document(dir.path(), "test", "<html>old</html>").unwrap();
        let fresh = write_document(dir.path(), "test", "<html>fresh</html>").unwrap();
        let bystander = old.parent().unwrap().join("keep.txt");
        std::fs::write(&bystander, b"keep").unwrap();

        let past = std::time::SystemTime::now() - PRINT_LIFETIME - std::time::Duration::from_secs(60);
        std::fs::OpenOptions::new().write(true).open(&old).unwrap().set_modified(past).unwrap();

        sweep_root(dir.path(), PRINT_LIFETIME);
        assert!(!old.exists(), "expired print file must be removed");
        assert!(fresh.exists(), "fresh print file must remain");
        assert!(bystander.exists(), "unrelated file must remain");

        // Zero-age purge (used on account removal) removes even fresh print files, leaving bystanders.
        sweep_root(dir.path(), std::time::Duration::ZERO);
        assert!(!fresh.exists(), "zero-age purge must remove all print files");
        assert!(bystander.exists(), "unrelated file must remain after purge");
    }

    #[cfg(windows)]
    #[test]
    fn windows_print_folder_sets_owner_only_acl_and_rejects_junctions() {
        let dir = tempfile::tempdir().unwrap();
        let base = write_document(dir.path(), "test", "test").unwrap().parent().unwrap().to_owned();
        assert!(
            crate::security::windows::private(&base, true).unwrap(),
            "Print directory must have a protected owner-only DACL"
        );
        // Written print file inherits the owner-only DACL.
        let file = write_document(dir.path(), "test", "<html>private</html>").unwrap();
        assert!(
            crate::security::windows::private(&file, false).unwrap(),
            "Generated print file must inherit owner-only DACL"
        );

        // Create a real NTFS directory junction at <root>/Print -> <target>.
        let jroot = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let decoy = target.path().join(format!("{PRINT_PREFIX}0123456789abcdef0123456789abcdef{PRINT_SUFFIX}"));
        std::fs::write(&decoy, b"do not delete").unwrap();
        let junction = jroot.path().join("Print");
        let status = maktab_kit::update::command_without_console("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(target.path())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");

        assert!(crate::security::directory(&junction.join("child")).is_err());
        let resolved = crate::security::checked(&junction.join("profile")).unwrap();
        assert_eq!(resolved, attachments::canonical_path(target.path()).unwrap().join("profile"));
        crate::security::profile(&resolved, true).unwrap();
        assert!(target.path().join("profile").is_dir());
        // sweep_root must refuse to follow the junction and leave target untouched.
        sweep_root(jroot.path(), std::time::Duration::ZERO);
        assert!(decoy.exists(), "sweep_root must never traverse a junction");
        // Clean up the junction itself (removes reparse point without deleting target contents).
        let _ = std::fs::remove_dir(&junction);
    }

    #[test]
    fn message_print_falls_back_to_plain_text_when_sanitized_html_is_empty_and_prints_draft_bcc() {
        let stripped = json!({
            "subject": "Stripped HTML",
            "receivedDateTime": "2026-12-10T09:00:00Z",
            "from": {"emailAddress": {"name": "Ann", "address": "ann@example.test"}},
            "toRecipients": [{"emailAddress": {"address": "me@example.test"}}],
            "body": {"content": "Plain fallback <text> & details"},
            "html": "<script>evil()</script><img src=\"https://track.test/p.gif\">"
        });
        let html = render_message_in(&Utc, &stripped, false);
        assert!(html.contains("Plain fallback &lt;text&gt; &amp; details"));
        assert!(!html.contains("<script>"));

        let empty_divs = json!({
            "subject": "Empty tags",
            "receivedDateTime": "2026-12-10T09:00:00Z",
            "from": {"emailAddress": {"address": "ann@example.test"}},
            "body": {"content": "Visible plain body"},
            "html": "<div>   <br>  </div>"
        });
        let html2 = render_message_in(&Utc, &empty_divs, false);
        assert!(html2.contains("Visible plain body"));

        let draft = json!({
            "subject": "Draft memo",
            "from": "me@example.test",
            "to": "alice@example.test",
            "cc": "bob@example.test",
            "bcc": "secret <blind@example.test>",
            "body": "Draft content",
            "html": ""
        });
        let draft_html = render_message_in(&Utc, &draft, true);
        assert!(draft_html.contains("<th>Bcc:</th><td>\u{2068}secret\u{2069} &lt;\u{2066}blind@example.test\u{2069}&gt;</td>"));
    }

    #[test]
    fn concurrent_write_document_handles_print_folder_creation_race_and_marks_motw() {
        let dir = tempfile::tempdir().unwrap();
        let barrier = std::sync::Barrier::new(8);
        let paths: Vec<PathBuf> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|i| {
                    let root = dir.path();
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        write_document(root, "test", &format!("<html>doc {i}</html>")).unwrap()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(paths.len(), 8);
        for p in &paths {
            assert!(p.is_file());
            #[cfg(windows)]
            {
                let mut stream = p.as_os_str().to_owned();
                stream.push(":Zone.Identifier");
                assert!(
                    std::fs::read_to_string(stream).unwrap().contains("ZoneId=3"),
                    "print file must carry Mark of the Web"
                );
            }
        }
    }
}
