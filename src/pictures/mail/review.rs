use super::*;
use crate::provider::mime::picture_html;
use slint::Model;

fn blocks(html: &str) -> Vec<Block> {
    layout(&picture_html(html)).unwrap()
}
#[test]
fn review_full_width_tables() {
    for name in ["05-receipt", "10-columns"] {
        let html =
            std::fs::read_to_string(format!("docs/design/rendering/fixtures/{name}.html")).unwrap();
        let output = rows(blocks(&html));
        let data: Vec<_> = output
            .iter()
            .filter(|row| row.cells.row_count() > 1)
            .map(|row| (row.compact, row.cells.row_data(0).unwrap().share))
            .collect();
        assert!(
            data.iter().all(|p| !p.0 && p.1 == data[0].1),
            "{name}: {data:?}"
        );
    }
}
#[test]
fn review_inline_descendants() {
    let b = blocks(
        r#"<div style="border:1px solid #ccc;padding:12px"><p>Hello <a href="https://example.test">world</a> and <span>friends</span>.</p></div>"#,
    );
    assert_eq!(b.len(), 1);
}
#[test]
fn review_nested_button() {
    let b = blocks(
        r#"<a href="https://example.test" style="display:inline-block;padding:10px 20px;border:2px solid #0649b1">Unlock <b>now</b></a>"#,
    );
    assert_eq!(b.len(), 1);
    assert!(b[0].style.button);
}
#[test]
fn review_opaque_child() {
    let b = blocks(
        r##"<table style="background-image:url(cid:outer);background-repeat:no-repeat;border-radius:9px"><tr><td bgcolor="#eee">Solid</td></tr></table>"##,
    );
    let s = b.last().unwrap().style;
    assert_eq!((s.backdrop, s.repeat, s.radius), (0, 0, 0));
}
#[test]
fn review_row_geometry() {
    for last in [
        r#"<div style="max-width:180px">Sidebar</div>"#,
        r#"<div align="right"><a href="https://example.test" style="display:inline-block">Go</a></div>"#,
    ] {
        let html = format!(
            r#"<table align="center" width="600"><tr><td width="60%">Main article</td><td width="40%">{last}</td></tr></table>"#
        );
        let r = rows(blocks(&html));
        assert_eq!((r[0].column, r[0].placement, r[0].compact), (600, 1, false));
    }
}
#[test]
fn review_text_and_table_alignment() {
    let r = rows(blocks(
        r#"<table align="center" width="600"><tr><td>Left body</td></tr><tr><td style="text-align:right"><div>$24.00</div></td></tr></table>"#,
    ));
    assert_eq!(
        (
            r[0].cells.row_data(0).unwrap().align,
            r[0].placement,
            r[1].placement
        ),
        (0, 1, 1)
    );
}
#[test]
fn review_inherited_paper() {
    let b = blocks(
        r##"<table bgcolor="#784120"><tr><td background="https://example.test/bg">Hi</td></tr></table>"##,
    );
    assert_eq!(b.last().unwrap().style.bg, Some(0x784120));
}
#[test]
fn review_important_cascade() {
    for suffix in ["!important", "!IMPORTANT", "! important"] {
        let html=format!("<style>.desktop{{display:none}}@media (min-width:600px){{.desktop{{display:block{suffix}}}}}.hidden{{display:none{suffix}}}</style><table><tr><td><p class='desktop' style='display:none'>Desktop</p><p class='hidden' style='display:block'>Hidden</p>End</td></tr></table>");
        let b = blocks(&html);
        assert_eq!(
            b.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
            ["Desktop", "End"],
            "{suffix}"
        );
    }
}
#[test]
fn review_list_weight() {
    let b = blocks(r#"<div style="font-weight:700"><ul><li>Buy milk</li></ul></div>"#);
    assert_eq!(b[0].text, "- **Buy milk**");
}
#[test]
fn review_uppercase_cid() {
    let b =
        blocks(r#"<table style="background-image:url(CID:panel)"><tr><td>Title</td></tr></table>"#);
    assert_eq!(b[0].src, "CID:panel");
    assert!(super::super::references(&picture_html(
        r#"<div style="background-image:url(CID:panel)">Text</div>"#
    ))
    .contains("panel"));
    assert!(super::super::references(&picture_html(
        r#"<style>td{background-image:url(CID:panel)}</style><table><tr><td>Text</td></tr></table>"#
    ))
    .contains("panel"));
}
#[test]
fn review_limit_amplification() {
    let html = format!(
        "<style>span{{{}}}</style>{}<img src='cid:kept'>",
        "color:#111111;".repeat(27),
        "<span>x</span>".repeat(1400)
    );
    let copy = picture_html(&html);
    assert!(layout(&copy).unwrap().iter().any(|b| b.src == "cid:kept"));
    assert!(
        copy.contains("cid:kept") && copy.len() < 2 * html.len(),
        "reader copy {} for {} input bytes",
        copy.len(),
        html.len()
    );
}
#[test]
fn review_quoted_parenthesis() {
    let b = blocks(
        r#"<table><tr><td><div style="font-family:'Foo (Bar';display:none">Hidden</div>Visible</td></tr></table>"#,
    );
    assert_eq!(
        b.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
        ["Visible"]
    );
}

#[test]
fn review_partial_weight_and_link_target() {
    let b = blocks(r#"<div style="font-weight:700"><b>Hello</b> world</div>"#);
    assert_eq!(b[0].text, "**Hello world**");
    let b = blocks(
        r#"<div style="font-weight:700">Visit <a href="https://example.test/x**y">here</a></div>"#,
    );
    assert!(b[0].text.contains("x**y"));
}

#[test]
fn review_rule_budget_includes_exact_limit() {
    let style = format!(
        "{}font-family:{}",
        "color:#111111;".repeat(23),
        "X".repeat(50)
    );
    assert_eq!(style.len(), 384);
    let rules = classes(&format!("<style>.full{{{style}}}</style>"));
    assert_eq!(rules["full"].len(), 384);
}

// Force retention of the reader copy even when only margins are present.
fn edge_blocks(html: &str) -> Vec<Block> {
    let mut b = blocks(&format!("{html}<img src='cid:end'>"));
    assert_eq!(b.pop().unwrap().src, "cid:end");
    b
}

#[test]
fn rereview_edges() {
    let b = edge_blocks(r#"<div style="margin-bottom:24px"><p>A</p><p>B</p></div>"#);
    assert_eq!(b.iter().map(|b| b.style.after).collect::<Vec<_>>(), [0, 24]);
}

#[test]
fn rereview_padding() {
    let b =
        blocks(r#"<table><tr><td style="padding-top:20px"><p>One</p><p>Two</p></td></tr></table>"#);
    assert_eq!(b.iter().map(|b| b.style.before).collect::<Vec<_>>(), [0, 0]);
    let r = rows(b);
    let line = r[0].lines.row_data(0).unwrap();
    assert_eq!(line.cells.row_data(0).unwrap().pad_y, 20);
    assert_eq!(r[0].inset_y, 0, "unframed inset");
}

#[test]
fn rereview_order() {
    let b = edge_blocks(
        r#"<div style="padding-top:10px;margin-top:5px">A</div><div style="margin-top:5px;padding-top:10px">B</div><div style="padding-top:30px"><div style="padding-top:30px">C</div></div>"#,
    );
    assert_eq!(
        b.iter()
            .map(|b| (b.style.before, b.style.vertical))
            .collect::<Vec<_>>(),
        [(5, 10), (5, 10), (0, 60)]
    );
}

#[test]
fn rereview_margin_reset() {
    let b = edge_blocks(
        r#"<style>.m{margin:20px}</style><p class="m" style="margin:0">x</p><p class="m" style="margin:0 auto">y</p>"#,
    );
    assert_eq!(b.iter().map(|b| b.style.before).collect::<Vec<_>>(), [0, 0]);
}

#[test]
fn rereview_nested_spacer() {
    let b = blocks(
        r#"<table><tr><td height="300" background="cid:bg"><table><tr><td>Title</td></tr></table></td></tr></table>"#,
    );
    assert_eq!(b.iter().filter(|b| b.style.spacer).count(), 0);
    assert_eq!(rows(b)[0].cells.row_data(0).unwrap().cell_height, 300);
}

#[test]
fn rereview_nested_backdrop() {
    let b = blocks(
        r#"<table><tr><td background="cid:bg"><table><tr><td>T</td></tr><tr><td>S</td></tr></table></td></tr></table>"#,
    );
    assert_eq!(rows(b).len(), 1);
    let b = blocks(r#"<table><tr><td background="cid:bg" height="20"></td></tr></table>"#);
    assert_eq!(b.last().unwrap().style.backdrop, 0);
}

#[test]
fn rereview_gutter_budget() {
    let html = format!(
        "<table>{}</table>",
        r#"<tr><td>A</td><td width="20">&nbsp;</td><td>B</td></tr>"#.repeat(100)
    );
    let b = layout(&picture_html(&html)).expect("100 gutter rows fell back to plain text");
    assert_eq!(rows(b).len(), 100);
}

#[test]
fn rereview_icon_row() {
    let html = format!(
        "<table><tr>{}</tr></table>",
        ["<td>icon</td>"; 7].join("<td width='10'></td>")
    );
    let r = rows(blocks(&html));
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].cells.row_count(), 13);
}

#[test]
fn rereview_columns() {
    let r = rows(blocks(
        r#"<table width="100%"><tr><td width="70%"><h2>Title</h2><p>Intro</p></td><td>Side</td></tr></table>"#,
    ));
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].cells.row_count(), 2);
    assert_eq!(r[0].cells.row_data(0).unwrap().share, 0.7);
}

#[test]
fn rereview_class_order() {
    let b = blocks(
        r#"<style>.b{color:red}.a{color:blue}p{color:white}.b{font-size:20px}</style><p class="a b">A</p><p class="b a">B</p>"#,
    );
    assert_eq!(
        b.iter()
            .map(|b| (b.style.fg, b.font_px))
            .collect::<Vec<_>>(),
        [(Some(0xff), 20); 2]
    );
}

#[test]
fn rereview_rule_order_hex() {
    let b = blocks(
        r#"<style>.b{color:#f00}.a{color:#00f}.b{font-size:20px}</style><p class="a b">A</p><p class="b a">B</p>"#,
    );
    assert_eq!(
        b.iter().map(|b| b.style.fg).collect::<Vec<_>>(),
        [Some(255); 2]
    );
}

#[test]
fn neon_placement() {
    let data = [
        r#"<table align="center" width="600"><tr><td><table width="100%"><tr><td>Hello</td></tr></table></td></tr></table>"#,
        r#"<div style="max-width:600px;margin:0 auto"><table width="100%"><tr><td>Hello</td></tr></table></div>"#,
        r#"<table width="400" style="text-align:right"><tr><td>Price</td></tr></table>"#,
    ];
    assert_eq!(
        data.map(|html| {
            let r = rows(blocks(html));
            (r[0].column, r[0].placement)
        }),
        [(600, 1), (600, 1), (400, 0)]
    );
}

#[test]
fn neon_hidden_only() {
    let b = blocks(
        r##"<table><tr><td width="600" height="60" bgcolor="#ff0000" style="padding:20px"><div style="display:none">Mobile</div></td></tr><tr><td>Desktop</td></tr></table>"##,
    );
    assert_eq!(
        b.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
        ["", "Desktop"]
    );
    let s = b[0].style;
    assert!(s.spacer && s.cell_width == 600 && s.cell_height == 60 && s.bg == Some(0xff0000));
    let b = blocks(
        r##"<table><tr><td bgcolor="#ff0000" style="padding:20px"><div style="display:none">Mobile</div></td></tr><tr><td>Desktop</td></tr></table>"##,
    );
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].label, "Desktop");
}

#[test]
fn neon_insets() {
    let b = blocks(
        r#"<style>.box{padding-top:20px}</style><table><tr><td class="box" style="padding-top:8px">Top</td></tr>
    <tr><td style="padding:24px 32px"><img src="cid:logo"><a href="https://example.test" style="display:inline-block;padding:4px 8px">Go</a></td></tr></table>"#,
    );
    assert_eq!(
        b.iter()
            .map(|b| (b.style.before, b.style.vertical, b.style.horizontal))
            .collect::<Vec<_>>(),
        [(0, 8, 0), (0, 0, 0), (0, 4, 8)]
    );
}

#[test]
fn neon_width_cascade() {
    let b = blocks(
        r#"<style>.desktop{width:0}@media(min-width:600px){.desktop{width:600px !important}}</style><table class="desktop"><tr><td>A</td></tr></table><table width="0" style="width:600px"><tr><td>B</td></tr></table><table><tr><td>End</td></tr></table>"#,
    );
    assert_eq!(
        b.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
        ["A", "B", "End"]
    );
}

#[test]
fn neon_declaration_recovery() {
    let b = blocks(
        r#"<table><tr><td><div style="width:calc(100px;display:none">Paren</div><div style="font-family:'Foo;display:none">Quote</div>End</td></tr></table>"#,
    );
    assert_eq!(
        b.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
        ["End"]
    );
}

#[test]
fn neon_picture_cascade() {
    let b = blocks(
        r#"<style>.panel{background-image:url(cid:mobile)}@media(min-width:600px){.panel{background-image:url(cid:desktop)}}.hero{background-image:url(cid:important)!important}</style>
    <div class="panel">A</div><div class="hero" style="background-image:url(cid:inline)">B</div>"#,
    );
    assert_eq!(
        b.iter()
            .filter(|b| b.style.is_backdrop)
            .map(|b| b.src.as_str())
            .collect::<Vec<_>>(),
        ["cid:desktop", "cid:important"]
    );
}

#[test]
fn neon_row_direction() {
    let r = rows(blocks(
        r#"<div style="text-align:left"><table dir="rtl" width="400"><tr><td dir="ltr">SKU</td><td>Arabic</td></tr></table></div><div dir="rtl"><a href="https://example.test" style="display:inline-block">Go</a></div>"#,
    ));
    assert_eq!(
        (
            r[0].cells.row_data(0).unwrap().label.to_string(),
            r[0].placement,
            r[1].placement
        ),
        ("Arabic".to_string(), 2, 2)
    );
}

#[test]
fn neon_repeat_override() {
    let b = blocks(
        r#"<table style="background:url(cid:outer) no-repeat"><tr><td style="background:url(cid:inner) repeat">Body</td></tr></table>"#,
    );
    assert_eq!(b.last().unwrap().style.repeat, 0);
}

#[test]
fn third_button_placement() {
    let results=["ltr","rtl"].map(|dir|{
        let r=rows(blocks(&format!(r#"<table dir="{dir}" align="center" width="600"><tr><td><a href="https://example.test" style="display:inline-block;background:#0050e0;padding:8px">Go</a></td></tr></table>"#)));
        (r[0].column,r[0].placement,r[0].lines.row_data(0).unwrap().placement)
    });
    assert_eq!(results, [(600, 1, 0), (600, 1, 2)]);
}

#[test]
fn third_wrapper_edges() {
    let r = rows(blocks(
        r##"<div style="padding:20px;margin:10px"><table width="100%"><tr><td bgcolor="#ff0000">A</td><td bgcolor="#0000ff">B</td></tr></table></div>"##,
    ));
    let line = r[0].lines.row_data(0).unwrap();
    let a = line.cells.row_data(0).unwrap();
    let b = line.cells.row_data(1).unwrap();
    assert_eq!(
        (a.pad_right, b.pad_x, a.right, b.left, a.pad_y, b.pad_y),
        (0, 0, 0, 0, 20, 20)
    );
    assert_eq!((a.pad_x, b.pad_right, a.left, b.right), (20, 20, 10, 10));
}

#[test]
fn third_frame_layers() {
    let r = rows(blocks(
        r#"<table><tr><td height="300" background="cid:a"><table><tr><td background="cid:b" height="120" style="padding:30px"><table><tr><td>T</td></tr></table></td></tr></table></td></tr></table>"#,
    ));
    let inner = r[0].lines.row_data(0).unwrap().cells.row_data(0).unwrap();
    assert_eq!(
        (
            r[0].cells.row_data(0).unwrap().cell_height,
            inner.cell_height,
            inner.pad_y
        ),
        (300, 120, 30)
    );
}

#[test]
fn third_collapse() {
    let r = rows(edge_blocks(
        r#"<div style="margin-bottom:20px">A</div><div style="margin-top:20px">B</div>"#,
    ));
    let gap =
        r[0].cells.row_data(0).unwrap().after + r[1].cells.row_data(0).unwrap().before + r[1].gap;
    assert_eq!(gap, 20);
}

#[test]
fn third_spacer_limit() {
    let html = format!(
        "<table>{}<tr><td>End</td></tr></table>",
        "<tr><td height='2'></td></tr>".repeat(520)
    );
    let b = layout(&picture_html(&html)).expect("excess spacers discarded the layout");
    assert_eq!(b.len(), 513);
    assert_eq!(b.last().unwrap().label, "End");
}

#[test]
fn third_frame_sibling() {
    let r = rows(blocks(
        r#"<table width="100%"><tr><td width="50%" height="200" background="cid:bg"><table><tr><td>Feature</td></tr></table></td><td>Text</td></tr></table>"#,
    ));
    assert_eq!(r.len(), 1);
    let line = r[0].lines.row_data(0).unwrap();
    assert_eq!(line.cells.row_count(), 2);
    let first = line.cells.row_data(0).unwrap();
    assert_eq!((first.share, first.cell_height), (0.5, 200));
    assert_eq!(line.cells.row_data(1).unwrap().label, "Text");
}
