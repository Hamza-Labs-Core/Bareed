//! Plain text, web pages and saved messages, shown as pages of text.
//!
//! Each is written out as paragraphs of styled text and handed to the
//! document engine, which lays it out and paints it like any document, so
//! its text can be selected and searched. A web page goes through the same
//! cleaning as a message in the reading pane first: no script survives it,
//! and nothing in the page is ever fetched. Pictures are left out, and a
//! link is only a place the reader may be asked about. All of this runs in
//! the engine process.
use super::Refusal;
use nosos_core::{Block, Document, Format, Paragraph, Run, Section};
use std::sync::Arc;

/// The most text shown from one file, and the most paragraphs.
pub const MAX_TEXT: usize = 1 << 20;
pub const MAX_PARAGRAPHS: usize = 20_000;
/// The most of one paragraph: the layout takes no more in one piece.
const MAX_PARAGRAPH: usize = 16 << 10;
/// The deepest tags of a web page are followed.
const MAX_DEPTH: usize = 64;

/// The kinds of file shown as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Plain,
    Web,
    Mail,
    Outlook,
}

impl Form {
    pub fn of_extension(extension: &str) -> Option<Form> {
        Some(match extension {
            "txt" => Form::Plain,
            "html" | "htm" => Form::Web,
            "eml" => Form::Mail,
            "msg" => Form::Outlook,
            _ => return None,
        })
    }
}

/// How a stretch of text looks.
#[derive(Clone, Debug, Default, PartialEq)]
struct Style {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    /// Grey, for what is not the file's own words.
    quiet: bool,
    size: Option<f32>,
    link: Option<Arc<str>>,
}

/// The document being written, within the limits above.
#[derive(Default)]
struct Writer {
    blocks: Vec<Block>,
    runs: Vec<Run>,
    /// Bytes in the paragraph being written, and in all of them.
    here: usize,
    used: usize,
    /// The paragraph being written is empty or ends in a space.
    spaced: bool,
    /// Lines of a text file stand close together.
    tight: bool,
    partial: bool,
}

impl Writer {
    fn new(tight: bool) -> Writer {
        Writer { spaced: true, tight, ..Writer::default() }
    }

    /// Adds text to the paragraph being written. Characters that show
    /// nothing are dropped, and a tab becomes four spaces.
    fn text(&mut self, text: &str, style: &Style) {
        let mut clean = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '\t' => clean.push_str("    "),
                c if c.is_control() => {}
                c => clean.push(c),
            }
        }
        let mut rest = clean.as_str();
        while !rest.is_empty() && !self.partial {
            if self.used >= MAX_TEXT {
                self.partial = true;
                return;
            }
            let room = (MAX_PARAGRAPH - self.here).min(MAX_TEXT - self.used);
            let mut end = rest.len().min(room);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            if end == 0 {
                // No room for one more character: a new paragraph, unless
                // this one is new and the room is simply all used.
                if self.here == 0 {
                    self.partial = true;
                    return;
                }
                self.line();
                continue;
            }
            let format = Format {
                bold: style.bold,
                italic: style.italic,
                underline: style.underline,
                strike: style.strike,
                size: style.size,
                color: if style.link.is_some() {
                    Some([0x0B, 0x57, 0xD0])
                } else if style.quiet {
                    Some([0x70, 0x70, 0x70])
                } else {
                    None
                },
                link: style.link.clone(),
                ..Format::default()
            };
            self.runs.push(Run { text: rest[..end].to_owned(), format, picture: None });
            self.here += end;
            self.used += end;
            self.spaced = rest[..end].ends_with(' ');
            rest = &rest[end..];
        }
    }

    /// Ends the paragraph being written, also when it is empty: a blank line.
    fn line(&mut self) {
        if self.blocks.len() >= MAX_PARAGRAPHS {
            self.partial = true;
            self.runs.clear();
            return;
        }
        if let Some(last) = self.runs.last_mut() {
            let kept = last.text.trim_end().len();
            last.text.truncate(kept);
        }
        let rtl = self.runs.iter().flat_map(|run| run.text.chars()).find_map(direction).unwrap_or(false);
        let format = Format {
            bidi: Some(rtl),
            rtl,
            spacing: [None, self.tight.then_some(0.0), None],
            ..Format::default()
        };
        self.blocks.push(Block::Paragraph(Box::new(Paragraph { format, runs: std::mem::take(&mut self.runs) })));
        self.here = 0;
        self.spaced = true;
    }

    /// Ends the paragraph being written if anything is in it.
    fn close(&mut self) {
        if !self.runs.is_empty() {
            self.line();
        }
    }

    /// A thin line across the page.
    fn rule(&mut self) {
        self.close();
        self.text(&"─".repeat(40), &Style { quiet: true, ..Style::default() });
        self.line();
    }

    fn finish(mut self) -> (Document, bool) {
        self.close();
        if self.blocks.is_empty() {
            self.blocks.push(Block::Paragraph(Box::default()));
        }
        let document = Document {
            // A4, in points.
            section: Section { width: 595.28, height: 841.89, margins: [56.0; 4], ..Section::default() },
            blocks: self.blocks,
            ..Document::default()
        };
        (document, self.partial)
    }
}

/// Which way a letter is written: `Some(true)` from right to left. `None`
/// for a character that does not say (a digit, a space, a mark).
fn direction(c: char) -> Option<bool> {
    if matches!(c, '\u{590}'..='\u{8FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}') {
        Some(true)
    } else if c.is_alphabetic() {
        Some(false)
    } else {
        None
    }
}

/// A file of one of the text kinds as a document, and whether part of it
/// was left out.
pub fn open(name: &str, bytes: &[u8]) -> Result<(Document, bool), Refusal> {
    let form = Form::of_extension(&crate::attachments::extension(name)).ok_or(Refusal::NotViewable)?;
    let mut out = Writer::new(form == Form::Plain);
    match form {
        Form::Plain => plain(&mut out, &decode(bytes)),
        Form::Web => web(&mut out, &decode(bytes)),
        Form::Mail => mail(&mut out, bytes)?,
        Form::Outlook => outlook(&mut out, bytes)?,
    }
    Ok(out.finish())
}

/// Bytes as text: by their mark if they have one, as UTF-8 if they are,
/// and otherwise in the encoding they most look like.
pub fn decode(bytes: &[u8]) -> String {
    // No more than could ever be shown, in the widest encoding.
    let bytes = &bytes[..bytes.len().min(MAX_TEXT * 4)];
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return encoding_rs::UTF_16LE.decode(rest).0.into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return encoding_rs::UTF_16BE.decode(rest).0.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        // Cut in the middle of a character by the limit above.
        Err(error) if error.error_len().is_none() => String::from_utf8_lossy(bytes).into_owned(),
        Err(_) => {
            let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
            detector.feed(bytes, true);
            detector.guess(None, chardetng::Utf8Detection::Allow).decode(bytes).0.into_owned()
        }
    }
}

/// A text file: every line a paragraph.
fn plain(out: &mut Writer, text: &str) {
    let style = Style::default();
    for line in text.lines() {
        if out.partial {
            return;
        }
        out.text(line, &style);
        out.line();
    }
}

const VOID: &[&str] = &["br", "hr", "img", "input", "meta", "link", "col", "wbr", "area", "base", "source"];
const BLOCKS: &[&str] = &[
    "p", "div", "blockquote", "pre", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "table", "thead", "tbody",
    "tfoot", "tr", "dl", "dt", "dd", "section", "article", "header", "footer", "nav", "aside", "main", "figure",
    "figcaption", "address", "center", "caption", "body", "html", "head", "title",
];

/// Where a tag that starts at the beginning of `rest` ends: its `>`, not
/// one inside a quoted value.
fn tag_end(rest: &str) -> Option<usize> {
    let mut quoted = false;
    for (at, c) in rest.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '>' if !quoted => return Some(at),
            _ => {}
        }
    }
    None
}

/// A web page: cleaned as a message is, then its text with what little of
/// its looks carries over: headings, bold, italic, underline, lists, links.
fn web(out: &mut Writer, html: &str) {
    let safe = crate::provider::mime::safe_html(html);
    let mut rest = safe.as_str();
    let mut style = Style::default();
    let mut open: Vec<(String, Style)> = Vec::new();
    // The lists being written: the number of the last item, for a numbered one.
    let mut lists: Vec<Option<u32>> = Vec::new();
    let mut pre = 0usize;
    while !rest.is_empty() && !out.partial {
        let Some(at) = rest.find('<') else {
            words(out, rest, &style, pre > 0);
            break;
        };
        words(out, &rest[..at], &style, pre > 0);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |end| &after[end + 3..]);
            continue;
        }
        let Some(end) = tag_end(rest) else { break };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let closing = tag.starts_with('/');
        let tag = tag.trim_start_matches('/').trim_end_matches('/');
        let (name, attrs) = tag.split_once(|c: char| c.is_ascii_whitespace()).unwrap_or((tag, ""));
        let name = name.to_ascii_lowercase();
        let block = BLOCKS.contains(&name.as_str());
        if closing {
            match name.as_str() {
                // A gap between the cells of a row.
                "td" | "th" => out.text("    ", &Style::default()),
                "ul" | "ol" => {
                    lists.pop();
                }
                "pre" => pre = pre.saturating_sub(1),
                _ => {}
            }
            if block {
                out.close();
            }
            if let Some(at) = open.iter().rposition(|(opened, _)| *opened == name) {
                style = open[at].1.clone();
                open.truncate(at);
            }
            continue;
        }
        match name.as_str() {
            "br" => out.line(),
            "hr" => out.rule(),
            _ => {}
        }
        if VOID.contains(&name.as_str()) {
            continue;
        }
        if block {
            out.close();
        }
        if open.len() < MAX_DEPTH {
            open.push((name.clone(), style.clone()));
        }
        match name.as_str() {
            "b" | "strong" | "th" => style.bold = true,
            "i" | "em" | "cite" => style.italic = true,
            "u" | "ins" => style.underline = true,
            "s" | "strike" | "del" => style.strike = true,
            "a" => {
                let href = crate::rich::attribute(attrs, "href").and_then(|href| crate::rich::url(href.trim()));
                if let Some(href) = href {
                    style.link = Some(href.into());
                    style.underline = true;
                }
            }
            "h1" => (style.bold, style.size) = (true, Some(22.0)),
            "h2" => (style.bold, style.size) = (true, Some(18.0)),
            "h3" => (style.bold, style.size) = (true, Some(15.0)),
            "h4" | "h5" | "h6" => style.bold = true,
            "ul" => lists.push(None),
            "ol" => lists.push(Some(0)),
            "li" => {
                let mark = match lists.last_mut() {
                    Some(Some(number)) => {
                        *number += 1;
                        format!("{number}. ")
                    }
                    _ => "• ".to_owned(),
                };
                let depth = lists.len().saturating_sub(1).min(8);
                out.text(&format!("{}{mark}", "    ".repeat(depth)), &Style::default());
            }
            "pre" => pre += 1,
            _ => {}
        }
    }
    out.close();
}

/// The text between two tags. Outside `<pre>`, any run of white space is
/// one space, and none starts a paragraph.
fn words(out: &mut Writer, raw: &str, style: &Style, pre: bool) {
    if raw.is_empty() {
        return;
    }
    let text = crate::rich::decode(raw);
    if pre {
        let mut lines = text.split('\n');
        if let Some(first) = lines.next() {
            out.text(first.trim_end_matches('\r'), style);
        }
        for line in lines {
            out.line();
            out.text(line.trim_end_matches('\r'), style);
        }
        return;
    }
    let mut collapsed = String::with_capacity(text.len());
    let mut spaced = out.spaced;
    for c in text.chars() {
        if c.is_whitespace() && c != '\u{a0}' {
            if !spaced {
                collapsed.push(' ');
                spaced = true;
            }
        } else {
            collapsed.push(c);
            spaced = false;
        }
    }
    out.text(&collapsed, style);
}

/// The lines above a saved message's text: who, when, what about, and the
/// names of its files. A line with nothing to say is left out.
fn headers(out: &mut Writer, rows: &[(&str, String)]) {
    let label = Style { bold: true, ..Style::default() };
    for (name, value) in rows {
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        if value.is_empty() {
            continue;
        }
        out.text(&format!("{name}: "), &label);
        out.text(&value, &Style::default());
        out.line();
    }
    out.rule();
}

fn people(list: Option<&mail_parser::Address<'_>>) -> String {
    list.into_iter()
        .flat_map(|all| all.iter())
        .filter_map(|one| {
            let address = one.address()?;
            Some(match one.name() {
                Some(name) if !name.is_empty() => format!("{name} <{address}>"),
                _ => address.to_owned(),
            })
        })
        .take(200)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A saved message (.eml): its header lines, then its text. Its files are
/// named, not shown.
fn mail(out: &mut Writer, raw: &[u8]) -> Result<(), Refusal> {
    use mail_parser::MimeHeaders;
    let message = mail_parser::MessageParser::default().parse(raw).ok_or(Refusal::Unreadable)?;
    let files: Vec<&str> = message.attachments().filter_map(|part| part.attachment_name()).take(100).collect();
    headers(
        out,
        &[
            (crate::i18n::tr("From"), people(message.from())),
            (crate::i18n::tr("To"), people(message.to())),
            (crate::i18n::tr("Cc"), people(message.cc())),
            (crate::i18n::tr("Date"), message.date().map(|date| date.to_rfc822()).unwrap_or_default()),
            (crate::i18n::tr("Subject"), message.subject().unwrap_or_default().to_owned()),
            (crate::i18n::tr("Attachments"), files.join(", ")),
        ],
    );
    let is_web = message.html_body_count() > 0
        && message.html_part(0).is_some_and(|part| part.is_content_type("text", "html"));
    match message.body_html(0).filter(|_| is_web) {
        Some(html) => web(out, &html),
        None => {
            out.tight = true;
            plain(out, &message.body_text(0).unwrap_or_default());
        }
    }
    Ok(())
}

/// A message saved by Outlook (.msg): the same lines, from its own format.
fn outlook(out: &mut Writer, raw: &[u8]) -> Result<(), Refusal> {
    let message = super::msg::read(raw).ok_or(Refusal::Unreadable)?;
    let from = match (message.from.trim(), message.address.trim()) {
        (name, "") => name.to_owned(),
        ("", address) => address.to_owned(),
        (name, address) if name == address => name.to_owned(),
        (name, address) => format!("{name} <{address}>"),
    };
    let sent = message
        .sent
        .and_then(|seconds| chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0))
        .map(|date| date.to_rfc2822())
        .unwrap_or_default();
    headers(
        out,
        &[
            (crate::i18n::tr("From"), from),
            (crate::i18n::tr("To"), message.to),
            (crate::i18n::tr("Cc"), message.cc),
            (crate::i18n::tr("Date"), sent),
            (crate::i18n::tr("Subject"), message.subject),
            (crate::i18n::tr("Attachments"), message.files.join(", ")),
        ],
    );
    match message.html.filter(|html| !html.trim().is_empty()) {
        Some(html) if message.body.trim().is_empty() => web(out, &html),
        _ => {
            out.tight = true;
            plain(out, &message.body);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
