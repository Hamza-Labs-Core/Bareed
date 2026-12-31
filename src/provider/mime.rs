//! Reading and writing messages: MIME parsing, safe HTML, recipient lists,
//! Bridge identities and Bareed's IMAP category flags.
use crate::Result;
use base64::Engine;
use chrono::{DateTime, FixedOffset, Utc};
use mail_parser::decoders::{base64::base64_decode, quoted_printable::quoted_printable_decode};
use mail_parser::{Address, Encoding, MessageParser, MimeHeaders, PartType};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

mod clean;
mod limits;
pub(crate) use limits::within;
pub(crate) use clean::shown_text;
#[cfg(test)]
pub(crate) use clean::document_dir;
pub(crate) use clean::stored_html;
pub use clean::{outgoing, picture_html, safe_html};

/// Splits "Ann <ann@x.test>, bob@y.test (Bob); \"Doe, J\" <j@z.test>" into
/// (name, address) pairs, the way a mail client reads a To field. A
/// parenthesized comment names a bare address, as Python's getaddresses
/// One parsed segment of a comma/semicolon-separated mailbox header list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedMailbox {
    Valid {
        raw: String,
        name: String,
        address: String,
    },
    Invalid {
        raw: String,
    },
}

/// Trims ONLY ordinary ASCII spaces and line-break separators (`\r`, `\n`),
/// preserving tabs (`\t`), control characters, and Unicode whitespace/format
/// characters so prohibited characters are caught by validation rather than
/// silently stripped (R7).
pub fn trim_mailbox_edge(s: &str) -> &str {
    s.trim_matches([' ', '\r', '\n'])
}

/// Splits a mailbox list on unquoted `,`, `;`, or line breaks (`\r`/`\n`) outside
/// `(...)` comments and `<...>` angle brackets, preserving quoted display names
/// containing commas such as `"Doe, Jane" <jane@example.test>` while letting
/// pasted one-address-per-line lists split cleanly without stripping tabs (R7).
pub fn split_mailbox_segments(text: &str) -> Vec<String> {
    let mut parts = vec![];
    let mut current = String::new();
    let (mut quoted, mut angle, mut depth) = (false, false, 0usize);
    let mut escaped = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if escaped {
            escaped = false;
            current.push('\\');
            current.push(c);
            continue;
        }
        match c {
            '\\' if quoted || depth > 0 => {
                escaped = true;
                continue;
            }
            '"' if !angle && depth == 0 => quoted = !quoted,
            '(' if !quoted && !angle => depth += 1,
            ')' if !quoted && !angle && depth > 0 => depth -= 1,
            '<' if !quoted && depth == 0 => angle = true,
            '>' if !quoted && depth == 0 => angle = false,
            ',' | ';' | '\r' | '\n' if !quoted && !angle && depth == 0 => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    parts.push(current);
    parts
}

/// Parses every non-empty segment of a mailbox list using the exact RFC-5322 rules
/// enforced by [`recipients`], returning invalid tokens instead of silently dropping them.
pub fn parse_mailbox_list(text: &str) -> Vec<ParsedMailbox> {
    let mut out = Vec::new();
    for seg in split_mailbox_segments(text) {
        let trimmed = trim_mailbox_edge(&seg);
        if trimmed.is_empty() {
            continue;
        }
        match recipients(trimmed) {
            Ok(mut list) if list.len() == 1 => {
                let (name, address) = list.remove(0);
                out.push(ParsedMailbox::Valid {
                    raw: trimmed.to_owned(),
                    name,
                    address,
                });
            }
            _ => out.push(ParsedMailbox::Invalid {
                raw: trimmed.to_owned(),
            }),
        }
    }
    out
}

/// did. Anything that isn't an address is refused rather than skipped, so a
/// message never goes out to fewer people than were typed.
pub fn recipients(text: &str) -> Result<Vec<(String, String)>> {
    let mut parts = vec![];
    let (mut current, mut comment) = (String::new(), String::new());
    let (mut quoted, mut angle, mut depth) = (false, false, 0usize);
    let mut escaped = false;
    for c in text.chars() {
        if escaped {
            escaped = false;
            if depth > 0 {
                comment.push(c)
            } else {
                current.push('\\');
                current.push(c)
            }
            continue;
        }
        match c {
            '\\' if quoted || depth > 0 => {
                escaped = true;
                continue;
            }
            '"' if !angle && depth == 0 => quoted = !quoted,
            '(' if !quoted && !angle => {
                depth += 1;
                if depth > 1 {
                    comment.push(c);
                }
                continue;
            }
            ')' if !quoted && !angle && depth > 0 => {
                depth -= 1;
                if depth > 0 {
                    comment.push(c);
                }
                continue;
            }
            _ if depth > 0 => {
                comment.push(c);
                continue;
            }
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' | ';' if !quoted && !angle => {
                parts.push((std::mem::take(&mut current), std::mem::take(&mut comment)));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if quoted || angle || depth > 0 {
        return Err("Check the recipients: a quote, bracket or parenthesis isn't closed.".into());
    }
    parts.push((current, comment));
    let mut out = vec![];
    for (part, comment) in parts {
        // R7: trim ONLY ordinary ASCII spaces here so tabs, line breaks, and
        // control/Unicode whitespace are rejected by validation rather than stripped.
        let p = part.trim_matches(' ');
        if p.is_empty() {
            continue;
        }
        let bad = || -> Box<dyn std::error::Error> { format!("\"{p}\" isn't an email address.").into() };
        // Outside quoted text a part holds at most one "<address>", and
        // nothing may follow it: "Ann <a@x> Bob <b@y>" names two people.
        let bare = unquoted(p);
        let (name, addr) = match (bare.find('<'), bare.rfind('<'), bare.find('>')) {
            (None, None, None) => ("", p),
            (Some(l), Some(l2), Some(r))
                if l == l2
                    && l < r
                    && bare[r + 1..].trim_matches(' ').is_empty()
                    && bare.matches('>').count() == 1 =>
            {
                (p[..l].trim_matches(' '), p[l + 1..r].trim_matches(' '))
            }
            _ => return Err(bad()),
        };
        if !valid_address(addr) {
            return Err(bad());
        }
        let name = unescape(name.trim_matches(' '));
        let name = name.trim_matches('"').trim_matches(' ');
        let name = if name.is_empty() { comment.trim_matches(' ') } else { name };
        out.push((name.to_owned(), addr.to_owned()));
    }
    Ok(out)
}
/// The text with quoted strings blanked out (same byte length), so their
/// contents can't be mistaken for structure.
fn unquoted(text: &str) -> String {
    let (mut quoted, mut escaped) = (false, false);
    text.chars()
        .map(|c| {
            let blank = quoted || c == '"';
            if escaped {
                escaped = false;
            } else if quoted && c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = !quoted;
            }
            if blank { " ".repeat(c.len_utf8()) } else { c.to_string() }
        })
        .collect()
}
fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' { chars.next().unwrap_or(c) } else { c });
    }
    out
}
/// An RFC 5322 addr-spec: a dot-atom or quoted local part, then a domain of
/// non-empty labels (internationalized names allowed) or an address literal.
/// Rejects zero-width, bidi, control, format, full-width, and ASCII-folding
/// confusable characters so look-alike addresses are always invalid and never
/// silently cleaned into a different valid address (C1).
fn valid_address(addr: &str) -> bool {
    if addr.chars().any(crate::avatar::is_confusable_email_char) {
        return false;
    }
    let Some(at) = addr.rfind('@') else { return false };
    let (local, domain) = (&addr[..at], &addr[at + 1..]);
    let atom = |part: &str, ok: &dyn Fn(char) -> bool| {
        !part.is_empty() && part.split('.').all(|piece| !piece.is_empty() && piece.chars().all(ok))
    };
    let local_ok = if local.len() >= 2 && local.starts_with('"') && local.ends_with('"') {
        let inner = &local[1..local.len() - 1];
        let mut escaped = false;
        inner.chars().all(|c| {
            if escaped {
                escaped = false;
                return !matches!(c, '\r' | '\n');
            }
            escaped = c == '\\';
            !matches!(c, '"' | '\r' | '\n')
        }) && !escaped
    } else {
        atom(local, &|c: char| c.is_alphanumeric() || "!#$%&'*+-/=?^_`{|}~".contains(c))
    };
    let domain_ok = if let Some(literal) = domain.strip_prefix('[').and_then(|d| d.strip_suffix(']')) {
        !literal.is_empty() && literal.chars().all(|c| c.is_ascii_graphic() && !"[]\\".contains(c))
    } else {
        atom(domain, &|c: char| c.is_alphanumeric() || c == '-')
            && domain.split('.').all(|label| !label.starts_with('-') && !label.ends_with('-'))
    };
    local_ok && domain_ok
}
/// Microsoft Graph recipient objects for a typed recipient list.
pub fn graph_recipients(text: &str) -> Result<Value> {
    Ok(json!(recipients(text)?
        .into_iter()
        .map(|(n, a)| json!({"emailAddress":{"name":n,"address":a}}))
        .collect::<Vec<_>>()))
}
fn addresses(a: Option<&Address>) -> Vec<Value> {
    let Some(a) = a else { return vec![] };
    a.iter()
        .filter_map(|x| {
            let address = x.address()?;
            Some(json!({"emailAddress":{"name":x.name().unwrap_or(""),"address":address}}))
        })
        .collect()
}
/// Message-IDs as they appear in headers, angle brackets included.
fn ids(v: &mail_parser::HeaderValue) -> String {
    match v {
        mail_parser::HeaderValue::Text(t) => format!("<{t}>"),
        mail_parser::HeaderValue::TextList(l) => {
            l.iter().map(|t| format!("<{t}>")).collect::<Vec<_>>().join(" ")
        }
        _ => String::new(),
    }
}

/// The largest message Bareed downloads whole, as for Microsoft Graph.
pub const MAX_MESSAGE_BYTES: usize = crate::attachments::MESSAGE_DOWNLOAD_LIMIT as usize;
/// The most files kept of one message.
const MAX_PARTS: usize = 500;
/// The longest text, and the longest HTML, kept of one message.
const MAX_TEXT: usize = 8 << 20;
/// What is read of a message too large to keep.
const LARGE_HEAD: usize = 256 * 1024;

/// The headers of a message, or of its first lines, as they are written.
pub fn header_lines(raw: &[u8]) -> Vec<(String, String)> {
    let mut raw = raw.to_vec();
    if !raw.ends_with(b"\r\n\r\n") {
        raw.extend_from_slice(b"\r\n\r\n");
    }
    let Some(parsed) = MessageParser::default().parse_headers(within(&raw)) else { return vec![] };
    parsed.headers_raw().map(|(name, value)| (name.to_owned(), value.to_owned())).collect()
}

/// Says on the record what was left out, where the reader lists the files.
/// Forwarding the whole message is refused while something is missing.
pub(super) fn left_out(record: &mut Value, notes: &[&str]) {
    if !notes.is_empty() {
        record["attachmentsSkipped"] = json!(notes);
    }
}

/// The record of a message that stopped the mail process: its headers, or at
/// the second `attempt` nothing a sender wrote, and why there is no more.
pub fn read_skipped(raw: &[u8], attempt: u64, received: DateTime<FixedOffset>) -> Value {
    #[cfg(test)]
    trip(raw, attempt);
    let raw = &raw[..raw.len().min(64 * 1024)];
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |at| at + 4);
    let mut record = read_whole(if attempt > 1 { b"" } else { &raw[..end] }, received);
    record["attachments"] = json!([]);
    record["hasAttachments"] = json!(false);
    left_out(&mut record, &[skipped_note()]);
    record
}

pub fn skipped_note() -> &'static str {
    crate::i18n::tr("Bareed couldn't read this message, so there is only what arrived with it, such as its sender and date. Open it on your mail provider's website to see all of it.")
}

/// Messages of tests that stop the process that reads them, at the first
/// attempt or also at the next one.
#[cfg(test)]
pub(super) fn trip(raw: &[u8], attempt: u64) {
    let has = |mark: &str| raw.windows(mark.len()).any(|w| w == mark.as_bytes());
    let last = if has("test-trip-twice") { 1 } else { 0 };
    if attempt <= last && has("test-trip-crash") {
        panic!("a message that ends the mail process");
    }
    if attempt <= last && has("test-trip-hang") {
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
}

/// The record for a message too large to download: its headers and what
/// text came first in `head`, without files.
pub fn read_large(head: &[u8], size: u64, received: DateTime<FixedOffset>) -> Value {
    let mut record = read_whole(&head[..head.len().min(LARGE_HEAD)], received);
    record["attachments"] = json!([]);
    // Nothing gets this large without files.
    record["hasAttachments"] = json!(true);
    record["tooLarge"] = json!(true);
    record["size"] = json!(size);
    left_out(&mut record, &[crate::i18n::tr("This message is too large to download. Open it on your mail provider's website to see all of it.")]);
    record
}

/// The record Bareed stores for a downloaded message, in the same shape as a
/// Microsoft Graph message.
pub fn read(raw: &[u8], received: DateTime<FixedOffset>) -> Value {
    #[cfg(test)]
    trip(raw, 0);
    if raw.len() > MAX_MESSAGE_BYTES {
        return read_large(raw, raw.len() as u64, received);
    }
    read_whole(raw, received)
}

/// `text` up to `MAX_TEXT` bytes, cut between characters.
fn bounded(mut text: String) -> String {
    text.truncate(text.floor_char_boundary(MAX_TEXT));
    text
}

fn read_whole(whole: &[u8], received: DateTime<FixedOffset>) -> Value {
    let raw = within(whole);
    let cut = raw.len() < whole.len();
    let unusual = crate::i18n::tr("This message is built in an unusual way, so Bareed shows only the first part of it.");
    let Some(m) = MessageParser::default().parse(raw) else {
        let mut record = json!({"subject":"","body":{"contentType":"text","content":bounded(String::from_utf8_lossy(raw).into_owned())},
            "receivedDateTime":received.with_timezone(&Utc).to_rfc3339(),"hasAttachments":false,"attachments":[],
            "html":"","importance":"normal","toRecipients":[],"ccRecipients":[],"replyTo":[],"from":{}});
        if cut {
            left_out(&mut record, &[unusual]);
        }
        return record;
    };
    let mut notes = vec![];
    let formatted = m
        .body_html(0)
        .filter(|_| m.html_body_count() > 0 && m.html_part(0).is_some_and(|p| p.is_content_type("text", "html")));
    let stored = formatted.as_deref().filter(|h| h.len() <= MAX_TEXT).map(stored_html).filter(|(html, _)| html.len() <= MAX_TEXT);
    if formatted.is_some() && stored.is_none() {
        notes.push(crate::i18n::tr("This message is very long, so Bareed shows its text without formatting."));
    }
    let (html, pictures) = stored.unwrap_or_default();
    // Rules, search and notifications read the text the reader shows. A
    // sender can put another one in the plain part.
    let shown = shown_text(&html, &pictures);
    let body = if shown.trim().is_empty() {
        let text = m.body_text(0).map(|t| t.to_string()).unwrap_or_default();
        if text.len() > MAX_TEXT {
            notes.push(crate::i18n::tr("This message is very long, so Bareed shows only the first part of its text."));
        }
        bounded(text)
    } else {
        shown
    };
    let files = m.attachments().count();
    let mut room = MAX_MESSAGE_BYTES;
    let attachments: Vec<Value> = m
        .attachments()
        .take(MAX_PARTS)
        .map_while(|p| {
            let data: Vec<u8> = match p.message() {
                Some(inner) => inner.raw_message().to_vec(),
                // mail-parser hands text parts back converted to UTF-8. A
                // forwarded file must keep its own bytes, so undo only the
                // transfer encoding of the original.
                None if matches!(p.body, PartType::Text(_) | PartType::Html(_)) => {
                    let raw = m
                        .raw_message()
                        .get(p.raw_body_offset() as usize..p.raw_end_offset() as usize)
                        .unwrap_or_default();
                    match p.encoding {
                        Encoding::Base64 => base64_decode(raw),
                        Encoding::QuotedPrintable => quoted_printable_decode(raw),
                        Encoding::None => Some(raw.to_vec()),
                    }
                    .unwrap_or_else(|| p.contents().to_vec())
                }
                None => p.contents().to_vec(),
            };
            room = room.checked_sub(data.len())?;
            let kind = p
                .content_type()
                .map(|c| match c.subtype() {
                    Some(s) => format!("{}/{}", c.ctype(), s),
                    None => c.ctype().to_string(),
                })
                .unwrap_or_else(|| "application/octet-stream".into());
            let mut file = json!({"name":p.attachment_name().unwrap_or("attachment"),"contentType":kind.to_lowercase(),
                   "contentBytes":B64.encode(data)});
            if let Some(id) = p.content_id().filter(|_| !p.content_disposition().is_some_and(|d|d.ctype().eq_ignore_ascii_case("attachment"))) {
                file["contentId"] = json!(id);
                file["isInline"] = json!(true);
            }
            Some(file)
        })
        .collect();
    if attachments.len() < files {
        notes.push(crate::i18n::tr("This message has too many attachments, so Bareed kept only the first ones."));
    } else if cut {
        notes.push(unusual);
    }
    let importance = m
        .header_raw("Importance")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_else(|| "normal".into());
    let mut record = json!({
        "html": html, "pictureHtml":pictures,
        "subject": m.subject().unwrap_or(""),
        "internetMessageId": m.message_id().map(|i| format!("<{i}>")).unwrap_or_default(),
        "replyTo": addresses(m.reply_to()),
        "references": ids(m.references()),
        "inReplyTo": ids(m.in_reply_to()),
        "from": addresses(m.from()).into_iter().next().unwrap_or_else(|| json!({})),
        "toRecipients": addresses(m.to()),
        "ccRecipients": addresses(m.cc()),
        "bccRecipients": addresses(m.bcc()),
        "body": {"contentType":"text","content":body},
        "receivedDateTime": received.with_timezone(&Utc).to_rfc3339(),
        "hasAttachments": !attachments.is_empty(),
        "attachments": attachments,
        "importance": if importance.is_empty() { "normal".into() } else { importance },
    });
    if !m.header_raw("Auto-Submitted").is_some_and(|v| !v.trim().eq_ignore_ascii_case("no"))
        && !m.header_raw("Content-Type").is_some_and(|v| v.to_ascii_lowercase().contains("multipart/report"))
    {
        if let Some(to) = m.header_raw("Disposition-Notification-To")
            .or_else(|| m.header_raw("X-Confirm-Reading-To"))
            .and_then(|v| super::delivery::single(v.trim()))
        {
            record["receiptTo"] = json!(to);
            record["isReadReceiptRequested"] = json!(true);
        }
    }
    if let Some(rights) = super::rights::from_headers(m.headers_raw()) {
        record["rights"] = rights;
    }
    left_out(&mut record, &notes);
    if m.header_raw("List-Unsubscribe")
        .or_else(|| m.header_raw("List-Unsubscribe-Post"))
        .is_some_and(|s| !s.trim().is_empty())
    {
        record["listUnsubscribe"] = json!(true);
    }
    let header_pairs: Vec<(&str, &str)> = m
        .headers()
        .iter()
        .filter_map(|h| {
            let val = m
                .raw_message()
                .get(h.offset_start as usize..h.offset_end as usize)
                .and_then(|b| std::str::from_utf8(b).ok())?;
            Some((h.name.as_str(), val))
        })
        .collect();
    if !header_pairs.is_empty() {
        crate::rules::apply_loop_headers(&mut record, header_pairs.iter().copied());
    }
    // Keep the local preview independent of the network, even for custom
    // fields not otherwise projected into the message summary.
    record["size"]=json!(whole.len());
    // Budget complete fields, never a prefix that would change :is results.
    let mut budget=32768;
    let mut rule_headers=Vec::new();
    for &(name,value) in &header_pairs {
        let lower=name.to_ascii_lowercase();
        if matches!(lower.as_str(),"received"|"dkim-signature"|"authentication-results")
            || lower.starts_with("arc-") {continue}
        if value.len()>8192 || name.len()>256 {
            record["ruleHeadersPartial"]=json!(true);
            continue;
        }
        let field=json!([name,crate::server_rules::decode_header(value)]);
        let size=field.to_string().len()+1;
        if size+2>budget{record["ruleHeadersPartial"]=json!(true);continue}
        budget-=size;
        rule_headers.push(field)
    }
    record["ruleHeaders"]=Value::Array(rule_headers);
    record["ruleHeadersDecoded"]=json!(true);
    let multiple_from = m.header_values(mail_parser::HeaderName::From).count() > 1
        || m.from().is_some_and(|list| list.iter().count() > 1);
    crate::pictures::apply_policy_headers(&mut record, header_pairs);
    if multiple_from {
        record["multipleFrom"] = json!(true);
    }
    record
}

/// Bridge exposes one message under several folders and labels. Its internal
/// ID, or the whole MIME when that header is missing, identifies the message.
pub fn bridge_key(raw: &[u8]) -> String {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let internal = MessageParser::default()
        .parse_headers(within(&raw[..end]))
        .and_then(|h| h.header_raw("X-Pm-Internal-Id").map(|v| v.trim().to_owned()))
        .filter(|v| !v.is_empty());
    let mut digest = Sha256::new();
    match internal {
        Some(id) => {
            digest.update(b"id:");
            digest.update(id.as_bytes());
        }
        None => {
            digest.update(b"mime:");
            digest.update(raw);
        }
    }
    format!("{:x}", digest.finalize())
}

/// Maximum length (in bytes) of an IMAP keyword Bareed sends to a server.
/// Match the default Dovecot limit. Longer encoded names stay local-only.
pub const MAX_IMAP_KEYWORD_LEN: usize = 50;

/// Bareed stores categories on IMAP servers as keywords: "Bareed-" + base32.
pub fn category_flag(name: &str) -> String {
    format!(
        "Bareed-{}",
        data_encoding::BASE32_NOPAD.encode(name.as_bytes())
    )
}

/// Encodes a category name as an IMAP keyword, returning `None` if the encoded
/// keyword exceeds `MAX_IMAP_KEYWORD_LEN` bytes.
pub fn category_flag_checked(name: &str) -> Option<String> {
    let flag = category_flag(name);
    (flag.len() <= MAX_IMAP_KEYWORD_LEN).then_some(flag)
}

/// Decodes one Bareed IMAP category keyword (`Bareed-<base32>`, case-insensitive)
/// back into its category name.
pub fn decode_category_flag(flag: &str) -> Option<String> {
    let prefix = flag.get(..7)?;
    if !prefix.eq_ignore_ascii_case("bareed-") {
        return None;
    }
    let upper = flag[7..].to_ascii_uppercase();
    let bytes = data_encoding::BASE32_NOPAD.decode(upper.as_bytes()).ok()?;
    let name = String::from_utf8(bytes).ok()?;
    let trimmed = name.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Read, flagged and category state from an IMAP flag list.
pub fn flags(marks: &[String]) -> Value {
    let lower: Vec<String> = marks.iter().map(|m| m.to_lowercase()).collect();
    let mut sorted = lower.clone();
    sorted.sort();
    let categories: Vec<String> = crate::categories::dedupe_names(
        sorted.iter().filter_map(|m| decode_category_flag(m)),
    );
    let is_junk = lower
        .iter()
        .any(|m| crate::pictures::is_junk_label(m));
    json!({
        "ruleFlags": marks.iter().filter(|m| !matches!(m.to_ascii_lowercase().as_str(), "\\seen"|"\\flagged"|"$junk")).collect::<Vec<_>>(),
        "isRead": lower.iter().any(|m| m == "\\seen"),
        "flagged": lower.iter().any(|m| m == "\\flagged"),
        "isJunk": is_junk,
        "categories": categories,
    })
}

/// A sender name or Reply-To as one safe header value: no line breaks or
/// other control characters, single spaces, at most 128 characters.
pub fn clean_name(name: &str) -> String {
    let flat: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    flat.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(128).collect()
}
/// Who an account's mail comes from: the name it sends under (empty for a
/// bare address) and the Reply-To address, if one is set.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub reply_to: String,
}
impl Identity {
    /// The identity an account config names (`displayName`, `replyTo`).
    pub fn of(config: &Value) -> Self {
        Self {
            name: clean_name(config["displayName"].as_str().unwrap_or("")),
            reply_to: config["replyTo"].as_str().unwrap_or("").trim().to_owned(),
        }
    }
}
/// Builds the outgoing message for SMTP. Bcc recipients go in the envelope only.
pub fn build(from: &str, draft: &Value) -> Result<Vec<u8>> {
    build_as(&Identity::default(), from, draft)
}
/// Builds the outgoing message from `"Name" <from>`. mail-builder encodes a
/// name with non-ASCII letters (Arabic included) as an RFC 2047 encoded word.
pub fn build_as(identity: &Identity, from: &str, draft: &Value) -> Result<Vec<u8>> {
    if super::protection::requested(draft) {
        return Err(crate::i18n::tr("Protected mail requires a verified MIME envelope.").into());
    }
    build_for_protection(identity, from, draft, false)
}

/// The IDs a reply names, without their brackets: what it answers, and the
/// whole thread ending in that, each once.
pub(super) fn thread_ids(reply: &str, references: &str) -> (Vec<String>, Vec<String>) {
    let clean = |s: &str| -> Vec<String> {
        s.split_whitespace()
            .map(|i| i.trim_matches(['<', '>']).to_owned())
            .filter(|i| !i.is_empty())
            .collect()
    };
    let parents = clean(reply);
    let mut thread: Vec<String> = vec![];
    for id in clean(references).into_iter().chain(parents.iter().cloned()) {
        if !thread.contains(&id) {
            thread.push(id);
        }
    }
    (parents, thread)
}

/// The message Microsoft submits as it is, with its own `In-Reply-To` when
/// the message it answers is in another mailbox.
pub(super) fn build_for_graph(identity: &Identity, from: &str, draft: &Value) -> Result<Vec<u8>> {
    if super::protection::requested(draft) {
        return Err(crate::i18n::tr("Protected mail requires a verified MIME envelope.").into());
    }
    build_for_protection(identity, from, draft, true)
}

/// Only Graph needs Bcc on its submission copy. SMTP has a separate envelope.
pub(super) fn build_for_protection(identity: &Identity, from: &str, draft: &Value, graph: bool) -> Result<Vec<u8>> {
    let field = |k: &str| draft[k].as_str().unwrap_or("").to_owned();
    for k in ["to", "cc", "bcc", "subject"] {
        if field(k).contains(['\r', '\n']) {
            return Err("Unexpected newline in a mail header.".into());
        }
    }
    let list = |k: &str| -> Result<Vec<(String, String)>> { recipients(&field(k)) };
    let name = clean_name(&identity.name);
    let sender = if name.is_empty() {
        mail_builder::headers::address::Address::new_address(None::<String>, from.to_owned())
    } else {
        mail_builder::headers::address::Address::new_address(Some(name.clone()), from.to_owned())
    };
    let mut b = mail_builder::MessageBuilder::new()
        .from(sender)
        .to(list("to")?)
        .subject(field("subject"));
    use mail_builder::headers::raw::Raw;
    if let Some(level @ ("high" | "low")) = draft["messageImportance"].as_str() {
        b = b.header("Importance", Raw::new(level.to_owned()));
    }
    if let Some(level @ ("Personal" | "Private" | "Company-Confidential")) = draft["messageSensitivity"].as_str() {
        b = b.header("Sensitivity", Raw::new(level.to_owned()));
    }
    if let Some(d) = super::delivery::delegated(draft)?.filter(|d| d.on_behalf) {
        // Who wrote it, beside whom it is from (RFC 5322).
        let by = crate::store::val(draft, "/delegatedSender/by");
        if super::delivery::single(&by).as_deref() != Some(by.as_str()) || by.eq_ignore_ascii_case(&d.owner) {
            return Err(crate::i18n::tr("Choose an authorized From address.").into());
        }
        b = b.sender(mail_builder::headers::address::Address::new_address(None::<String>, by));
    }
    if draft["isReadReceiptRequested"] == true {
        b = b.header("Disposition-Notification-To", Raw::new(from.to_owned()));
    }
    if draft["isDeliveryReceiptRequested"] == true {
        b = b.header("Return-Receipt-To", Raw::new(from.to_owned()));
    }
    if !identity.reply_to.trim().is_empty() && !draft["receiptOriginal"].is_string() {
        let reply_to = recipients(&identity.reply_to)?;
        let [(_, address)] = reply_to.as_slice() else {
            return Err("Enter one reply-to address.".into());
        };
        b = b.reply_to(mail_builder::headers::address::Address::new_address(
            (!name.is_empty()).then(|| name.clone()),
            address.clone(),
        ));
    }
    if let Ok(stamp) = chrono::DateTime::parse_from_rfc3339(&field("originalDate")) {
        b = b.date(stamp.timestamp());
    }
    // A queued message keeps one Message-ID across every attempt, so a
    // receiving server or client can tell a repeat from a new message.
    let stable = if field("originalId").trim().is_empty() { field("messageId") } else { field("originalId") };
    if let Some(id) = crate::store::message_ids(&stable).first()
        .filter(|id| !id.contains(['\r', '\n', '<', '>'])) {
        b = b.message_id(id.clone());
    }
    let auto_sub = field("autoSubmitted");
    if !auto_sub.trim().is_empty() && !auto_sub.contains(['\r', '\n']) {
        b = b.header("Auto-Submitted", mail_builder::headers::raw::Raw::new(auto_sub.trim().to_owned()));
    }
    let bareed_auto = field("bareedAuto");
    if !bareed_auto.trim().is_empty() && !bareed_auto.contains(['\r', '\n']) {
        b = b.header(
            crate::rules::BAREED_AUTO_HEADER,
            mail_builder::headers::raw::Raw::new(bareed_auto.trim().to_owned()),
        );
    }
    if graph && !field("bcc").trim().is_empty() {
        b = b.bcc(list("bcc")?);
    }
    let cc = list("cc")?;
    if !cc.is_empty() {
        b = b.cc(cc);
    }
    let reply = field("inReplyTo");
    if !reply.trim().is_empty() {
        let (parents, references) = thread_ids(&reply, &field("references"));
        b = b.in_reply_to(parents);
        b = b.references(references);
    }
    use mail_builder::mime::MimePart;
    let html = if draft["plainTextOnly"] == true {
        String::new()
    } else {
        outgoing(&field("html"))
    };
    use mail_builder::headers::content_type::ContentType;
    let ids=crate::pictures::references(&html);
    let mut related = vec![];
    let mut regular = vec![];
    if !html.is_empty() {
        related.push(MimePart::new("text/html", html));
    }
    for a in draft["attachments"].as_array().into_iter().flatten() {
        if draft["plainTextOnly"] == true && crate::pictures::inline_id(a).is_some() {
            continue;
        }
        let data = B64
            .decode(a["contentBytes"].as_str().unwrap_or(""))
            .map_err(|_| "An attachment is damaged.")?;
        let name = crate::attachments::safe_name(a["name"].as_str().unwrap_or("attachment"));
        let kind = crate::attachments::content_type_or(a["contentType"].as_str().unwrap_or(""), &name).to_owned();
        let part = MimePart::new(kind, data);
        if let Some(cid) = crate::pictures::inline_id(a).filter(|id|ids.contains(&id.to_ascii_lowercase())) {
            related.push(part.header("Content-Disposition",ContentType::new("inline").attribute("filename",name)).cid(cid.to_owned()));
        } else {
            regular.push(part.attachment(name));
        }
    }
    let mut body = MimePart::new("text/plain", field("body"));
    if !related.is_empty() {
        let rich = if related.len() == 1 { related.remove(0) } else { MimePart::new(ContentType::new("multipart/related").attribute("type","text/html"), related) };
        body = MimePart::new("multipart/alternative", vec![body, rich]);
    }
    // An answer to a meeting or an invitation: calendar programs read this
    // part, everyone else the text (RFC 6047).
    if let Some(text) = draft["calendar"]["text"].as_str() {
        let method = match draft["calendar"]["method"].as_str() {
            Some(m @ ("REQUEST" | "CANCEL" | "COUNTER")) => m,
            _ => "REPLY",
        };
        let kind = ContentType::new("text/calendar").attribute("method", method).attribute("charset", "utf-8");
        body = MimePart::new("multipart/alternative", vec![body, MimePart::new(kind, text.to_owned())]);
    }
    if let Some(original) = draft["receiptOriginal"].as_str() {
        let disposition = if draft["automaticReceipt"] == true {
            "automatic-action/MDN-sent-automatically"
        } else {
            "manual-action/MDN-sent-manually"
        };
        let mut report = format!("Final-Recipient: rfc822; {from}\r\n");
        if !original.is_empty() && !original.contains(['\r', '\n']) {
            report.push_str(&format!("Original-Message-ID: {original}\r\n"));
        }
        report.push_str(&format!("Disposition: {disposition}; displayed\r\n"));
        body = MimePart::new(ContentType::new("multipart/report").attribute("report-type", "disposition-notification"),
            vec![body, MimePart::new("message/disposition-notification", report)]);
    }
    if !regular.is_empty() {
        regular.insert(0, body);
        body = MimePart::new("multipart/mixed", regular);
    }
    Ok(b.body(body).write_to_vec()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The sender's name goes out as Outlook sends it, `"Name" <addr>`, with
    /// non-ASCII names (Arabic included) as RFC 2047 encoded words.
    #[test]
    fn sender_name_and_reply_to_are_encoded() {
        let draft = json!({"to":"friend@example.test","subject":"Hi","body":"Hello","messageId":"<q1@example.test>"});
        let parse = |raw: &[u8]| {
            let m = MessageParser::default().parse(raw).unwrap();
            let from = m.from().and_then(|a| a.first()).map(|a| (a.name().map(str::to_owned), a.address().map(str::to_owned)));
            let reply = m.reply_to().and_then(|a| a.first()).map(|a| (a.name().map(str::to_owned), a.address().map(str::to_owned)));
            (from, reply, m.message_id().map(str::to_owned))
        };
        let plain = build_as(&Identity { name: "Ann Lee".into(), reply_to: String::new() }, "ann@example.test", &draft).unwrap();
        let text = String::from_utf8_lossy(&plain);
        assert!(text.contains("From: \"Ann Lee\" <ann@example.test>\r\n"), "{text}");
        assert!(!text.contains("Reply-To"), "{text}");
        let arabic = Identity { name: "حمزة العلي".into(), reply_to: "replies@example.test".into() };
        let raw = build_as(&arabic, "hamza@example.test", &draft).unwrap();
        let text = String::from_utf8_lossy(&raw);
        let from_line = text.lines().find(|l| l.starts_with("From:")).unwrap();
        assert!(from_line.is_ascii() && from_line.contains("=?utf-8?"), "{from_line}");
        let (from, reply, id) = parse(&raw);
        assert_eq!(from, Some((Some("حمزة العلي".to_owned()), Some("hamza@example.test".to_owned()))));
        assert_eq!(reply, Some((Some("حمزة العلي".to_owned()), Some("replies@example.test".to_owned()))));
        // Every attempt of a queued message carries the same Message-ID.
        assert_eq!(id.as_deref(), Some("q1@example.test"));
        assert_eq!(parse(&build_as(&arabic, "hamza@example.test", &draft).unwrap()).2, id);
        // No name: the bare address, as before.
        let bare = build("me@example.test", &draft).unwrap();
        assert!(String::from_utf8_lossy(&bare).contains("From: <me@example.test>\r\n"));
        // A name can't break the header; two reply-to addresses are refused.
        let sneaky = Identity { name: "Eve\r\nBcc: x@evil.test".into(), reply_to: String::new() };
        let text = String::from_utf8_lossy(&build_as(&sneaky, "eve@example.test", &draft).unwrap()).into_owned();
        assert!(!text.contains("\r\nBcc:"), "{text}");
        let two = Identity { name: String::new(), reply_to: "a@x.test, b@x.test".into() };
        assert!(build_as(&two, "me@example.test", &draft).is_err());
        assert_eq!(Identity::of(&json!({"displayName":"  Ann\t Lee ","replyTo":" r@x.test "})),
            Identity { name: "Ann Lee".into(), reply_to: "r@x.test".into() });
    }
    fn when() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-12-10T08:00:00+00:00").unwrap()
    }
    #[test]
    fn recipients_handle_names_quotes_and_separators() {
        assert_eq!(
            recipients("Ann <ann@x.test>, bob@y.test; \"Doe, J\" <j@z.test>, c@w.test (Cat (the) one),").unwrap(),
            [
                ("Ann".into(), "ann@x.test".into()),
                ("".into(), "bob@y.test".into()),
                ("Doe, J".into(), "j@z.test".into()),
                ("Cat (the) one".into(), "c@w.test".into())
            ]
        );
        // Never send to fewer people than were typed.
        for bad in [
            "a@x.test, not an address",
            "a@x.test, \"Open <b@y.test>",
            "a@x.test (note",
            "a@b@c.test",
            "Ann <a@x.test> Bob <b@y.test>",
            "<a@x.test> trailing",
            "abc..d@x.test",
            ".a@x.test",
            "b@y.test)",
            "a@-x.test",
            "a@x..test",
        ] {
            assert!(recipients(bad).is_err(), "{bad}");
        }
        // Real-world names and addresses that must keep working.
        assert_eq!(
            recipients("\"local part\"@example.test, J.R. O'Neil <jr@example.test>, \"Bob <b>\" <b@y.test>, ü@bücher.de, a@[192.0.2.1],")
                .unwrap(),
            [
                ("".into(), "\"local part\"@example.test".into()),
                ("J.R. O'Neil".into(), "jr@example.test".into()),
                ("Bob <b>".into(), "b@y.test".into()),
                ("".into(), "ü@bücher.de".into()),
                ("".into(), "a@[192.0.2.1]".into()),
            ]
        );
        assert!(recipients("  ").unwrap().is_empty());
    }
    #[test]
    fn text_attachments_keep_their_original_bytes() {
        // "café" in ISO-8859-1 must not come back re-encoded as UTF-8.
        let raw = b"From: a@example.test\r\nTo: b@example.test\r\nSubject: s\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=X\r\n\r\n--X\r\nContent-Type: text/plain\r\n\r\nSee attached\r\n\
--X\r\nContent-Type: text/plain; charset=iso-8859-1; name=\"menu.txt\"\r\n\
Content-Disposition: attachment; filename=\"menu.txt\"\r\nContent-Transfer-Encoding: base64\r\n\r\n\
Y2Fm6Q==\r\n--X\r\nContent-Type: text/plain; charset=iso-8859-1; name=\"qp.txt\"\r\n\
Content-Disposition: attachment; filename=\"qp.txt\"\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n\
caf=E9\r\n--X--\r\n";
        let m = read(raw, when());
        assert_eq!(m["attachments"][0]["contentBytes"], "Y2Fm6Q==");
        let qp = B64.decode(m["attachments"][1]["contentBytes"].as_str().unwrap()).unwrap();
        assert!(qp.starts_with(b"caf\xe9"), "{qp:?}");
    }
    #[test]
    fn plain_and_html_bodies_and_attachments() {
        let raw = b"From: \"Bills\" <bills@example.test>\r\nTo: me@example.test\r\nCc: A <a@example.test>\r\n\
Subject: =?utf-8?q?Invoice_=E2=82=AC?=\r\nMessage-ID: <m1@example.test>\r\nIn-Reply-To: <p@example.test>\r\n\
References: <o@example.test> <p@example.test>\r\nImportance: High\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=X\r\n\r\n--X\r\nContent-Type: multipart/alternative; boundary=Y\r\n\r\n\
--Y\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nAmount due\r\n--Y\r\nContent-Type: text/html\r\n\r\n\
<p onclick=\"x()\">Amount <b>due</b><img src=\"https://track.example/p.gif\"><script>alert(1)</script>\
<a href=\"https://pay.example\">pay</a><a href=\"javascript:x()\">bad</a></p>\r\n--Y--\r\n--X\r\n\
Content-Type: application/pdf; name=\"bill.pdf\"\r\nContent-Disposition: attachment; filename=\"bill.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\nJVBERi0=\r\n--X--\r\n";
        let m = read(raw, when());
        assert_eq!(m["subject"], "Invoice €");
        assert_eq!(m["from"]["emailAddress"]["address"], "bills@example.test");
        assert_eq!(m["from"]["emailAddress"]["name"], "Bills");
        assert_eq!(m["ccRecipients"][0]["emailAddress"]["address"], "a@example.test");
        // The text of the HTML part, which is what the reader shows.
        assert_eq!(m["body"]["content"], crate::rich::plain(m["html"].as_str().unwrap()));
        assert!(m["body"]["content"].as_str().unwrap().starts_with("Amount due"));
        assert_eq!(m["internetMessageId"], "<m1@example.test>");
        assert_eq!(m["inReplyTo"], "<p@example.test>");
        assert_eq!(m["references"], "<o@example.test> <p@example.test>");
        assert_eq!(m["importance"], "high");
        assert_eq!(m["receivedDateTime"], "2026-12-10T08:00:00+00:00");
        let html = m["html"].as_str().unwrap();
        assert!(html.contains("<b>due</b>") && html.contains("https://pay.example"));
        for banned in ["onclick", "<img", "track.example", "script", "alert", "javascript"] {
            assert!(!html.contains(banned), "{banned} in {html}");
        }
        assert_eq!(m["attachments"][0]["name"], "bill.pdf");
        assert_eq!(m["attachments"][0]["contentType"], "application/pdf");
        assert_eq!(m["attachments"][0]["contentBytes"], "JVBERi0=");
        assert_eq!(m["hasAttachments"], true);
    }
    #[test]
    fn rules_and_search_read_what_the_reader_shows() {
        let message = |plain: &str, html: &str| {
            read(
                format!(
                    "Subject: s\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=X\r\n\r\n\
                     --X\r\nContent-Type: text/plain\r\n\r\n{plain}\r\n--X\r\n{html}\r\n--X--\r\n"
                )
                .as_bytes(),
                when(),
            )
        };
        let text = |m: &Value| m["body"]["content"].as_str().unwrap().trim().to_owned();
        let m = message("hello", "Content-Type: text/html\r\n\r\n<p>invoice due</p>");
        assert_eq!(text(&m), "invoice due");
        // Only a picture to show: the plain part is all the text there is.
        let m = message("hello", "Content-Type: text/html\r\n\r\n<img src=\"cid:a\">");
        assert_eq!(text(&m), "hello");
        // Headers that contradict each other: whichever wins, both agree.
        for html in [
            "Content-Type: text/html\r\nContent-Transfer-Encoding: base64\r\nContent-Transfer-Encoding: 7bit\r\n\r\n<p>invoice due</p>",
            "Content-Type: text/html\r\nContent-Transfer-Encoding: 7bit\r\nContent-Transfer-Encoding: base64\r\n\r\nPHA+aW52b2ljZSBkdWU8L3A+",
            "Content-Type: text/plain\r\nContent-Type: text/html\r\n\r\n<p>invoice due</p>",
            "Content-Type: text/html\r\nContent-Type: text/plain\r\n\r\n<p>invoice due</p>",
        ] {
            let m = message("hello", html);
            let shown = crate::rich::plain(m["html"].as_str().unwrap());
            if !shown.trim().is_empty() {
                assert_eq!(text(&m), shown.trim(), "{html}");
            }
        }
    }
    #[test]
    fn a_message_of_very_many_parts_or_bytes_stays_small() {
        let start = std::time::Instant::now();
        let parts = |count: usize, quote: &str| {
            let mut raw = format!(
                "From: a@b.test\r\nSubject: parts\r\nContent-Type: multipart/mixed; BOUNDARY={quote}X{quote}\r\n\r\n--X\r\n\r\nHello\r\n"
            );
            for _ in 0..count {
                raw.push_str("--X\r\nContent-Type: image/png\r\n\r\nx\r\n");
            }
            raw + "--X--\r\n"
        };
        let few = read(parts(MAX_PARTS, "").as_bytes(), when());
        assert_eq!(few["attachments"].as_array().unwrap().len(), MAX_PARTS);
        assert!(few["attachmentsSkipped"].is_null());
        for (count, quote) in [(600, ""), (600, "\""), (21_000, "\"")] {
            let raw = parts(count, quote);
            let m = read(raw.as_bytes(), when());
            assert_eq!(m["attachments"].as_array().unwrap().len(), MAX_PARTS, "{count}");
            assert_eq!(m["attachmentsSkipped"].as_array().unwrap().len(), 1);
            assert_eq!(m["subject"], "parts");
            assert_eq!(m["body"]["content"].as_str().unwrap().trim(), "Hello");
            assert_eq!(m["hasAttachments"], true);
            assert_eq!(m["size"], raw.len());
            assert!(m.to_string().len() < 8 << 20);
        }
        assert!(within(parts(21_000, "").as_bytes()).len() < parts(21_000, "").len());

        // A 120 MiB file: the headers and the text, and why there is no more.
        let mut raw = b"From: a@b.test\r\nSubject: film\r\nMessage-ID: <f@b.test>\r\n\
Content-Type: multipart/mixed; boundary=X\r\n\r\n--X\r\n\r\nHere it is\r\n--X\r\n\
Content-Type: video/mp4; name=film.mp4\r\nContent-Transfer-Encoding: base64\r\n\r\n".to_vec();
        raw.resize(120 << 20, b'A');
        let m = read(&raw, when());
        assert_eq!((m["tooLarge"].as_bool(), m["hasAttachments"].as_bool()), (Some(true), Some(true)));
        assert_eq!(m["attachments"], json!([]));
        assert_eq!(m["attachmentsSkipped"].as_array().unwrap().len(), 1);
        assert_eq!((m["subject"].as_str(), m["internetMessageId"].as_str()), (Some("film"), Some("<f@b.test>")));
        assert_eq!(m["body"]["content"].as_str().unwrap().trim(), "Here it is");
        assert_eq!(m["size"], 120 << 20);
        assert!(m.to_string().len() < 1 << 20);
        // One text of 60 MiB, plain or HTML, is cut, not carried whole.
        for kind in ["plain", "html"] {
            let mut raw = format!("Subject: long\r\nContent-Type: text/{kind}\r\n\r\n").into_bytes();
            raw.resize(60 << 20, b'a');
            let m = read(&raw, when());
            assert!(m.to_string().len() < 3 * MAX_TEXT, "{kind}");
            // And it says so.
            let notes = m["attachmentsSkipped"].to_string();
            assert!(notes.contains("only the first part of its text"), "{notes}");
            assert_eq!(notes.contains("without formatting"), kind == "html", "{notes}");
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(60), "{:?}", start.elapsed());
    }
    #[test]
    fn a_message_full_of_dashed_lines_loses_nothing() {
        let start = std::time::Instant::now();
        let mut raw = String::from(
            "Subject: log\r\nContent-Type: multipart/mixed; boundary=\"----=_Part_1\"\r\n\r\n------=_Part_1\r\n\r\n",
        );
        for n in 0..60_000 {
            raw.push_str(["--\r\n", "----------------\r\n", "-----BEGIN-----\r\n", "--boundary=x\r\n", "------=_Part_2\r\n"][n % 5]);
        }
        raw.push_str("the last line\r\n------=_Part_1\r\nContent-Type: application/pdf; name=z.pdf\r\n\r\nfile\r\n------=_Part_1--\r\n");
        let m = read(raw.as_bytes(), when());
        let text = m["body"]["content"].as_str().unwrap();
        assert_eq!(text.lines().count(), 60_001);
        assert!(text.trim_end().ends_with("the last line"));
        assert_eq!((m["attachments"].as_array().unwrap().len(), &m["attachments"][0]["name"]), (1, &json!("z.pdf")));
        assert!(m["attachmentsSkipped"].is_null());
        assert!(start.elapsed() < std::time::Duration::from_secs(20), "{:?}", start.elapsed());
    }
    #[test]
    fn very_many_headers_take_little_and_say_so() {
        let start = std::time::Instant::now();
        let raw = format!("From: a@b.test\r\nSubject: many\r\n{}\r\nhi", "a:\r\n".repeat(1_000_000));
        let m = read(raw.as_bytes(), when());
        assert_eq!((&m["subject"], &m["from"]["emailAddress"]["address"]), (&json!("many"), &json!("a@b.test")));
        assert!(m["attachmentsSkipped"].to_string().contains("only the first part"));
        assert!(m.to_string().len() < 1 << 20);
        assert!(start.elapsed() < std::time::Duration::from_secs(30), "{:?}", start.elapsed());
    }
    #[test]
    fn rules_and_search_do_not_read_what_the_reader_hides() {
        let text = |html: &str| {
            let m = read(format!("Subject: s\r\nContent-Type: text/html\r\n\r\n{html}").as_bytes(), when());
            m["body"]["content"].as_str().unwrap().to_owned()
        };
        for hide in [
            "display:none", "visibility:hidden", "opacity:0", "font-size:0", "max-height:0;overflow:hidden",
            "color:#ffffff;font-size:1px", "mso-hide:all;font-size:1px",
        ] {
            for tag in ["div", "span"] {
                let shown = text(&format!(
                    "<table width=\"600\"><tr><td style=\"padding:8px\"><ul><li>One</li><li>Two</li></ul><{tag} style=\"{hide}\">SECRET <a href=\"https://hidden.test/\">LINK</a><br></{tag}>\
                     <a href=\"https://a.test/\">Pay</a></td></tr></table>"
                ));
                assert!(!shown.contains("SECRET") && !shown.contains("LINK") && !shown.contains("hidden.test"), "{hide}: {shown}");
                assert!(["One", "Two", "Pay", "https://a.test/"].iter().all(|word| shown.contains(word)), "{hide}: {shown}");
            }
        }
        // By a rule of the page, and shown again inside.
        let page = "<html><head><style>.n{display:none}</style></head><body><table><tr><td style=\"padding:8px\">Shown<p class=\"n\">SECRET</p>\
                    <div style=\"visibility:hidden\">SECRET<b style=\"visibility:visible\">Back</b></div></td></tr></table></body></html>";
        let shown = text(page);
        assert!(shown.contains("Shown") && shown.contains("Back") && !shown.contains("SECRET"), "{shown}");
        // Visible linked text inside a visibility:hidden anchor keeps its href once across siblings.
        let linked = "<table><tr><td style=\"padding:8px\"><a href=\"https://visible.test/go\" style=\"visibility:hidden\">\
                      SECRET<span style=\"visibility:visible\">Click </span><span style=\"visibility:visible\">here</span></a>\
                      <a href=\"https://hidden-link.test/\" style=\"visibility:hidden\">SECRET</a></td></tr></table>";
        let shown = text(linked);
        assert!(shown.contains("Click here") && shown.contains("https://visible.test/go"), "{shown}");
        assert_eq!(shown.matches("https://visible.test/go").count(), 1, "href must not repeat across visible siblings: {shown}");
        assert!(!shown.contains("SECRET") && !shown.contains("hidden-link.test"), "{shown}");
        // Text and links revealed by narrow-pane @media rules (up to WIDEST = 1024) are kept
        // without duplicating wide-view lines, while permanently hidden text stays out.
        let media = "<html><head><style>\
            .m{display:none} .xs{display:none} .never{display:none}\
            @media (max-width: 900px){ .m{display:block} }\
            @media (max-width: 480px){ .xs{display:block} }\
            </style></head><body><table><tr><td style=\"padding:8px\">\
            <p>Shared line</p>\
            <div class=\"m\">Mobile alert <a href=\"https://mobile.test/pay\">Verify</a></div>\
            <div class=\"xs\">Tiny alert</div>\
            <div class=\"never\">SECRET</div>\
            </td></tr></table></body></html>";
        let shown = text(media);
        assert!(shown.contains("Shared line"), "{shown}");
        assert_eq!(shown.matches("Shared line").count(), 1, "shared lines must not duplicate: {shown}");
        assert!(shown.contains("Mobile alert") && shown.contains("https://mobile.test/pay"), "{shown}");
        assert!(shown.contains("Tiny alert"), "{shown}");
        assert!(!shown.contains("SECRET"), "{shown}");
        // Verbose HTML (>64 KiB serialized markup, small rendered text) still keeps narrow-only text.
        let verbose_spans = "<span><b><i>a</i></b></span>".repeat(2_600);
        let verbose_media = format!(
            "<html><head><style>.m{{display:none}} @media (max-width: 600px){{.m{{display:block}}}}</style></head>\
             <body><table><tr><td style=\"padding:8px\"><p>{verbose_spans}</p><div class=\"m\">Verbose narrow alert</div></td></tr></table></body></html>"
        );
        let shown = text(&verbose_media);
        assert!(shown.contains("Verbose narrow alert"), "verbose HTML must not drop narrow-only text: {}", &shown[shown.len().saturating_sub(200)..]);
        // Where nothing is hidden the text is what it was.
        let plain = "<table><tr><td style=\"padding:8px\"><h1>Title</h1><p>A &lt;b&gt; &amp; c<br>d</p><ol start=\"3\"><li>x</li></ol></td></tr></table>";
        assert_eq!(text(plain), crate::rich::plain(&safe_html(plain)));
    }
    #[test]
    fn html_only_mail_gets_a_text_body_and_bad_charsets_do_not_fail() {
        let raw = b"Subject: Hi\r\nContent-Type: text/html; charset=bogus-charset\r\n\r\n<p>Hello<br>there</p><style>p{}</style>";
        let m = read(raw, when());
        let text = m["body"]["content"].as_str().unwrap();
        assert!(text.contains("Hello") && text.contains("there") && !text.contains("p{}"));
        assert!(m["html"].as_str().unwrap().contains("Hello"));
        assert_eq!(read(b"\xff\xfe not mime", when())["subject"], "");
    }
    #[test]
    fn bridge_key_prefers_the_internal_id() {
        let a = bridge_key(b"X-Pm-Internal-Id: abc\r\nSubject: one\r\n\r\nbody");
        let b = bridge_key(b"Subject: two\r\nX-Pm-Internal-Id:  abc \r\n\r\nother");
        assert_eq!(a, b);
        assert_eq!(a, format!("{:x}", Sha256::digest(b"id:abc")));
        let raw = b"Subject: x\r\n\r\nbody";
        assert_eq!(bridge_key(raw), format!("{:x}", Sha256::digest(b"mime:Subject: x\r\n\r\nbody")));
    }
    #[test]
    fn category_flags_round_trip() {
        let flag = category_flag("Bills & tax");
        let state = flags(&["\\Seen".into(), flag.to_lowercase(), "Bareed-!!".into()]);
        assert_eq!(state["isRead"], true);
        assert_eq!(state["flagged"], false);
        assert_eq!(state["categories"], json!(["Bills & tax"]));
    }
    #[test]
    fn sent_copy_preserves_bcc_header_for_correspondent_seeding() {
        let msg = read(b"From: me@example.test\r\nBcc: hidden@example.test\r\n\r\nHi", when());
        assert_eq!(msg["bccRecipients"][0]["emailAddress"]["address"], "hidden@example.test");
    }
    #[test]
    fn built_mail_threads_replies_and_hides_bcc() {
        let raw = build(
            "me@example.test",
            &json!({"to":"Ann <ann@x.test>","cc":"c@x.test","bcc":"secret@x.test","subject":"Re: Plan",
                    "body":"Sounds good","inReplyTo":"<p@x.test>","references":"<o@x.test>",
                    "attachments":[{"name":"a.txt","contentBytes":"aGk="}]}),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(!text.contains("secret@x.test"));
        assert!(text.contains("In-Reply-To: <p@x.test>"));
        assert!(text.contains("References: <o@x.test> <p@x.test>"));
        let back = read(&raw, when());
        assert_eq!(back["subject"], "Re: Plan");
        assert_eq!(back["toRecipients"][0]["emailAddress"]["address"], "ann@x.test");
        assert_eq!(back["attachments"][0]["name"], "a.txt");
        assert!(build("me@x", &json!({"to":"a@x","subject":"a\r\nBcc: b@x"})).is_err());
    }
}

#[cfg(test)]
mod picture_tests {
    use super::clean::clean;
    use super::*;
    #[test]
    fn related_html_is_an_alternative_and_ordinary_files_are_mixed() {
        let raw=build("me@example.test",&json!({"to":"a@example.test","body":"Plain","html":"<b>Rich</b><img src=\"cid:logo@bareed\">",
            "attachments":[{"name":"logo.png","contentType":"image/png","contentBytes":"AQID","isInline":true,"contentId":"logo@bareed"},
            {"name":"bill.pdf","contentType":"application/pdf","contentBytes":"BAUG"}]})).unwrap();
        let msg = MessageParser::default().parse(&raw).unwrap();
        let types: Vec<_> = msg
            .parts
            .iter()
            .map(|p| p.content_type().unwrap().subtype().unwrap())
            .collect();
        assert_eq!(
            types,
            [
                "mixed",
                "alternative",
                "plain",
                "related",
                "html",
                "png",
                "pdf"
            ]
        );
        assert_eq!(
            msg.parts[3].content_type().unwrap().attribute("type"),
            Some("text/html")
        );
        assert_eq!(msg.parts[5].attachment_name(), Some("logo.png"));
        assert_eq!(msg.parts[5].content_id(), Some("logo@bareed"));
        assert!(msg.body_html(0).unwrap().contains("cid:logo@bareed"));
        assert_eq!(msg.body_text(0).unwrap().trim(), "Plain");
        let back = read(&raw, Utc::now().fixed_offset());
        assert_eq!(back["attachments"][0]["contentId"], "logo@bareed");
        assert_eq!(back["attachments"][0]["isInline"], true);
        assert!(back["pictureHtml"]
            .as_str()
            .unwrap()
            .contains("cid:logo@bareed"));
    }
    #[test]
    fn reader_copy_requires_renderable_layout_or_an_image() {
        assert!(picture_html(r#"<div width="600">Hello</div>"#).is_empty());
        assert!(picture_html(r#"<span style="color:#123456">Inline</span>"#).is_empty());
        let table = format!("<table>{}</table>", "<tr><td>Line</td></tr>".repeat(600));
        assert!(picture_html(&table).is_empty());
        assert!(picture_html(&format!(r#"{table}<img src="cid:logo">"#)).contains("cid:logo"));
        let (html, extra) = stored_html("<table><tr><td>Amount</td></tr></table>");
        assert!(html.contains("Amount") && extra.is_empty());
        assert!(!stored_html(r#"<div style="text-align:center">Heading</div>"#).1.is_empty());
        assert!(!stored_html(r#"<div style="padding:2px 0">Small gap</div>"#).1.is_empty());
    }

    #[test]
    fn reader_corpus_encrypted_mail_bytes() {
        use crate::store::Store;
        // The screenshot set deliberately exercises supported layout. Add
        // plain, decorative and oversized mail to exercise the other paths.
        let mut paths = std::fs::read_dir("docs/design/rendering/fixtures").unwrap()
            .map(|p| p.unwrap().path()).collect::<Vec<_>>();
        paths.sort();
        let mut corpus: Vec<_> = paths.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect();
        let originals = corpus.len();
        let row = "<tr><td>Green tea</td><td>2</td><td>$8.00</td><td>Paid</td></tr>";
        corpus.extend([
            format!("<table>{}</table>", row.repeat(35)),
            format!("<table>{}</table>", row.repeat(70)),
            format!(r#"<div width="600">{}</div>"#, "<p>Weekday sessions start at noon.</p>".repeat(40)),
            format!(r#"<span style="color:#334455">{}</span>"#, "Northbound trains use track 2. ".repeat(40)),
        ]);
        let measure = |baseline: bool| {
            let tmp = tempfile::tempdir().unwrap();
            let store = Store::open(tmp.path()).unwrap();
            let (mut bytes, mut original_bytes) = (0usize, 0usize);
            for (i, html) in corpus.iter().enumerate() {
                let id = format!("fixture-{i}");
                let raw = format!("Subject: Dispatch {i}\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}");
                let mut msg = read(raw.as_bytes(), DateTime::parse_from_rfc3339("2026-12-10T08:00:00Z").unwrap());
                msg["folder"] = json!("Inbox");
                if baseline {
                    // The 0.6.21 rule stored every structured candidate.
                    let parsed = MessageParser::default().parse(raw.as_bytes()).unwrap();
                    let copy = clean(&parsed.body_html(0).unwrap(), true, true);
                    msg["pictureHtml"] = json!(if copy.contains("<img ") || crate::pictures::mail::structured(&copy) { copy } else { String::new() });
                }
                store.ingest("a", &id, msg, &[]).unwrap();
                if !baseline {
                    // Include the first-read legacy cache marker, when needed.
                    let mut job = None;
                    crate::reader::read(&store, crate::reader::Query::Detail {
                        account:"a".into(), kind:"Mail".into(), id:id.clone(), index:i,
                        part:0, consent:None, selection:1, thread:String::new(),
                    }, 1, &mut job, || false).unwrap();
                }
                bytes += store.raw_mail_record("a", &id).unwrap().unwrap().len();
                if i + 1 == originals { original_bytes = bytes; }
            }
            (original_bytes, bytes)
        };
        let before = measure(true);
        let after = measure(false);
        println!("Reader storage: {originals} originals {} -> {}, {} total {} -> {} encrypted bytes",
            before.0, after.0, corpus.len(), before.1, after.1);
        assert!(after.1 < before.1);
    }

    #[test]
    fn only_inert_reader_copy_preserves_remote_sources() {
        let html = r#"<style>url(evil)</style><script>alert(1)</script><img src="https://host.test/a?b=1&amp;c=2" onerror="alert(2)" srcset="evil"><img src="cid:abc"><img src="data:image/svg+xml,evil"><img src="//evil"><a href="javascript:evil">X</a><font size="5" style="url(evil)">big</font>"#;
        for rendered in [picture_html(html), safe_html(html), outgoing(html)] {
            for bad in [
                "evil", "alert", "script", "onerror", "srcset", "style", "data:",
            ] {
                assert!(!rendered.contains(bad), "{rendered}")
            }
        }
        assert!(picture_html(html).contains("https://host.test"));
        assert!(!picture_html(r#"<img src="http://insecure.test/x">"#).contains("insecure.test"));
        assert!(!outgoing(html).contains("host.test"));
        assert!(outgoing(html).contains("cid:abc"));
        assert!(outgoing(html).contains("size=\"5\""));
        assert!(!safe_html(html).contains("<img"));
    }

    #[test]
    fn disposition_attachment_wins_over_content_id() {
        let raw=b"From: a@test\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nHello\r\n--x\r\nContent-Type: image/png\r\nContent-Disposition: attachment; filename=pic.png\r\nContent-ID: <pic>\r\n\r\n123\r\n--x--\r\n";
        let mut d = read(raw, Utc::now().fixed_offset());
        assert_eq!(d["attachments"][0]["name"], "pic.png");
        assert_ne!(d["attachments"][0]["isInline"], true);
        d["to"] = json!("a@test.example");
        d["body"] = json!("forward");
        d["html"] = json!("<img src=\"cid:pic\">");
        let sent = build("b@test.example", &d).unwrap();
        assert!(String::from_utf8_lossy(&sent).contains("Content-Disposition: attachment"));
        d["attachments"][0]["isInline"] = json!(true);
        d["attachments"][0]["contentId"] = json!("other");
        assert!(
            String::from_utf8_lossy(&build("b@test.example", &d).unwrap())
                .contains("Content-Disposition: attachment")
        );
    }
    #[test]
    fn active_and_non_image_sources_are_removed() {
        let html = r#"<svg><image href="https://evil"/></svg><meta http-equiv="refresh" content="0;url=evil">
            <table background="evil"></table><link rel="stylesheet" href="https://evil">
            <style>@import 'evil';</style><picture><source srcset="https://evil"><img src="dAt&#x61;:evil"></picture>
            <a href="CiD:evil">text</a><a href="JaVa&#x53;cript:evil">text</a><img src="c&#x49;D:good">"#;
        for text in [safe_html(html), picture_html(html), outgoing(html)] {
            assert!(!text.contains("evil"), "{text}");
        }
        assert!(outgoing(html).to_lowercase().contains("cid:good"));
    }

    #[test]
    fn built_rule_auto_headers_round_trip_through_read() {
        let raw = build(
            "me@example.test",
            &json!({
                "to": "dest@work.test",
                "subject": "Fwd: Invoice",
                "body": "Forwarded",
                "autoSubmitted": "auto-forwarded",
                "bareedAuto": "rule-forward"
            }),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("Auto-Submitted: auto-forwarded"), "{text}");
        assert!(text.contains("X-Bareed-Auto: rule-forward"), "{text}");
        let parsed = read(&raw, Utc::now().fixed_offset());
        assert_eq!(parsed["autoSubmitted"], "auto-forwarded");
        assert_eq!(parsed["bareedAuto"], "rule-forward");
        assert!(crate::rules::is_auto_sent_by_bareed(&parsed));
        assert!(crate::rules::is_auto_submitted(&parsed));
    }
}
