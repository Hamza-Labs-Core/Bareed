//! Outgoing HTML serialization, plain-text export, draft JSON persistence,
//! and sanitized HTML import for `RichDocument`.
//!
//! Every outgoing HTML string passes through `crate::provider::mime::outgoing`
//! before leaving the editor.

use super::{office, table};
use super::{
    sanitize_font_family, Block, BlockDir, BlockKind, DocPos, DocSelection, InlineStyle,
    PictureSpan, RichDocument, TextAlign, DEFAULT_FONT_SIZE, MAX_BLOCKS, MAX_DOC_BYTES,
    MAX_HTML_BYTES, MAX_INDENT, MAX_RICH_JSON_BYTES, OBJECT_REPLACEMENT,
};
use crate::provider::mime;
use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredRichDoc {
    version: u8,
    #[serde(default)]
    plain_text_mode: bool,
    blocks: Vec<Block>,
}

#[derive(Clone, Debug, Deserialize)]
struct LegacySpan {
    start: usize,
    end: usize,
    style: String,
    #[serde(default)]
    value: String,
}

impl RichDocument {
    /// Single canonical draft-size validation used identically on Save (`compose::finish`)
    /// and Reopen (`reader::Query::EditDraft`) (T4).
    ///
    /// Judges size ONLY on the editable document (never on derived `body` / `editorText`
    /// that include list markers, `[Picture]` expansions, or appended `quoteText`), and
    /// enforces the `MAX_RICH_JSON_BYTES` (16 MiB) JSON cap on both Save and Reopen.
    pub fn validate_draft_for_editor(draft: &Value) -> Result<()> {
        if let Some(rich_val) = draft.get("richDoc").filter(|v| v.is_object()) {
            let rich_json_bytes = serde_json::to_string(rich_val)
                .map_err(|_| crate::i18n::tr("This draft exceeds the native editor's current size limit."))?
                .len();
            if rich_json_bytes > MAX_RICH_JSON_BYTES {
                return Err(
                    crate::i18n::tr("This draft exceeds the native editor's current size limit.")
                        .into(),
                );
            }
            let stored: StoredRichDoc = serde_json::from_value(rich_val.clone()).map_err(|_| {
                crate::i18n::tr("This draft exceeds the native editor's current size limit.")
            })?;
            let total_bytes = Self::blocks_total_bytes(&stored.blocks);
            if Self::check_projected_size(stored.blocks.len(), total_bytes).is_err() {
                return Err(crate::i18n::tr("This draft is too large to open in the editor.").into());
            }
            return Ok(());
        }
        // Legacy draft without `richDoc`: measure the editable source text only.
        let source = draft["editorText"]
            .as_str()
            .or_else(|| draft["body"].as_str())
            .unwrap_or("");
        let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
        let block_count = normalized.split('\n').count();
        if Self::check_projected_size(block_count, normalized.len()).is_err() {
            return Err(crate::i18n::tr("This draft is too large to open in the editor.").into());
        }
        Ok(())
    }

    /// Opens a stored draft for editing without silently truncating paragraphs or bytes (Q3/T4).
    /// Returns an error if the stored draft exceeds `MAX_BLOCKS`, `MAX_DOC_BYTES`, or
    /// `MAX_RICH_JSON_BYTES`, leaving the stored draft untouched.
    pub fn try_open_from_draft(text: &str, draft: &Value) -> Result<Self> {
        let legacy_unmodified = draft["id"].is_string()
            && !draft["editorText"].is_string()
            && !draft["richDoc"].is_object();

        if let Some(rich_val) = draft.get("richDoc").filter(|v| v.is_object()) {
            Self::validate_draft_for_editor(draft)?;
            let stored: StoredRichDoc = serde_json::from_value(rich_val.clone())
                .map_err(|_| crate::i18n::tr("This draft is too large to open in the editor."))?;
            let mut doc = Self::new();
            doc.plain_text_mode = stored.plain_text_mode || draft["plainTextMode"] == true;
            doc.set_loaded_blocks(sanitize_loaded_blocks(stored.blocks));
            doc.selection = DocSelection::collapsed(DocPos::new(0, 0));
            doc.legacy_unmodified = false;
            return Ok(doc);
        }

        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let block_count = normalized.split('\n').count();
        if Self::check_projected_size(block_count, normalized.len()).is_err() {
            return Err(crate::i18n::tr("This draft is too large to open in the editor.").into());
        }

        // Upgrade from legacy `editorText` + `formats` spans.
        let mut doc = Self::from_plain_text(text);
        doc.plain_text_mode = draft["plainTextMode"] == true;
        doc.legacy_unmodified = legacy_unmodified;

        let legacy_spans: Vec<LegacySpan> =
            serde_json::from_value(draft["formats"].clone()).unwrap_or_default();
        if !legacy_spans.is_empty() && !text.is_empty() {
            apply_legacy_spans(&mut doc, text, &legacy_spans);
        }
        Ok(doc)
    }

    /// Opens a `RichDocument` from a stored draft JSON record and fallback plain text.
    /// Supports both the new `richDoc` schema and legacy `editorText` + `formats` drafts.
    pub fn open_from_draft(text: &str, draft: &Value) -> Self {
        let legacy_unmodified = draft["id"].is_string()
            && !draft["editorText"].is_string()
            && !draft["richDoc"].is_object();

        if let Some(stored) = draft
            .get("richDoc")
            .and_then(|v| serde_json::from_value::<StoredRichDoc>(v.clone()).ok())
        {
            let mut doc = Self::new();
            doc.plain_text_mode = stored.plain_text_mode || draft["plainTextMode"] == true;
            doc.set_loaded_blocks(sanitize_loaded_blocks(stored.blocks));
            doc.selection = DocSelection::collapsed(DocPos::new(0, 0));
            doc.legacy_unmodified = false;
            return doc;
        }

        // Upgrade from legacy `editorText` + `formats` spans.
        let mut doc = Self::from_plain_text(text);
        doc.plain_text_mode = draft["plainTextMode"] == true;
        doc.legacy_unmodified = legacy_unmodified;

        let legacy_spans: Vec<LegacySpan> =
            serde_json::from_value(draft["formats"].clone()).unwrap_or_default();
        if !legacy_spans.is_empty() && !text.is_empty() {
            apply_legacy_spans(&mut doc, text, &legacy_spans);
        }
        doc
    }

    /// Saves this document into a draft JSON object, keeping legacy `editorText`
    /// and `formats` populated for backward compatibility with older versions.
    pub fn save_to_draft(&self, draft: &mut Value) {
        if self.legacy_unmodified {
            return;
        }
        let blocks = self.committed_blocks();
        let stored = StoredRichDoc {
            version: 1,
            plain_text_mode: self.plain_text_mode,
            blocks,
        };
        draft["richDoc"] = serde_json::to_value(&stored).unwrap_or(Value::Null);
        draft["plainTextMode"] = json!(self.plain_text_mode);
        let (legacy_text, legacy_spans) = self.to_legacy_representation();
        draft["editorText"] = json!(legacy_text);
        draft["formats"] = json!(legacy_spans);
    }

    /// Exports plain text suitable for the `text/plain` MIME part and search previews.
    /// Always reads committed blocks so uncommitted IME preedit text is never persisted.
    pub fn to_plain_text(&self) -> String {
        let blocks = self.committed_blocks();
        let mut out = String::new();
        for (bi, block) in blocks.iter().enumerate() {
            let beside = bi > 0 && block.cell.is_some_and(|c| !c.row_start && !c.table_start);
            if beside && blocks[bi - 1].cell.is_some() {
                out.push_str(" | ");
            } else if bi > 0 {
                out.push('\n');
            }
            if block.cell.is_some() {
                out.push_str(&block_plain_content(block).replace('\n', " "));
                continue;
            }
            if block.kind == BlockKind::HorizontalRule {
                out.push_str("---");
                continue;
            }
            if !self.plain_text_mode {
                for _ in 0..block.indent {
                    out.push_str("  ");
                }
                match block.kind {
                    BlockKind::BulletItem => out.push_str("- "),
                    BlockKind::NumberedItem => {
                        let n = list_ordinal_in(&blocks, bi).unwrap_or(1);
                        out.push_str(&format!("{n}. "));
                    }
                    BlockKind::Quote => out.push_str("> "),
                    _ => {}
                }
            }
            out.push_str(&block_plain_content(block));
        }
        out
    }

    /// Exports sanitized outgoing HTML via `crate::provider::mime::outgoing`.
    /// Always reads committed blocks so uncommitted IME preedit text is never sent.
    pub fn to_html(&self) -> Result<String> {
        let blocks = self.committed_blocks();
        if self.plain_text_mode {
            let plain = self.to_plain_text();
            let escaped = escape_html(&plain).replace('\n', "<br>");
            let wrapped = if crate::bidi::has_rtl(&plain) {
                format!("<div dir=\"auto\">{escaped}</div>")
            } else {
                escaped
            };
            return Ok(mime::outgoing(&wrapped));
        }

        // Fast compact path when the document has only simple paragraphs with no
        // block-level styling, lists, headings, or explicit directions — keeps
        // simple outgoing mail clean and compatible with existing tests.
        let all_simple_para = blocks.iter().all(|b| {
            b.kind == BlockKind::Paragraph
                && b.align == TextAlign::Start
                && b.dir == BlockDir::Auto
                && b.indent == 0
        });
        if all_simple_para {
            let mut out = String::new();
            let mut any_rtl = false;
            for (bi, block) in blocks.iter().enumerate() {
                if bi > 0 {
                    out.push_str("<br>");
                }
                if crate::bidi::has_rtl(&block.text) {
                    any_rtl = true;
                }
                render_inline_html(block, &mut out)?;
                if out.len() > MAX_HTML_BYTES {
                    return Err(crate::i18n::tr("Formatted message is too large.").into());
                }
            }
            let wrapped = if any_rtl {
                if blocks.len() > 1 {
                    let mut divs = String::new();
                    for block in &blocks {
                        let mut inner = String::new();
                        render_inline_html(block, &mut inner)?;
                        if inner.is_empty() {
                            divs.push_str("<div dir=\"auto\"><br></div>");
                        } else {
                            divs.push_str(&format!("<div dir=\"auto\">{inner}</div>"));
                        }
                    }
                    divs
                } else {
                    format!("<div dir=\"auto\">{out}</div>")
                }
            } else {
                out
            };
            return Ok(mime::outgoing(&wrapped));
        }

        let mut out = String::new();
        let mut open_list: Option<(&'static str, u8)> = None;

        let mut table = false;
        let mut cells_until = 0;
        for (bi, block) in blocks.iter().enumerate() {
            if bi < cells_until {
                continue;
            }
            let row = block.cell.is_none()
                && matches!(block.kind, BlockKind::TableHeader | BlockKind::TableRow);
            if table && (!row || block.kind == BlockKind::TableHeader) {
                out.push_str("</table>");
                table = false;
            }
            let want_list = match block.kind {
                BlockKind::BulletItem => Some(("ul", block.indent)),
                BlockKind::NumberedItem => Some(("ol", block.indent)),
                _ => None,
            };
            if want_list != open_list {
                if let Some((tag, _)) = open_list.take() {
                    out.push_str(&format!("</{tag}>"));
                }
                if let Some((tag, indent)) = want_list {
                    let style = if indent > 0 {
                        format!(" style=\"margin-left:{}px\"", usize::from(indent) * 24)
                    } else {
                        String::new()
                    };
                    out.push_str(&format!("<{tag}{style}>"));
                    open_list = Some((tag, indent));
                }
            }

            if let Some(cells) = table::range_at(&blocks, bi) {
                cells_until = cells.end;
                render_table(&blocks, cells, &mut out)?;
                continue;
            }

            if block.kind == BlockKind::HorizontalRule {
                out.push_str("<hr>");
                continue;
            }

            let dir_attr = block_dir_attr(block);
            let block_style = block_style_attr(block, open_list.is_some());
            let mut inner = String::new();
            if row {
                if !table {
                    out.push_str("<table border=\"1\">");
                    table = true;
                }
                let tag = if block.kind == BlockKind::TableHeader {
                    "th"
                } else {
                    "td"
                };
                out.push_str(&format!("<tr{dir_attr}>"));
                let mut start = 0;
                for cell in block.text.split('|') {
                    let part = block.slice(start, start + cell.len());
                    out.push_str(&format!("<{tag}{block_style}>"));
                    render_inline_html(&part, &mut out)?;
                    out.push_str(&format!("</{tag}>"));
                    start += cell.len() + 1;
                    if out.len() > MAX_HTML_BYTES {
                        return Err(crate::i18n::tr("Formatted message is too large.").into());
                    }
                }
                out.push_str("</tr>");
                continue;
            }
            render_inline_html(block, &mut inner)?;
            if inner.is_empty() {
                inner.push_str("<br>");
            }

            match block.kind {
                BlockKind::BulletItem | BlockKind::NumberedItem => {
                    out.push_str(&format!("<li{dir_attr}{block_style}>{inner}</li>"));
                }
                BlockKind::Heading(level) => {
                    let h = level.clamp(1, 3);
                    out.push_str(&format!("<h{h}{dir_attr}{block_style}>{inner}</h{h}>"));
                }
                BlockKind::Quote => {
                    out.push_str(&format!("<blockquote{dir_attr}{block_style}>{inner}</blockquote>"));
                }
                BlockKind::CodeBlock => {
                    out.push_str(&format!("<pre{dir_attr}{block_style}><code>{inner}</code></pre>"));
                }
                BlockKind::Paragraph => {
                    out.push_str(&format!("<div{dir_attr}{block_style}>{inner}</div>"));
                }
                BlockKind::HorizontalRule | BlockKind::TableHeader | BlockKind::TableRow => {}
            }

            if out.len() > MAX_HTML_BYTES {
                return Err(crate::i18n::tr("Formatted message is too large.").into());
            }
        }
        if table {
            out.push_str("</table>");
        }
        if let Some((tag, _)) = open_list {
            out.push_str(&format!("</{tag}>"));
        }

        Ok(mime::outgoing(&out))
    }

    fn to_legacy_representation(&self) -> (String, Vec<Value>) {
        let mut text = String::new();
        let mut spans: Vec<Value> = Vec::new();
        for (bi, block) in self.committed_blocks().iter().enumerate() {
            if bi > 0 {
                text.push('\n');
            }
            let block_start = text.len();
            // Map byte offsets in block.text -> byte offsets in legacy `text` (since \u{FFFC} becomes "[Picture]").
            let mut offset_map = vec![0usize; block.text.len() + 1];
            for (idx, ch) in block.text.char_indices() {
                offset_map[idx] = text.len();
                if ch == OBJECT_REPLACEMENT {
                    let pic_start = text.len();
                    text.push_str("[Picture]");
                    let pic_end = text.len();
                    if let Some(pic) = block
                        .spans
                        .iter()
                        .find(|s| s.start == idx && s.style.picture.is_some())
                        .and_then(|s| s.style.picture.as_ref())
                    {
                        spans.push(json!({
                            "start": pic_start,
                            "end": pic_end,
                            "style": "Picture",
                            "value": pic.id,
                        }));
                    }
                } else {
                    text.push(ch);
                }
            }
            offset_map[block.text.len()] = text.len();
            let block_end = text.len();

            if block_start < block_end {
                match block.kind {
                    BlockKind::BulletItem => spans.push(json!({
                        "start": block_start,
                        "end": block_end,
                        "style": "Bullets",
                        "value": "",
                    })),
                    BlockKind::NumberedItem => spans.push(json!({
                        "start": block_start,
                        "end": block_end,
                        "style": "Numbers",
                        "value": "",
                    })),
                    _ => {}
                }
            }

            for s in &block.spans {
                if s.style.picture.is_some() {
                    continue;
                }
                let a = offset_map[s.start];
                let b = offset_map[s.end];
                if a >= b {
                    continue;
                }
                if s.style.bold {
                    spans.push(json!({"start": a, "end": b, "style": "Bold", "value": ""}));
                }
                if s.style.italic {
                    spans.push(json!({"start": a, "end": b, "style": "Italic", "value": ""}));
                }
                if s.style.underline {
                    spans.push(json!({"start": a, "end": b, "style": "Underline", "value": ""}));
                }
                if let Some(sz) = s.style.font_size {
                    if sz <= 12 {
                        spans.push(json!({"start": a, "end": b, "style": "Small", "value": ""}));
                    } else if sz >= 18 {
                        spans.push(json!({"start": a, "end": b, "style": "Large", "value": ""}));
                    }
                }
                if let Some(link) = &s.style.link {
                    spans.push(json!({"start": a, "end": b, "style": "Link", "value": link}));
                }
            }
        }
        (text, spans)
    }
}

fn list_ordinal_in(blocks: &[Block], block_idx: usize) -> Option<usize> {
    let b = blocks.get(block_idx)?;
    if b.kind != BlockKind::NumberedItem {
        return None;
    }
    let indent = b.indent;
    let mut n = 1usize;
    let mut i = block_idx;
    while i > 0 {
        i -= 1;
        let prev = &blocks[i];
        if prev.kind == BlockKind::NumberedItem && prev.indent == indent {
            n += 1;
        } else if prev.kind == BlockKind::NumberedItem && prev.indent > indent {
            continue;
        } else {
            break;
        }
    }
    Some(n)
}

fn block_dir_attr(block: &Block) -> &'static str {
    match block.dir {
        BlockDir::Ltr => " dir=\"ltr\"",
        BlockDir::Rtl => " dir=\"rtl\"",
        BlockDir::Auto => {
            if crate::bidi::has_rtl(&block.text) {
                " dir=\"auto\""
            } else {
                ""
            }
        }
    }
}

fn block_style_attr(block: &Block, in_list: bool) -> String {
    let mut decls = Vec::new();
    match block.align {
        TextAlign::Start => {}
        TextAlign::Left => decls.push("text-align:left".to_owned()),
        TextAlign::Center => decls.push("text-align:center".to_owned()),
        TextAlign::Right => decls.push("text-align:right".to_owned()),
        TextAlign::Justify => decls.push("text-align:justify".to_owned()),
    }
    if !in_list && block.indent > 0 {
        let px = usize::from(block.indent.min(MAX_INDENT)) * 24;
        if block.resolved_rtl(false) {
            decls.push(format!("margin-right:{px}px"));
        } else {
            decls.push(format!("margin-left:{px}px"));
        }
    }
    if decls.is_empty() {
        String::new()
    } else {
        format!(" style=\"{}\"", decls.join(";"))
    }
}

/// Writes one table with inline styles only: mail programs drop style sheets.
fn render_table(blocks: &[Block], range: std::ops::Range<usize>, out: &mut String) -> Result<()> {
    let rows = table::rows(blocks, range.clone());
    let widths = table::percents(blocks, &rows);
    let own = table::dir_at(blocks, range.start);
    let dir = match own {
        BlockDir::Ltr => " dir=\"ltr\"",
        BlockDir::Rtl => " dir=\"rtl\"",
        BlockDir::Auto => block_dir_attr(&blocks[range.start]),
    };
    out.push_str(&format!(
        "<table{dir} style=\"border-collapse:collapse;width:100%\">"
    ));
    for row in &rows {
        out.push_str("<tr>");
        for (column, block) in blocks[row.clone()].iter().enumerate() {
            let header = block.kind == BlockKind::TableHeader;
            let border = if block.cell.is_some_and(|c| c.borderless) {
                "none"
            } else {
                "1px solid #dddddd"
            };
            let mut css = format!("border:{border};padding:6px");
            match block.align {
                TextAlign::Start if header => css.push_str(";text-align:start"),
                TextAlign::Start => {}
                TextAlign::Left => css.push_str(";text-align:left"),
                TextAlign::Center => css.push_str(";text-align:center"),
                TextAlign::Right => css.push_str(";text-align:right"),
                TextAlign::Justify => css.push_str(";text-align:justify"),
            }
            let fill = block.cell.and_then(|c| c.fill);
            if let Some(fill) = fill.or(header.then_some(0xf5f5f5)) {
                css.push_str(&format!(";background-color:#{fill:06x}"));
            }
            if let Some(width) = widths.as_ref().and_then(|w| w.get(column)) {
                css.push_str(&format!(";width:{width}%"));
            }
            let tag = if header { "th" } else { "td" };
            // Text without a direction of its own would take the table's.
            let dir = match (own, block_dir_attr(block)) {
                (BlockDir::Ltr | BlockDir::Rtl, "") => " dir=\"auto\"",
                (_, dir) => dir,
            };
            out.push_str(&format!("<{tag}{dir} style=\"{css}\">"));
            let mut start = 0;
            for (i, line) in block.text.split('\n').enumerate() {
                if i > 0 {
                    out.push_str("<br>");
                }
                render_inline_html(&block.slice(start, start + line.len()), out)?;
                start += line.len() + 1;
            }
            out.push_str(&format!("</{tag}>"));
            if out.len() > MAX_HTML_BYTES {
                return Err(crate::i18n::tr("Formatted message is too large.").into());
            }
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>");
    Ok(())
}

fn render_inline_html(block: &Block, out: &mut String) -> Result<()> {
    let mut cuts = vec![0, block.text.len()];
    for s in &block.spans {
        cuts.push(s.start);
        cuts.push(s.end);
    }
    cuts.sort_unstable();
    cuts.dedup();
    for pair in cuts.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end {
            continue;
        }
        let style = block
            .spans
            .iter()
            .find(|s| s.start <= start && s.end >= end)
            .map(|s| &s.style);
        if let Some(pic) = style.and_then(|s| s.picture.as_ref()) {
            let alt_attr = if pic.alt.is_empty() {
                String::new()
            } else {
                format!(" alt=\"{}\"", escape_html(&pic.alt))
            };
            out.push_str(&format!(
                "<img src=\"cid:{}@bareed\"{alt_attr}>",
                escape_html(&pic.id)
            ));
            continue;
        }
        let mut close: Vec<&'static str> = Vec::new();
        if let Some(st) = style {
            if let Some(link) = &st.link {
                out.push_str(&format!("<a href=\"{}\">", escape_html(link)));
                close.push("</a>");
            }
            let mut css = Vec::new();
            if let Some(family) = st.font_family.as_deref().and_then(sanitize_font_family) {
                css.push(format!("font-family:{family}"));
            }
            if let Some(size) = st.font_size {
                if size != DEFAULT_FONT_SIZE {
                    css.push(format!("font-size:{}px", size.clamp(8, 72)));
                }
            }
            if let Some(c) = st.color {
                css.push(format!("color:#{:06x}", c & 0x00FF_FFFF));
            }
            if let Some(bg) = st.highlight {
                css.push(format!("background-color:#{:06x}", bg & 0x00FF_FFFF));
            }
            if !css.is_empty() {
                out.push_str(&format!("<span style=\"{}\">", css.join(";")));
                close.push("</span>");
            }
            if st.bold {
                out.push_str("<b>");
                close.push("</b>");
            }
            if st.italic {
                out.push_str("<i>");
                close.push("</i>");
            }
            if st.underline {
                out.push_str("<u>");
                close.push("</u>");
            }
            if st.strikethrough {
                out.push_str("<s>");
                close.push("</s>");
            }
            if st.code {
                out.push_str("<code>");
                close.push("</code>");
            }
        }
        out.push_str(&escape_html(&block.text[start..end]));
        for tag in close.into_iter().rev() {
            out.push_str(tag);
        }
        if out.len() > MAX_HTML_BYTES {
            return Err(crate::i18n::tr("Formatted message is too large.").into());
        }
    }
    Ok(())
}

fn block_plain_content(block: &Block) -> String {
    if !block.text.contains(OBJECT_REPLACEMENT) {
        return block.text.clone();
    }
    let mut out = String::with_capacity(block.text.len());
    for (idx, ch) in block.text.char_indices() {
        if ch == OBJECT_REPLACEMENT {
            let label = block
                .spans
                .iter()
                .find(|s| s.start == idx && s.style.picture.is_some())
                .and_then(|s| s.style.picture.as_ref())
                .map(|p| {
                    if p.alt.is_empty() {
                        "[Picture]".to_owned()
                    } else {
                        format!("[{}]", p.alt)
                    }
                })
                .unwrap_or_else(|| "[Picture]".to_owned());
            out.push_str(&label);
        } else {
            out.push(ch);
        }
    }
    out
}

fn sanitize_loaded_blocks(blocks: Vec<Block>) -> Vec<Block> {
    let mut blocks = table::normalize(blocks);
    // Q3: Never silently truncate stored blocks here; limit checks happen in
    // `try_open_from_draft` which refuses cleanly and leaves stored drafts untouched.
    for b in &mut blocks {
        b.indent = b.indent.min(MAX_INDENT);
        if let Some(cell) = &mut b.cell {
            cell.fill = cell.fill.map(|c| c & 0x00FF_FFFF);
        }
        if let BlockKind::Heading(h) = b.kind {
            b.kind = BlockKind::Heading(h.clamp(1, 3));
        }
        for s in &mut b.spans {
            s.style.font_family = s
                .style
                .font_family
                .as_deref()
                .and_then(sanitize_font_family);
            s.style.font_size = s.style.font_size.map(|n| n.clamp(8, 72));
            s.style.color = s.style.color.map(|c| c & 0x00FF_FFFF);
            s.style.highlight = s.style.highlight.map(|c| c & 0x00FF_FFFF);
            if let Some(link) = s.style.link.as_deref() {
                s.style.link = crate::provider::net::clean_link(link).ok();
            }
        }
        b.normalize_spans();
    }
    if blocks.is_empty() {
        blocks.push(Block::default());
    }
    blocks
}

/// Builds a byte-offset translation table from `raw_text` to newline-normalized text
/// (`\r\n` -> `\n`, `\r` -> `\n`) so legacy Windows CRLF drafts keep every formatting
/// span and inline picture at its exact offset (T6).
fn build_crlf_offset_map(raw_text: &str) -> Vec<usize> {
    let bytes = raw_text.as_bytes();
    let mut map = vec![0usize; bytes.len() + 1];
    let mut i = 0usize;
    let mut norm_pos = 0usize;
    while i < bytes.len() {
        map[i] = norm_pos;
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            map[i + 1] = norm_pos;
            i += 2;
            norm_pos += 1;
        } else {
            i += 1;
            norm_pos += 1;
        }
    }
    map[bytes.len()] = norm_pos;
    map
}

/// Converts legacy `compose::Editor` byte-offset spans onto a `RichDocument`,
/// translating offsets across `\r\n` / `\r` line-ending normalization (T6).
fn apply_legacy_spans(doc: &mut RichDocument, raw_text: &str, legacy: &[LegacySpan]) {
    let offset_map = build_crlf_offset_map(raw_text);
    doc.with_loaded_blocks_mut(|blocks| {
        // Compute each block's byte range in normalized text.
        let mut block_ranges: Vec<(usize, usize)> = Vec::with_capacity(blocks.len());
        let mut pos = 0usize;
        for b in blocks.iter() {
            let end = pos + b.text.len();
            block_ranges.push((pos, end));
            pos = end + 1;
        }

        // First apply inline and block styles (excluding pictures, handled second because replacement shrinks "[Picture]").
        for span in legacy {
            if span.start >= span.end
                || span.end > raw_text.len()
                || !raw_text.is_char_boundary(span.start)
                || !raw_text.is_char_boundary(span.end)
                || span.style == "Picture"
            {
                continue;
            }
            let n_start = offset_map[span.start];
            let n_end = offset_map[span.end];
            if n_start >= n_end {
                continue;
            }
            for (bi, &(bstart, bend)) in block_ranges.iter().enumerate() {
                if n_end <= bstart || n_start >= bend {
                    continue;
                }
                let local_a = n_start.saturating_sub(bstart);
                let local_b = n_end.min(bend) - bstart;
                match span.style.as_str() {
                    "Bullets" => {
                        blocks[bi].kind = BlockKind::BulletItem;
                        blocks[bi].touch();
                    }
                    "Numbers" => {
                        blocks[bi].kind = BlockKind::NumberedItem;
                        blocks[bi].touch();
                    }
                    "Bold" => blocks[bi].map_style(local_a..local_b, |s| s.bold = true),
                    "Italic" => blocks[bi].map_style(local_a..local_b, |s| s.italic = true),
                    "Underline" => blocks[bi].map_style(local_a..local_b, |s| s.underline = true),
                    "Small" => blocks[bi].map_style(local_a..local_b, |s| s.font_size = Some(11)),
                    "Large" => blocks[bi].map_style(local_a..local_b, |s| s.font_size = Some(20)),
                    "Link" => {
                        if let Ok(clean) = crate::provider::net::clean_link(&span.value) {
                            blocks[bi]
                                .map_style(local_a..local_b, |s| s.link = Some(clean.clone()));
                        }
                    }
                    _ => {}
                }
            }
        }

        // Now replace legacy "[Picture]" markers from back to front so earlier offsets stay valid.
        let mut pics: Vec<(usize, usize, &str)> = legacy
            .iter()
            .filter_map(|s| {
                if s.style == "Picture"
                    && s.start < s.end
                    && s.end <= raw_text.len()
                    && raw_text.is_char_boundary(s.start)
                    && raw_text.is_char_boundary(s.end)
                {
                    let na = offset_map[s.start];
                    let nb = offset_map[s.end];
                    (na < nb).then_some((na, nb, s.value.as_str()))
                } else {
                    None
                }
            })
            .collect();
        pics.sort_by_key(|p| std::cmp::Reverse(p.0));
        for (na, nb, pic_id) in pics {
            for (bi, &(bstart, bend)) in block_ranges.iter().enumerate() {
                if na >= bstart && nb <= bend {
                    let la = na - bstart;
                    let lb = nb - bstart;
                    if lb <= blocks[bi].text.len() {
                        blocks[bi].delete_range(la, lb);
                        let marker = OBJECT_REPLACEMENT.to_string();
                        blocks[bi].insert_styled(
                            la,
                            &marker,
                            InlineStyle {
                                picture: Some(PictureSpan {
                                    id: pic_id.to_owned(),
                                    alt: String::new(),
                                    width: None,
                                    height: None,
                                }),
                                ..Default::default()
                            },
                        );
                    }
                    break;
                }
            }
        }
    });
}

/// Extracts the HTML fragment from Windows `CF_HTML` clipboard format if present.
pub fn extract_clipboard_html_fragment(raw: &str) -> &str {
    if let (Some(s), Some(e)) = (raw.find("<!--StartFragment-->"), raw.find("<!--EndFragment-->")) {
        let start = s + "<!--StartFragment-->".len();
        if start <= e {
            return &raw[start..e];
        }
    }
    if raw.starts_with("Version:") {
        if let Some(at) = raw.find('<') {
            return &raw[at..];
        }
    }
    raw
}

/// Parses untrusted external HTML (from Word, Outlook, or browsers) safely into `Vec<Block>`
/// by passing it through `crate::provider::mime::outgoing` first and stripping all `<img>` tags
/// (no remote pictures, no unowned `cid:` references, no `file://` links).
/// Returns an overflow error instead of silently losing paragraph breaks past `MAX_BLOCKS` (Q8).
pub fn try_parse_sanitized_external_html(
    raw_html: &str,
) -> std::result::Result<Vec<Block>, &'static str> {
    let sheet = office::styles(raw_html);
    let copied = office::with_table(raw_html, extract_clipboard_html_fragment(raw_html));
    let fragment = office::inline(&copied, &sheet);
    parse_sanitized_html_inner(&fragment, false)
}

/// Parses untrusted HTML safely into `Vec<Block>` by passing it through
/// `crate::provider::mime::outgoing` first, returning an error on block/size overflow (Q8).
pub fn try_parse_sanitized_html(raw_html: &str) -> std::result::Result<Vec<Block>, &'static str> {
    parse_sanitized_html_inner(extract_clipboard_html_fragment(raw_html), true)
}

/// Parses untrusted external HTML safely into `Vec<Block>` (convenience wrapper).
#[allow(dead_code)]
pub fn parse_sanitized_external_html(raw_html: &str) -> Vec<Block> {
    try_parse_sanitized_external_html(raw_html).unwrap_or_default()
}

/// Parses untrusted HTML safely into `Vec<Block>` (convenience wrapper).
#[allow(dead_code)]
pub fn parse_sanitized_html(raw_html: &str) -> Vec<Block> {
    try_parse_sanitized_html(raw_html).unwrap_or_default()
}

fn parse_sanitized_html_inner(
    raw_html: &str,
    allow_bareed_cid_img: bool,
) -> std::result::Result<Vec<Block>, &'static str> {
    use html5ever::tokenizer::{BufferQueue, EndTag, StartTag, Token, TokenSink, TokenSinkResult, Tokenizer};
    use std::cell::{Cell, RefCell};

    let safe = mime::outgoing(&office::prepare(raw_html));

    struct Sink {
        blocks: RefCell<Vec<Block>>,
        style_stack: RefCell<Vec<(String, InlineStyle)>>,
        list_stack: RefCell<Vec<BlockKind>>,
        quote_depth: RefCell<u8>,
        in_pre: RefCell<bool>,
        tables: RefCell<Vec<OpenTable>>,
        allow_bareed_cid_img: bool,
        total_bytes: Cell<usize>,
        overflow: Cell<bool>,
    }

    /// A table whose end tag has not come yet.
    #[derive(Default)]
    struct OpenTable {
        first: bool,
        row_first: bool,
        head: bool,
        in_cell: bool,
        new_line: bool,
        /// Tables open inside the current cell.
        nested: usize,
        column: usize,
        /// For each column, how many more rows a cell above covers.
        covered: Vec<usize>,
        pending: usize,
        pending_kind: BlockKind,
        /// The length of the style stack outside the cell.
        styles: usize,
        dir: BlockDir,
        /// What the table says about the lines of its cells.
        borderless: bool,
    }

    impl Sink {
        fn current_style(&self) -> InlineStyle {
            self.style_stack
                .borrow()
                .last()
                .map(|(_, s)| s.clone())
                .unwrap_or_default()
        }

        fn ensure_block(&self) {
            let mut blocks = self.blocks.borrow_mut();
            if blocks.is_empty() {
                blocks.push(Block::default());
            }
        }

        fn in_cell(&self) -> bool {
            self.tables.borrow().last().is_some_and(|t| t.in_cell)
        }

        /// A paragraph, list item or line break inside a cell is a new line of it.
        fn break_line(&self) {
            if let Some(table) = self.tables.borrow_mut().last_mut() {
                table.new_line = true;
            }
        }

        fn push_cell(&self, block: Block) {
            let mut blocks = self.blocks.borrow_mut();
            if blocks.len() >= MAX_BLOCKS {
                self.overflow.set(true);
                return;
            }
            // The empty paragraph a wrapper made is not text before the table.
            if block.cell.is_some_and(|c| c.table_start)
                && blocks.last().is_some_and(|b| {
                    b.cell.is_none() && b.kind == BlockKind::Paragraph && b.text.trim().is_empty()
                })
            {
                blocks.pop();
            }
            blocks.push(block);
        }

        /// Starts the next cell of the open row, past those a taller cell above
        /// still covers. `None` starts nothing and only fills up the row.
        fn next_cell(&self, cell: Option<(Block, usize, usize)>) {
            let mut tables = self.tables.borrow_mut();
            let Some(table) = tables.last_mut() else {
                return;
            };
            let flags = |table: &mut OpenTable| table::TableCell {
                table_start: std::mem::take(&mut table.first),
                row_start: std::mem::take(&mut table.row_first),
                dir: table.dir,
                borderless: table.borderless,
                ..Default::default()
            };
            while table.covered.get(table.column).is_some_and(|n| *n > 0) {
                table.covered[table.column] -= 1;
                table.column += 1;
                let mut empty = table::empty_cell(BlockKind::TableRow);
                empty.cell = Some(flags(table));
                self.push_cell(empty);
            }
            let Some((mut block, across, down)) = cell else {
                return;
            };
            let style = block.cell.unwrap_or_default();
            block.cell = Some(table::TableCell {
                width: style.width.map(|w| w / across as u16),
                fill: style.fill,
                borderless: style.borderless,
                ..flags(table)
            });
            let kind = block.kind;
            let column = table.column;
            table.column += across;
            if table.covered.len() < table.column {
                table.covered.resize(table.column, 0);
            }
            for n in &mut table.covered[column..column + across] {
                *n = down - 1;
            }
            // Text goes to the last block, so the other columns it spans are added
            // when it closes.
            table.pending = across - 1;
            table.pending_kind = kind;
            table.in_cell = true;
            table.new_line = false;
            self.push_cell(block);
        }

        fn close_cell(&self) {
            let mut tables = self.tables.borrow_mut();
            let Some(table) = tables.last_mut() else {
                return;
            };
            if !std::mem::take(&mut table.in_cell) {
                return;
            }
            for _ in 0..std::mem::take(&mut table.pending) {
                let mut empty = table::empty_cell(table.pending_kind);
                if let Some(cell) = &mut empty.cell {
                    cell.dir = table.dir;
                    cell.borderless = table.borderless;
                }
                self.push_cell(empty);
            }
            let mut stack = self.style_stack.borrow_mut();
            stack.truncate(table.styles);
        }

        fn close_row(&self) {
            self.close_cell();
            // `</tr>` and the `<tr>` after it close the same row.
            if self.tables.borrow().last().is_none_or(|t| t.row_first) {
                return;
            }
            self.next_cell(None);
            if let Some(table) = self.tables.borrow_mut().last_mut() {
                table.row_first = true;
                table.column = 0;
            }
        }

        /// Tags of tables. False for any other tag, and for those of a table
        /// within a cell, whose text goes to that cell.
        fn table_tag(
            &self,
            name: &str,
            start: bool,
            attr: &dyn Fn(&str) -> Option<String>,
        ) -> bool {
            let nested = {
                let mut tables = self.tables.borrow_mut();
                match (name, start, tables.last_mut()) {
                    ("table", true, Some(outer)) if outer.in_cell => {
                        outer.nested += 1;
                        true
                    }
                    ("table", false, Some(outer)) if outer.nested > 0 => {
                        outer.nested -= 1;
                        true
                    }
                    (_, _, Some(outer)) => outer.nested > 0,
                    _ => false,
                }
            };
            if nested {
                if matches!(name, "table" | "tr" | "td" | "th") {
                    self.break_line();
                    return true;
                }
                return false;
            }
            match (name, start) {
                ("table", true) => {
                    let css = attr("style");
                    self.tables.borrow_mut().push(OpenTable {
                        first: true,
                        row_first: true,
                        dir: parse_dir(attr("dir").as_deref()),
                        borderless: css.as_deref().and_then(css_borderless) == Some(true),
                        ..Default::default()
                    });
                }
                ("table", false) => {
                    self.close_row();
                    self.tables.borrow_mut().pop();
                }
                ("thead" | "tbody", _) => {
                    if let Some(table) = self.tables.borrow_mut().last_mut() {
                        table.head = name == "thead" && start;
                    }
                }
                ("tr", _) => self.close_row(),
                ("td" | "th", false) => self.close_cell(),
                ("td" | "th", true) => {
                    self.close_cell();
                    let number = |key: &str| {
                        attr(key)
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(1)
                            .clamp(1, table::MAX_SIDE)
                    };
                    let css = attr("style");
                    let mut style = self.current_style();
                    if let Some(table) = self.tables.borrow_mut().last_mut() {
                        table.styles = self.style_stack.borrow().len();
                    }
                    apply_inline_css(&mut style, css.as_deref());
                    let (table_dir, table_bare) = self
                        .tables
                        .borrow()
                        .last()
                        .map_or((BlockDir::Auto, false), |t| (t.dir, t.borderless));
                    // The fill of a cell is not a highlight behind its text.
                    let fill = style.highlight.take();
                    let head = name == "th" || self.tables.borrow().last().is_some_and(|t| t.head);
                    if head {
                        // Header cells are bold already.
                        style.bold = false;
                    }
                    self.style_stack.borrow_mut().push((name.to_owned(), style));
                    let block = Block {
                        kind: if head {
                            BlockKind::TableHeader
                        } else {
                            BlockKind::TableRow
                        },
                        align: parse_block_css(css.as_deref()).0,
                        // A cell that says nothing reads as its table does.
                        dir: match attr("dir") {
                            Some(dir) => parse_dir(Some(&dir)),
                            None => table_dir,
                        },
                        cell: Some(table::TableCell {
                            width: css.as_deref().and_then(css_width),
                            borderless: css
                                .as_deref()
                                .and_then(css_borderless)
                                .unwrap_or(table_bare),
                            fill: fill.filter(|c| *c != 0x00FF_FFFF),
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    self.next_cell(Some((block, number("colspan"), number("rowspan"))));
                }
                _ => return false,
            }
            true
        }

        fn push_new_block(&self, kind: BlockKind, align: TextAlign, dir: BlockDir, indent: u8) {
            if self.overflow.get() {
                return;
            }
            if self.in_cell() {
                self.break_line();
                return;
            }
            let mut blocks = self.blocks.borrow_mut();
            if let Some(last) = blocks.last_mut() {
                if last.text.is_empty() && last.kind == BlockKind::Paragraph && last.spans.is_empty() {
                    last.kind = kind;
                    last.align = align;
                    last.dir = dir;
                    last.indent = indent.min(MAX_INDENT);
                    return;
                }
            }
            if blocks.len() >= MAX_BLOCKS {
                self.overflow.set(true);
                return;
            }
            blocks.push(Block {
                kind,
                align,
                dir,
                indent: indent.min(MAX_INDENT),
                ..Default::default()
            });
        }
    }

    impl TokenSink for Sink {
        type Handle = ();
        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            if self.overflow.get() {
                return TokenSinkResult::Continue;
            }
            match token {
                Token::CharacterTokens(chars) => {
                    let s = chars.as_ref();
                    if s.is_empty() {
                        return TokenSinkResult::Continue;
                    }
                    let in_pre = *self.in_pre.borrow();
                    let mut text = if in_pre {
                        s.replace("\r\n", "\n").replace('\r', "\n")
                    } else {
                        s.replace(['\r', '\n'], " ")
                    };
                    let blank = text.trim_matches(' ').is_empty();
                    let in_table = !self.tables.borrow().is_empty();
                    if self.in_cell() {
                        let mut tables = self.tables.borrow_mut();
                        let mut blocks = self.blocks.borrow_mut();
                        if let (Some(table), Some(cell)) = (tables.last_mut(), blocks.last_mut()) {
                            if blank && (table.new_line || cell.text.is_empty()) {
                                return TokenSinkResult::Continue;
                            }
                            if std::mem::take(&mut table.new_line) && !cell.text.is_empty() {
                                let kept = cell.text.trim_end_matches(' ').len();
                                cell.delete_range(kept, cell.text.len());
                                text = format!("\n{}", text.trim_start_matches(' '));
                            } else if cell.text.is_empty() {
                                text = text.trim_start_matches(' ').to_owned();
                            }
                        }
                    } else {
                        let below = self
                            .blocks
                            .borrow()
                            .last()
                            .is_some_and(|b| b.cell.is_some());
                        // Spaces between the tags of a table are not text.
                        if blank && (in_table || below) {
                            return TokenSinkResult::Continue;
                        }
                        if below {
                            self.push_new_block(
                                BlockKind::Paragraph,
                                TextAlign::Start,
                                BlockDir::Auto,
                                0,
                            );
                            if self.overflow.get() {
                                return TokenSinkResult::Continue;
                            }
                        }
                    }
                    let next_bytes = self.total_bytes.get().saturating_add(text.len());
                    if next_bytes > MAX_DOC_BYTES {
                        self.overflow.set(true);
                        return TokenSinkResult::Continue;
                    }
                    self.total_bytes.set(next_bytes);
                    self.ensure_block();
                    let style = self.current_style();
                    let mut blocks = self.blocks.borrow_mut();
                    let block = blocks.last_mut().unwrap();
                    if block.kind == BlockKind::HorizontalRule {
                        if blocks.len() >= MAX_BLOCKS {
                            self.overflow.set(true);
                            return TokenSinkResult::Continue;
                        }
                        blocks.push(Block::default());
                    }
                    let block = blocks.last_mut().unwrap();
                    let at = block.text.len();
                    block.insert_styled(at, &text, style);
                }
                Token::TagToken(tag) => {
                    let name = tag.name.as_ref();
                    let attr = |key: &str| -> Option<String> {
                        tag.attrs
                            .iter()
                            .find(|a| &*a.name.local == key)
                            .map(|a| a.value.to_string())
                    };
                    if self.table_tag(name, tag.kind == StartTag, &attr) {
                        return TokenSinkResult::Continue;
                    }
                    if tag.kind == StartTag {
                        match name {
                            "br" if self.in_cell() => self.break_line(),
                            "br" => {
                                let mut blocks = self.blocks.borrow_mut();
                                if blocks.len() >= MAX_BLOCKS {
                                    self.overflow.set(true);
                                } else {
                                    let (kind, align, dir, indent) = blocks
                                        .last()
                                        .map(|b| (b.kind, b.align, b.dir, b.indent))
                                        .unwrap_or_default();
                                    blocks.push(Block {
                                        kind: match kind {
                                            BlockKind::Heading(_) | BlockKind::HorizontalRule => {
                                                BlockKind::Paragraph
                                            }
                                            other => other,
                                        },
                                        align,
                                        dir,
                                        indent,
                                        ..Default::default()
                                    });
                                }
                            }
                            "hr" => {
                                self.push_new_block(
                                    BlockKind::HorizontalRule,
                                    TextAlign::Start,
                                    BlockDir::Auto,
                                    0,
                                );
                            }
                            "ul" => self.list_stack.borrow_mut().push(BlockKind::BulletItem),
                            "ol" => self.list_stack.borrow_mut().push(BlockKind::NumberedItem),
                            "li" => {
                                let kind = self
                                    .list_stack
                                    .borrow()
                                    .last()
                                    .copied()
                                    .unwrap_or(BlockKind::BulletItem);
                                let indent = self.list_stack.borrow().len().saturating_sub(1) as u8;
                                let (align, css_indent) = parse_block_css(attr("style").as_deref());
                                let dir = parse_dir(attr("dir").as_deref());
                                self.push_new_block(kind, align, dir, indent.max(css_indent));
                            }
                            "blockquote" => {
                                *self.quote_depth.borrow_mut() += 1;
                                let (align, indent) = parse_block_css(attr("style").as_deref());
                                let dir = parse_dir(attr("dir").as_deref());
                                self.push_new_block(BlockKind::Quote, align, dir, indent);
                            }
                            "pre" => {
                                *self.in_pre.borrow_mut() = true;
                                let (align, indent) = parse_block_css(attr("style").as_deref());
                                let dir = parse_dir(attr("dir").as_deref());
                                self.push_new_block(BlockKind::CodeBlock, align, dir, indent);
                            }
                            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                                let lvl = name[1..].parse::<u8>().unwrap_or(1).clamp(1, 3);
                                let (align, indent) = parse_block_css(attr("style").as_deref());
                                let dir = parse_dir(attr("dir").as_deref());
                                self.push_new_block(BlockKind::Heading(lvl), align, dir, indent);
                            }
                            "p" | "div" => {
                                let (align, indent) = parse_block_css(attr("style").as_deref());
                                let dir = parse_dir(attr("dir").as_deref());
                                let kind = if *self.quote_depth.borrow() > 0 {
                                    BlockKind::Quote
                                } else {
                                    BlockKind::Paragraph
                                };
                                self.push_new_block(kind, align, dir, indent);
                            }
                            "img" if self.allow_bareed_cid_img => {
                                if let Some(src) = attr("src") {
                                    if let Some(cid) = src
                                        .strip_prefix("cid:")
                                        .and_then(|s| s.strip_suffix("@bareed"))
                                    {
                                        self.ensure_block();
                                        let mut blocks = self.blocks.borrow_mut();
                                        let b = blocks.last_mut().unwrap();
                                        let at = b.text.len();
                                        let marker = OBJECT_REPLACEMENT.to_string();
                                        b.insert_styled(
                                            at,
                                            &marker,
                                            InlineStyle {
                                                picture: Some(PictureSpan {
                                                    id: cid.to_owned(),
                                                    alt: attr("alt").unwrap_or_default(),
                                                    width: None,
                                                    height: None,
                                                }),
                                                ..Default::default()
                                            },
                                        );
                                    }
                                }
                            }
                            "b" | "strong" | "i" | "em" | "u" | "s" | "code" | "a" | "span"
                            | "font" => {
                                let mut next = self.current_style();
                                match name {
                                    "b" | "strong" => next.bold = true,
                                    "i" | "em" => next.italic = true,
                                    "u" => next.underline = true,
                                    "s" => next.strikethrough = true,
                                    "code" => next.code = true,
                                    "a" => {
                                        if let Some(href) = attr("href")
                                            .and_then(|u| crate::provider::net::clean_link(&u).ok())
                                        {
                                            next.link = Some(href);
                                        }
                                    }
                                    "font" => {
                                        if let Some(sz) = attr("size") {
                                            next.font_size = match sz.trim() {
                                                "1" => Some(10),
                                                "2" => Some(12),
                                                "3" => Some(14),
                                                "4" => Some(16),
                                                "5" => Some(20),
                                                "6" => Some(24),
                                                "7" => Some(32),
                                                _ => next.font_size,
                                            };
                                        }
                                        if let Some(color) = attr("color").and_then(|c| parse_hex_color(&c)) {
                                            next.color = Some(color);
                                        }
                                        if let Some(face) = attr("face").and_then(|f| sanitize_font_family(&f)) {
                                            next.font_family = Some(face);
                                        }
                                    }
                                    "span" => {
                                        apply_inline_css(&mut next, attr("style").as_deref());
                                    }
                                    _ => {}
                                }
                                self.style_stack.borrow_mut().push((name.to_owned(), next));
                            }
                            _ => {}
                        }
                    } else if tag.kind == EndTag {
                        match name {
                            "ul" | "ol" => {
                                self.list_stack.borrow_mut().pop();
                            }
                            "blockquote" => {
                                let mut d = self.quote_depth.borrow_mut();
                                *d = d.saturating_sub(1);
                            }
                            "pre" => {
                                *self.in_pre.borrow_mut() = false;
                            }
                            "b" | "strong" | "i" | "em" | "u" | "s" | "code" | "a" | "span"
                            | "font" => {
                                let mut stack = self.style_stack.borrow_mut();
                                if let Some(pos) = stack.iter().rposition(|(n, _)| n == name) {
                                    stack.truncate(pos);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            TokenSinkResult::Continue
        }
    }

    let sink = Sink {
        blocks: RefCell::new(Vec::new()),
        style_stack: RefCell::new(Vec::new()),
        list_stack: RefCell::new(Vec::new()),
        quote_depth: RefCell::new(0),
        in_pre: RefCell::new(false),
        tables: RefCell::new(Vec::new()),
        allow_bareed_cid_img,
        total_bytes: Cell::new(0),
        overflow: Cell::new(false),
    };
    let input = BufferQueue::default();
    input.push_back(safe.into());
    let tokenizer = Tokenizer::new(sink, Default::default());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    if tokenizer.sink.overflow.get() {
        return Err("Paste is too large for this message.");
    }
    Ok(sanitize_loaded_blocks(tokenizer.sink.blocks.into_inner()))
}

fn parse_dir(raw: Option<&str>) -> BlockDir {
    match raw.and_then(crate::bidi::parse_html_dir) {
        Some("ltr") => BlockDir::Ltr,
        Some("rtl") => BlockDir::Rtl,
        _ => BlockDir::Auto,
    }
}

fn parse_hex_color(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        None
    }
}

fn parse_block_css(style: Option<&str>) -> (TextAlign, u8) {
    let mut align = TextAlign::Start;
    let mut indent = 0u8;
    let Some(style) = style else {
        return (align, indent);
    };
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        let k = k.trim().to_ascii_lowercase();
        let v = v.trim().to_ascii_lowercase();
        match k.as_str() {
            "text-align" => {
                align = match v.as_str() {
                    "left" => TextAlign::Left,
                    "center" => TextAlign::Center,
                    "right" => TextAlign::Right,
                    "justify" => TextAlign::Justify,
                    _ => TextAlign::Start,
                };
            }
            "margin-left" | "margin-right" | "padding-left" | "padding-right" => {
                if let Some(px) = v.strip_suffix("px").and_then(|n| n.trim().parse::<u32>().ok()) {
                    indent = indent.max(((px + 12) / 24).min(MAX_INDENT as u32) as u8);
                }
            }
            _ => {}
        }
    }
    (align, indent)
}

/// The width of a cell as a weight against the other columns.
fn css_width(style: &str) -> Option<u16> {
    style.split(';').find_map(|decl| {
        let (key, value) = decl.split_once(':')?;
        if !key.trim().eq_ignore_ascii_case("width") {
            return None;
        }
        let value = value.trim();
        let (number, scale) = match value.strip_suffix('%') {
            Some(n) => (n, 6.0),
            None => (value.strip_suffix("px")?, 1.0),
        };
        let weight = number.trim().parse::<f32>().ok()? * scale;
        (weight >= 1.0).then(|| weight.min(10_000.0) as u16)
    })
}

/// Whether a style says that there are no lines, or that there are.
fn css_borderless(style: &str) -> Option<bool> {
    style.split(';').find_map(|decl| {
        let (key, value) = decl.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case("border")
            .then(|| value.trim().eq_ignore_ascii_case("none"))
    })
}

fn apply_inline_css(target: &mut InlineStyle, style: Option<&str>) {
    let Some(style) = style else { return };
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        let k = k.trim().to_ascii_lowercase();
        let v = v.trim();
        match k.as_str() {
            "color" => {
                if let Some(c) = parse_hex_color(v) {
                    target.color = Some(c);
                }
            }
            "background-color" => {
                if let Some(c) = parse_hex_color(v) {
                    target.highlight = Some(c);
                }
            }
            "font-weight" => {
                target.bold =
                    v.eq_ignore_ascii_case("bold") || v.parse::<u16>().is_ok_and(|n| n >= 600);
            }
            "font-style" => target.italic = v.eq_ignore_ascii_case("italic"),
            "font-family" => {
                if let Some(fam) = sanitize_font_family(v) {
                    target.font_family = Some(fam);
                }
            }
            "font-size" => {
                let lower = v.to_ascii_lowercase();
                if let Some(px) = lower.strip_suffix("px").and_then(|n| n.trim().parse::<f32>().ok())
                {
                    target.font_size = Some((px.round() as u16).clamp(8, 72));
                } else if let Some(pt) =
                    lower.strip_suffix("pt").and_then(|n| n.trim().parse::<f32>().ok())
                {
                    target.font_size = Some(((pt * 4.0 / 3.0).round() as u16).clamp(8, 72));
                }
            }
            "text-decoration" => {
                let lower = v.to_ascii_lowercase();
                if lower.contains("underline") {
                    target.underline = true;
                }
                if lower.contains("line-through") {
                    target.strikethrough = true;
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
