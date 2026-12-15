use super::*;

fn line(html: &str) -> crate::MailLine {
    rows(blocks(html))[0].lines.row_data(0).unwrap()
}

#[test]
fn paired_cards() {
    let card = |label: &str| {
        format!(
            r#"<td width="50%"><table><tr><td style="background:#fff;padding:16px"><p>Card {label}</p><table><tr><td style="background:#0050e0;padding:8px"><a href="https://example.test">Go {label}</a></td></tr></table></td></tr></table></td>"#
        )
    };
    let r = rows(blocks(&format!(
        r#"<table width="600"><tr><td style="padding:20px;background:#eee"><p>Head</p><table width="100%"><tr>{}{}</tr></table></td></tr></table>"#,
        card("A"),
        card("B")
    )));
    let counts = r
        .iter()
        .flat_map(|b| b.lines.iter().map(|l| l.cells.row_count()))
        .collect::<Vec<_>>();
    assert_eq!(counts, [1, 2]);
}

fn feature() -> &'static str {
    r##"<table width="600"><tr><td width="50%" height="200" bgcolor="#143a33"><table width="100%"><tr><td bgcolor="#fef3db" style="border-radius:8px;padding:12px"><table width="100%"><tr><td>Feature</td></tr></table></td></tr></table></td><td width="50%" bgcolor="#cceadb">Sibling</td></tr></table>"##
}

#[test]
fn column_never_becomes_band() {
    let r = rows(blocks(feature()));
    assert_eq!(
        (
            r[0].framed,
            r[0].inset_x,
            r[0].lines.row_data(0).unwrap().cells.row_count()
        ),
        (false, 0, 2)
    );
}

#[test]
fn column_inside_band() {
    let r = rows(blocks(&format!(
        r##"<table><tr><td height="300" bgcolor="#142d54">{}</td></tr></table>"##,
        feature()
    )));
    assert_eq!(
        (
            r.len(),
            r[0].lines.row_count(),
            r[0].lines.row_data(0).unwrap().cells.row_count()
        ),
        (1, 1, 2)
    );
}

#[test]
fn innermost_paper() {
    let l = line(
        r##"<table width="600"><tr><td height="300" bgcolor="#fff"><table width="100%"><tr><td width="50%" bgcolor="#142d54" style="padding:24px"><table><tr><td bgcolor="#fff">White</td></tr></table></td><td>Other</td></tr></table></td></tr></table>"##,
    );
    let run = l.parts.row_data(0).unwrap().runs.row_data(0).unwrap();
    assert_eq!(run.background, paint(Some(0xffffff)));
}

#[test]
fn band_border() {
    let r = rows(blocks(
        r##"<table width="520" align="center"><tr><td bgcolor="#0050e0" style="border:2px solid #002a73;border-radius:14px;padding:24px"><table width="100%"><tr><td>Row 1</td></tr><tr><td>Row 2</td></tr></table></td></tr></table>"##,
    ));
    assert_eq!(r[0].radius, 14);
    assert_eq!((r[0].border, r[0].stroke), (2, paint(Some(0x002a73))));
}

#[test]
fn painted_wrapper() {
    let values=[r##"<table width="100%"><tr><td bgcolor="#fef3db">Card</td></tr></table>"##,r#"<div style="background:#fef3db;padding:8px">Card</div>"#].map(|content|{
        let r=rows(blocks(&format!(r##"<table width="600" align="center"><tr><td bgcolor="#142d54" style="padding:24px">{content}</td></tr></table>"##)));
        (r[0].framed,r[0].paper,r[0].inset_x)
    });
    assert_eq!(values, [(true, paint(Some(0x142d54)), 24); 2]);
}

#[test]
fn direction_switch() {
    let places=[("ltr","rtl"),("rtl","ltr")].map(|(a,b)|rows(blocks(&format!(r#"<div dir="{a}" style="max-width:600px;margin:0 auto"><table dir="{b}" width="600"><tr><td>Text</td></tr></table></div>"#)))[0].placement);
    assert_eq!(places, [1, 1]);
}

#[test]
fn button_insets() {
    let button = |padding: &str| {
        format!(
            r#"<a href="https://x.test" style="display:inline-block;background:#000;color:white;padding:{padding}">Shop</a>"#
        )
    };
    let cases = [
        format!(
            r#"<div style="padding:24px;text-align:center">{}</div>"#,
            button("12px 24px")
        ),
        format!(
            r#"<table><tr><td style="padding:20px"><p>{}</p></td></tr></table>"#,
            button("8px")
        ),
        format!(
            r#"<table><tr><td style="padding:24px 32px;background:#f4e6c9"><div>{}</div></td></tr></table>"#,
            button("4px 8px")
        ),
    ];
    let data = cases.map(|h| {
        let l = line(&h);
        let parent = l.cells.row_data(0).unwrap();
        let c = l
            .parts
            .row_data(0)
            .unwrap()
            .runs
            .row_data(0)
            .unwrap_or(parent.clone());
        (c.pad_y, c.pad_x, parent.pad_y, parent.pad_x)
    });
    assert_eq!(data, [(12, 24, 24, 24), (8, 8, 20, 20), (4, 8, 24, 32)]);
}

#[test]
fn button_placement() {
    let l = line(
        r#"<table align="center" width="600"><tr><td align="left"><a href="https://example.test" style="display:inline-block;text-align:center;padding:8px">Go</a></td></tr></table>"#,
    );
    assert_eq!(l.placement, 0);
}

#[test]
fn survivor_paper() {
    let html = picture_html(
        r#"<table><tr><td style="padding:24px 32px;background:#ddeeff;border-radius:14px" background="cid:bg"><p style="background:#ffffff">Hello</p><img src="https://example.test/pixel" width="1" height="1"></td></tr></table>"#,
    );
    let mut layout = super::super::super::layout(&html).unwrap();
    let interim = layout.interim().unwrap();
    for b in &mut layout.blocks {
        if !b.src.is_empty() {
            resolve_fixture(b);
        }
    }
    let [a, b] = [interim, layout.blocks].map(|v| {
        let l = rows(v)[0].lines.row_data(0).unwrap();
        let h = l.cells.row_data(0).unwrap();
        (
            (
                h.background,
                h.pad_y,
                h.pad_x,
                h.radius,
                l.parts.row_data(0).unwrap().runs.row_count(),
            ),
            h.backdrop.size().width,
        )
    });
    assert_eq!(a.0, (paint(Some(0xddeeff)), 24, 32, 14, 1));
    assert_eq!(b.0, a.0);
    assert_eq!(b.1, 48);
}

#[test]
fn frame_margins() {
    let a = rows(blocks(
        r#"<p>Intro</p><div style="margin-top:40px"><table><tr><td style="padding:10px;background:#eee"><table><tr><td>A</td></tr></table><p>B</p></td></tr></table></div>"#,
    ));
    let b = rows(blocks(
        r##"<div style="margin:20px"><table width="520"><tr><td height="150" bgcolor="#784120"><table width="100%"><tr><td>Hello</td></tr></table></td></tr></table></div>"##,
    ));
    assert_eq!((a[1].gap, b[0].gap), (40, 20));
}

#[test]
fn column_margins() {
    let data=[r#"<div style="margin-top:30px"><table><tr><td style="background:#eee;padding:10px"><p>A</p><p>B</p></td></tr></table></div>"#,r##"<div style="padding:20px;margin:10px"><table width="100%"><tr><td bgcolor="#ff0000"><h2>One</h2><p>Two</p></td><td bgcolor="#0000ff">B</td></tr></table></div>"##].map(|h|{
        let l=line(h);
        let c=l.cells.row_data(0).unwrap();
        let run=l.parts.row_data(0).unwrap().runs.row_data(0).unwrap();
        (c.before,c.left,run.before,run.left)
    });
    assert_eq!(data, [(30, 0, 0, 0), (10, 10, 0, 0)]);
}

#[test]
fn parent_margins() {
    let b = rows(blocks(
        r#"<div style="margin-top:20px;margin-bottom:20px"><p style="margin-top:20px;margin-bottom:20px">A</p></div><img src="cid:end">"#,
    ));
    let head = b[0].lines.row_data(0).unwrap().cells.row_data(0).unwrap();
    assert_eq!((head.before, head.after), (20, 20));
}

#[test]
fn filtered_margins() {
    let gaps=[r#"<p style="margin:0 0 40px">A</p><img src="https://x.test/a.png" style="margin:50px 0"><p style="margin:0">B</p>"#,r#"<div style="margin-bottom:20px">A</div><img src="https://example.test/pixel" width="1" height="1"><div style="margin-top:20px">B</div>"#].map(|h|{
        let r=rows(blocks(h));
        r[0].cells.row_data(0).unwrap().after+r[1].cells.row_data(0).unwrap().before+r[1].gap
    });
    assert_eq!(gaps, [40, 20]);
}

#[test]
fn preheader() {
    let b = rows(blocks(
        r##"<table><tr><td width="600" bgcolor="#ff0000"><div style="font-size:0;line-height:0">Preheader</div></td></tr><tr><td>Desktop</td></tr></table>"##,
    ));
    assert_eq!(
        b.into_iter()
            .map(|b| b
                .lines
                .row_data(0)
                .unwrap()
                .cells
                .row_data(0)
                .unwrap()
                .label
                .to_string())
            .collect::<Vec<_>>(),
        ["Desktop"]
    );
}

fn loaded(html: &str) -> crate::MailLine {
    let mut b = blocks(html);
    for x in &mut b {
        if !x.src.is_empty() {
            resolve_fixture(x);
        }
    }
    rows(b)[0].lines.row_data(0).unwrap()
}

#[test]
fn decorated_parent() {
    let l = loaded(
        r#"<table><tr><td style="border:2px solid #000000;border-radius:12px"><div style="background-image:url(cid:bg)"><p>One</p><p>Two</p></div></td></tr></table>"#,
    );
    let c = l.cells.row_data(0).unwrap();
    assert_eq!((c.border, c.radius), (2, 12));
}

#[test]
fn later_backdrop() {
    let l = loaded(
        r#"<table><tr><td width="50%"><table><tr><td>First</td></tr><tr><td height="80" background="cid:trim">Second</td></tr></table></td><td>Other</td></tr></table>"#,
    );
    let run = l.parts.row_data(0).unwrap().runs.row_data(1).unwrap();
    assert_eq!((run.cell_height, run.backdrop.size().width), (80, 48));
}
