use super::*;
fn render(html: &str) -> Vec<crate::BodyBlock> {
    let mut b = blocks(html);
    for x in &mut b {
        if !x.src.is_empty() {
            resolve_fixture(x)
        }
    }
    rows(b)
}
fn line(h: &str) -> crate::MailLine {
    render(h)[0].lines.row_data(0).unwrap()
}
fn head(h: &str) -> crate::BodyCell {
    line(h).cells.row_data(0).unwrap()
}
fn labels(h: &str) -> Vec<String> {
    render(h)
        .iter()
        .flat_map(|b| b.lines.iter())
        .flat_map(|l| l.cells.iter().collect::<Vec<_>>())
        .map(|c| c.label.to_string())
        .collect()
}
#[test]
fn non_mso() {
    assert_eq!(
        labels(
            r#"<div><!--[if mso]><v:roundrect><center>Show me the button!</center></v:roundrect><![endif]--><a href="https://x.test" style="background-color:#556270;border:1px solid #1e3650;border-radius:4px;color:#ffffff;display:inline-block;line-height:40px;width:200px;mso-hide:all;">Show me the button!</a></div><p>After</p>"#
        ),
        ["Show me the button!", "After"]
    );
}
#[test]
fn table_paper() {
    let r=render("<table width='600' bgcolor='#111111'><tr><td style='padding:24px'><table width='100%'><tr><td bgcolor='#222222' style='padding:16px;border-radius:10px'><p>Dark A</p><p>Dark B</p></td></tr></table></td></tr></table>");
    let h = r[0].lines.row_data(0).unwrap().cells.row_data(0).unwrap();
    assert_eq!(
        (r[0].paper, r[0].inset_x, h.pad_x),
        (paint(Some(0x111111)), 24, 16)
    );
}
#[test]
fn rounded_paper() {
    assert_eq!(render("<table width='600' bgcolor='#142d54'><tr><td style='padding:20px;background:#fff;border-radius:12px'><p>Hello</p><p>World</p></td></tr></table>")[0].paper,paint(Some(0x142d54)))
}
#[test]
fn invoice() {
    let r=render("<table width='100%'><tr><td style='background:#f4f4f4;padding:24px'><table width='600' align='center'><tr><td style='background:#fff;padding:24px'><p>Order #1234</p><table width='100%'><tr><td width='70%'>Coffee Beans</td><td width='30%' align='right'>$18.00</td></tr></table></td></tr></table></td></tr></table>");
    assert_eq!(
        r[0].lines
            .iter()
            .map(|l| l.cells.row_count())
            .collect::<Vec<_>>(),
        [1, 2]
    );
    for l in r[0].lines.iter() {
        assert_eq!((l.stack.column, l.stack.placement), (600, 1));
    }
}
#[test]
fn nested_pair() {
    let r=render("<table width='600' align='center'><tr><td style='padding:20px'><p>Header</p><table width='100%'><tr><td style='background:#fff;padding:24px;border:1px solid #ccc'><table width='100%'><tr><td width='50%'>Left</td><td width='50%'>Right</td></tr></table></td></tr></table></td></tr></table>");
    assert_eq!(
        r[0].lines
            .iter()
            .map(|l| l.cells.row_count())
            .collect::<Vec<_>>(),
        [1, 2]
    );
}
fn hero(body: &str) -> crate::MailLine {
    line(&format!("<table width='600'><tr><td bgcolor='#142d54' background='cid:hero' style='padding:20px'><table width='100%'><tr><td width='50%'>{body}</td><td width='50%'>Right</td></tr></table></td></tr></table>"))
}
#[test]
fn transparent() {
    let l = hero("<p>Left 1</p><p>Left 2</p>");
    assert_eq!(
        l.parts
            .row_data(0)
            .unwrap()
            .runs
            .row_data(0)
            .unwrap()
            .background
            .alpha(),
        0
    );
}
#[test]
fn transparent_border() {
    let l=hero("<table><tr><td style='border:2px solid #fff;padding:12px'><p>A</p><p>B</p></td></tr></table>");
    let f = l
        .parts
        .row_data(0)
        .unwrap()
        .groups
        .row_data(0)
        .unwrap()
        .surface;
    assert_eq!(
        (f.background.alpha(), f.backdrop.size().width, f.border),
        (0, 0, 2)
    );
}
#[test]
fn fixed_card() {
    let p=line("<table width='600'><tr><td width='50%'><table width='100%'><tr><td height='120' bgcolor='#ddeeff'><h2>Title</h2><p>Line 1</p><p>Line 2</p></td></tr></table></td><td width='50%'>Other</td></tr></table>").parts.row_data(0).unwrap();
    assert_eq!(
        p.runs.iter().map(|c| c.cell_height).collect::<Vec<_>>(),
        [0, 0, 0]
    );
    assert_eq!(p.groups.row_data(0).unwrap().surface.cell_height, 120)
}
#[test]
fn inner_margin() {
    let a=["<table><tr><td bgcolor='#eee' style='padding:20px'><p style='margin-top:16px'>Left</p></td><td bgcolor='#ddd' style='padding:20px'>Right</td></tr></table>","<div style='background:#eee;padding:20px'><p style='margin-top:16px'>Hello</p></div>"].map(|h|{let c=head(h);(c.before,c.pad_y)});
    assert_eq!(a, [(0, 36); 2]);
}
#[test]
fn margin_chain() {
    let h=head("<div style='padding-top:20px'><div style='margin-top:10px'><p style='margin-top:10px'>A</p></div></div><img src='cid:end'>");
    assert_eq!((h.before, h.pad_y), (10, 20));
}
#[test]
fn pending() {
    let mut layout=super::super::super::layout(&picture_html("<table width='600'><tr><td width='50%'><img src='https://example.test/a.png' width='300' height='200'></td><td width='50%'><p>Text beside</p></td></tr></table>")).unwrap();
    let interim = layout.interim().unwrap();
    let blocked = layout.blocks.clone();
    for b in &mut layout.blocks {
        if !b.src.is_empty() {
            resolve_fixture(b)
        }
    }
    let data = [interim, blocked, layout.blocks].map(|b| {
        let l = rows(b)[0].lines.row_data(0).unwrap();
        let c = l.cells.row_data(0).unwrap();
        (l.cells.row_count(), c.share, c.image_width, c.image_height)
    });
    assert_eq!(data, [(2, 0.5, 300., 200.); 3]);
}
fn deep(content: &str) -> crate::MailParts {
    line(&format!("<table width='600'><tr><td bgcolor='#eee' style='padding:10px'><table><tr><td width='50%'><table><tr><td bgcolor='#fff' style='padding:10px'><table><tr><td bgcolor='#0050e0' style='border:2px solid #002a73;border-radius:6px'>{content}</td></tr></table></td></tr></table></td><td>B</td></tr></table></td></tr></table>")).parts.row_data(0).unwrap()
}
#[test]
fn deep_border() {
    let p = deep("<p>One</p><p>Two</p>");
    assert_eq!(
        p.groups
            .iter()
            .map(|g| (g.surface.border, g.surface.radius, g.runs.row_count()))
            .collect::<Vec<_>>(),
        [(2, 6, 2)]
    )
}
fn button(p: crate::MailParts) -> (i32, i32, i32, i32) {
    let c = p.runs.iter().find(|c| c.button).unwrap();
    (c.pad_y, c.pad_bottom, c.pad_x, c.pad_right)
}
#[test]
fn deep_button() {
    assert_eq!(button(deep("<div style='padding:20px'><a href='https://example.test' style='display:inline-block;padding:6px 12px'>Go</a></div>")),(6,6,12,12));
}
#[test]
fn card_button() {
    let l=line("<table width='600'><tr><td><div style='background:#f4e6c9;padding:24px'><p>Welcome</p><a href='https://example.test' style='display:inline-block;background:#0050e0;color:#fff;padding:8px 16px'>Go</a></div></td></tr></table>");
    assert_eq!(button(l.parts.row_data(0).unwrap()), (8, 8, 16, 16));
}
#[test]
fn table_button() {
    let l=line("<table align='center' width='600'><tr><td align='center' style='padding:20px'><table align='center' cellspacing='0' cellpadding='0'><tr><td bgcolor='#0050e0' style='border-radius:6px;padding:12px 24px'><a href='https://example.test' style='color:#fff;text-decoration:none'>Shop now</a></td></tr></table></td></tr></table>");
    let c = l.cells.row_data(0).unwrap();
    assert_eq!(
        (
            l.compact,
            l.placement,
            c.pad_y,
            c.pad_x,
            c.radius,
            c.background
        ),
        (true, 1, 12, 24, 6, paint(Some(0x0050e0)))
    );
}
#[test]
fn outline() {
    let r=render("<table width='600'><tr><td style='border:2px solid #142d54;border-radius:12px;padding:24px'><div style='background:#fef3db;padding:8px'>Card</div></td></tr></table>");
    let b = &r[0];
    assert_eq!(
        (
            b.border,
            b.radius,
            b.inset_x,
            b.lines
                .row_data(0)
                .unwrap()
                .cells
                .row_data(0)
                .unwrap()
                .pad_x
        ),
        (2, 12, 24, 8)
    );
}
#[test]
fn block_gap() {
    let a = "<table><tr><td>A</td></tr></table>";
    let b = format!("<table><tr><td height='120'>{a}</td></tr></table>");
    let gaps = [
        (a, a, 30, 40),
        (b.as_str(), b.as_str(), 20, 20),
        (&b, "<p>B</p>", 20, 0),
    ]
    .map(|(x, y, m, n)| {
        let r = render(&format!(
            "<div style='margin-bottom:{m}px'>{x}</div><div style='margin-top:{n}px'>{y}</div>"
        ));
        let edge = |i: usize| {
            if r[i].framed {
                (0, 0)
            } else {
                let c = r[i].lines.row_data(0).unwrap().cells.row_data(0).unwrap();
                (c.before, c.after)
            }
        };
        r[0].margin_bottom + edge(0).1 + r[1].gap + edge(1).0
    });
    assert_eq!(gaps, [40, 20, 20]);
}
#[test]
fn auto() {
    let a = [
        "margin:20px auto",
        "margin:0 auto 0 auto",
        "margin-left:auto;margin-right:auto",
    ]
    .map(|css| {
        let r = render(&format!(
            "<table width='520' style='{css}'><tr><td>X</td></tr></table>"
        ));
        let c = r[0].lines.row_data(0).unwrap().cells.row_data(0).unwrap();
        (r[0].placement, c.before, c.after)
    });
    assert_eq!(a, [(1, 20, 20), (1, 0, 0), (1, 0, 0)]);
}
#[test]
fn border_reset() {
    assert_eq!(["0","none"].map(|css|head(&format!("<style>.box{{border:2px solid #abc}}</style><table><tr><td class='box' style='border:{css}'>Hello</td></tr></table>")).border),[0,0]);
}
#[test]
fn badges() {
    let img="<a style='display:inline-block' href='https://example.test'><img width='108' height='36' src='cid:badge'></a>";
    let r=render(&format!("<table><tr><td align='center' bgcolor='#222222' style='padding:16px;border:2px solid #fff;border-radius:8px'>{img}{img}</td></tr></table>"));
    let b = &r[0];
    let l = b.lines.row_data(0).unwrap();
    assert_eq!(
        (
            b.border,
            b.radius,
            b.inset_x,
            l.cells.row_count(),
            l.cells.iter().map(|c| c.border).sum::<i32>()
        ),
        (2, 8, 16, 2, 0)
    );
}
#[test]
fn vertical() {
    assert_eq!(head("<table><tr><td valign='top'><table><tr><td>Weekend selection</td></tr></table></td></tr></table>").valign,0);
}
#[test]
fn heading() {
    assert_eq!(labels("<table style='font-size:0;line-height:0'><tr><td><img src='cid:hero'></td></tr><tr><td><h1>Headline</h1></td></tr></table>"),["","Headline"]);
}
#[test]
fn zero() {
    assert_eq!(labels("<table><tr><td style='font-size:0px'>Hidden gap text</td></tr><tr><td>Desktop</td></tr></table>"),["Desktop"]);
}
#[test]
fn solid() {
    let c=head("<table bgcolor='#fff' background='cid:hero'><tr><td style='background:#fff'>Hello</td></tr></table>");
    assert_eq!(c.backdrop.size().width, 0);
}
#[test]
fn hybrid() {
    let col = "<div style='display:inline-block;max-width:300px;width:100%'>Content</div>";
    let l = line(&format!(
        "<table width='600'><tr><td>{col}{col}</td></tr></table>"
    ));
    assert_eq!(l.cells.row_count(), 2);
}

#[test]
fn generated_button() {
    let r = render(include_str!(
        "../../../../docs/design/rendering/fixtures/20-mjml.html"
    ));
    let l = r
        .iter()
        .flat_map(|b| b.lines.iter())
        .find(|l| {
            l.cells.iter().any(|c| c.label.trim() == "Open the guide")
                || l.parts
                    .iter()
                    .any(|p| p.runs.iter().any(|c| c.label.trim() == "Open the guide"))
        })
        .unwrap();
    assert_eq!((l.compact, l.placement), (true, 1));
}
#[test]
fn inky_normal_weight() {
    let c=head("<table><tr><th style='font-weight:normal'><p style='font-weight:normal;line-height:20px'>Body</p></th></tr></table>");
    assert_eq!(c.weight, 400);
}
