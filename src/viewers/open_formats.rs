//! Hardened, zero-network, bounded in-app text and structure preview extractor
//! for open-source document, publication, diagram, data, mail, calendar, and
//! contact formats.
//!
//! Security invariants:
//! - Pure in-memory parsing: touches no disk, network, or external processes.
//! - Strict ZIP entry count, per-entry uncompressed byte cap, aggregate archive
//!   uncompressed byte cap, compression ratio cap, path-traversal blocking, and
//!   encrypted-entry rejection.
//! - DTD-disabled XML parsing with explicit node and nesting-depth bounds.
//! - Strips all untrusted Unicode bidi override, embedding, isolate, and mark
//!   control characters from every extracted string.
//! - Emits privacy-redacted structured `tracing` events (never logging paths,
//!   filenames, titles, addresses, subjects, or extracted content).
use super::{safe_link, Refusal, MAX_BYTES};
use base64::Engine as _;
use flate2::read::DeflateDecoder;
use nosos_core::{Block, Document, Format, Paragraph, Run, Section};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;

/// Maximum input payload accepted by the open-format preview extractor.
pub const MAX_INPUT_BYTES: usize = MAX_BYTES as usize;
/// Maximum number of ZIP entries inspected in one archive.
pub const MAX_ZIP_ENTRIES: usize = 512;
/// Maximum uncompressed bytes read from any single ZIP entry.
pub const MAX_ENTRY_UNCOMPRESSED_BYTES: usize = 4 << 20;
/// Maximum total uncompressed bytes read across all entries of one ZIP archive.
pub const MAX_TOTAL_UNCOMPRESSED_BYTES: usize = 16 << 20;
/// Maximum compression ratio (uncompressed / compressed) once an entry exceeds 64 KiB.
pub const MAX_COMPRESSION_RATIO: usize = 100;
const RATIO_THRESHOLD_BYTES: usize = 64 << 10;
/// Maximum XML DOM nodes parsed by `roxmltree`.
const MAX_XML_NODES: u32 = 200_000;
/// Maximum `=` attribute signs permitted inside any single `<...>` XML tag
/// before calling `roxmltree` (guards against quadratic pairwise attribute checks).
pub const MAX_XML_TAG_ATTRIBUTES: usize = 4_096;
/// Maximum XML element nesting depth walked during extraction.
const MAX_XML_DEPTH: usize = 64;
/// Maximum total UTF-8 bytes accumulated in an extracted preview.
const MAX_PREVIEW_BYTES: usize = 1 << 20;
/// Maximum number of structured blocks kept in one preview.
const MAX_PREVIEW_BLOCKS: usize = 10_000;
/// Maximum table rows and columns extracted for spreadsheets and CSV/TSV.
const MAX_TABLE_ROWS: usize = 2_000;
const MAX_TABLE_COLS: usize = 100;
/// Maximum expansion of ODF `number-rows-repeated` / `number-columns-repeated`.
const MAX_REPEAT_EXPAND: usize = 64;
/// Maximum spine chapters read from an EPUB publication.
const MAX_EPUB_CHAPTERS: usize = 128;
/// Maximum messages summarized when previewing an `.mbox` attachment.
const MAX_MBOX_PREVIEW_MESSAGES: usize = 50;
/// Maximum bytes in one Nosos layout paragraph.
const MAX_LAYOUT_PARAGRAPH: usize = 16 << 10;

/// Extracted structured preview of an open-format attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPreview {
    pub format: &'static str,
    pub title: String,
    pub sections: Vec<PreviewSection>,
    pub plain_text: String,
    pub rtl: bool,
    pub truncated: bool,
}

/// One named section, sheet, slide, page, chapter, or message in a preview.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewSection {
    pub heading: String,
    pub blocks: Vec<PreviewBlock>,
}

/// One structured block inside a preview section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewBlock {
    Heading { level: u8, text: String },
    Paragraph { text: String, link: Option<String> },
    ListItem { text: String, ordered: Option<u32> },
    Table { rows: Vec<Vec<String>> },
    Note { text: String },
    Divider,
}

/// Strips untrusted Unicode bidi controls and C0/C1 control characters.
fn clean_text(raw: &str) -> String {
    let stripped = crate::bidi::strip_bidi_controls(raw);
    let mut out = String::with_capacity(stripped.len());
    for c in stripped.chars() {
        match c {
            '\t' => out.push_str("    "),
            '\n' | '\r' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Collapses runs of whitespace and strips bidi and control characters.
fn clean_inline(raw: &str) -> String {
    let stripped = crate::bidi::strip_bidi_controls(raw);
    let mut out = String::with_capacity(stripped.len());
    let mut spaced = true;
    for c in stripped.chars() {
        if c.is_control() && !matches!(c, '\t' | '\n' | '\r') {
            continue;
        }
        if c.is_whitespace() && c != '\u{a0}' {
            if !spaced {
                out.push(' ');
                spaced = true;
            }
        } else {
            out.push(c);
            spaced = false;
        }
    }
    out.trim().to_owned()
}

/// Accumulates structured preview sections within strict byte and block budgets.
struct PreviewBuilder {
    format: &'static str,
    title: String,
    sections: Vec<PreviewSection>,
    current: PreviewSection,
    plain: String,
    blocks_count: usize,
    truncated: bool,
}

impl PreviewBuilder {
    fn new(format: &'static str) -> Self {
        Self {
            format,
            title: String::new(),
            sections: Vec::new(),
            current: PreviewSection::default(),
            plain: String::new(),
            blocks_count: 0,
            truncated: false,
        }
    }

    fn set_title(&mut self, title: &str) {
        let cleaned = clean_inline(title);
        if !cleaned.is_empty() && self.title.is_empty() {
            self.title = cleaned;
        }
    }

    fn start_section(&mut self, heading: &str) {
        if !self.current.heading.is_empty() || !self.current.blocks.is_empty() {
            self.sections.push(std::mem::take(&mut self.current));
        }
        let cleaned = clean_inline(heading);
        if !cleaned.is_empty() {
            self.append_plain(&cleaned);
        }
        self.current.heading = cleaned;
    }

    fn push_block(&mut self, block: PreviewBlock) -> bool {
        if self.blocks_count >= MAX_PREVIEW_BLOCKS || self.plain.len() >= MAX_PREVIEW_BYTES {
            self.truncated = true;
            return false;
        }
        let summary = match &block {
            PreviewBlock::Heading { text, .. }
            | PreviewBlock::Paragraph { text, .. }
            | PreviewBlock::ListItem { text, .. }
            | PreviewBlock::Note { text } => text.clone(),
            PreviewBlock::Table { rows } => rows
                .iter()
                .map(|r| r.join("\t"))
                .collect::<Vec<_>>()
                .join("\n"),
            PreviewBlock::Divider => String::new(),
        };
        if !summary.is_empty() && !self.append_plain(&summary) {
            return false;
        }
        self.current.blocks.push(block);
        self.blocks_count += 1;
        true
    }

    fn append_plain(&mut self, piece: &str) -> bool {
        if self.plain.len() >= MAX_PREVIEW_BYTES {
            self.truncated = true;
            return false;
        }
        let need = piece.len() + usize::from(!self.plain.is_empty());
        if self.plain.len().saturating_add(need) > MAX_PREVIEW_BYTES {
            let room = MAX_PREVIEW_BYTES
                .saturating_sub(self.plain.len() + usize::from(!self.plain.is_empty()));
            if room > 0 {
                let mut end = piece.len().min(room);
                while end > 0 && !piece.is_char_boundary(end) {
                    end -= 1;
                }
                if end > 0 {
                    if !self.plain.is_empty() {
                        self.plain.push('\n');
                    }
                    self.plain.push_str(&piece[..end]);
                }
            }
            self.truncated = true;
            return false;
        }
        if !self.plain.is_empty() {
            self.plain.push('\n');
        }
        self.plain.push_str(piece);
        true
    }

    fn finish(mut self) -> OpenPreview {
        if !self.current.heading.is_empty() || !self.current.blocks.is_empty() {
            self.sections.push(self.current);
        }
        let rtl = crate::bidi::is_rtl_paragraph(
            if self.title.is_empty() {
                &self.plain
            } else {
                &self.title
            },
            false,
        ) || crate::bidi::is_rtl_paragraph(&self.plain, false);
        OpenPreview {
            format: self.format,
            title: self.title,
            sections: self.sections,
            plain_text: self.plain,
            rtl,
            truncated: self.truncated,
        }
    }
}

// ---------------------------------------------------------------------------
// Bounded, pure-Rust ZIP archive reader (Stored + Deflate, zero disk I/O)
// ---------------------------------------------------------------------------

struct ZipEntryMeta {
    method: u16,
    flags: u16,
    compressed_size: usize,
    uncompressed_size: usize,
    local_header_offset: usize,
}

struct BoundedZip<'a> {
    data: &'a [u8],
    entries: HashMap<String, ZipEntryMeta>,
    total_unpacked: usize,
}

fn read_u16_le(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn is_valid_zip_path(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 512
        || name.starts_with('/')
        || name.contains('\\')
        || name.contains('\0')
        || name
            .chars()
            .any(|c| c.is_control() || crate::bidi::is_bidi_control(c))
    {
        return false;
    }
    !name.split('/').any(|seg| seg == "..")
}

impl<'a> BoundedZip<'a> {
    fn open(data: &'a [u8]) -> Result<Self, Refusal> {
        if data.len() < 22 || !data.starts_with(b"PK\x03\x04") {
            return Err(Refusal::Unreadable);
        }
        // Locate End of Central Directory (PK\x05\x06) within the trailing 65557 bytes.
        let search_start = data.len().saturating_sub(65_557);
        let mut eocd_pos = None;
        let mut pos = data.len() - 22;
        loop {
            if data.get(pos..pos + 4) == Some(b"PK\x05\x06".as_slice()) {
                let comment_len = read_u16_le(data, pos + 20).unwrap_or(u16::MAX) as usize;
                if pos + 22 + comment_len == data.len() {
                    eocd_pos = Some(pos);
                    break;
                }
            }
            if pos <= search_start {
                break;
            }
            pos -= 1;
        }
        let eocd = eocd_pos.ok_or(Refusal::Unreadable)?;
        let total_entries = read_u16_le(data, eocd + 10).ok_or(Refusal::Unreadable)? as usize;
        if total_entries > MAX_ZIP_ENTRIES {
            return Err(Refusal::TooMuch);
        }
        let cd_size = read_u32_le(data, eocd + 12).ok_or(Refusal::Unreadable)? as usize;
        let cd_offset = read_u32_le(data, eocd + 16).ok_or(Refusal::Unreadable)? as usize;
        let cd_end = cd_offset.checked_add(cd_size).ok_or(Refusal::Unreadable)?;
        if cd_end > eocd {
            return Err(Refusal::Unreadable);
        }

        let mut entries = HashMap::with_capacity(total_entries.min(64));
        let mut cursor = cd_offset;
        for _ in 0..total_entries {
            if cursor + 46 > cd_end
                || data.get(cursor..cursor + 4) != Some(b"PK\x01\x02".as_slice())
            {
                return Err(Refusal::Unreadable);
            }
            let flags = read_u16_le(data, cursor + 8).ok_or(Refusal::Unreadable)?;
            let method = read_u16_le(data, cursor + 10).ok_or(Refusal::Unreadable)?;
            let compressed_size =
                read_u32_le(data, cursor + 20).ok_or(Refusal::Unreadable)? as usize;
            let uncompressed_size =
                read_u32_le(data, cursor + 24).ok_or(Refusal::Unreadable)? as usize;
            let name_len = read_u16_le(data, cursor + 28).ok_or(Refusal::Unreadable)? as usize;
            let extra_len = read_u16_le(data, cursor + 30).ok_or(Refusal::Unreadable)? as usize;
            let comment_len = read_u16_le(data, cursor + 32).ok_or(Refusal::Unreadable)? as usize;
            let local_header_offset =
                read_u32_le(data, cursor + 42).ok_or(Refusal::Unreadable)? as usize;

            let name_start = cursor + 46;
            let name_end = name_start
                .checked_add(name_len)
                .ok_or(Refusal::Unreadable)?;
            let next = name_end
                .checked_add(extra_len)
                .and_then(|v| v.checked_add(comment_len))
                .ok_or(Refusal::Unreadable)?;
            if next > cd_end {
                return Err(Refusal::Unreadable);
            }
            if flags & 0x0001 != 0 {
                return Err(Refusal::Protected);
            }
            let raw_name = std::str::from_utf8(&data[name_start..name_end])
                .map_err(|_| Refusal::Unreadable)?;
            if !is_valid_zip_path(raw_name) {
                return Err(Refusal::Unreadable);
            }
            entries.insert(
                raw_name.to_owned(),
                ZipEntryMeta {
                    method,
                    flags,
                    compressed_size,
                    uncompressed_size,
                    local_header_offset,
                },
            );
            cursor = next;
        }
        Ok(Self {
            data,
            entries,
            total_unpacked: 0,
        })
    }

    fn read_entry(&mut self, name: &str) -> Result<Option<Vec<u8>>, Refusal> {
        let Some(meta) = self.entries.get(name) else {
            return Ok(None);
        };
        if meta.flags & 0x0001 != 0 {
            return Err(Refusal::Protected);
        }
        if meta.uncompressed_size > MAX_ENTRY_UNCOMPRESSED_BYTES {
            return Err(Refusal::TooMuch);
        }
        if meta.uncompressed_size > RATIO_THRESHOLD_BYTES
            && meta.compressed_size > 0
            && meta.uncompressed_size / meta.compressed_size > MAX_COMPRESSION_RATIO
        {
            return Err(Refusal::TooMuch);
        }
        let lh = meta.local_header_offset;
        if lh + 30 > self.data.len() || self.data.get(lh..lh + 4) != Some(b"PK\x03\x04".as_slice())
        {
            return Err(Refusal::Unreadable);
        }
        let local_flags = read_u16_le(self.data, lh + 6).ok_or(Refusal::Unreadable)?;
        if local_flags & 0x0001 != 0 {
            return Err(Refusal::Protected);
        }
        let name_len = read_u16_le(self.data, lh + 26).ok_or(Refusal::Unreadable)? as usize;
        let extra_len = read_u16_le(self.data, lh + 28).ok_or(Refusal::Unreadable)? as usize;
        let payload_start = lh
            .checked_add(30)
            .and_then(|v| v.checked_add(name_len))
            .and_then(|v| v.checked_add(extra_len))
            .ok_or(Refusal::Unreadable)?;
        let payload_end = payload_start
            .checked_add(meta.compressed_size)
            .ok_or(Refusal::Unreadable)?;
        let compressed = self
            .data
            .get(payload_start..payload_end)
            .ok_or(Refusal::Unreadable)?;
        let budget = MAX_TOTAL_UNCOMPRESSED_BYTES
            .saturating_sub(self.total_unpacked)
            .min(MAX_ENTRY_UNCOMPRESSED_BYTES);

        let unpacked = match meta.method {
            0 => {
                if compressed.len() > budget {
                    return Err(Refusal::TooMuch);
                }
                compressed.to_vec()
            }
            8 => {
                let mut decoder = DeflateDecoder::new(compressed).take((budget as u64) + 1);
                let mut buf = Vec::with_capacity(meta.uncompressed_size.min(budget).min(64 << 10));
                decoder
                    .read_to_end(&mut buf)
                    .map_err(|_| Refusal::Unreadable)?;
                if buf.len() > budget {
                    return Err(Refusal::TooMuch);
                }
                if buf.len() > RATIO_THRESHOLD_BYTES
                    && !compressed.is_empty()
                    && buf.len() / compressed.len() > MAX_COMPRESSION_RATIO
                {
                    return Err(Refusal::TooMuch);
                }
                buf
            }
            _ => return Err(Refusal::Unreadable),
        };
        self.total_unpacked = self.total_unpacked.saturating_add(unpacked.len());
        if self.total_unpacked > MAX_TOTAL_UNCOMPRESSED_BYTES {
            return Err(Refusal::TooMuch);
        }
        Ok(Some(unpacked))
    }
}

// ---------------------------------------------------------------------------
// DTD-disabled XML parser
// ---------------------------------------------------------------------------

fn contains_dtd_or_entity(xml: &str) -> bool {
    let lower = xml.as_bytes();
    for needle in [&b"<!doctype"[..], &b"<!entity"[..]] {
        if lower
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
        {
            return true;
        }
    }
    false
}

/// Rejects any single `<...>` XML tag containing more than
/// [`MAX_XML_TAG_ATTRIBUTES`] unquoted `=` signs before calling `roxmltree`.
fn has_excessive_tag_attributes(xml: &str) -> bool {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if bytes[i..].starts_with(b"<!--") {
                if let Some(end) = bytes[i + 4..].windows(3).position(|w| w == b"-->") {
                    i += 4 + end + 3;
                    continue;
                }
                return false;
            }
            if bytes[i..].starts_with(b"<![CDATA[") {
                if let Some(end) = bytes[i + 9..].windows(3).position(|w| w == b"]]>") {
                    i += 9 + end + 3;
                    continue;
                }
                return false;
            }
            let mut eq_count = 0usize;
            let mut quote: Option<u8> = None;
            i += 1;
            while i < bytes.len() {
                let b = bytes[i];
                i += 1;
                match quote {
                    Some(q) => {
                        if b == q {
                            quote = None;
                        }
                    }
                    None => match b {
                        b'"' | b'\'' => quote = Some(b),
                        b'=' => {
                            eq_count += 1;
                            if eq_count > MAX_XML_TAG_ATTRIBUTES {
                                return true;
                            }
                        }
                        b'>' => break,
                        _ => {}
                    },
                }
            }
        } else {
            i += 1;
        }
    }
    false
}

fn parse_xml(xml: &str) -> Result<roxmltree::Document<'_>, Refusal> {
    if contains_dtd_or_entity(xml) {
        return Err(Refusal::Unreadable);
    }
    if has_excessive_tag_attributes(xml) {
        return Err(Refusal::TooMuch);
    }
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_XML_NODES,
        entity_resolver: None,
    };
    roxmltree::Document::parse_with_options(xml, options).map_err(|e| match e {
        roxmltree::Error::NodesLimitReached => Refusal::TooMuch,
        _ => Refusal::Unreadable,
    })
}

fn decode_xml_bytes(bytes: &[u8]) -> Result<String, Refusal> {
    let text = super::text::decode(bytes);
    if text.trim().is_empty() {
        return Err(Refusal::Unreadable);
    }
    Ok(text)
}

// ---------------------------------------------------------------------------
// OpenDocument (ISO/IEC 26300) ZIP + Flat XML extractor
// ---------------------------------------------------------------------------

fn odf_collect_text(
    node: roxmltree::Node<'_, '_>,
    depth: usize,
    out: &mut String,
    first_link: &mut Option<String>,
) {
    if depth > MAX_XML_DEPTH || out.len() > MAX_LAYOUT_PARAGRAPH {
        return;
    }
    for child in node.children() {
        if child.is_text() {
            if let Some(t) = child.text() {
                out.push_str(t);
            }
        } else if child.is_element() {
            let local = child.tag_name().name();
            match local {
                "s" => {
                    let count = child
                        .attributes()
                        .find(|a| a.name() == "c")
                        .and_then(|a| a.value().parse::<usize>().ok())
                        .unwrap_or(1)
                        .min(32);
                    for _ in 0..count {
                        out.push(' ');
                    }
                }
                "tab" => out.push_str("    "),
                "line-break" => out.push(' '),
                "a" => {
                    if first_link.is_none() {
                        *first_link = child
                            .attributes()
                            .find(|a| a.name() == "href")
                            .and_then(|a| safe_link(a.value()));
                    }
                    odf_collect_text(child, depth + 1, out, first_link);
                }
                "annotation" => {}
                _ => odf_collect_text(child, depth + 1, out, first_link),
            }
        }
    }
}

fn odf_attr_usize(node: roxmltree::Node<'_, '_>, local: &str) -> Option<usize> {
    node.attributes()
        .find(|a| a.name() == local)
        .and_then(|a| a.value().parse::<usize>().ok())
}

fn odf_attr_str<'a>(node: roxmltree::Node<'a, 'a>, local: &str) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name() == local)
        .map(|a| a.value())
}

fn extract_odf_table(
    table_node: roxmltree::Node<'_, '_>,
    out: &mut PreviewBuilder,
    named_section: bool,
) {
    if named_section {
        let name = odf_attr_str(table_node, "name").unwrap_or_else(|| crate::i18n::tr("Sheet"));
        out.start_section(name);
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    for child in table_node.children().filter(|n| n.is_element()) {
        if rows.len() >= MAX_TABLE_ROWS {
            out.truncated = true;
            break;
        }
        if child.tag_name().name() != "table-row" {
            continue;
        }
        let row_repeat_raw = odf_attr_usize(child, "number-rows-repeated").unwrap_or(1);
        let mut cells: Vec<String> = Vec::new();
        for cell in child.children().filter(|n| n.is_element()) {
            let local = cell.tag_name().name();
            if !matches!(local, "table-cell" | "covered-table-cell") {
                continue;
            }
            if cells.len() >= MAX_TABLE_COLS {
                out.truncated = true;
                break;
            }
            let col_repeat_raw = odf_attr_usize(cell, "number-columns-repeated").unwrap_or(1);
            let mut text = String::new();
            let mut link = None;
            odf_collect_text(cell, 0, &mut text, &mut link);
            let cleaned = clean_inline(&text);
            let col_repeat = if cleaned.is_empty() {
                col_repeat_raw.min(4)
            } else {
                if col_repeat_raw > MAX_REPEAT_EXPAND {
                    out.truncated = true;
                }
                col_repeat_raw.min(MAX_REPEAT_EXPAND)
            };
            for _ in 0..col_repeat {
                if cells.len() >= MAX_TABLE_COLS {
                    out.truncated = true;
                    break;
                }
                cells.push(cleaned.clone());
            }
        }
        while cells.last().is_some_and(String::is_empty) {
            cells.pop();
        }
        if cells.is_empty() {
            continue;
        }
        let row_repeat = if row_repeat_raw > MAX_REPEAT_EXPAND {
            out.truncated = true;
            MAX_REPEAT_EXPAND
        } else {
            row_repeat_raw.max(1)
        };
        for _ in 0..row_repeat {
            if rows.len() >= MAX_TABLE_ROWS {
                out.truncated = true;
                break;
            }
            rows.push(cells.clone());
        }
    }
    if !rows.is_empty() {
        out.push_block(PreviewBlock::Table { rows });
    }
}

fn walk_odf_text_node(
    node: roxmltree::Node<'_, '_>,
    depth: usize,
    in_list: bool,
    out: &mut PreviewBuilder,
) {
    if depth > MAX_XML_DEPTH || out.truncated {
        if depth > MAX_XML_DEPTH {
            out.truncated = true;
        }
        return;
    }
    for child in node.children().filter(|n| n.is_element()) {
        if out.truncated {
            return;
        }
        match child.tag_name().name() {
            "h" => {
                let level = odf_attr_usize(child, "outline-level")
                    .unwrap_or(1)
                    .clamp(1, 6) as u8;
                let mut text = String::new();
                let mut link = None;
                odf_collect_text(child, depth + 1, &mut text, &mut link);
                let cleaned = clean_inline(&text);
                if !cleaned.is_empty() {
                    out.push_block(PreviewBlock::Heading {
                        level,
                        text: cleaned,
                    });
                }
            }
            "p" => {
                let mut text = String::new();
                let mut link = None;
                odf_collect_text(child, depth + 1, &mut text, &mut link);
                let cleaned = clean_inline(&text);
                if !cleaned.is_empty() {
                    if in_list {
                        out.push_block(PreviewBlock::ListItem {
                            text: cleaned,
                            ordered: None,
                        });
                    } else {
                        out.push_block(PreviewBlock::Paragraph {
                            text: cleaned,
                            link,
                        });
                    }
                }
            }
            "list" | "list-item" => walk_odf_text_node(child, depth + 1, true, out),
            "table" => extract_odf_table(child, out, false),
            "notes" => {
                let mut text = String::new();
                let mut link = None;
                odf_collect_text(child, depth + 1, &mut text, &mut link);
                let cleaned = clean_inline(&text);
                if !cleaned.is_empty() {
                    let label = crate::i18n::tr("Notes");
                    out.push_block(PreviewBlock::Note {
                        text: format!("{label}: {cleaned}"),
                    });
                }
            }
            "page" => {
                let fallback = if matches!(out.format, "odp" | "otp" | "fodp") {
                    crate::i18n::tr("Slide")
                } else {
                    crate::i18n::tr("Page")
                };
                let name = odf_attr_str(child, "name").unwrap_or(fallback);
                out.start_section(name);
                walk_odf_text_node(child, depth + 1, false, out);
            }
            _ => walk_odf_text_node(child, depth + 1, in_list, out),
        }
    }
}

fn extract_odf_meta(doc: &roxmltree::Document<'_>, out: &mut PreviewBuilder) {
    for node in doc.descendants().filter(|n| n.is_element()) {
        match (node.tag_name().name(), node.text()) {
            ("title", Some(t)) => out.set_title(t),
            ("creator", Some(t)) => {
                let author = clean_inline(t);
                if !author.is_empty() {
                    out.push_block(PreviewBlock::Note {
                        text: format!("{}: {author}", crate::i18n::tr("Author")),
                    });
                }
            }
            _ => {}
        }
    }
}

fn extract_odf_body(
    doc: &roxmltree::Document<'_>,
    out: &mut PreviewBuilder,
) -> Result<(), Refusal> {
    let body = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "body")
        .ok_or(Refusal::Unreadable)?;
    if let Some(sheet_root) = body
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "spreadsheet")
    {
        for table in sheet_root
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "table")
        {
            if out.truncated {
                break;
            }
            extract_odf_table(table, out, true);
        }
    } else {
        walk_odf_text_node(body, 0, false, out);
    }
    Ok(())
}

fn load_odf_meta(zip: &mut BoundedZip<'_>, out: &mut PreviewBuilder) -> Result<(), Refusal> {
    let Some(meta_bytes) = zip.read_entry("meta.xml")? else {
        return Ok(());
    };
    let Ok(meta_text) = decode_xml_bytes(&meta_bytes) else {
        return Ok(());
    };
    if let Ok(meta_doc) = parse_xml(&meta_text) {
        extract_odf_meta(&meta_doc, out);
    }
    Ok(())
}

fn extract_odf_zip(format: &'static str, bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    let mut zip = BoundedZip::open(bytes)?;
    let mime = zip.read_entry("mimetype")?.ok_or(Refusal::Mismatch)?;
    let mime_str = std::str::from_utf8(&mime)
        .map_err(|_| Refusal::Mismatch)?
        .trim();
    if !mime_str.starts_with("application/vnd.oasis.opendocument.") {
        return Err(Refusal::Mismatch);
    }
    let mut out = PreviewBuilder::new(format);
    load_odf_meta(&mut zip, &mut out)?;
    let content_bytes = zip.read_entry("content.xml")?.ok_or(Refusal::Unreadable)?;
    let content_text = decode_xml_bytes(&content_bytes)?;
    let content_doc = parse_xml(&content_text)?;
    extract_odf_body(&content_doc, &mut out)?;
    Ok(out.finish())
}

fn extract_odf_flat(format: &'static str, bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    let xml = decode_xml_bytes(bytes)?;
    let doc = parse_xml(&xml)?;
    let root = doc.root_element();
    if root.tag_name().name() != "document" {
        return Err(Refusal::Mismatch);
    }
    let mut out = PreviewBuilder::new(format);
    extract_odf_meta(&doc, &mut out);
    extract_odf_body(&doc, &mut out)?;
    Ok(out.finish())
}

// ---------------------------------------------------------------------------
// EPUB extractor (zero-network, DTD-disabled, sanitized XHTML spine)
// ---------------------------------------------------------------------------

fn resolve_zip_relative(base_dir: &str, href: &str) -> Option<String> {
    let bare = href.split('#').next().unwrap_or(href);
    let bare = bare.split('?').next().unwrap_or(bare);
    let decoded = percent_encoding::percent_decode_str(bare)
        .decode_utf8()
        .ok()?;
    let joined = if base_dir.is_empty() {
        decoded.into_owned()
    } else {
        format!("{base_dir}/{decoded}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    let candidate = parts.join("/");
    is_valid_zip_path(&candidate).then_some(candidate)
}

fn extract_sanitized_html_into(html: &str, out: &mut PreviewBuilder) {
    let safe = crate::provider::mime::safe_html(html);
    let mut rest = safe.as_str();
    let mut buf = String::new();
    let mut heading: Option<u8> = None;
    let mut in_li = false;
    let mut link: Option<String> = None;

    let flush = |buf: &mut String,
                 heading: Option<u8>,
                 in_li: bool,
                 link: &mut Option<String>,
                 out: &mut PreviewBuilder| {
        let cleaned = clean_inline(&crate::rich::decode(buf));
        buf.clear();
        let active_link = link.take();
        if cleaned.is_empty() {
            return;
        }
        if let Some(level) = heading {
            out.push_block(PreviewBlock::Heading {
                level,
                text: cleaned,
            });
        } else if in_li {
            out.push_block(PreviewBlock::ListItem {
                text: cleaned,
                ordered: None,
            });
        } else {
            out.push_block(PreviewBlock::Paragraph {
                text: cleaned,
                link: active_link,
            });
        }
    };

    while !rest.is_empty() && !out.truncated {
        let Some(at) = rest.find('<') else {
            buf.push_str(rest);
            break;
        };
        buf.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |e| &after[e + 3..]);
            continue;
        }
        let Some(end) = rest.find('>') else {
            break;
        };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let closing = tag.starts_with('/');
        let tag = tag.trim_start_matches('/').trim_end_matches('/');
        let (raw_name, attrs) = tag
            .split_once(|c: char| c.is_ascii_whitespace())
            .unwrap_or((tag, ""));
        let name = raw_name.to_ascii_lowercase();
        match name.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if closing {
                    flush(&mut buf, heading, in_li, &mut link, out);
                    heading = None;
                } else {
                    flush(&mut buf, heading, in_li, &mut link, out);
                    heading = name.as_bytes()[1].checked_sub(b'0');
                }
            }
            "li" => {
                if closing {
                    flush(&mut buf, heading, in_li, &mut link, out);
                    in_li = false;
                } else {
                    flush(&mut buf, heading, in_li, &mut link, out);
                    in_li = true;
                }
            }
            "p" | "div" | "blockquote" | "tr" | "section" | "article" | "br" | "hr" => {
                flush(&mut buf, heading, in_li, &mut link, out);
                if name == "hr" {
                    out.push_block(PreviewBlock::Divider);
                }
            }
            "td" | "th" if closing => buf.push_str("    "),
            "a" if !closing => {
                if let Some(href) = crate::rich::attribute(attrs, "href") {
                    link = safe_link(href.trim());
                }
            }
            _ => {}
        }
    }
    flush(&mut buf, heading, in_li, &mut link, out);
}

fn extract_epub(bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    let mut zip = BoundedZip::open(bytes)?;
    let mime = zip.read_entry("mimetype")?.ok_or(Refusal::Mismatch)?;
    if std::str::from_utf8(&mime)
        .map_err(|_| Refusal::Mismatch)?
        .trim()
        != "application/epub+zip"
    {
        return Err(Refusal::Mismatch);
    }
    let container_bytes = zip
        .read_entry("META-INF/container.xml")?
        .ok_or(Refusal::Unreadable)?;
    let container_xml = decode_xml_bytes(&container_bytes)?;
    let container_doc = parse_xml(&container_xml)?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .map(str::to_owned)
        .ok_or(Refusal::Unreadable)?;
    if !is_valid_zip_path(&opf_path) {
        return Err(Refusal::Unreadable);
    }
    let opf_dir = opf_path.rsplit_once('/').map_or("", |(d, _)| d);
    let opf_bytes = zip.read_entry(&opf_path)?.ok_or(Refusal::Unreadable)?;
    let opf_xml = decode_xml_bytes(&opf_bytes)?;
    let opf_doc = parse_xml(&opf_xml)?;

    let mut out = PreviewBuilder::new("epub");
    extract_odf_meta(&opf_doc, &mut out);

    let mut manifest: HashMap<String, (String, String)> = HashMap::new();
    for item in opf_doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "item")
    {
        if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
            let media = item.attribute("media-type").unwrap_or("");
            manifest.insert(id.to_owned(), (href.to_owned(), media.to_owned()));
        }
    }

    let mut spine_ids: Vec<String> = opf_doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        .filter_map(|n| n.attribute("idref").map(str::to_owned))
        .take(MAX_EPUB_CHAPTERS + 1)
        .collect();
    let chapters_truncated = spine_ids.len() > MAX_EPUB_CHAPTERS;
    spine_ids.truncate(MAX_EPUB_CHAPTERS);

    for (idx, idref) in spine_ids.iter().enumerate() {
        if out.truncated {
            break;
        }
        let Some((href, media)) = manifest.get(idref) else {
            continue;
        };
        let is_html = media.is_empty()
            || media.contains("html")
            || href.ends_with(".xhtml")
            || href.ends_with(".html")
            || href.ends_with(".htm");
        if !is_html {
            continue;
        }
        let Some(chapter_path) = resolve_zip_relative(opf_dir, href) else {
            continue;
        };
        let Some(chapter_bytes) = zip.read_entry(&chapter_path)? else {
            continue;
        };
        if idx > 0 {
            out.push_block(PreviewBlock::Divider);
        }
        let html = super::text::decode(&chapter_bytes);
        extract_sanitized_html_into(&html, &mut out);
    }
    if chapters_truncated {
        out.truncated = true;
    }
    Ok(out.finish())
}

// ---------------------------------------------------------------------------
// diagrams.net (.drawio) extractor (plain XML + base64/deflate diagrams)
// ---------------------------------------------------------------------------

fn inflate_drawio_diagram(encoded: &str) -> Result<String, Refusal> {
    let compact: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() > MAX_ENTRY_UNCOMPRESSED_BYTES {
        return Err(Refusal::TooMuch);
    }
    let compressed = base64::engine::general_purpose::STANDARD
        .decode(compact.as_bytes())
        .map_err(|_| Refusal::Unreadable)?;
    let mut decoder =
        DeflateDecoder::new(compressed.as_slice()).take((MAX_ENTRY_UNCOMPRESSED_BYTES as u64) + 1);
    let mut inflated = Vec::new();
    decoder
        .read_to_end(&mut inflated)
        .map_err(|_| Refusal::Unreadable)?;
    if inflated.len() > MAX_ENTRY_UNCOMPRESSED_BYTES {
        return Err(Refusal::TooMuch);
    }
    if inflated.len() > RATIO_THRESHOLD_BYTES
        && !compressed.is_empty()
        && inflated.len() / compressed.len() > MAX_COMPRESSION_RATIO
    {
        return Err(Refusal::TooMuch);
    }
    let utf8 = std::str::from_utf8(&inflated).map_err(|_| Refusal::Unreadable)?;
    let decoded = percent_encoding::percent_decode_str(utf8)
        .decode_utf8()
        .map_err(|_| Refusal::Unreadable)?;
    Ok(decoded.into_owned())
}

fn extract_drawio_graph(doc: &roxmltree::Document<'_>, out: &mut PreviewBuilder) {
    for cell in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "mxCell")
    {
        if out.truncated {
            break;
        }
        let Some(raw) = cell.attribute("value") else {
            continue;
        };
        if raw.trim().is_empty() {
            continue;
        }
        let cleaned = if raw.contains('<') {
            let safe = crate::provider::mime::safe_html(raw);
            clean_inline(&crate::rich::plain(&safe))
        } else {
            clean_inline(raw)
        };
        if !cleaned.is_empty() {
            out.push_block(PreviewBlock::Paragraph {
                text: cleaned,
                link: None,
            });
        }
    }
}

fn extract_drawio(bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    let xml = decode_xml_bytes(bytes)?;
    let doc = parse_xml(&xml)?;
    let root = doc.root_element();
    if root.tag_name().name() != "mxfile" && root.tag_name().name() != "mxGraphModel" {
        return Err(Refusal::Mismatch);
    }
    let mut out = PreviewBuilder::new("drawio");
    if root.tag_name().name() == "mxGraphModel" {
        out.start_section(crate::i18n::tr("Diagram"));
        extract_drawio_graph(&doc, &mut out);
        return Ok(out.finish());
    }
    for diagram in root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "diagram")
    {
        if out.truncated {
            break;
        }
        let label = diagram
            .attribute("name")
            .unwrap_or_else(|| crate::i18n::tr("Diagram"));
        out.start_section(label);
        if diagram
            .children()
            .any(|n| n.is_element() && n.tag_name().name() == "mxGraphModel")
        {
            for cell in diagram
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "mxCell")
            {
                if out.truncated {
                    break;
                }
                let Some(raw) = cell.attribute("value") else {
                    continue;
                };
                if raw.trim().is_empty() {
                    continue;
                }
                let cleaned = if raw.contains('<') {
                    let safe = crate::provider::mime::safe_html(raw);
                    clean_inline(&crate::rich::plain(&safe))
                } else {
                    clean_inline(raw)
                };
                if !cleaned.is_empty() {
                    out.push_block(PreviewBlock::Paragraph {
                        text: cleaned,
                        link: None,
                    });
                }
            }
        } else if let Some(payload) = diagram.text().map(str::trim).filter(|s| !s.is_empty()) {
            let inner_xml = inflate_drawio_diagram(payload)?;
            let inner_doc = parse_xml(&inner_xml)?;
            extract_drawio_graph(&inner_doc, &mut out);
        }
    }
    Ok(out.finish())
}

// ---------------------------------------------------------------------------
// Markdown (.md / .markdown) extractor
// ---------------------------------------------------------------------------

fn heading_level_num(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn extract_markdown(bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    let text = super::text::decode(bytes);
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    let mut out = PreviewBuilder::new("md");
    let mut buf = String::new();
    let mut heading: Option<u8> = None;
    let mut list_stack: Vec<Option<u32>> = Vec::new();
    let mut in_item = false;
    let mut active_link: Option<String> = None;
    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut in_cell = false;
    let mut in_code_block = false;

    for event in Parser::new_ext(&text, opts) {
        if out.truncated {
            break;
        }
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                buf.clear();
                heading = Some(heading_level_num(level));
            }
            Event::End(TagEnd::Heading(_)) => {
                let cleaned = clean_inline(&buf);
                buf.clear();
                let lvl = heading.take().unwrap_or(1);
                if !cleaned.is_empty() {
                    if lvl == 1 {
                        out.set_title(&cleaned);
                    }
                    out.push_block(PreviewBlock::Heading {
                        level: lvl,
                        text: cleaned,
                    });
                }
            }
            Event::Start(Tag::List(start)) => {
                list_stack.push(start.map(|n| n.min(u32::MAX as u64) as u32));
            }
            Event::End(TagEnd::List(_)) => {
                list_stack.pop();
            }
            Event::Start(Tag::Item) => {
                buf.clear();
                in_item = true;
            }
            Event::End(TagEnd::Item) => {
                let cleaned = clean_inline(&buf);
                buf.clear();
                in_item = false;
                active_link = None;
                if !cleaned.is_empty() {
                    let ordered = match list_stack.last_mut() {
                        Some(Some(num)) => {
                            let current = *num;
                            *num = num.saturating_add(1);
                            Some(current)
                        }
                        _ => None,
                    };
                    out.push_block(PreviewBlock::ListItem {
                        text: cleaned,
                        ordered,
                    });
                }
            }
            Event::TaskListMarker(checked) => {
                buf.push_str(if checked { "[x] " } else { "[ ] " });
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                if active_link.is_none() {
                    active_link = safe_link(&dest_url);
                }
            }
            Event::Start(Tag::Table(_)) => {
                in_table = true;
                table_rows.clear();
            }
            Event::End(TagEnd::Table) => {
                in_table = false;
                if !table_rows.is_empty() {
                    out.push_block(PreviewBlock::Table {
                        rows: std::mem::take(&mut table_rows),
                    });
                }
            }
            Event::Start(Tag::TableHead | Tag::TableRow) => {
                current_row.clear();
            }
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                if !current_row.is_empty() && table_rows.len() < MAX_TABLE_ROWS {
                    table_rows.push(std::mem::take(&mut current_row));
                }
            }
            Event::Start(Tag::TableCell) => {
                buf.clear();
                in_cell = true;
            }
            Event::End(TagEnd::TableCell) => {
                in_cell = false;
                if current_row.len() < MAX_TABLE_COLS {
                    current_row.push(clean_inline(&buf));
                }
                buf.clear();
            }
            Event::Start(Tag::CodeBlock(_)) => {
                buf.clear();
                in_code_block = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
                for line in buf.lines() {
                    let cleaned = clean_text(line);
                    if !out.push_block(PreviewBlock::Paragraph {
                        text: cleaned,
                        link: None,
                    }) {
                        break;
                    }
                }
                buf.clear();
            }
            Event::End(TagEnd::Paragraph) if !in_item && !in_table => {
                let cleaned = clean_inline(&buf);
                buf.clear();
                let link = active_link.take();
                if !cleaned.is_empty() {
                    out.push_block(PreviewBlock::Paragraph {
                        text: cleaned,
                        link,
                    });
                }
            }
            Event::Rule => {
                out.push_block(PreviewBlock::Divider);
            }
            Event::Text(t) | Event::Code(t) => {
                buf.push_str(&t);
            }
            Event::SoftBreak | Event::HardBreak => {
                if in_code_block {
                    buf.push('\n');
                } else {
                    buf.push(' ');
                }
            }
            // Raw HTML, inline HTML, images, and link ends are intentionally ignored.
            _ => {}
        }
    }
    if !buf.trim().is_empty() && !in_table && !in_cell {
        let cleaned = clean_inline(&buf);
        if !cleaned.is_empty() {
            out.push_block(PreviewBlock::Paragraph {
                text: cleaned,
                link: active_link.take(),
            });
        }
    }
    Ok(out.finish())
}

// ---------------------------------------------------------------------------
// CSV & TSV extractor
// ---------------------------------------------------------------------------

fn extract_delimited(
    format: &'static str,
    bytes: &[u8],
    delim: char,
) -> Result<OpenPreview, Refusal> {
    let text = super::text::decode(bytes);
    let mut out = PreviewBuilder::new(format);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().chain(['\n']).peekable();
    while let Some(c) = chars.next() {
        if rows.len() >= MAX_TABLE_ROWS {
            out.truncated = true;
            break;
        }
        match c {
            '"' if delim == ',' && quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' if delim == ',' => quoted = !quoted,
            c if c == delim && !quoted => {
                if row.len() < MAX_TABLE_COLS {
                    row.push(clean_inline(&cell));
                } else {
                    out.truncated = true;
                }
                cell.clear();
            }
            '\r' if !quoted => {}
            '\n' if !quoted => {
                if row.len() < MAX_TABLE_COLS {
                    row.push(clean_inline(&cell));
                }
                cell.clear();
                if row.iter().any(|v| !v.is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            _ => {
                if cell.len() < 4096 {
                    cell.push(c);
                }
            }
        }
    }
    if !rows.is_empty() {
        out.push_block(PreviewBlock::Table { rows });
    }
    Ok(out.finish())
}

// ---------------------------------------------------------------------------
// XFDF, MBOX, ICS, VCF extractors
// ---------------------------------------------------------------------------

fn walk_xfdf_fields(
    node: roxmltree::Node<'_, '_>,
    prefix: &str,
    depth: usize,
    out: &mut PreviewBuilder,
) {
    if depth > MAX_XML_DEPTH || out.truncated {
        return;
    }
    for field in node
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "field")
    {
        let name = clean_inline(field.attribute("name").unwrap_or(""));
        let full = if prefix.is_empty() {
            name
        } else if name.is_empty() {
            prefix.to_owned()
        } else {
            format!("{prefix}.{name}")
        };
        let values: Vec<String> = field
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "value")
            .filter_map(|v| v.text())
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .collect();
        if !full.is_empty() && !values.is_empty() {
            out.push_block(PreviewBlock::Paragraph {
                text: format!("{full}: {}", values.join(", ")),
                link: None,
            });
        }
        walk_xfdf_fields(field, &full, depth + 1, out);
    }
}

fn extract_xfdf(bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    let xml = decode_xml_bytes(bytes)?;
    let doc = parse_xml(&xml)?;
    if doc.root_element().tag_name().name() != "xfdf" {
        return Err(Refusal::Mismatch);
    }
    let mut out = PreviewBuilder::new("xfdf");
    if let Some(fields) = doc
        .root_element()
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "fields")
    {
        walk_xfdf_fields(fields, "", 0, &mut out);
    }
    if let Some(annots) = doc
        .root_element()
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "annots")
    {
        for annot in annots.children().filter(|n| n.is_element()) {
            if out.truncated {
                break;
            }
            let subj = clean_inline(annot.attribute("subject").unwrap_or(""));
            let body = annot
                .children()
                .find(|n| {
                    n.is_element()
                        && matches!(n.tag_name().name(), "contents" | "contents-richtext")
                })
                .and_then(|n| {
                    let mut buf = String::new();
                    let mut link = None;
                    odf_collect_text(n, 0, &mut buf, &mut link);
                    let cleaned = clean_inline(&buf);
                    (!cleaned.is_empty()).then_some(cleaned)
                })
                .unwrap_or_default();
            let line = match (subj.is_empty(), body.is_empty()) {
                (false, false) => format!("{subj}: {body}"),
                (false, true) => subj,
                (true, false) => body,
                (true, true) => continue,
            };
            out.push_block(PreviewBlock::Note { text: line });
        }
    }
    Ok(out.finish())
}

fn extract_mbox(bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    if !bytes.starts_with(b"From ") {
        return Err(Refusal::Mismatch);
    }
    let mut out = PreviewBuilder::new("mbox");
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"From ") {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                if chunks.len() >= MAX_MBOX_PREVIEW_MESSAGES {
                    out.truncated = true;
                    break;
                }
            }
        } else {
            let start = line.iter().take_while(|&&b| b == b'>').count();
            let escaped = start > 0 && line[start..].starts_with(b"From ");
            current.extend_from_slice(&line[usize::from(escaped)..]);
        }
    }
    if !current.is_empty() && chunks.len() < MAX_MBOX_PREVIEW_MESSAGES {
        chunks.push(current);
    }
    if chunks.is_empty() {
        return Err(Refusal::Unreadable);
    }
    out.push_block(PreviewBlock::Note {
        text: format!("{}: {}", crate::i18n::tr("Messages"), chunks.len()),
    });
    for (idx, raw) in chunks.iter().enumerate() {
        if out.truncated {
            break;
        }
        let Some(msg) = mail_parser::MessageParser::default().parse(raw) else {
            continue;
        };
        if idx > 0 {
            out.push_block(PreviewBlock::Divider);
        }
        let subject = clean_inline(msg.subject().unwrap_or(""));
        let heading = if subject.is_empty() {
            format!("{} {}", crate::i18n::tr("Message"), idx + 1)
        } else {
            subject
        };
        out.start_section(&heading);
        let from = clean_inline(&super::text::people(msg.from()));
        if !from.is_empty() {
            out.push_block(PreviewBlock::Paragraph {
                text: format!("{}: {from}", crate::i18n::tr("From")),
                link: None,
            });
        }
        let to = clean_inline(&super::text::people(msg.to()));
        if !to.is_empty() {
            out.push_block(PreviewBlock::Paragraph {
                text: format!("{}: {to}", crate::i18n::tr("To")),
                link: None,
            });
        }
        if let Some(date) = msg.date() {
            out.push_block(PreviewBlock::Paragraph {
                text: format!(
                    "{}: {}",
                    crate::i18n::tr("Date"),
                    clean_inline(&date.to_rfc822())
                ),
                link: None,
            });
        }
        let body = msg
            .body_text(0)
            .map(|t| clean_inline(&t))
            .unwrap_or_default();
        if !body.is_empty() {
            let excerpt: String = body.chars().take(1000).collect();
            out.push_block(PreviewBlock::Paragraph {
                text: excerpt,
                link: None,
            });
        }
    }
    Ok(out.finish())
}

fn extract_ics(bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    let items = crate::invitation::calendar_items(bytes).ok_or(Refusal::Unreadable)?;
    if items.is_empty() {
        return Err(Refusal::Unreadable);
    }
    let mut out = PreviewBuilder::new("ics");
    for (idx, item) in items.iter().take(200).enumerate() {
        if out.truncated {
            break;
        }
        if idx > 0 {
            out.push_block(PreviewBlock::Divider);
        }
        let subj = clean_inline(&item.subject);
        let title = if subj.is_empty() {
            crate::i18n::tr("Event").to_owned()
        } else {
            subj
        };
        out.start_section(&title);
        if let Some(start) = &item.start {
            out.push_block(PreviewBlock::Paragraph {
                text: format!(
                    "{}: {}",
                    crate::i18n::tr("Start"),
                    start.at.format("%Y-%m-%d %H:%M")
                ),
                link: None,
            });
        }
        if let Some(end) = &item.end {
            out.push_block(PreviewBlock::Paragraph {
                text: format!(
                    "{}: {}",
                    crate::i18n::tr("End"),
                    end.at.format("%Y-%m-%d %H:%M")
                ),
                link: None,
            });
        }
        let loc = clean_inline(&item.location);
        if !loc.is_empty() {
            out.push_block(PreviewBlock::Paragraph {
                text: format!("{}: {loc}", crate::i18n::tr("Location")),
                link: None,
            });
        }
        let comment = clean_inline(&item.comment);
        if !comment.is_empty() {
            out.push_block(PreviewBlock::Paragraph {
                text: comment,
                link: None,
            });
        }
    }
    Ok(out.finish())
}

fn extract_vcf(bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    let text = super::text::decode(bytes);
    let list = crate::contacts::cards(text.trim_start_matches('\u{feff}'))
        .map_err(|_| Refusal::Unreadable)?;
    let mut out = PreviewBuilder::new("vcf");
    for (idx, c) in list.iter().take(500).enumerate() {
        if out.truncated {
            break;
        }
        if idx > 0 {
            out.push_block(PreviewBlock::Divider);
        }
        let name = clean_inline(&c.name);
        let heading = if name.is_empty() {
            crate::i18n::tr("Contact").to_owned()
        } else {
            name
        };
        out.start_section(&heading);
        let email = clean_inline(&c.email);
        if !email.is_empty() {
            out.push_block(PreviewBlock::Paragraph {
                text: format!("{}: {email}", crate::i18n::tr("Email")),
                link: None,
            });
        }
        let company = clean_inline(&c.company);
        if !company.is_empty() {
            out.push_block(PreviewBlock::Paragraph {
                text: format!("{}: {company}", crate::i18n::tr("Company")),
                link: None,
            });
        }
    }
    Ok(out.finish())
}

// ---------------------------------------------------------------------------
// Public entry points with privacy-redacted structured tracing
// ---------------------------------------------------------------------------

fn canonical_format(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "odt" => "odt",
        "ott" => "ott",
        "fodt" => "fodt",
        "ods" => "ods",
        "ots" => "ots",
        "fods" => "fods",
        "odp" => "odp",
        "otp" => "otp",
        "fodp" => "fodp",
        "odg" => "odg",
        "otg" => "otg",
        "fodg" => "fodg",
        "epub" => "epub",
        "drawio" => "drawio",
        "md" | "markdown" => "md",
        "csv" => "csv",
        "tsv" => "tsv",
        "xfdf" => "xfdf",
        "mbox" => "mbox",
        "ics" => "ics",
        "vcf" => "vcf",
        _ => return None,
    })
}

fn refusal_reason(r: Refusal) -> &'static str {
    match r {
        Refusal::NotViewable => "not_viewable",
        Refusal::TooLarge(_) => "too_large",
        Refusal::Mismatch => "mismatch",
        Refusal::Unreadable => "unreadable",
        Refusal::Protected => "protected",
        Refusal::TooSlow => "too_slow",
        Refusal::Cancelled => "cancelled",
        Refusal::Busy => "busy",
        Refusal::Unsealed => "unsealed",
        Refusal::TooMuch => "too_much",
    }
}

/// Extracts a bounded, zero-network, bidi-sanitized preview for any supported
/// open-source document, publication, diagram, data, mail, calendar, or contact
/// attachment.
pub fn extract_preview(name: &str, bytes: &[u8]) -> Result<OpenPreview, Refusal> {
    let ext = crate::attachments::extension(name);
    let Some(format) = canonical_format(&ext) else {
        tracing::warn!(
            event = "attachment.preview.rejected",
            reason = "not_viewable"
        );
        return Err(Refusal::NotViewable);
    };
    let _span = tracing::info_span!("attachment.preview", format, bytes = bytes.len()).entered();
    if bytes.len() > MAX_INPUT_BYTES {
        tracing::warn!(
            event = "attachment.preview.rejected",
            format,
            bytes = bytes.len(),
            reason = "too_large"
        );
        return Err(Refusal::TooLarge(MAX_BYTES));
    }
    let result = match format {
        "odt" | "ott" | "ods" | "ots" | "odp" | "otp" | "odg" | "otg" => {
            extract_odf_zip(format, bytes)
        }
        "fodt" | "fods" | "fodp" | "fodg" => extract_odf_flat(format, bytes),
        "epub" => extract_epub(bytes),
        "drawio" => extract_drawio(bytes),
        "md" => extract_markdown(bytes),
        "csv" => extract_delimited("csv", bytes, ','),
        "tsv" => extract_delimited("tsv", bytes, '\t'),
        "xfdf" => extract_xfdf(bytes),
        "mbox" => extract_mbox(bytes),
        "ics" => extract_ics(bytes),
        "vcf" => extract_vcf(bytes),
        _ => Err(Refusal::NotViewable),
    };
    match result {
        Ok(preview) => {
            let blocks: usize = preview.sections.iter().map(|s| s.blocks.len()).sum();
            tracing::info!(
                event = "attachment.preview.extracted",
                format = preview.format,
                bytes = bytes.len(),
                chars = preview.plain_text.len(),
                sections = preview.sections.len(),
                blocks,
                rtl = preview.rtl,
                truncated = preview.truncated,
            );
            Ok(preview)
        }
        Err(err) => {
            tracing::warn!(
                event = "attachment.preview.rejected",
                format,
                bytes = bytes.len(),
                reason = refusal_reason(err),
            );
            Err(err)
        }
    }
}

fn push_layout_paragraph(
    blocks: &mut Vec<Block>,
    text: &str,
    bold: bool,
    quiet: bool,
    size: Option<f32>,
    link: Option<Arc<str>>,
) {
    let mut rest = text;
    while !rest.is_empty() && blocks.len() < MAX_PREVIEW_BLOCKS {
        let mut end = rest.len().min(MAX_LAYOUT_PARAGRAPH);
        while end > 0 && !rest.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            break;
        }
        let chunk = &rest[..end];
        let rtl = crate::bidi::is_rtl_paragraph(chunk, false);
        let run_format = Format {
            bold,
            underline: link.is_some(),
            size,
            color: if link.is_some() {
                Some([0x0B, 0x57, 0xD0])
            } else if quiet {
                Some([0x70, 0x70, 0x70])
            } else {
                None
            },
            link: link.clone(),
            ..Format::default()
        };
        let para_format = Format {
            bidi: Some(rtl),
            rtl,
            ..Format::default()
        };
        blocks.push(Block::Paragraph(Box::new(Paragraph {
            format: para_format,
            runs: vec![Run {
                text: chunk.to_owned(),
                format: run_format,
                picture: None,
            }],
        })));
        rest = &rest[end..];
    }
}

/// Extracts an open-format preview and converts it into a paginated `nosos_core::Document`
/// suitable for Bareed's in-app reading pane and full-text attachment search.
pub fn write_to_document(name: &str, bytes: &[u8]) -> Result<(Document, bool), Refusal> {
    let preview = extract_preview(name, bytes)?;
    let mut blocks: Vec<Block> = Vec::new();
    if !preview.title.is_empty() {
        push_layout_paragraph(&mut blocks, &preview.title, true, false, Some(20.0), None);
    }
    for section in &preview.sections {
        if !section.heading.is_empty() {
            push_layout_paragraph(&mut blocks, &section.heading, true, false, Some(16.0), None);
        }
        for block in &section.blocks {
            match block {
                PreviewBlock::Heading { level, text } => {
                    let size = match level {
                        1 => Some(20.0),
                        2 => Some(17.0),
                        3 => Some(15.0),
                        _ => None,
                    };
                    push_layout_paragraph(&mut blocks, text, true, false, size, None);
                }
                PreviewBlock::Paragraph { text, link } => {
                    let href = link.as_deref().map(Arc::<str>::from);
                    push_layout_paragraph(&mut blocks, text, false, false, None, href);
                }
                PreviewBlock::ListItem { text, ordered } => {
                    let line = match ordered {
                        Some(n) => format!("{n}. {text}"),
                        None => format!("• {text}"),
                    };
                    push_layout_paragraph(&mut blocks, &line, false, false, None, None);
                }
                PreviewBlock::Table { rows } => {
                    for row in rows {
                        let line = row.join("    ");
                        push_layout_paragraph(&mut blocks, &line, false, false, None, None);
                    }
                }
                PreviewBlock::Note { text } => {
                    push_layout_paragraph(&mut blocks, text, false, true, None, None);
                }
                PreviewBlock::Divider => {
                    push_layout_paragraph(&mut blocks, &"─".repeat(40), false, true, None, None);
                }
            }
        }
    }
    if blocks.is_empty() {
        blocks.push(Block::Paragraph(Box::default()));
    }
    let document = Document {
        section: Section {
            width: 595.28,
            height: 841.89,
            margins: [56.0; 4],
            ..Section::default()
        },
        blocks,
        ..Document::default()
    };
    Ok((document, preview.truncated))
}

#[cfg(test)]
mod tests;
