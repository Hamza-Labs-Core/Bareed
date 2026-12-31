//! Exhaustive headless tests for the rich text editor model, Parley bidi/Arabic
//! layout, visual caret navigation, undo/redo, IME, clipboard, accessibility,
//! outgoing HTML sanitization, and legacy/quote/picture/signature preservation.

mod table;

use super::clipboard::ClipboardPayload;
use super::html::parse_sanitized_html;
use super::layout::{BlockMisspelling, DecorKind, EditorLayout};
use super::{
    Block, BlockDir, BlockKind, DocPos, DocSelection, RichDocument, TextAlign, DEFAULT_FONT_SIZE,
    MAX_BLOCKS, MAX_DOC_BYTES, MAX_UNDO_BYTES,
};
use serde_json::json;
use std::collections::HashMap;

#[test]
fn typing_newlines_backspace_delete_and_word_deletion() {
    let mut doc = RichDocument::new();
    assert!(doc.is_empty());
    let rev0 = doc.revision();
    doc.insert_text("Hello world");
    assert!(!doc.is_empty());
    assert!(doc.revision() > rev0);
    doc.break_undo_group();
    doc.move_block_end(false);
    doc.move_word_logical(false, false);
    assert_eq!(doc.selection.focus, DocPos::new(0, 6));
    doc.select_block_at(DocPos::new(0, 2));
    assert_eq!(doc.selection.focus, DocPos::new(0, 11));
    doc.move_block_end(false);
    assert_eq!(doc.to_plain_text(), "Hello world");
    assert_eq!(doc.selection.focus, DocPos::new(0, 11));

    doc.insert_newline();
    doc.insert_text("Second line");
    assert_eq!(doc.blocks.len(), 2);
    assert_eq!(doc.to_plain_text(), "Hello world\nSecond line");

    // Delete word backward removes "line".
    doc.delete_word_backward();
    assert_eq!(doc.blocks[1].text, "Second ");

    // Backspace at start of second block merges it onto the first block.
    doc.move_block_start(false);
    doc.backspace();
    assert_eq!(doc.blocks.len(), 1);
    assert_eq!(doc.blocks[0].text, "Hello worldSecond ");

    // Delete forward removes characters cleanly.
    doc.set_selection(DocSelection::collapsed(DocPos::new(0, 5)));
    doc.delete_forward();
    assert_eq!(doc.blocks[0].text, "HelloworldSecond ");
}

#[test]
fn all_formatting_controls_and_pending_style_at_collapsed_caret() {
    let mut doc = RichDocument::new();
    doc.insert_text("Hello ");
    // Collapsed caret formatting: toggle bold + italic + color + font + size, then type.
    doc.toggle_bold();
    doc.toggle_italic();
    doc.toggle_underline();
    doc.toggle_strikethrough();
    doc.set_font_family(Some("Georgia".into()));
    doc.set_font_size(Some(18));
    doc.set_color(Some(0xCC0000));
    doc.set_highlight(Some(0xFFFF00));
    assert!(doc.active_format().bold);
    assert!(doc.active_format().italic);
    assert!(doc.active_format().underline);
    assert!(doc.active_format().strikethrough);
    assert_eq!(doc.active_format().font_family, "Georgia");
    assert_eq!(doc.active_format().font_size, 18);
    assert_eq!(doc.active_format().color, Some(0xCC0000));
    assert_eq!(doc.active_format().highlight, Some(0xFFFF00));

    doc.insert_text("World");
    let html = doc.to_html().unwrap();
    for needle in [
        "<b>",
        "<i>",
        "<u>",
        "<s>",
        "font-family:Georgia",
        "font-size:18px",
        "color:#cc0000",
        "background-color:#ffff00",
        "World",
    ] {
        assert!(html.contains(needle), "missing {needle} in {html}");
    }

    // Step font size larger and smaller.
    doc.set_selection(DocSelection {
        anchor: DocPos::new(0, 6),
        focus: DocPos::new(0, 11),
    });
    doc.step_font_size(1);
    assert_eq!(doc.active_format().font_size, 20);
    doc.step_font_size(-1);
    assert_eq!(doc.active_format().font_size, 18);

    // Clear formatting resets inline & block formatting.
    doc.clear_formatting();
    let fmt = doc.active_format();
    assert!(!fmt.bold && !fmt.italic && !fmt.underline && !fmt.strikethrough);
    assert_eq!(fmt.font_size, DEFAULT_FONT_SIZE);
    assert_eq!(fmt.color, None);
    assert_eq!(fmt.highlight, None);
}

#[test]
fn lists_indent_alignment_direction_hr_and_links() {
    let mut doc = RichDocument::new();
    doc.insert_text("Item one");
    doc.toggle_list(BlockKind::BulletItem);
    assert_eq!(doc.blocks[0].kind, BlockKind::BulletItem);
    doc.insert_newline();
    doc.insert_text("Item two");
    assert_eq!(doc.blocks[1].kind, BlockKind::BulletItem);
    doc.indent();
    assert_eq!(doc.blocks[1].indent, 1);
    doc.outdent();
    assert_eq!(doc.blocks[1].indent, 0);

    // Enter on an empty bullet exits the list cleanly.
    doc.insert_newline();
    assert_eq!(doc.blocks[2].kind, BlockKind::BulletItem);
    doc.insert_newline();
    assert_eq!(doc.blocks[2].kind, BlockKind::Paragraph);

    // Numbered list ordinals.
    doc.insert_text("First");
    doc.toggle_list(BlockKind::NumberedItem);
    doc.insert_newline();
    doc.insert_text("Second");
    assert_eq!(doc.list_ordinal(2), Some(1));
    assert_eq!(doc.list_ordinal(3), Some(2));

    // Alignment, direction, horizontal rule.
    doc.set_align(TextAlign::Center);
    doc.set_dir(BlockDir::Rtl);
    doc.insert_horizontal_rule();
    assert!(doc.blocks.iter().any(|b| b.kind == BlockKind::HorizontalRule));

    // Valid and invalid links.
    doc.insert_text("Click here");
    let last = doc.blocks.len() - 1;
    doc.set_selection(DocSelection {
        anchor: DocPos::new(last, 0),
        focus: DocPos::new(last, 10),
    });
    assert!(doc.set_link("javascript:alert(1)").is_err());
    assert!(doc.set_link("file:///etc/passwd").is_err());
    assert!(doc.set_link("data:text/html,<b>x</b>").is_err());
    doc.set_link("https://example.test/docs").unwrap();

    let html = doc.to_html().unwrap();
    assert!(html.contains("<ul>"), "{html}");
    assert!(html.contains("<ol>"), "{html}");
    assert!(html.contains("<hr>"), "{html}");
    assert!(html.contains("text-align:center"), "{html}");
    assert!(html.contains("dir=\"rtl\""), "{html}");
    assert!(html.contains("https://example.test/docs"), "{html}");
}

#[test]
fn undo_redo_groups_typing_and_restores_formatting_and_pictures() {
    let mut doc = RichDocument::new();
    // Single-character typing within one word coalesces into one undo step.
    for ch in ["H", "e", "l", "l", "o"] {
        doc.insert_text(ch);
    }
    doc.insert_text(" ");
    for ch in ["W", "o", "r", "l", "d"] {
        doc.insert_text(ch);
    }
    assert_eq!(doc.to_plain_text(), "Hello World");

    // Formatting and picture insertion each get their own undo step.
    doc.set_selection(DocSelection {
        anchor: DocPos::new(0, 0),
        focus: DocPos::new(0, 5),
    });
    doc.toggle_bold();
    doc.move_doc_end(false);
    doc.insert_picture("pic-1", "Chart", Some(320), Some(200));
    assert_eq!(doc.pictures(), vec!["pic-1"]);

    // Undo picture -> undo bold -> undo "World" -> undo " " -> undo "Hello".
    assert!(doc.undo());
    assert!(doc.pictures().is_empty());
    assert!(doc.to_html().unwrap().contains("<b>Hello</b>"));

    assert!(doc.undo());
    assert!(!doc.to_html().unwrap().contains("<b>"));

    assert!(doc.undo());
    assert_eq!(doc.to_plain_text(), "Hello ");

    assert!(doc.undo());
    assert_eq!(doc.to_plain_text(), "Hello");

    assert!(doc.undo());
    assert_eq!(doc.to_plain_text(), "");
    assert!(!doc.undo());

    // Redo restores all the way back including the inline picture.
    while doc.redo() {}
    assert_eq!(doc.pictures(), vec!["pic-1"]);
    assert!(doc.to_html().unwrap().contains("<b>Hello</b>"));
    assert!(doc.to_html().unwrap().contains("cid:pic-1@bareed"));
    assert!(doc.to_html().unwrap().contains("alt=\"Chart\""));
    assert!(doc.set_picture_alt("pic-1", "Updated chart"));
    assert!(doc.to_html().unwrap().contains("alt=\"Updated chart\""));
    assert!(!doc.set_picture_alt("missing", "Nope"));
}

#[test]
fn clipboard_copy_cut_paste_rich_plain_and_sanitizes_untrusted_html() {
    let mut src = RichDocument::new();
    src.insert_text("Alpha");
    src.select_all();
    src.toggle_bold();
    src.set_color(Some(0x112233));
    src.move_doc_end(false);
    src.insert_newline();
    src.insert_text("Beta");
    src.select_all();

    let copied: ClipboardPayload = src.copy();
    assert!(copied.html.contains("<b>Alpha</b>"));
    assert!(copied.html.contains("color:#112233"));

    let mut dst = RichDocument::new();
    dst.insert_text("Start ");
    dst.paste_rich(&copied);
    assert_eq!(dst.blocks.len(), 2);
    assert!(dst.to_html().unwrap().contains("<b>Alpha</b>"));
    assert_eq!(dst.blocks[1].text, "Beta");

    // Plain-text paste strips formatting.
    let mut plain_dst = RichDocument::new();
    plain_dst.paste_plain(&copied.plain);
    assert!(!plain_dst.to_html().unwrap().contains("<b>"));

    // Untrusted external HTML paste strips <script>, event handlers, remote img, unsafe CSS.
    let hostile = r#"<p><b>Safe</b><script>alert(1)</script><img src="https://tracker.test/p.gif" onerror="evil()"><span style="color:#ff0000;background-image:url(https://spy.test/x);position:fixed">Red</span></p>"#;
    let parsed = parse_sanitized_html(hostile);
    let mut clean_doc = RichDocument::new();
    clean_doc.paste_html(hostile);
    let out_html = clean_doc.to_html().unwrap();
    assert!(!parsed.is_empty());
    assert!(out_html.contains("<b>Safe</b>"), "{out_html}");
    assert!(out_html.contains("color:#ff0000"), "{out_html}");
    assert!(!out_html.contains("script"), "{out_html}");
    assert!(!out_html.contains("tracker.test"), "{out_html}");
    assert!(!out_html.contains("spy.test"), "{out_html}");
    assert!(!out_html.contains("onerror"), "{out_html}");
    assert!(!out_html.contains("position"), "{out_html}");
}

#[test]
fn arabic_harakat_backspace_vs_grapheme_navigation_and_zwj_split() {
    let mut doc = RichDocument::new();
    // "مَرْحَبًا" has base letters + combining harakat (fatha, sukun, tanwin).
    doc.insert_text("مَرْحَبًا");
    assert!(doc.blocks[0].resolved_rtl(false));

    // Logical grapheme step moves over base+diacritic as one cluster.
    doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
    doc.move_logical(true, false);
    assert_eq!(
        doc.selection.focus.offset,
        "مَ".len(),
        "forward grapheme skips over base letter + fatha together"
    );

    // Backspace after "مَ" removes only the fatha diacritic first, preserving "م".
    doc.backspace();
    assert!(doc.blocks[0].text.starts_with("مرْ"), "got: {}", doc.blocks[0].text);

    // Styling a mid-word Arabic slice preserves joining via ZWJ in paint runs without mutating model text.
    let mut join_doc = RichDocument::from_plain_text("مرحبا");
    let start = "م".len();
    let end = "مرح".len();
    join_doc.set_selection(DocSelection {
        anchor: DocPos::new(0, start),
        focus: DocPos::new(0, end),
    });
    join_doc.toggle_bold();
    let mut layout = EditorLayout::new();
    layout.rebuild(&join_doc, 400.0, &HashMap::new());
    let paint = layout.paint(&join_doc, &[]);
    assert!(paint.runs.len() >= 2, "expected split styled runs");
    assert!(
        paint.runs.iter().any(|r| r.text.contains('\u{200D}')),
        "expected ZWJ joining preservation in split Arabic runs: {:?}",
        paint.runs
    );
    assert!(
        !join_doc.to_plain_text().contains('\u{200D}'),
        "ZWJ is paint-only and never leaks into the document model"
    );
}

#[test]
fn mixed_script_paint_matches_caret_and_selection() {
    for (text, token, link) in [
        ("الساعة 10 صباحاً", "10", false),
        ("راجع Bareed اليوم", "Bareed", false),
        ("افتح example.com ثم تابع", "example.com", true),
        ("الموعد (10:30)، غداً", "10:30", false),
        ("Read بريد today", "بريد", false),
    ] {
        let mut doc = RichDocument::from_plain_text(text);
        let start = text.find(token).unwrap();
        let end = start + token.len();
        doc.set_selection(DocSelection {
            anchor: DocPos::new(0, start),
            focus: DocPos::new(0, end),
        });
        if link {
            doc.set_link("https://example.com").unwrap();
        }
        let mut layout = EditorLayout::new();
        layout.rebuild(&doc, 800.0, &HashMap::new());
        let paint = layout.paint(&doc, &[]);
        assert!(paint.runs.iter().all(|r| r.text.trim() == r.text));
        let left = paint.selection_rects.iter().map(|r| r.x).fold(f32::INFINITY, f32::min);
        let right = paint.selection_rects.iter().map(|r| r.x + r.w).fold(0.0, f32::max);
        assert!(left < right, "{text}");
        let run = paint.runs.iter().find(|r| r.text.contains(token)).unwrap();
        assert_eq!(run.is_link, link);
        assert!((run.x - left).abs() < 1.0 && (run.x + run.w - right).abs() < 1.0,
            "{text}: {run:?} vs {left}..{right}");
        for (offset, _) in token.char_indices().skip(1) {
            let pos = DocPos::new(0, start + offset);
            let caret = layout.caret_rect(pos);
            assert!(caret.x >= left - 1.0 && caret.x <= right + 1.0, "{text}");
            assert_eq!(layout.hit_test(caret.x, caret.y + caret.height / 2.0), pos, "{text}");
        }
    }
}

/// Letters joined into one glyph («لا», "ffi") have one style, wherever the boundary falls:
/// the text on the page must still be all of the text, once.
#[test]
fn paint_draws_all_text_once_wherever_styles_change() {
    let samples = [
        "الساعة 10 صباحاً راجع Bareed اليوم ثم example.com (10:30)، غداً",
        "السلام عليكم لا لأ لإ بالاسم الله office difficult fi ffl",
        "مُحَمَّدٌ قال \"Hello\" 😀 👨\u{200d}👩\u{200d}👧 🇯🇴 e\u{301}a",
        "A\tB\t ج \tد  double  spaces 12 34 ",
        "می\u{200c}خواهم \u{200f}abc\u{200f} x\u{200e}y\u{feff}z ❤\u{fe0f} ok",
        "Read بريد today - 3 + 4 = 7 [ref] {x} 25% من",
    ];
    fn seen(text: &str) -> Vec<char> {
        let mut out: Vec<char> = text
            .chars()
            .filter(|c| {
                !c.is_whitespace()
                    && !matches!(*c, '\u{200c}'..='\u{200f}' | '\u{feff}' | '\u{fe0f}')
            })
            .collect();
        out.sort_unstable();
        out
    }
    fn restyle(doc: &mut RichDocument, from: usize, to: usize, how: usize) {
        doc.set_selection(DocSelection { anchor: DocPos::new(0, from), focus: DocPos::new(0, to) });
        match how {
            0 => doc.set_color(Some(0xff0000)),
            1 => doc.set_link("https://example.com").unwrap(),
            2 => doc.toggle_bold(),
            _ => doc.toggle_underline(),
        }
    }
    fn check(doc: &RichDocument, width: f32) {
        let mut layout = EditorLayout::new();
        layout.rebuild(doc, width, &HashMap::new());
        let runs = layout.paint(doc, &[]).runs;
        let painted: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            seen(&painted),
            seen(&doc.to_plain_text()),
            "width {width}: {:?}",
            runs.iter().map(|r| &r.text).collect::<Vec<_>>()
        );
    }
    // A boundary at every letter, coloured only so that the font and so the joining stay.
    for text in samples {
        for (cut, _) in text.char_indices().skip(1) {
            let mut doc = RichDocument::from_plain_text(text);
            restyle(&mut doc, 0, cut, 0);
            check(&doc, 800.0);
        }
    }
    // Then the reviewer's random mixture, from a fixed seed.
    let mut seed = 1u64;
    let mut random = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for text in samples {
        let cuts: Vec<usize> = text.char_indices().map(|(i, _)| i).chain([text.len()]).collect();
        for case in 0..200 {
            let mut doc = RichDocument::from_plain_text(text);
            for _ in 0..case % 4 {
                let (a, b) = (cuts[random(cuts.len())], cuts[random(cuts.len())]);
                if a != b {
                    restyle(&mut doc, a.min(b), a.max(b), random(4));
                }
            }
            check(&doc, [90.0, 160.0, 300.0, 800.0][random(4)]);
        }
    }
}

#[test]
fn arabic_and_mixed_bidi_visual_caret_movement_and_hit_testing() {
    // 1. Pure Arabic RTL line: logical start (offset 0) is on the visual RIGHT;
    //    moving visually LEFT advances toward the logical end!
    let mut rtl_doc = RichDocument::from_plain_text("مرحبا بالعالم");
    let mut layout = EditorLayout::new();
    layout.rebuild(&rtl_doc, 500.0, &HashMap::new());

    rtl_doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
    let start_caret = layout.caret_rect(rtl_doc.selection.focus);
    layout.move_visual_left(&mut rtl_doc, false);
    let after_left = rtl_doc.selection.focus;
    let left_caret = layout.caret_rect(after_left);
    assert!(
        after_left.offset > 0,
        "in RTL Arabic, visual Left arrow advances logical offset (got {after_left:?})"
    );
    assert!(
        left_caret.x < start_caret.x,
        "in RTL Arabic, visual Left arrow moves caret x leftward ({} -> {})",
        start_caret.x,
        left_caret.x
    );

    // Moving visually RIGHT returns to offset 0.
    layout.move_visual_right(&mut rtl_doc, false);
    assert_eq!(rtl_doc.selection.focus.offset, 0);

    // 2. Mixed Arabic + English + digits bidi line: stepping visually left across the
    //    entire line never stalls and visits both scripts smoothly.
    let mut mixed = RichDocument::from_plain_text("مرحبا hello 123 عالم");
    layout.rebuild(&mixed, 600.0, &HashMap::new());
    mixed.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
    let mut visited = vec![mixed.selection.focus.offset];
    for _ in 0..40 {
        let prev = mixed.selection.focus;
        layout.move_visual_left(&mut mixed, false);
        if mixed.selection.focus == prev {
            break;
        }
        visited.push(mixed.selection.focus.offset);
    }
    assert!(
        visited.len() >= 10,
        "visual caret should traverse every cluster in mixed bidi line: {visited:?}"
    );
    // Selection geometry on a mixed range produces non-empty visual rectangles.
    mixed.set_selection(DocSelection {
        anchor: DocPos::new(0, 0),
        focus: DocPos::new(0, mixed.blocks[0].text.len()),
    });
    let paint = layout.paint(&mixed, &[]);
    assert!(!paint.selection_rects.is_empty());

    // 3. Hit-testing a point near the left vs right edge of an RTL Arabic line resolves cleanly.
    let right_hit = layout.hit_test(580.0, 16.0);
    let left_hit = layout.hit_test(20.0, 16.0);
    assert_eq!(right_hit.block, 0);
    assert_eq!(left_hit.block, 0);
    assert!(
        left_hit.offset >= right_hit.offset,
        "in RTL line, clicking further left hits a later logical offset ({right_hit:?} vs {left_hit:?})"
    );
}

#[test]
fn empty_body_fits_the_smallest_compose_viewport() {
    let doc = RichDocument::new();
    let mut layout = EditorLayout::new();
    layout.rebuild(&doc, 620.0, &HashMap::new());
    let caret = layout.caret_rect(doc.selection.focus);
    assert!(layout.content_height() >= caret.y + caret.height);
    assert!(layout.content_height() <= 50.0);
}

#[test]
fn vertical_caret_navigation_across_wrapped_lines_and_blocks() {
    let mut doc = RichDocument::from_plain_text("First line with enough words to wrap across multiple visual lines easily\nSecond paragraph");
    let mut layout = EditorLayout::new();
    layout.rebuild(&doc, 220.0, &HashMap::new());
    assert!(layout.content_height() > 40.0);

    doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
    let y0 = layout.caret_rect(doc.selection.focus).y;
    layout.move_vertical(&mut doc, true, false);
    let y1 = layout.caret_rect(doc.selection.focus).y;
    assert!(y1 > y0, "Down arrow moves to lower visual line ({y0} -> {y1})");

    // Keep moving down until we reach block 1.
    for _ in 0..10 {
        if doc.selection.focus.block == 1 {
            break;
        }
        layout.move_vertical(&mut doc, true, false);
    }
    assert_eq!(doc.selection.focus.block, 1);

    // Move back up returns to block 0.
    layout.move_vertical(&mut doc, false, false);
    assert_eq!(doc.selection.focus.block, 0);
}

#[test]
fn ime_preedit_commit_and_cancel_keep_undo_clean() {
    let mut doc = RichDocument::from_plain_text("Hello ");
    doc.move_doc_end(false);
    doc.toggle_bold();

    // Start preedit -> updates inline text transiently without adding undo entries
    // and without leaking uncommitted preedit into persisted plain text/HTML.
    let undo_before = doc.can_undo();
    doc.ime_preedit("ni", Some((0, 2)));
    assert!(doc.is_composing());
    assert_eq!(doc.blocks[0].text, "Hello ni");
    assert_eq!(doc.to_plain_text(), "Hello ");
    assert_eq!(doc.can_undo(), undo_before);

    // Update preedit text.
    doc.ime_preedit("nihao", Some((2, 5)));
    assert_eq!(doc.blocks[0].text, "Hello nihao");
    assert_eq!(doc.to_plain_text(), "Hello ");
    let comp = doc.ime_composition().unwrap();
    assert_eq!(comp.0, 0);
    assert_eq!(comp.1, 6..11);

    // Cancel restores exact pre-composition state.
    doc.ime_cancel();
    assert!(!doc.is_composing());
    assert_eq!(doc.to_plain_text(), "Hello ");

    // New composition committed becomes a single undoable edit.
    doc.ime_preedit("mar", Some((0, 3)));
    doc.ime_commit("مرحبا");
    assert!(!doc.is_composing());
    assert_eq!(doc.to_plain_text(), "Hello مرحبا");
    assert!(doc.undo());
    assert_eq!(doc.to_plain_text(), "Hello ");
}

#[test]
fn accessibility_snapshot_roundtrips_selection_and_picture_alt_text() {
    let mut doc = RichDocument::from_plain_text("Hi ");
    doc.move_doc_end(false);
    doc.insert_picture("img-1", "Sunset photo", Some(200), Some(100));
    doc.insert_text(" there");
    doc.insert_newline();
    doc.insert_text("Line two");
    doc.toggle_list(BlockKind::BulletItem);

    let snap = doc.accessible_snapshot();
    assert_eq!(snap.value, "Hi [Sunset photo] there\nLine two");
    assert_eq!(snap.word_count, 6);
    assert!(snap.active_format_summary.contains("Bulleted list"));

    // Screen reader sets selection across "there" using global UTF-8 byte offsets.
    let start = snap.value.find("there").unwrap();
    let end = start + "there".len();
    doc.accessible_set_selection(start, end);
    let copied = doc.copy();
    assert_eq!(copied.plain, "there");
}

#[test]
fn draft_roundtrip_legacy_upgrade_quotes_pictures_and_signatures_survive() {
    // 1. Legacy draft upgrade: preserves bold, list, link, picture, and signature.
    let legacy_draft = json!({
        "id": "d-1",
        "editorText": "Hello [Picture]\nOne\nTwo\n\n-- \nPat",
        "formats": [
            {"start": 0, "end": 5, "style": "Bold", "value": ""},
            {"start": 6, "end": 15, "style": "Picture", "value": "pic42"},
            {"start": 16, "end": 23, "style": "Bullets", "value": ""}
        ],
        "quoted": true,
        "quoteHtml": "<b>Original</b><script>bad()</script>",
        "quoteText": "Original",
        "attachments": [{"fileId": "pic42"}]
    });
    let mut doc = RichDocument::open_from_draft(
        legacy_draft["editorText"].as_str().unwrap(),
        &legacy_draft,
    );
    assert_eq!(doc.pictures(), vec!["pic42"]);
    assert_eq!(doc.blocks[1].kind, BlockKind::BulletItem);
    assert_eq!(doc.blocks[2].kind, BlockKind::BulletItem);
    assert!(doc.to_plain_text().contains("-- \nPat"));

    // Edit and save back into draft JSON; reopen via richDoc and verify full fidelity.
    doc.set_selection(DocSelection::collapsed(DocPos::new(0, 5)));
    doc.insert_text(" friend");
    let mut saved = legacy_draft.clone();
    doc.save_to_draft(&mut saved);
    assert!(saved["richDoc"].is_object());
    assert_eq!(saved["quoteText"], "Original");

    let reopened = RichDocument::open_from_draft(saved["editorText"].as_str().unwrap(), &saved);
    assert_eq!(reopened.pictures(), vec!["pic42"]);
    let html = reopened.to_html().unwrap();
    assert!(html.contains("<b>Hello friend</b>"), "{html}");
    assert!(html.contains("cid:pic42@bareed"), "{html}");
    assert!(html.contains("<ul>"), "{html}");
    assert!(html.contains("-- "), "{html}");
    assert!(html.contains("Pat"), "{html}");

    // Plain-text mode strips formatting cleanly and omits text/html in MIME output.
    let mut plain = reopened.clone();
    plain.set_plain_text_mode(true);
    let plain_html = plain.to_html().unwrap();
    assert!(!plain_html.contains("<b>"));
    assert!(!plain_html.contains("<ul>"));
    let mut plain_draft = json!({"to": "friend@example.test", "subject": "Plain", "attachments": []});
    let mut simple_plain = RichDocument::from_plain_text("Just text");
    simple_plain.set_plain_text_mode(true);
    simple_plain.save_to_draft(&mut plain_draft);
    crate::compose::finish(&mut plain_draft).unwrap();
    assert_eq!(plain_draft["plainTextOnly"], true);
    let raw_mime = String::from_utf8(
        crate::provider::mime::build("me@example.test", &plain_draft).unwrap(),
    )
    .unwrap();
    assert!(raw_mime.contains("Just text"));
    assert!(!raw_mime.contains("text/html"), "plain-text mode must not attach an HTML part: {raw_mime}");
}

#[test]
fn typed_html_tags_are_never_interpreted_and_spell_marks_paint_rects() {
    let mut doc = RichDocument::from_plain_text("Check <script>alert(1)</script> wrngword");
    let html = doc.to_html().unwrap();
    assert!(html.contains("&lt;script&gt;"), "{html}");
    assert!(!html.contains("<script>"), "{html}");

    let mut layout = EditorLayout::new();
    layout.rebuild(&doc, 500.0, &HashMap::new());
    let start = doc.blocks[0].text.find("wrngword").unwrap();
    let end = start + "wrngword".len();
    let paint = layout.paint(
        &doc,
        &[BlockMisspelling {
            block: 0,
            start,
            end,
            word: "wrngword".into(),
        }],
    );
    assert!(
        paint.decor.iter().any(|d| d.kind == DecorKind::SpellWave),
        "misspelled word should emit a SpellWave decoration"
    );
    assert_eq!(paint.spell_rects.len(), 1);
    assert_eq!(paint.spell_rects[0].word, "wrngword");

    // Replacing a misspelled word preserves surrounding text cleanly.
    assert!(doc.replace_range_in_block(0, start, end, "wrongword"));
    assert!(doc.blocks[0].text.ends_with("wrongword"));
}

#[test]
fn empty_draft_without_rich_doc_or_editor_text_stays_legacy_unmodified_until_edited() {
    let legacy = json!({"id": "old-1", "body": "Old body", "html": "<b>Old body</b>"});
    let mut doc = RichDocument::open_from_draft("Old body", &legacy);
    assert!(doc.legacy_unmodified);
    let mut out = legacy.clone();
    doc.save_to_draft(&mut out);
    assert!(out.get("richDoc").is_none());
    doc.insert_text("!");
    assert!(!doc.legacy_unmodified);
    doc.save_to_draft(&mut out);
    assert!(out["richDoc"].is_object());
}

#[test]
fn r4_pasting_hr_mid_paragraph_at_10000_blocks_rejected_atomically() {
    let mut doc = RichDocument::new();
    doc.set_loaded_blocks(
        (0..MAX_BLOCKS)
            .map(|i| {
                if i == 0 {
                    Block::paragraph("HelloWorld")
                } else {
                    Block::paragraph("x")
                }
            })
            .collect(),
    );
    // Place caret right in the middle of paragraph 0 ("Hello|World").
    let mid_sel = DocSelection::collapsed(DocPos::new(0, 5));
    doc.set_selection(mid_sel);

    let res = doc.try_paste_html("<hr>");
    assert!(
        res.is_err(),
        "pasting <hr> mid-paragraph at MAX_BLOCKS (10,000) must be rejected before mutating doc"
    );
    assert_eq!(doc.blocks.len(), MAX_BLOCKS, "block count must stay at MAX_BLOCKS");
    assert_eq!(doc.blocks[0].text, "HelloWorld", "paragraph 0 must be untouched");
    assert_eq!(doc.selection, mid_sel, "selection must be untouched on rejected paste");

    // Same for external HTML paste.
    let res_ext = doc.try_paste_external_html("<hr>");
    assert!(
        res_ext.is_err(),
        "pasting external <hr> mid-paragraph at MAX_BLOCKS must be rejected atomically"
    );
    assert_eq!(doc.blocks.len(), MAX_BLOCKS);
    assert_eq!(doc.selection, mid_sel);

    // Document must still be savable and reopenable!
    let mut draft = json!({});
    doc.save_to_draft(&mut draft);
    RichDocument::try_open_from_draft(draft["editorText"].as_str().unwrap_or(""), &draft)
        .expect("document after rejected <hr> paste must remain savable/openable");
}

#[test]
fn r6_enter_at_exact_max_doc_bytes_rejected_and_property_edits_always_savable() {
    // 1. Exact MAX_DOC_BYTES: pressing Enter must fail because the new paragraph separator (+1 byte)
    //    would push total_bytes() over MAX_DOC_BYTES and produce an unsavable draft!
    let mut doc = RichDocument::new();
    let filler_len = MAX_DOC_BYTES - doc.total_bytes();
    doc.try_insert_text(&"a".repeat(filler_len))
        .expect("filling to exact MAX_DOC_BYTES must succeed");
    assert_eq!(doc.total_bytes(), MAX_DOC_BYTES);
    doc.set_selection(DocSelection::collapsed(DocPos::new(0, 10)));

    let enter_res = doc.try_insert_newline();
    assert!(
        enter_res.is_err(),
        "Enter at exact MAX_DOC_BYTES must be rejected (separator byte exceeds limit)"
    );
    assert!(
        doc.total_bytes() <= MAX_DOC_BYTES,
        "total_bytes after rejected Enter must not exceed MAX_DOC_BYTES: {} > {}",
        doc.total_bytes(),
        MAX_DOC_BYTES
    );

    // Must remain savable!
    let mut draft = json!({});
    doc.save_to_draft(&mut draft);
    RichDocument::try_open_from_draft(draft["editorText"].as_str().unwrap_or(""), &draft)
        .expect("doc at MAX_DOC_BYTES after rejected Enter must still open cleanly");

    // 2. Property-style test: run deterministic sequences of every growing/structural edit
    //    near BOTH MAX_BLOCKS and MAX_DOC_BYTES, asserting that EVERY accepted edit leaves
    //    a document accepted by Save (`try_open_from_draft` + `compose::finish`).
    let verify_savable = |d: &RichDocument, step: &str| {
        assert!(
            d.blocks.len() <= MAX_BLOCKS,
            "{step}: blocks {} > MAX_BLOCKS",
            d.blocks.len()
        );
        assert!(
            d.total_bytes() <= MAX_DOC_BYTES,
            "{step}: bytes {} > MAX_DOC_BYTES",
            d.total_bytes()
        );
        let mut rec = json!({"attachments": []});
        for pid in d.pictures() {
            rec["attachments"].as_array_mut().unwrap().push(json!({
                "fileId": pid,
                "name": "p.png",
                "isInline": true,
                "contentId": format!("{pid}@bareed"),
            }));
        }
        d.save_to_draft(&mut rec);
        RichDocument::try_open_from_draft(rec["editorText"].as_str().unwrap_or(""), &rec)
            .unwrap_or_else(|e| panic!("{step}: try_open_from_draft rejected accepted doc: {e}"));
    };

    // Scenario A: near MAX_BLOCKS (start at MAX_BLOCKS - 3).
    let mut near_blocks = RichDocument::new();
    near_blocks.set_loaded_blocks((0..MAX_BLOCKS - 3).map(|_| Block::paragraph("ab")).collect());
    near_blocks.set_selection(DocSelection::collapsed(DocPos::new(0, 1)));
    let ops_a: &[(&str, fn(&mut RichDocument))] = &[
        ("type", |d| { let _ = d.try_insert_text("xy"); }),
        ("enter", |d| { let _ = d.try_insert_newline(); }),
        ("hr", |d| { let _ = d.try_insert_horizontal_rule(); }),
        ("paste_hr", |d| { let _ = d.try_paste_html("<hr>"); }),
        ("paste_multi", |d| { let _ = d.try_paste_html("<p>1</p><hr><p>2</p>"); }),
        ("paste_plain_nl", |d| { let _ = d.try_paste_plain("a\nb\nc"); }),
        ("pic", |d| { let _ = d.insert_picture("p1", "alt", Some(10), Some(10)); }),
        ("link", |d| { let _ = d.set_link("https://example.test"); }),
        ("list", |d| { d.toggle_list(BlockKind::BulletItem); }),
        ("indent", |d| { d.indent(); }),
        ("undo", |d| { d.undo(); }),
        ("redo", |d| { d.redo(); }),
        ("enter2", |d| { let _ = d.try_insert_newline(); }),
        ("hr2", |d| { let _ = d.try_insert_horizontal_rule(); }),
    ];
    for (name, op) in ops_a {
        op(&mut near_blocks);
        verify_savable(&near_blocks, &format!("near_blocks/{name}"));
    }

    // Scenario B: near MAX_DOC_BYTES (start 10 bytes below MAX_DOC_BYTES).
    let mut near_bytes = RichDocument::new();
    let pad = MAX_DOC_BYTES - 10;
    near_bytes.set_loaded_blocks(vec![Block::paragraph(&"z".repeat(pad))]);
    near_bytes.set_selection(DocSelection::collapsed(DocPos::new(0, 5)));
    for (name, op) in ops_a {
        op(&mut near_bytes);
        verify_savable(&near_bytes, &format!("near_bytes/{name}"));
    }
}

#[test]
fn t5_refused_redo_does_not_lose_redo_entry() {
    let mut doc = RichDocument::from_plain_text("hello");
    doc.move_doc_end(false);
    doc.try_insert_text(" world").unwrap();
    assert!(doc.undo());
    assert!(doc.can_redo());
    // Artificially simulate an oversized entry on top of redo_stack to verify redo()
    // checks BEFORE popping so a refused redo never drops the redo entry.
    doc.push_oversized_redo_for_test();
    let depth_before = doc.redo_depth_for_test();
    assert!(!doc.redo(), "T5: oversized redo entry must be refused");
    assert_eq!(
        doc.redo_depth_for_test(),
        depth_before,
        "T5: refused redo must NOT pop/lose the redo entry"
    );
}

#[test]
fn t7_large_4mib_draft_work_is_bounded_for_many_paragraphs_and_one_huge_paragraph() {
    // Part A: 4 MiB document with 10,000 paragraphs — 1 keystroke must rebuild ONLY 1 block,
    // hash 0 paragraph text bytes in layout, and clone ONLY 1 block in undo snapshot!
    let mut many = RichDocument::new();
    let para = "a".repeat(400);
    let mut text = String::with_capacity(4_010_000);
    for i in 0..10_000 {
        if i > 0 {
            text.push('\n');
        }
        text.push_str(&para);
    }
    many.try_insert_text(&text).unwrap();
    let mut layout = EditorLayout::new();
    layout.rebuild(&many, 600.0, &HashMap::new());

    // Prime snapshot cache once, then measure work for one subsequent keystroke.
    many.break_undo_group();
    many.set_selection(DocSelection::collapsed(DocPos::new(5000, 10)));
    many.try_insert_text("Y").unwrap();
    many.break_undo_group();
    many.try_insert_text("Z").unwrap();
    assert_eq!(
        many.last_snapshot_cloned_blocks_for_test(),
        1,
        "T7: snapshot on a 10,000-paragraph 4 MiB draft must clone only the 1 edited block"
    );
    layout.rebuild(&many, 600.0, &HashMap::new());
    assert_eq!(
        layout.last_rebuilt_blocks(),
        1,
        "T7: typing in a 10,000-paragraph 4 MiB draft must re-shape only the 1 edited block"
    );
    assert_eq!(
        layout.last_hashed_text_bytes(),
        0,
        "T7: layout cache keys must use cached block versions without hashing paragraph text"
    );

    // Part B: 4 MiB document in ONE huge paragraph — 25 distinct undoable edits must stay
    // within the 64 MiB undo byte cap (keeping at least the latest step, <= 16 snapshots of 4 MiB).
    let mut huge = RichDocument::new();
    let pad = "b".repeat(MAX_DOC_BYTES - 100);
    huge.try_insert_text(&pad).unwrap();
    huge.set_selection(DocSelection::collapsed(DocPos::new(0, 5)));
    for _ in 0..25 {
        huge.break_undo_group();
        huge.try_insert_text("x").unwrap();
    }
    assert!(huge.can_undo(), "T7: undo must always keep at least the latest step");
    assert!(
        huge.undo_retained_bytes_for_test() <= MAX_UNDO_BYTES,
        "T7: undo retained bytes {} must stay within MAX_UNDO_BYTES ({})",
        huge.undo_retained_bytes_for_test(),
        MAX_UNDO_BYTES
    );
    assert!(
        huge.undo_depth_for_test() <= 17,
        "T7: 25 edits on a 4 MiB paragraph must be bounded by the 64 MiB undo byte cap, got depth {}",
        huge.undo_depth_for_test()
    );
    // Single huge paragraph layout cache also hashes 0 text bytes on unchanged rebuilds!
    let mut huge_layout = EditorLayout::new();
    huge_layout.rebuild(&huge, 600.0, &HashMap::new());
    assert_eq!(huge_layout.last_hashed_text_bytes(), 0);
}

#[test]
fn t10_refused_edit_or_paste_preserves_active_arabic_ime_composition() {
    // 1. Oversized text/paste while composing Arabic IME near MAX_DOC_BYTES.
    let mut doc = RichDocument::new();
    let pad = "م".repeat((MAX_DOC_BYTES - 100) / "م".len());
    doc.try_insert_text(&pad).unwrap();
    doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
    doc.ime_preedit("مرحبا", None);
    assert!(doc.is_composing());

    assert!(
        doc.try_insert_text(&"x".repeat(200)).is_err(),
        "oversized insert must be refused"
    );
    assert!(
        doc.is_composing(),
        "T10: refused try_insert_text must NOT cancel active Arabic IME composition"
    );
    assert_eq!(
        doc.ime_composition().map(|(_, r, _)| r.len()),
        Some("مرحبا".len())
    );

    assert!(
        doc.try_paste_html(&format!("<p>{}</p>", "y".repeat(200))).is_err(),
        "oversized HTML paste must be refused"
    );
    assert!(
        doc.is_composing(),
        "T10: refused try_paste_html must NOT cancel active Arabic IME composition"
    );

    // 2. Enter at MAX_BLOCKS while composing Arabic IME must NOT cancel IME.
    let mut max_blocks_doc = RichDocument::new();
    let mut lines = String::with_capacity(MAX_BLOCKS * 2);
    for i in 0..MAX_BLOCKS {
        if i > 0 {
            lines.push('\n');
        }
        lines.push('a');
    }
    max_blocks_doc.try_insert_text(&lines).unwrap();
    max_blocks_doc.set_selection(DocSelection::collapsed(DocPos::new(0, 1)));
    max_blocks_doc.ime_preedit("سلام", None);
    assert!(max_blocks_doc.is_composing());
    assert!(max_blocks_doc.try_insert_newline().is_err());
    assert!(
        max_blocks_doc.is_composing(),
        "T10: refused Enter at MAX_BLOCKS must NOT cancel active Arabic IME composition"
    );
}

#[test]
fn x1_deleting_selection_from_divider_keeps_text_and_property_roundtrip() {
    // 1. Direct repro: selection starts on a HorizontalRule divider and ends mid-paragraph.
    let mut doc = RichDocument::new();
    doc.try_insert_horizontal_rule().unwrap();
    doc.try_insert_text("Keep me").unwrap();
    // Ensure block 0 is HorizontalRule and block 1 is Paragraph("Keep me").
    assert_eq!(doc.blocks()[0].kind, BlockKind::HorizontalRule);
    assert_eq!(doc.blocks()[1].text, "Keep me");

    // Select from divider (0, 0) through "Keep " (1, 5), leaving "me", then Backspace!
    doc.set_selection(DocSelection {
        anchor: DocPos::new(0, 0),
        focus: DocPos::new(1, 5),
    });
    doc.backspace();
    assert_ne!(
        doc.blocks()[0].kind,
        BlockKind::HorizontalRule,
        "X1: leftover text after deleting from divider must live in a text block, not HorizontalRule"
    );
    assert!(
        doc.to_plain_text().contains("me"),
        "X1: leftover text 'me' must appear in plain text export, got: {:?}",
        doc.to_plain_text()
    );
    assert!(
        doc.to_html().unwrap().contains("me"),
        "X1: leftover text 'me' must appear in HTML export, got: {:?}",
        doc.to_html().unwrap()
    );

    // Same via try_insert_text("X") replacing selection starting on divider!
    let mut doc2 = RichDocument::new();
    doc2.try_insert_horizontal_rule().unwrap();
    doc2.try_insert_text("Keep me").unwrap();
    assert_eq!(doc2.blocks()[0].kind, BlockKind::HorizontalRule);
    assert_eq!(doc2.blocks()[1].text, "Keep me");
    doc2.set_selection(DocSelection {
        anchor: DocPos::new(0, 0),
        focus: DocPos::new(1, 5),
    });
    doc2.try_insert_text("X").unwrap();
    assert_eq!(doc2.to_plain_text(), "Xme");
    assert!(doc2.to_html().unwrap().contains("Xme"));

    // 2. Property-style roundtrip across dividers, lists, quotes, pictures, cross-block deletes,
    //    checking export visibility, save/reopen identity, and exact undo/redo at every step!
    let mut prop = RichDocument::from_plain_text("Alpha\nBeta\nGamma");
    let check_all = |d: &mut RichDocument, label: &str| {
        for (i, b) in d.blocks().iter().enumerate() {
            if b.kind == BlockKind::HorizontalRule {
                assert!(
                    b.text.is_empty() && b.spans.is_empty(),
                    "{label}: HR block {i} must hold no text or spans"
                );
            } else {
                let plain = d.to_plain_text();
                let html = d.to_html().unwrap();
                let mut html_text = String::with_capacity(html.len());
                let mut in_tag = false;
                for ch in html.chars() {
                    match ch {
                        '<' => in_tag = true,
                        '>' => in_tag = false,
                        c if !in_tag => html_text.push(c),
                        _ => {}
                    }
                }
                for chunk in b.text.split('\u{FFFC}').filter(|c| !c.is_empty()) {
                    assert!(
                        plain.contains(chunk),
                        "{label}: block {i} text chunk {chunk:?} missing from plain export {plain:?}"
                    );
                    assert!(
                        html_text.contains(chunk),
                        "{label}: block {i} text chunk {chunk:?} missing from HTML export {html:?}"
                    );
                }
            }
        }
        // Save & reopen identity check.
        let mut draft = json!({"attachments": []});
        for pid in d.pictures() {
            draft["attachments"].as_array_mut().unwrap().push(json!({
                "fileId": pid,
                "name": "p.png",
                "isInline": true,
                "contentId": format!("{pid}@bareed"),
            }));
        }
        d.save_to_draft(&mut draft);
        let reopened =
            RichDocument::try_open_from_draft(draft["editorText"].as_str().unwrap_or(""), &draft)
                .unwrap_or_else(|e| panic!("{label}: reopen failed: {e}"));
        assert_eq!(reopened.blocks(), d.blocks(), "{label}: reopened blocks differ");
        // Exact undo + redo round-trip!
        let snapshot_blocks = d.blocks().to_vec();
        if d.can_undo() {
            assert!(d.undo(), "{label}: undo failed");
            assert!(d.redo(), "{label}: redo failed");
            assert_eq!(d.blocks(), snapshot_blocks.as_slice(), "{label}: undo+redo diverged");
        }
    };

    // Step 1: divider at start
    prop.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
    prop.try_insert_horizontal_rule().unwrap();
    check_all(&mut prop, "divider");
    // Step 2: bullet list + quote
    prop.set_selection(DocSelection::collapsed(DocPos::new(1, 0)));
    prop.toggle_list(BlockKind::BulletItem);
    check_all(&mut prop, "bullets");
    prop.set_selection(DocSelection::collapsed(DocPos::new(2, 0)));
    prop.set_block_kind(BlockKind::Quote);
    check_all(&mut prop, "quote");
    // Step 3: inline picture
    prop.set_selection(DocSelection::collapsed(DocPos::new(2, 2)));
    prop.try_insert_picture("x1-pic", "pic", Some(20), Some(20)).unwrap();
    check_all(&mut prop, "picture");
    // Step 4: delete selection starting on divider across into bullet item
    prop.set_selection(DocSelection {
        anchor: DocPos::new(0, 0),
        focus: DocPos::new(1, 2),
    });
    prop.backspace();
    check_all(&mut prop, "delete-from-divider");
    // Step 5: insert divider mid-text, then replace across divider into quote
    prop.set_selection(DocSelection::collapsed(DocPos::new(0, 1)));
    prop.try_insert_horizontal_rule().unwrap();
    check_all(&mut prop, "mid-divider");
    prop.set_selection(DocSelection {
        anchor: DocPos::new(1, 0),
        focus: DocPos::new(2, 1),
    });
    prop.try_insert_text("Replaced").unwrap();
    check_all(&mut prop, "replace-from-divider");

    // Step 6: Deterministic random-edit property loop covering typing, Enter, dividers,
    // bullet & numbered lists, quotes, inline pictures, cross-block selections, backspace,
    // and delete_forward, verifying text export + save/reopen + undo/redo after EVERY step!
    let mut rng: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_u = || -> usize {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (rng >> 33) as usize
    };
    let mut pic_seq = 10u32;
    for step in 0..50 {
        let nb = prop.blocks().len();
        let b1 = next_u() % nb;
        let b2 = next_u() % nb;
        let pick_offset = |doc: &RichDocument, bi: usize, r: usize| -> usize {
            let t = &doc.blocks()[bi].text;
            let bounds: Vec<usize> = t.char_indices().map(|(i, _)| i).chain(std::iter::once(t.len())).collect();
            bounds[r % bounds.len()]
        };
        let o1 = pick_offset(&prop, b1, next_u());
        let o2 = pick_offset(&prop, b2, next_u());
        if next_u() % 2 == 0 {
            prop.set_selection(DocSelection::collapsed(DocPos::new(b1, o1)));
        } else {
            prop.set_selection(DocSelection {
                anchor: DocPos::new(b1, o1),
                focus: DocPos::new(b2, o2),
            });
        }
        prop.break_undo_group();
        match next_u() % 10 {
            0 => { let _ = prop.try_insert_text(&format!("W{step}")); }
            1 => { let _ = prop.try_insert_newline(); }
            2 => { let _ = prop.try_insert_horizontal_rule(); }
            3 => { prop.toggle_list(BlockKind::BulletItem); }
            4 => { prop.toggle_list(BlockKind::NumberedItem); }
            5 => { prop.toggle_list(BlockKind::Quote); }
            6 => {
                pic_seq += 1;
                let _ = prop.try_insert_picture(
                    &format!("p-{pic_seq}"),
                    &format!("img{pic_seq}"),
                    Some(24),
                    Some(24),
                );
            }
            7 => { prop.backspace(); }
            8 => { prop.delete_forward(); }
            _ => {
                prop.toggle_bold();
                let _ = prop.try_insert_text("B");
            }
        }
        check_all(&mut prop, &format!("rand-step-{step}"));
    }
}

#[test]
fn x4_undo_memory_recount_accounts_for_shared_blocks_styles_eviction_and_redo() {
    // Part A: Shared-block eviction undercount.
    // Block 0 is 3.5 MiB and untouched; push 215 tiny edits to block 1 (> MAX_UNDO = 200)
    // so entry 0 (which paid block 0's delta_bytes) is evicted while block 0's Arc
    // is STILL retained by all remaining snapshots.
    let mut doc = RichDocument::new();
    let big_shared = "S".repeat(3_500_000);
    doc.try_insert_text(&format!("{big_shared}\nEditHere")).unwrap();
    for i in 0..215 {
        doc.break_undo_group();
        let len = doc.blocks()[1].text.len();
        doc.set_selection(DocSelection {
            anchor: DocPos::new(1, 0),
            focus: DocPos::new(1, len),
        });
        doc.try_insert_text(&format!("v{i}")).unwrap();
    }
    let retained_a = doc.undo_retained_bytes_for_test();
    assert!(
        retained_a >= 3_500_000,
        "X4 Part A: after evicting entry 0, retained undo bytes ({retained_a}) must still count the shared 3.5 MiB block 0"
    );
    assert!(retained_a <= MAX_UNDO_BYTES);

    // Part B: Style-string heap allocations must count toward MAX_UNDO_BYTES so
    // many snapshots with large link/font strings cannot exceed 64 MiB!
    let mut styled = RichDocument::new();
    styled.try_insert_text(&"a".repeat(250)).unwrap();
    let long_url = format!("https://example.test/{}", "u".repeat(3900));
    for s in 0..250 {
        styled.set_selection(DocSelection {
            anchor: DocPos::new(0, s),
            focus: DocPos::new(0, s + 1),
        });
        styled.set_link(&format!("{long_url}/{s}")).unwrap();
    }
    // Now block 0 holds ~1 MiB of style link strings. Each edit clones block 0 (~1 MiB).
    // Pushing 90 edits would retain ~90 MiB (> 64 MiB MAX_UNDO_BYTES) if style strings
    // aren't counted!
    for i in 0..90 {
        styled.break_undo_group();
        styled.set_selection(DocSelection {
            anchor: DocPos::new(0, 0),
            focus: DocPos::new(0, 1),
        });
        styled.try_insert_text(if i % 2 == 0 { "b" } else { "c" }).unwrap();
    }
    let actual_retained_b = styled.undo_retained_bytes_for_test();
    assert!(
        actual_retained_b <= MAX_UNDO_BYTES,
        "X4 Part B: retained bytes ({actual_retained_b}) must stay <= MAX_UNDO_BYTES ({MAX_UNDO_BYTES})"
    );
    // With ~1 MiB per distinct block snapshot and MAX_UNDO_BYTES = 64 MiB, eviction MUST
    // have kept fewer than 70 snapshots (well below MAX_UNDO = 128)!
    assert!(
        styled.undo_len_for_test() < 70,
        "X4 Part B: style-string heap must trigger MAX_UNDO_BYTES eviction (got {} snapshots)",
        styled.undo_len_for_test()
    );

    // Undo + redo must also preserve accurate recount and enforce MAX_UNDO_BYTES.
    assert!(styled.undo());
    assert!(styled.redo());
    assert!(styled.undo_retained_bytes_for_test() <= MAX_UNDO_BYTES);
    assert!(styled.undo_len_for_test() < 70);
}

#[test]
fn x5_oversized_ime_commit_preserves_active_composition() {
    let mut doc = RichDocument::new();
    let pad = "م".repeat((MAX_DOC_BYTES - 50) / "م".len());
    doc.try_insert_text(&pad).unwrap();
    doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
    doc.ime_preedit("مرحبا", None);
    assert!(doc.is_composing());

    // Committing text that exceeds MAX_DOC_BYTES must fail WITHOUT losing the active IME composition!
    let res = doc.try_ime_commit(&"ع".repeat(100));
    assert!(res.is_err(), "oversized IME commit must return Err");
    assert!(
        doc.is_composing(),
        "X5: oversized try_ime_commit must preserve active IME composition instead of dropping it"
    );
    assert_eq!(
        doc.ime_composition().map(|(_, r, _)| r.len()),
        Some("مرحبا".len()),
        "X5: preedit text must remain intact after refused commit"
    );
}

#[test]
fn random_styles_keep_all_text_and_the_caret_in_place() {
    let samples = [
        "بِسْمِ اللَّهِ الرَّحْمَٰنِ الرَّحِيمِ لا إله",
        "Order 10 إلى الأردن 👨\u{200d}👩\u{200d}👧 🇯🇴 (٣٫٥) لا، ffi office",
        "كتابـــة لأ لآ e\u{301}\u{323} नमस्ते हिन्दी שלום 😀😀 مُحَمَّدٌ",
        "a لا b لا c ffi لا",
    ];
    let mut seed = 4242u64;
    let mut rnd = move |n: usize| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed % n as u64) as usize };
    let norm = |t: &str| { let mut v: Vec<char> = t.chars().filter(|c| !c.is_whitespace() && !matches!(*c, '\u{200c}'..='\u{200f}' | '\u{feff}' | '\u{fe0f}')).collect(); v.sort_unstable(); v };
    let mut fail = 0;
    for text in samples {
        let cuts: Vec<usize> = text.char_indices().map(|(i, _)| i).chain([text.len()]).collect();
        for case in 0..400 {
            let mut doc = RichDocument::from_plain_text(text);
            for _ in 0..1 + case % 6 {
                let (a, b) = (cuts[rnd(cuts.len())], cuts[rnd(cuts.len())]);
                if a == b { continue; }
                doc.set_selection(DocSelection { anchor: DocPos::new(0, a.min(b)), focus: DocPos::new(0, a.max(b)) });
                match rnd(8) { 0 => doc.set_color(Some(0xff0000)), 1 => doc.toggle_bold(), 2 => doc.toggle_italic(), 3 => doc.toggle_underline(), 4 => doc.toggle_strikethrough(), 5 => doc.set_font_size(Some(24)), 6 => doc.set_highlight(Some(0xffff00)), _ => doc.toggle_code() }
            }
            assert_eq!(doc.to_plain_text(), text);
            let width = [70.0, 140.0, 300.0, 900.0][rnd(4)];
            let mut layout = EditorLayout::new();
            layout.rebuild(&doc, width, &HashMap::new());
            let runs = layout.paint(&doc, &[]).runs;
            let painted: String = runs.iter().map(|r| r.text.as_str()).collect();
            if norm(&painted) != norm(text) { fail += 1; if fail < 6 { eprintln!("PAINT {text:?} w{width}: {:?}", runs.iter().map(|r| &r.text).collect::<Vec<_>>()); } }
            let mut pos = DocPos::new(0, 0);
            loop {
                let c = layout.caret_rect(pos);
                assert!(c.x.is_finite() && c.height > 0.0 && c.x >= -2.0 && c.x <= runs.iter().map(|r| r.x + r.w).fold(width, f32::max) + 40.0, "caret {c:?} at {pos:?} width {width}");
                let near = runs.iter().any(|r| c.y < r.y + r.h && r.y < c.y + c.height);
                assert!(near, "caret off every line");
                let next = doc.next_grapheme_pos(pos);
                if next == pos { break; }
                pos = next;
            }
        }
    }
    assert_eq!(fail, 0);
}

/// Finding the fonts of the system takes longer than laying out a draft: only the
/// first editor does it, and the text of the later ones is laid out the same.
#[test]
fn later_editors_reuse_the_fonts_of_the_first() {
    const TEST: &str = "rich_editor::tests::later_editors_reuse_the_fonts_of_the_first";
    // In a process of its own, where no other test has made an editor yet.
    let _ = crate::diagnostics::logged_in_child(TEST, || {
        let tmp = tempfile::tempdir().unwrap();
        let sub = crate::diagnostics::RedactedFileSubscriber::for_profile_at(
            tmp.path(),
            tracing::Level::DEBUG,
        )
        .unwrap();
        let english = "Please read the plan today";
        let arabic = "الرجاء قراءة الخطة اليوم";
        let doc = RichDocument::from_plain_text(&format!("{english}\n{arabic}"));
        assert_eq!(doc.blocks.len(), 2);
        // The width and height of the page, then every caret on it.
        let lay_out = || {
            let mut layout = EditorLayout::new();
            layout.rebuild(&doc, 600.0, &HashMap::new());
            assert_eq!(layout.last_rebuilt_blocks(), 2);
            let mut carets = Vec::new();
            for (block, text) in [english, arabic].into_iter().enumerate() {
                for (at, _) in text.char_indices() {
                    let caret = layout.caret_rect(DocPos::new(block, at));
                    carets.push((caret.x, caret.y, caret.height));
                }
            }
            (layout.content_height(), carets)
        };
        let log_of_thread = sub.clone();
        let (_, carets) = tracing::subscriber::with_default(sub, || {
            let first = lay_out();
            for _ in 0..4 {
                assert_eq!(lay_out(), first);
            }
            // Another thread has no fonts of its own either.
            let other = std::thread::scope(|s| {
                s.spawn(|| tracing::subscriber::with_default(log_of_thread, lay_out))
                    .join()
                    .unwrap()
            });
            assert_eq!(other, first);
            first
        });
        let (english_carets, arabic_carets) = carets.split_at(english.chars().count());
        assert!(
            english_carets.windows(2).all(|c| c[0].0 < c[1].0),
            "{english_carets:?}"
        );
        assert!(
            arabic_carets.windows(2).all(|c| c[0].0 > c[1].0),
            "{arabic_carets:?}"
        );
        assert!(
            arabic_carets[0].1 > english_carets[0].1,
            "the second paragraph is below"
        );
        let log =
            std::fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap_or_default();
        assert_eq!(log.matches("Editor fonts loaded").count(), 1, "{log}");
    });
}
