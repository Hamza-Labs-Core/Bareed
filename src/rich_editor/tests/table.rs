//! Tables of cells: editing, sending, storing, and tables from Office.
use super::super::table::{self, TableCell};
use super::super::{blocks, html};
use super::*;

/// A table of these texts, the first row its header, with the caret in it.
fn filled(rows: &[&[&str]]) -> RichDocument {
    let mut doc = RichDocument::new();
    doc.insert_table_sized(rows.len(), rows[0].len()).unwrap();
    for (i, text) in rows.iter().flat_map(|r| r.iter()).enumerate() {
        doc.set_selection(DocSelection::collapsed(DocPos::new(i, 0)));
        doc.insert_text(text);
    }
    doc
}
/// The texts of the first table, row by row.
fn texts(blocks: &[Block]) -> Vec<Vec<String>> {
    let first = blocks.iter().position(|b| b.cell.is_some()).unwrap();
    let range = table::range_at(blocks, first).unwrap();
    table::rows(blocks, range)
        .into_iter()
        .map(|r| blocks[r].iter().map(|b| b.text.clone()).collect())
        .collect()
}
fn caret(doc: &mut RichDocument, block: usize, offset: usize) {
    doc.set_selection(DocSelection::collapsed(DocPos::new(block, offset)));
}

#[test]
fn tab_goes_from_cell_to_cell_and_adds_a_row_after_the_last() {
    let mut doc = RichDocument::new();
    doc.insert_text("Above");
    assert_eq!(doc.go_to_cell(false), Ok(false), "Tab outside a table");
    doc.insert_table_sized(2, 2).unwrap();
    assert!(doc.in_table());
    assert_eq!(doc.selection.focus, DocPos::new(1, 0));
    for text in ["Name", "Count", "Paper", "12", "Pens"] {
        doc.insert_text(text);
        assert_eq!(doc.go_to_cell(false), Ok(true));
    }
    assert_eq!(
        texts(doc.blocks()),
        [["Name", "Count"], ["Paper", "12"], ["Pens", ""]]
    );
    assert_eq!(doc.blocks()[1].kind, BlockKind::TableHeader);
    assert_eq!(doc.blocks()[3].kind, BlockKind::TableRow);
    // Shift+Tab selects the cell before, and stays in the first one.
    doc.go_to_cell(true).unwrap();
    assert_eq!(doc.selection.anchor, DocPos::new(5, 0));
    assert_eq!(doc.selection.focus, DocPos::new(5, 4));
    for _ in 0..9 {
        doc.go_to_cell(true).unwrap();
    }
    assert_eq!(doc.selection.focus.block, 1);
    assert!(doc
        .to_plain_text()
        .starts_with("Above\nName | Count\nPaper | 12\nPens | "));
}

#[test]
fn rows_and_columns_are_added_and_removed_in_one_step_to_undo() {
    let mut doc = filled(&[&["A", "B"], &["1", "2"]]);
    caret(&mut doc, 2, 0);
    let before = doc.blocks().to_vec();
    assert_eq!(doc.insert_row(true), Ok(true));
    assert_eq!(texts(doc.blocks()), [["A", "B"], ["1", "2"], ["", ""]]);
    assert!(doc.undo());
    assert!(blocks::same(doc.blocks(), &before));

    caret(&mut doc, 2, 0);
    doc.insert_column(true).unwrap();
    assert_eq!(texts(doc.blocks()), [["A", "", "B"], ["1", "", "2"]]);
    assert_eq!(doc.blocks()[1].kind, BlockKind::TableHeader);
    assert_eq!(doc.selection.focus.block, 4, "the caret is in the new cell");
    doc.delete_column().unwrap();
    assert_eq!(texts(doc.blocks()), [["A", "B"], ["1", "2"]]);

    caret(&mut doc, 0, 0);
    doc.delete_row().unwrap();
    assert_eq!(texts(doc.blocks()), [["1", "2"]]);
    // The last row takes the table with it, and a paragraph is left to type in.
    doc.delete_row().unwrap();
    assert!(doc.blocks().iter().all(|b| b.cell.is_none()));
    assert!(!doc.blocks().is_empty());
    assert_eq!(doc.insert_row(true), Ok(false), "no table is left");
}

#[test]
fn a_column_is_aligned_and_resized_as_a_whole() {
    let mut doc = filled(&[&["A", "B"], &["1", "2"]]);
    caret(&mut doc, 3, 0);
    doc.align_column(TextAlign::Center).unwrap();
    let centered: Vec<bool> = doc.blocks()[..4]
        .iter()
        .map(|b| b.align == TextAlign::Center)
        .collect();
    assert_eq!(centered, [false, true, false, true]);
    let shares = |doc: &RichDocument| {
        let rows = table::rows(doc.blocks(), 0..4);
        table::percents(doc.blocks(), &rows)
    };
    assert_eq!(shares(&doc), None, "no width was chosen yet");
    doc.resize_column(true).unwrap();
    let wide = shares(&doc).unwrap();
    assert!(wide[1] > wide[0], "{wide:?}");
    for _ in 0..3 {
        doc.resize_column(false).unwrap();
    }
    let narrow = shares(&doc).unwrap();
    assert!(narrow[1] < narrow[0], "{narrow:?}");
}

#[test]
fn an_edit_never_merges_cells() {
    let mut doc = filled(&[&["Name", "Count"], &["Paper", "12"]]);
    caret(&mut doc, 1, 0);
    doc.backspace();
    assert_eq!(texts(doc.blocks()), [["Name", "Count"], ["Paper", "12"]]);
    assert_eq!(doc.selection.focus, DocPos::new(0, 4));
    doc.delete_forward();
    assert_eq!(texts(doc.blocks())[0], ["Name", "Count"]);
    // Enter is a new line of the same cell.
    caret(&mut doc, 2, 5);
    doc.insert_newline();
    doc.insert_text("A4");
    assert_eq!(texts(doc.blocks())[1], ["Paper\nA4", "12"]);
    doc.try_paste_plain("one\ntwo").unwrap();
    assert_eq!(texts(doc.blocks())[1], ["Paper\nA4one\ntwo", "12"]);
    // A selection over cells empties them.
    doc.set_selection(DocSelection {
        anchor: DocPos::new(0, 2),
        focus: DocPos::new(2, 3),
    });
    doc.delete_forward();
    assert_eq!(texts(doc.blocks())[0], ["Na", ""]);
    assert_eq!(texts(doc.blocks())[1][1], "12");
    assert_eq!(texts(doc.blocks())[1].len(), 2);
}

#[test]
fn cells_keep_their_formatting_when_sent_and_when_stored() {
    let mut doc = filled(&[&["Name", "العدد"], &["Paper<ink>&", "12"]]);
    doc.set_selection(DocSelection {
        anchor: DocPos::new(2, 0),
        focus: DocPos::new(2, 5),
    });
    doc.toggle_bold();
    doc.set_color(Some(0x1155cc));
    caret(&mut doc, 3, 0);
    doc.align_column(TextAlign::Center).unwrap();
    doc.resize_column(true).unwrap();
    caret(&mut doc, 2, 5);
    doc.insert_newline();

    let html = doc.to_html().unwrap();
    for part in [
        "<table",
        "<tr>",
        "</th>",
        "</td>",
        "text-align:center",
        "%",
        "&lt;ink&gt;",
        "<br>",
        "border:1px solid #dddddd",
    ] {
        assert!(html.contains(part), "{part}: {html}");
    }
    assert!(!html.contains(" | "), "{html}");
    // What is sent is already clean, and reads back as the same cells.
    let safe = crate::provider::mime::outgoing(&html);
    let back = parse_sanitized_html(&safe);
    assert_eq!(texts(&back), texts(doc.blocks()));
    for (was, is) in doc.blocks()[..4].iter().zip(&back) {
        assert_eq!(was.kind, is.kind);
        assert_eq!(was.align, is.align);
    }
    let name = back[2].style_at(1);
    assert!(name.bold);
    assert_eq!(name.color, Some(0x1155cc));
    assert!(!back[2].style_at(8).bold);

    let mut draft = json!({});
    doc.save_to_draft(&mut draft);
    let reopened = RichDocument::try_open_from_draft("", &draft).unwrap();
    assert!(blocks::same(reopened.blocks(), doc.blocks()));
}

#[test]
fn a_draft_with_rows_kept_as_text_opens_as_cells() {
    let row = |kind, text: &str| Block {
        kind,
        text: text.into(),
        ..Default::default()
    };
    let opened = table::normalize(vec![
        row(BlockKind::Paragraph, "a | b"),
        row(BlockKind::TableHeader, "Name | Count | Note"),
        row(BlockKind::TableRow, "Paper | 12"),
        row(BlockKind::Paragraph, "below"),
    ]);
    assert_eq!(opened[0].text, "a | b", "a bar in a paragraph is text");
    assert_eq!(
        texts(&opened),
        [["Name", "Count", "Note"], ["Paper", "12", ""]]
    );
    assert!(opened[1].cell.is_some_and(|c| c.table_start && c.row_start));
    assert_eq!(opened.last().unwrap().text, "below");
    assert!(opened.last().unwrap().cell.is_none());
    // Doing it again changes nothing.
    let again = table::normalize(opened.clone());
    assert!(blocks::same(&again, &opened));
}

#[test]
fn cells_copied_in_excel_keep_their_look() {
    let raw = "Version:1.0\r\nStartHTML:0000000100\r\nEndHTML:0000000900\r\n\
        <html xmlns:x=\"urn:schemas-microsoft-com:office:excel\"><head><style><!--\r\n\
        td {padding:0px; color:black;}\r\n\
        .xl65 {font-weight:700; background:#FFFF00; text-align:right;}\r\n\
        --></style></head><body><table border=0 width=192>\r\n<!--StartFragment-->\r\n\
        <tr height=20><td height=20 class=xl65 width=64 style='width:48pt'>Total</td>\
        <td width=128 style='width:96pt'>Count</td></tr>\r\n\
        <tr height=20><td colspan=2>Both</td></tr>\r\n\
        <!--EndFragment-->\r\n</table></body></html>";
    let mut doc = RichDocument::new();
    assert_eq!(doc.try_paste_external_html(raw), Ok(true));
    assert_eq!(texts(doc.blocks()), [["Total", "Count"], ["Both", ""]]);
    let total = &doc.blocks()[0];
    assert!(total.style_at(1).bold);
    assert_eq!(total.align, TextAlign::Right);
    assert_eq!(total.cell.unwrap().fill, Some(0xffff00));
    assert_eq!(total.style_at(1).highlight, None, "a fill is no highlight");
    let wide = |i: usize| doc.blocks()[i].cell.unwrap().width.unwrap();
    assert!(wide(1) > wide(0));
    assert!(!doc.to_plain_text().contains("xl65"));
}

#[test]
fn a_word_table_keeps_paragraphs_merged_cells_and_nested_text() {
    let raw = "<html><body><!--StartFragment--><p class=MsoNormal>Before</p>\
        <table class=MsoTableGrid border=1><tr>\
        <td rowspan=2 valign=top><p class=MsoNormal><b>Name</b><o:p></o:p></p><p class=MsoNormal>second line</p></td>\
        <td><p class=MsoNormal>B</p></td></tr>\
        <tr><td><table><tr><td>in</td><td>side</td></tr></table></td></tr></table>\
        <p class=MsoNormal>After</p><!--EndFragment--></body></html>";
    let found = html::try_parse_sanitized_external_html(raw).unwrap();
    let rows = texts(&found);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], ["Name\nsecond line", "B"]);
    // The place the tall cell covers stays, so the columns still line up.
    assert_eq!(rows[1][0], "");
    assert!(rows[1][1].contains("in") && rows[1][1].contains("side"));
    let first = found.iter().find(|b| b.cell.is_some()).unwrap();
    assert!(first.style_at(1).bold && !first.style_at(6).bold);
    assert_eq!(found.first().unwrap().text, "Before");
    assert_eq!(found.last().unwrap().text, "After");
}

#[test]
fn a_pasted_table_brings_nothing_that_runs_or_hides() {
    let raw = "<table onclick=\"x()\"><tr><td style=\"position:fixed;width:99999px;background:url(https://t.test/x)\">\
        <a href=\"javascript:alert(1)\">go</a><script>alert(1)</script></td></tr></table>";
    let mut doc = RichDocument::new();
    doc.try_paste_external_html(raw).unwrap();
    let html = doc.to_html().unwrap();
    for bad in ["javascript", "alert", "onclick", "position", "url("] {
        assert!(!html.contains(bad), "{bad}: {html}");
    }
    assert!(html.contains("go"));
}

#[test]
fn a_table_pasted_in_a_cell_stays_in_that_cell() {
    let mut doc = filled(&[&["A", "B"], &["1", "2"]]);
    caret(&mut doc, 2, 1);
    doc.try_paste_external_html("<table><tr><td>x</td><td>y</td></tr><tr><td>z</td></tr></table>")
        .unwrap();
    let rows = texts(doc.blocks());
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1][1], "2");
    assert!(rows[1][0].starts_with("1x y\nz"), "{rows:?}");
}

#[test]
fn columns_are_drawn_from_the_side_the_text_starts_on() {
    let mut doc = filled(&[&["A", "B"], &["1", "2"]]);
    caret(&mut doc, 1, 0);
    doc.resize_column(true).unwrap();
    let frames = table::frames(doc.blocks(), 400.0, false);
    let at = |i: usize| frames[i].clone().unwrap();
    assert_eq!(at(0).x, 0.0);
    assert!((at(1).x - at(0).w).abs() < 0.01);
    assert!((at(0).w + at(1).w - 400.0).abs() < 0.01);
    assert!(at(1).w > at(0).w);
    assert_eq!(
        (at(2).row, at(2).last_row, at(0).last_row),
        (2..4, true, false)
    );
    assert!(frames[4].is_none(), "the paragraph below has no cell");

    let doc = filled(&[&["الاسم", "العدد"]]);
    let frames = table::frames(doc.blocks(), 400.0, false);
    let at = |i: usize| frames[i].clone().unwrap();
    assert!(at(0).x > at(1).x, "the first column is on the right");
    assert_eq!(at(1).x, 0.0);
}

#[test]
fn a_table_that_does_not_fit_changes_nothing() {
    let mut doc = RichDocument::new();
    let mut fitted = 0;
    // Each is as large as a table gets, so the third one is past the limit.
    while doc.insert_table_sized(500, 500).is_ok() {
        fitted += 1;
        assert!(doc.blocks().len() <= MAX_BLOCKS);
        assert!(fitted < 10, "no limit was reached");
        let last = doc.blocks().len() - 1;
        caret(&mut doc, last, 0);
    }
    assert!(fitted > 0);
    let kept = doc.blocks().len();
    assert!(doc.insert_table_sized(500, 500).is_err());
    assert_eq!(doc.blocks().len(), kept);
    assert_eq!(table::MAX_SIDE * table::MAX_SIDE * fitted, {
        doc.blocks().iter().filter(|b| b.cell.is_some()).count()
    });
    assert_eq!(
        TableCell::default(),
        table::empty_cell(BlockKind::TableRow).cell.unwrap()
    );
}

/// What is sent, read back as the message of a reply or a draft.
fn sent_and_read(blocks: &[Block]) -> Vec<Block> {
    let html = RichDocument::from_blocks(blocks.to_vec())
        .to_html()
        .unwrap();
    parse_sanitized_html(&crate::provider::mime::outgoing(&html))
}
fn cells(blocks: &[Block]) -> Vec<TableCell> {
    blocks.iter().filter_map(|b| b.cell).collect()
}

#[test]
fn a_table_keeps_the_side_it_starts_on_whatever_its_first_cell_says() {
    for table in [
        "<table dir=rtl>",
        "<table style='direction:rtl;mso-table-dir:\"bidi\"'>",
    ] {
        let raw = format!(
            "{table}<tr><td dir=ltr>SKU</td><td>الاسم</td></tr><tr><td>7</td><td>ورق</td></tr></table>"
        );
        let mut doc = RichDocument::new();
        doc.try_paste_external_html(&raw).unwrap();
        assert!(cells(doc.blocks()).iter().all(|c| c.dir == BlockDir::Rtl));
        assert_eq!(doc.blocks()[0].dir, BlockDir::Ltr);
        let html = doc.to_html().unwrap();
        assert!(html.contains("<table dir=\"rtl\""), "{html}");
        let frames = table::frames(doc.blocks(), 400.0, false);
        let at = |i: usize| frames[i].clone().unwrap().x;
        assert!(at(0) > at(1), "the first column is on the right");
        let back = sent_and_read(doc.blocks());
        assert_eq!(cells(&back), cells(doc.blocks()));
        assert_eq!(back[0].dir, BlockDir::Ltr);

        // Changing the table does not turn it round.
        caret(&mut doc, 0, 0);
        doc.insert_column(false).unwrap();
        doc.insert_row(true).unwrap();
        assert!(cells(doc.blocks()).iter().all(|c| c.dir == BlockDir::Rtl));
        let mut draft = json!({});
        doc.save_to_draft(&mut draft);
        let reopened = RichDocument::try_open_from_draft("", &draft).unwrap();
        assert!(blocks::same(reopened.blocks(), doc.blocks()));
    }
    let raw = "<table dir=ltr><tr><td>الاسم</td><td>B</td></tr></table>";
    let found = html::try_parse_sanitized_external_html(raw).unwrap();
    let frames = table::frames(&found, 400.0, true);
    assert_eq!(frames[0].clone().unwrap().x, 0.0);
}

#[test]
fn a_table_without_lines_stays_without_them() {
    let bare = |raw: &str| -> Vec<bool> {
        let found = html::try_parse_sanitized_external_html(raw).unwrap();
        let back = sent_and_read(&found);
        assert_eq!(cells(&back), cells(&found), "{raw}");
        cells(&found).iter().map(|c| c.borderless).collect()
    };
    assert_eq!(
        bare("<table border=0><tr><td>a</td><td colspan=2>b</td></tr></table>"),
        [true; 3]
    );
    // Word says `none` on the table and draws the lines of its cells.
    assert_eq!(
        bare(
            "<table class=MsoTableGrid border=1 style='border-collapse:collapse;border:none'><tr>\
            <td style='border:solid windowtext 1.0pt;border-left:none'>a</td>\
            <td style='border:none'>b</td><td>c</td></tr></table>"
        ),
        [false, true, false]
    );
    // Excel says 0 on the table, before the part that is copied.
    assert_eq!(
        bare("<html><head><style>.xl65 {border-top:.5pt solid windowtext;border-left:none;}</style></head>\
            <body><table border=0 dir=LTR><!--StartFragment--><tr><td class=xl65>a</td><td>b</td></tr>\
            <!--EndFragment--></table></body></html>"),
        [false, true]
    );
    assert_eq!(bare("<table><tr><td>a</td></tr></table>"), [false]);

    let mut doc = RichDocument::new();
    doc.try_paste_external_html("<table border=0><tr><td>a</td></tr></table>")
        .unwrap();
    caret(&mut doc, 0, 0);
    doc.insert_row(true).unwrap();
    let html = doc.to_html().unwrap();
    assert_eq!(html.matches("border:none").count(), 2, "{html}");
    assert!(!html.contains("solid"), "{html}");
}
