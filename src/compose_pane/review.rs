use super::*;
use crate::rich_editor::InlineStyle;

#[derive(Default)]
pub(super) struct Review {
    paint: Option<InlineStyle>,
    current: Option<(u64, Finding)>,
    ignored: Vec<DocSelection>,
    revision: u64,
    pub(super) subject: bool,
    pub(super) alt: Option<String>,
}

#[derive(PartialEq)]
enum Fix {
    Subject,
    Image(String),
    Contrast,
    Header,
    BlankHeader,
    Grammar(String),
}

struct Finding {
    range: DocSelection,
    fix: Fix,
}

fn range(block: usize, start: usize, end: usize) -> DocSelection {
    DocSelection {
        anchor: DocPos::new(block, start),
        focus: DocPos::new(block, end),
    }
}

fn luminance(rgb: u32) -> f64 {
    let component = |shift: u32| {
        let c = f64::from((rgb >> shift) & 255) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * component(16) + 0.7152 * component(8) + 0.0722 * component(0)
}

fn accessibility(doc: &RichDocument, missing_subject: bool, images_only: bool) -> Vec<Finding> {
    let mut results = Vec::new();
    if missing_subject && !images_only {
        results.push(Finding {
            range: range(0, 0, 0),
            fix: Fix::Subject,
        });
    }
    if doc.plain_text_mode {
        return results;
    }
    let mut in_table = false;
    for (i, b) in doc.blocks().iter().enumerate() {
        if !images_only {
            let begins = !in_table || b.cell.is_some_and(|c| c.table_start);
            if b.kind == BlockKind::TableRow && begins {
                results.push(Finding {
                    range: range(i, 0, b.text.len()),
                    fix: Fix::Header,
                });
            }
            if b.kind == BlockKind::TableHeader {
                if b.text.trim().is_empty() {
                    results.push(Finding {
                        range: range(i, 0, b.text.len()),
                        fix: Fix::BlankHeader,
                    });
                }
            }
            in_table = matches!(b.kind, BlockKind::TableHeader | BlockKind::TableRow);
        }
        for span in &b.spans {
            let style = &span.style;
            let target = range(i, span.start, span.end);
            if let Some(pic) = &style.picture {
                if images_only || pic.alt.trim().is_empty() {
                    results.push(Finding {
                        range: target,
                        fix: Fix::Image(pic.alt.clone()),
                    });
                }
            } else if !images_only && (style.color.is_some() || style.highlight.is_some()) {
                let a = luminance(style.color.unwrap_or(0));
                let b = luminance(style.highlight.unwrap_or(0xffffff));
                if (a.max(b) + 0.05) / (a.min(b) + 0.05) < 4.5 {
                    results.push(Finding {
                        range: target,
                        fix: Fix::Contrast,
                    });
                }
            }
        }
    }
    results
}

fn grammar(doc: &RichDocument, lang: SpellLang) -> Vec<Finding> {
    use std::sync::LazyLock;
    static TOKENS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\p{L}[\p{L}\p{M}]*| +|[,،؛!؟?]|[^\s]").unwrap());
    let mut results = Vec::new();
    if lang == SpellLang::Off {
        return results;
    }
    for (i, b) in doc.blocks().iter().enumerate() {
        if b.kind == BlockKind::CodeBlock {
            continue;
        }
        let mut spans = b.spans.iter().peekable();
        let mut previous: Option<regex::Match<'_>> = None;
        let mut before_space: Option<regex::Match<'_>> = None;
        for token in TOKENS.find_iter(&b.text) {
            // Bound the working set on large pasted passages. Rechecking after
            // a correction picks up subsequent suggestions.
            if results.len() >= 4096 {
                return results;
            }
            let text = token.as_str();
            let mut propose = |start, end, replacement: &str| {
                while spans.peek().is_some_and(|s| s.end <= start) {
                    spans.next();
                }
                if !spans
                    .clone()
                    .take_while(|s| s.start <= end)
                    .any(|s| s.style.code || s.style.link.is_some())
                {
                    results.push(Finding {
                        range: range(i, start, end),
                        fix: Fix::Grammar(replacement.into()),
                    });
                }
            };
            let punctuation = ",،؛!؟?.".contains(text);
            if let Some(prev) = previous {
                let gap = prev.as_str();
                if gap.starts_with(' ') {
                    if punctuation {
                        propose(prev.start(), prev.end(), "");
                    } else if gap.len() > 1 && prev.start() > 0 {
                        propose(prev.start(), prev.end(), " ");
                    }
                    if let Some(word) = before_space {
                        let first = word.as_str().to_lowercase();
                        let second = text.to_lowercase();
                        let arabic = first
                            .chars()
                            .any(|c| ('\u{0600}'..='\u{06ff}').contains(&c));
                        if text.starts_with(char::is_alphabetic)
                            && first == second
                            && (lang == SpellLang::Auto || arabic == (lang == SpellLang::Arabic))
                        {
                            propose(prev.start(), token.end(), "");
                        } else if lang != SpellLang::Arabic
                            && matches!(first.as_str(), "he" | "she" | "it")
                            && second == "are"
                        {
                            propose(token.start(), token.end(), "is");
                        } else if lang != SpellLang::English && first == "هذه" && second == "كتاب"
                        {
                            propose(word.start(), word.end(), "هذا");
                        }
                    }
                } else if ",،؛!?؟".contains(gap) && text.starts_with(char::is_alphabetic) {
                    propose(token.start(), token.start(), " ");
                }
            }
            before_space = previous;
            previous = Some(token);
        }
    }
    results
}

impl Review {
    pub(super) fn can_apply(&self, doc: &RichDocument) -> bool {
        self.current.as_ref().is_some_and(|(rev, finding)| {
            *rev == doc.revision()
                && finding.range == doc.selection
                && matches!(finding.fix, Fix::Grammar(_) | Fix::Contrast | Fix::Header)
        })
    }

    pub(super) fn can_ignore(&self, doc: &RichDocument) -> bool {
        self.can_apply(doc)
            && self
                .current
                .as_ref()
                .is_some_and(|(_, finding)| matches!(finding.fix, Fix::Grammar(_)))
    }

    pub(super) fn reset_proofing(&mut self) {
        self.ignored.clear();
        self.current = None;
        self.alt = None;
        self.subject = false;
    }
}

impl DraftSession {
    pub(super) fn review_action(&mut self, name: &str, arg: &str) {
        if self.doc.plain_text_mode
            && matches!(
                name,
                "insert-table" | "table" | "style" | "copy-format" | "apply-format" | "save-alt"
            )
        {
            self.status = i18n::tr("Switch to formatted HTML").into();
            return;
        }
        let signature = self.is_signature();
        let rev = self.doc.revision();
        let review = &mut self.review;
        let doc = &mut self.doc;
        if rev != review.revision {
            review.ignored.clear();
            review.revision = rev;
        }
        review.subject = false;
        review.alt = None;
        let current = review
            .current
            .take()
            .filter(|(r, _)| *r == rev)
            .map(|(_, f)| f);
        let mut changed = false;
        self.status = match name {
            "copy-format" => {
                review.paint = Some(doc.copy_format());
                i18n::tr("Format copied. Select text and choose Apply format.").into()
            }
            "apply-format" => {
                if let Some(style) = &review.paint {
                    doc.paint_format(style);
                    changed = true;
                    i18n::tr("Format applied.").into()
                } else {
                    i18n::tr("Copy a format first.").into()
                }
            }
            "insert-table" => {
                let made = match arg
                    .split_once('x')
                    .and_then(|(r, c)| Some((r.parse().ok()?, c.parse().ok()?)))
                {
                    Some((rows, columns)) => doc.insert_table_sized(rows, columns),
                    None => doc.insert_table(),
                };
                match made {
                    Ok(()) => {
                        changed = true;
                        i18n::tr("Table inserted. Tab goes to the next cell.").into()
                    }
                    Err(e) => i18n::tr(e).into(),
                }
            }
            "table" => {
                let edited = match arg {
                    "row-above" => doc.insert_row(false),
                    "row-below" => doc.insert_row(true),
                    "row-delete" => doc.delete_row(),
                    "column-before" => doc.insert_column(false),
                    "column-after" => doc.insert_column(true),
                    "column-delete" => doc.delete_column(),
                    "column-wider" => doc.resize_column(true),
                    "column-narrower" => doc.resize_column(false),
                    "column-start" => doc.align_column(TextAlign::Start),
                    "column-center" => doc.align_column(TextAlign::Center),
                    "column-end" => {
                        let rtl = doc
                            .block(doc.selection.focus.block)
                            .is_some_and(|b| b.resolved_rtl(doc.default_rtl));
                        doc.align_column(if rtl {
                            TextAlign::Left
                        } else {
                            TextAlign::Right
                        })
                    }
                    "delete" => doc.delete_table(),
                    _ => Ok(false),
                };
                match edited {
                    Ok(true) => {
                        changed = true;
                        String::new()
                    }
                    Ok(false) => i18n::tr("Place the cursor in a table first.").into(),
                    Err(e) => i18n::tr(e).into(),
                }
            }
            "style" => {
                let kind = match arg {
                    "1" => BlockKind::Heading(1),
                    "2" => BlockKind::Heading(2),
                    "3" => BlockKind::Heading(3),
                    "4" => BlockKind::Quote,
                    "5" => BlockKind::TableHeader,
                    "6" => BlockKind::TableRow,
                    _ => BlockKind::Paragraph,
                };
                doc.set_block_kind(kind);
                changed = true;
                i18n::tr("Style applied.").into()
            }
            "review-fix" | "save-alt" => {
                let fix = current.filter(|f| f.range == doc.selection).map(|f| f.fix);
                match fix {
                    Some(Fix::Image(_)) if name == "save-alt" && doc.set_selected_alt(arg) => {
                        changed = true;
                        i18n::tr("Image description saved.").into()
                    }
                    Some(Fix::Contrast) if name == "review-fix" => {
                        doc.set_color(Some(0));
                        doc.set_highlight(Some(0xffffff));
                        changed = true;
                        i18n::tr("Contrast corrected.").into()
                    }
                    Some(Fix::Header) if name == "review-fix" => {
                        doc.set_block_kind(BlockKind::TableHeader);
                        changed = true;
                        i18n::tr("Header row added.").into()
                    }
                    Some(Fix::Grammar(value)) if name == "review-fix" => {
                        let (a, b) = doc.selection.ordered();
                        match doc.try_replace_range_in_block(a.block, a.offset, b.offset, &value) {
                            Ok(true) => {
                                changed = true;
                                i18n::tr("Suggestion applied.").into()
                            }
                            Ok(false) => i18n::tr("Run the review again.").into(),
                            Err(e) => i18n::tr(e).into(),
                        }
                    }
                    _ => i18n::tr("Run the review again.").into(),
                }
            }
            _ => {
                let proof = matches!(name, "grammar" | "grammar-ignore");
                let images = name == "edit-alt";
                if name == "grammar-ignore" {
                    if let Some(Finding {
                        range,
                        fix: Fix::Grammar(_),
                    }) = &current
                    {
                        review.ignored.push(*range);
                    }
                }
                let mut results = if proof {
                    grammar(doc, self.spell_lang)
                } else {
                    accessibility(doc, self.subject.trim().is_empty() && !signature, images)
                };
                if proof {
                    results.retain(|f| !review.ignored.contains(&f.range));
                }
                let count = results.len();
                tracing::debug!(event = "compose.review", proof, images, count);
                if count == 0 {
                    if images {
                        i18n::tr("No inline images.").into()
                    } else if proof && self.spell_lang == SpellLang::Off {
                        i18n::tr("Choose a proofing language first.").into()
                    } else if proof {
                        i18n::tr("No grammar suggestions.").into()
                    } else {
                        i18n::tr("No accessibility issues found.").into()
                    }
                } else {
                    let index = results
                        .iter()
                        .position(|f| {
                            current
                                .as_ref()
                                .is_some_and(|c| c.range == f.range && c.fix == f.fix)
                        })
                        .map_or(0, |n| (n + 1) % count);
                    let finding = results.swap_remove(index);
                    if finding.fix != Fix::Subject {
                        doc.set_selection(finding.range);
                    }
                    let message: String = match &finding.fix {
                        Fix::Subject => {
                            review.subject = true;
                            i18n::tr("Add a subject.").into()
                        }
                        Fix::Image(alt) => {
                            review.alt = Some(alt.clone());
                            i18n::tr("Edit the selected image description.").into()
                        }
                        Fix::Contrast => {
                            i18n::tr("Low contrast. Apply to use black on white.").into()
                        }
                        Fix::Header => {
                            i18n::tr("Missing table header. Apply to mark the first row.").into()
                        }
                        Fix::BlankHeader => i18n::tr("Type a heading in the selected cell.").into(),
                        Fix::Grammar(s) if s.is_empty() => {
                            i18n::tr("Remove the repeated word or extra space.").into()
                        }
                        Fix::Grammar(s) if s == " " => i18n::tr("Use one space here.").into(),
                        Fix::Grammar(s) => {
                            i18n::tr_fmt("Replace with {}.", &[&format!("\u{2068}{s}\u{2069}")])
                        }
                    };
                    review.current = Some((rev, finding));
                    i18n::tr_fmt("{} of {}. {}", &[&(index + 1), &count, &message])
                }
            }
        };
        if changed {
            self.mark_dirty();
        }
    }
}
