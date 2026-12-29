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
const MAX_TAG_DEPTH: usize = 64;

/// The kinds of file shown as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Plain,
    Web,
    Mail,
    Outlook,
    /// Rich text (.rtf): its words and simple looks, nothing it embeds.
    Rich,
    /// Open-source documents, publications, Markdown, forms, archives, calendar, and contacts.
    OpenFormat,
}

impl Form {
    pub fn of_extension(extension: &str) -> Option<Form> {
        Some(match extension {
            "txt" => Form::Plain,
            "html" | "htm" => Form::Web,
            "eml" => Form::Mail,
            "msg" => Form::Outlook,
            "rtf" => Form::Rich,
            "ott" | "ots" | "otp" | "otg" | "fodt" | "fods" | "fodp" | "fodg" | "epub" | "md" | "markdown"
            | "xfdf" | "mbox" | "ics" | "vcf" => Form::OpenFormat,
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
    if form == Form::OpenFormat {
        return super::open_formats::write_to_document(name, bytes);
    }
    let mut out = Writer::new(form == Form::Plain);
    match form {
        Form::Plain => plain(&mut out, &decode(bytes)),
        Form::Web => web(&mut out, &decode(bytes)),
        Form::Mail => mail(&mut out, bytes)?,
        Form::Outlook => outlook(&mut out, bytes)?,
        Form::Rich => rich(&mut out, bytes),
        Form::OpenFormat => unreachable!(),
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

/// Parts of a rich text file that are not its words: tables of fonts,
/// colours and styles, facts about the file, pictures, objects and their
/// data, and the hidden half of a field. Skipped whole.
const HIDDEN: &[&str] = &[
    "fonttbl", "colortbl", "stylesheet", "info", "pict", "object", "objdata", "header", "headerl", "headerr", "headerf",
    "footer", "footerl", "footerr", "footerf", "listtable", "listoverridetable", "rsidtbl", "generator", "themedata",
    "colorschememapping", "datastore", "latentstyles", "xmlnstbl", "mmathPr", "fldinst", "filetbl", "revtbl",
    "pgdsctbl", "bkmkstart", "bkmkend", "shpinst", "nonshppict", "xe", "tc", "txe", "private", "userprops", "operator",
    "company", "template", "docvar", "background",
];

/// The code page a font's character set (`\fcharset`) stands for. None for
/// the sets that mean the file's own.
fn charset(number: i64) -> Option<&'static encoding_rs::Encoding> {
    Some(match number {
        128 => encoding_rs::SHIFT_JIS,
        129 => encoding_rs::EUC_KR,
        134 => encoding_rs::GBK,
        136 => encoding_rs::BIG5,
        161 => encoding_rs::WINDOWS_1253,
        162 => encoding_rs::WINDOWS_1254,
        163 => encoding_rs::WINDOWS_1258,
        177 => encoding_rs::WINDOWS_1255,
        178 => encoding_rs::WINDOWS_1256,
        186 => encoding_rs::WINDOWS_1257,
        204 => encoding_rs::WINDOWS_1251,
        222 => encoding_rs::WINDOWS_874,
        238 => encoding_rs::WINDOWS_1250,
        _ => return None,
    })
}

/// The characters a rich text file writes by name.
fn named(word: &str) -> Option<char> {
    Some(match word {
        "lquote" => '\u{2018}',
        "rquote" => '\u{2019}',
        "ldblquote" => '\u{201c}',
        "rdblquote" => '\u{201d}',
        "endash" => '\u{2013}',
        "emdash" => '\u{2014}',
        "bullet" => '\u{2022}',
        "enspace" => '\u{2002}',
        "emspace" => '\u{2003}',
        "zwj" => '\u{200d}',
        "zwnj" => '\u{200c}',
        "ltrmark" => '\u{200e}',
        "rtlmark" => '\u{200f}',
        _ => return None,
    })
}

/// The deepest groups are nested in a rich text file before the rest is
/// left out.
const MAX_GROUP_DEPTH: usize = 256;

/// The words of a rich text file, with bold, italic and underline. Read
/// once from start to end; nothing in it is run, fetched or opened.
fn rich(out: &mut Writer, bytes: &[u8]) {
    #[derive(Clone)]
    struct Group {
        style: Style,
        hidden: bool,
        /// Characters to skip after `\u`.
        skip: usize,
        /// The code page of the font in use, where it has one of its own.
        code: Option<&'static encoding_rs::Encoding>,
    }
    let first = Group { style: Style::default(), hidden: false, skip: 1, code: None };
    let mut page: &'static encoding_rs::Encoding = encoding_rs::WINDOWS_1252;
    // The fonts that have a code page of their own, the one the font table
    // is telling of, and the one used where none is named.
    let mut fonts: std::collections::HashMap<i64, &'static encoding_rs::Encoding> = Default::default();
    let (mut font, mut usual) = (0i64, 0i64);
    // The first half of a character written as two `\u`.
    let mut half: Option<u32> = None;
    let mut groups = vec![first.clone()];
    // Bytes written as `\'hh`, decoded together in the file's code page.
    let mut pending: Vec<u8> = Vec::new();
    let mut words = String::new();
    // Characters still to skip after a `\u`.
    let mut skipping = 0usize;
    // The group just opened, before its first word: `\*` or a hidden name
    // there hides it.
    let mut fresh = false;
    let flush = |pending: &mut Vec<u8>, words: &mut String, code: &'static encoding_rs::Encoding| {
        if !pending.is_empty() {
            words.push_str(&code.decode_without_bom_handling(pending).0);
            pending.clear();
        }
    };
    let mut at = 0;
    while at < bytes.len() && !out.partial {
        let top = groups.last().cloned().unwrap_or_else(|| first.clone());
        let code = top.code.unwrap_or(page);
        match bytes[at] {
            b'{' => {
                skipping = 0;
                flush(&mut pending, &mut words, code);
                if !top.hidden {
                    out.text(&words, &top.style);
                }
                words.clear();
                if groups.len() >= MAX_GROUP_DEPTH {
                    out.partial = true;
                    return;
                }
                groups.push(top);
                fresh = true;
                at += 1;
            }
            b'}' => {
                skipping = 0;
                flush(&mut pending, &mut words, code);
                if !top.hidden {
                    out.text(&words, &top.style);
                }
                words.clear();
                groups.pop();
                if groups.is_empty() {
                    return;
                }
                fresh = false;
                at += 1;
            }
            b'\\' => {
                at += 1;
                let Some(&next) = bytes.get(at) else { break };
                if next == b'\'' {
                    // A byte in the code page.
                    let value = bytes.get(at + 1..at + 3).and_then(|hex| std::str::from_utf8(hex).ok()).and_then(|hex| u8::from_str_radix(hex, 16).ok());
                    at += 3;
                    fresh = false;
                    if skipping > 0 {
                        skipping -= 1;
                    } else if let Some(value) = value {
                        pending.push(value);
                    }
                    continue;
                }
                if !next.is_ascii_alphabetic() {
                    // A character standing for itself, or a symbol.
                    at += 1;
                    let was_fresh = std::mem::replace(&mut fresh, false);
                    if next == b'*' && was_fresh {
                        if let Some(group) = groups.last_mut() {
                            group.hidden = true;
                        }
                        continue;
                    }
                    flush(&mut pending, &mut words, code);
                    if skipping > 0 {
                        skipping -= 1;
                        continue;
                    }
                    match next {
                        b'\\' | b'{' | b'}' => words.push(next as char),
                        b'~' => words.push('\u{a0}'),
                        b'-' | b'_' => {}
                        b'\n' | b'\r' => {
                            if !top.hidden {
                                out.text(&words, &top.style);
                                out.line();
                            }
                            words.clear();
                        }
                        _ => {}
                    }
                    continue;
                }
                let start = at;
                while at < bytes.len() && bytes[at].is_ascii_alphabetic() && at - start < 32 {
                    at += 1;
                }
                let word = std::str::from_utf8(&bytes[start..at]).unwrap_or_default();
                let sign = if bytes.get(at) == Some(&b'-') {
                    at += 1;
                    -1i64
                } else {
                    1
                };
                let digits = at;
                while at < bytes.len() && bytes[at].is_ascii_digit() && at - digits < 10 {
                    at += 1;
                }
                let number = std::str::from_utf8(&bytes[digits..at]).ok().and_then(|n| n.parse::<i64>().ok()).map(|n| n * sign);
                // One space ends a control word and is part of it.
                if bytes.get(at) == Some(&b' ') {
                    at += 1;
                }
                let was_fresh = std::mem::replace(&mut fresh, false);
                if was_fresh && HIDDEN.contains(&word) {
                    if let Some(group) = groups.last_mut() {
                        group.hidden = true;
                    }
                    continue;
                }
                let on = number != Some(0);
                match word {
                    "ansicpg" => {
                        if let Some(number) = number {
                            if let Some(found) = encoding_rs::Encoding::for_label(format!("windows-{number}").as_bytes())
                                .or_else(|| encoding_rs::Encoding::for_label(format!("cp{number}").as_bytes()))
                            {
                                page = found;
                            }
                        }
                    }
                    "deff" => usual = number.unwrap_or(0),
                    "fcharset" => {
                        if let Some(own) = charset(number.unwrap_or(0)) {
                            fonts.insert(font, own);
                        }
                    }
                    // In the font table, the font told of; elsewhere, the
                    // font from here on.
                    "f" if top.hidden => font = number.unwrap_or(0),
                    "f" => {
                        flush(&mut pending, &mut words, code);
                        if let Some(group) = groups.last_mut() {
                            group.code = fonts.get(&number.unwrap_or(0)).copied();
                        }
                    }
                    "uc" => {
                        if let Some(group) = groups.last_mut() {
                            group.skip = number.unwrap_or(1).clamp(0, 16) as usize;
                        }
                    }
                    "u" => {
                        flush(&mut pending, &mut words, code);
                        if let Some(unit) = number {
                            // A 16-bit value, written signed.
                            let unit = (unit as i16) as u16 as u32;
                            match (half.take(), unit) {
                                (_, 0xd800..=0xdbff) => half = Some(unit),
                                (Some(first), 0xdc00..=0xdfff) => {
                                    let whole = 0x1_0000 + ((first - 0xd800) << 10) + (unit - 0xdc00);
                                    words.push(char::from_u32(whole).unwrap_or('\u{fffd}'));
                                }
                                _ => words.push(char::from_u32(unit).unwrap_or('\u{fffd}')),
                            }
                        }
                        skipping = top.skip;
                    }
                    "par" | "line" | "sect" | "page" | "row" => {
                        flush(&mut pending, &mut words, code);
                        if !top.hidden {
                            out.text(&words, &top.style);
                            out.line();
                        }
                        words.clear();
                    }
                    "tab" | "cell" => {
                        flush(&mut pending, &mut words, code);
                        words.push('\t');
                    }
                    "b" | "i" | "ul" | "ulnone" | "strike" | "plain" => {
                        flush(&mut pending, &mut words, code);
                        if !top.hidden {
                            out.text(&words, &top.style);
                        }
                        words.clear();
                        if let Some(group) = groups.last_mut() {
                            match word {
                                "b" => group.style.bold = on,
                                "i" => group.style.italic = on,
                                "ul" => group.style.underline = on,
                                "ulnone" => group.style.underline = false,
                                "strike" => group.style.strike = on,
                                _ => {
                                    group.style = Style::default();
                                    group.code = fonts.get(&usual).copied();
                                }
                            }
                        }
                    }
                    "bin" => {
                        // Raw bytes of something embedded: stepped over.
                        at = at.saturating_add(number.unwrap_or(0).max(0) as usize).min(bytes.len());
                    }
                    _ => {
                        if let Some(c) = named(word) {
                            if skipping > 0 {
                                skipping -= 1;
                            } else {
                                flush(&mut pending, &mut words, code);
                                words.push(c);
                            }
                        }
                    }
                }
            }
            b'\r' | b'\n' => at += 1,
            byte => {
                fresh = false;
                at += 1;
                if skipping > 0 {
                    skipping -= 1;
                    continue;
                }
                if byte.is_ascii() {
                    flush(&mut pending, &mut words, code);
                    words.push(byte as char);
                } else {
                    pending.push(byte);
                }
                // Long stretches of words go out as they come.
                if words.len() > 4096 {
                    if !top.hidden {
                        out.text(&words, &top.style);
                    }
                    words.clear();
                }
            }
        }
    }
    if let Some(top) = groups.last() {
        flush(&mut pending, &mut words, top.code.unwrap_or(page));
        if !top.hidden {
            out.text(&words, &top.style);
        }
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
        if open.len() < MAX_TAG_DEPTH {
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

pub(crate) fn people(list: Option<&mail_parser::Address<'_>>) -> String {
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
