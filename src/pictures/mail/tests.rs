//! Tests of the mail layout: the browser gate over the corpus, then one test
//! for every rule a review found broken, then the limits that must hold.
use super::engine::{self, Item, Kind, Page, Picture};
use super::gate;
use super::tree::{self, Leaf, DARK_PAPER, LIGHT_PAPER};
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(std::env::var("BAREED_ROOT").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").into()))
}

struct Laid {
    page: Page,
    leaves: Vec<Leaf>,
}

/// A test picture says its size in its name: `cid:600x400`.
fn sized(leaf: &Leaf) -> Picture {
    leaf.src
        .strip_prefix("cid:")
        .and_then(|s| s.split_once('x'))
        .and_then(|(w, h)| Some(Picture::Sized(w.parse().ok()?, h.parse().ok()?)))
        .unwrap_or(Picture::Unknown)
}

fn lay_with(html: &str, width: f32, natural: &dyn Fn(&Leaf) -> Picture) -> Laid {
    let copy = crate::provider::mime::picture_html(html);
    let (tree, leaves) = tree::parse(&copy).expect("the message is laid out");
    let mut shaper = gate::shaper(&root());
    let page = engine::layout(&tree, &leaves, &mut shaper, natural, width);
    Laid { page, leaves }
}

/// Lay a message out in a 680 pixel pane with no margin around the body.
fn lay(body: &str) -> Laid {
    lay_with(
        &format!(r#"<!DOCTYPE html><html><body style="margin:0;padding:0;font-family:sans-serif">{body}</body></html>"#),
        gate::WIDTH,
        &sized,
    )
}

impl Laid {
    fn text(&self, needle: &str) -> &Item {
        self.page
            .items
            .iter()
            .find(|i| i.kind == Kind::Text && self.leaves[i.leaf - 1].label.contains(needle))
            .unwrap_or_else(|| panic!("no text {needle:?}"))
    }

    fn leaf(&self, needle: &str) -> &Leaf {
        self.leaves
            .iter()
            .find(|l| l.label.contains(needle))
            .unwrap_or_else(|| panic!("no leaf {needle:?}"))
    }

    fn paint(&self, bg: u32) -> &Item {
        self.page
            .items
            .iter()
            .find(|i| i.kind == Kind::Paint && i.style.own_bg == Some(bg))
            .unwrap_or_else(|| panic!("nothing is painted #{bg:06x}"))
    }

    fn pictures(&self) -> Vec<&Item> {
        self.page.items.iter().filter(|i| i.kind == Kind::Image).collect()
    }
}

#[track_caller]
fn near(what: &str, ours: f32, wanted: f32) {
    assert!((ours - wanted).abs() <= 1., "{what}: {ours} instead of {wanted}");
}

#[track_caller]
fn rect(what: &str, item: &Item, wanted: [f32; 4]) {
    let ours = [item.x, item.y, item.w, item.h];
    assert!(
        (0..4).all(|k| (ours[k] - wanted[k]).abs() <= 1.),
        "{what}: {:?} instead of {:?}",
        ours,
        wanted
    );
}

const TABLE: &str = r#"<table role="presentation" cellpadding="0" cellspacing="0" border="0""#;

// The gate.

#[test]
fn the_layout_matches_the_browser_on_every_corpus_template() {
    let outcomes = gate::run(&root(), None);
    for o in &outcomes {
        println!("{:<28} worst {:>5.1}px  failing {:>2} of {:>2}", o.name, o.worst.min(9999.), o.failed, o.total);
    }
    for name in [
        "cerberus-hybrid",
        "cerberus-fluid",
        "cerberus-responsive",
        "mjml-two-column",
        "mjml-three-column",
        "mjml-rtl",
        "mjml-hero",
        "mjml-social",
        "foundation-hero",
        "foundation-sidebar",
        "foundation-order",
        "bulletproof-button",
        "bulletproof-background",
        "boilerplate-inlined",
        "outlook-reply",
        "arabic-newsletter",
        "review-01-hybrid-columns",
        "review-02-margins",
        "review-03-collapse",
        "review-04-image-widths",
        "review-05-image-paint",
        "review-06-buttons",
        "review-07-nested-steps",
        "review-08-inline-images",
        "review-09-borders",
        "review-10-rtl",
        "review-12-typography",
        "seventh-01-gmail",
        "seventh-02-outlook",
        "seventh-03-news",
        "seventh-04-receipt",
        "seventh-05-rtl",
        "seventh-06-url",
        "seventh-08-code",
        "seventh-09-dark",
        "seventh-10-legal",
        "eighth-01-break-all-link", "eighth-06-link-colour",
        "eighth-08-pre-size",
    ] {
        let o = outcomes.iter().find(|o| o.name == name).unwrap_or_else(|| panic!("{name} has no reference"));
        assert!(o.total > 0, "{name} compares nothing");
    }
    assert!(outcomes.len() >= 62, "only {} gate cases were found", outcomes.len());
    // Every line of text, every picture and every painted box is compared.
    // Fewer comparisons means a reference lost its lines or its boxes.
    let compared: usize = outcomes.iter().map(|o| o.total).sum();
    assert!(compared >= 1800, "only {compared} comparisons were made");
    let failing: Vec<String> = outcomes
        .iter()
        .filter(|o| o.failed > 0)
        .map(|o| format!("{}: worst {:.1}px, {} of {} boxes\n    {}", o.name, o.worst, o.failed, o.total, o.notes.join("\n    ")))
        .collect();
    assert!(failing.is_empty(), "the layout left the browser's:\n{}", failing.join("\n"));
}

fn judged(body: &str, reference: serde_json::Value) -> gate::Outcome {
    let laid = lay(body);
    gate::compare("case", &laid.page, &laid.leaves, &reference, &mut gate::shaper(&root()))
}

#[test]
fn the_gate_notices_a_box_that_moved() {
    let body = format!(r##"{TABLE} width="600"><tr><td bgcolor="#336699" style="font-size:14px;line-height:20px;color:#ffffff">Moved</td></tr></table>"##);
    let text = |x: f32| serde_json::json!({"text": "Moved", "x": x, "y": 2.0, "w": 43.6, "h": 16.0, "size": 14, "color": "#ffffff"});
    let paint = |w: f32| serde_json::json!({"x": 0.0, "y": 0.0, "w": w, "h": 20.0, "tag": "td", "bg": "#336699", "border": [0, 0, 0, 0]});
    let reference = |x: f32, w: f32| serde_json::json!({"height": 20, "images": [], "texts": [text(x)], "paints": [paint(w)]});
    let right = judged(&body, reference(0., 600.));
    assert_eq!((right.failed, right.total), (0, 5), "{:?}", right.notes);
    let moved = judged(&body, reference(40., 300.));
    assert_eq!(moved.failed, 2, "{:?}", moved.notes);
    assert!(moved.worst >= 40., "{}", moved.worst);
}

#[test]
fn seventh_03_an_edge_eight_pixels_out_fails_a_tolerance_of_four() {
    // A box a hundred wide that moved four pixels and grew four.
    let body = r##"<div style="margin-left:4px;width:104px;height:50px;background:#336699;font-size:14px;line-height:20px">Box</div>"##;
    let ink = lay(body).text("Box").ink;
    let reference = |x: f32, w: f32| {
        serde_json::json!({"height": 50, "images": [],
            "texts": [{"text": "Box", "x": ink[0], "y": ink[1], "w": ink[2], "h": ink[3]}],
            "paints": [{"x": x, "y": 0.0, "w": w, "h": 50.0, "tag": "div", "bg": "#336699", "border": [0, 0, 0, 0]}]})
    };
    let right = judged(body, reference(4., 104.));
    assert_eq!(right.failed, 0, "{:?}", right.notes);
    let out = judged(body, reference(0., 100.));
    assert_eq!(out.failed, 1, "{:?}", out.notes);
    assert_eq!(out.worst, 8.);
}

#[test]
fn seventh_03_a_word_answers_for_itself_once_and_from_its_own_place() {
    let words = "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";
    let body = format!(r#"{TABLE} width="600"><tr><td style="font-size:14px;line-height:20px">{words}</td></tr></table><div style="font-size:0">INVISIBLE IN BROWSER</div>"#);
    let laid = lay(&body);
    assert!(laid.leaves.iter().all(|l| !l.label.contains("INVISIBLE")), "text of no size is not shown");
    let word = |text: &str, x: f32, y: f32| serde_json::json!({"text": text, "x": x, "y": y, "w": 40.0, "h": 16.0});
    // Three spans the browser saw somewhere else, and one of them twice.
    let out = judged(&body, serde_json::json!({"images": [], "paints": [],
        "texts": [word("gamma", 300., 20.), word("omega", 10., 0.), word("gamma", 500., 0.), word("gamma", 9., 9.)]}));
    let notes = out.notes.join("\n");
    assert!(notes.contains(r#"text "gamma" line 1: ours 71,2 47x16 browser 300,20 40x16"#), "{notes}");
    assert!(notes.contains(r#"text "omega" line 1: ours"#), "{notes}");
    assert!(notes.contains(r#"text "gamma": missing"#), "the run says gamma twice, not three times:\n{notes}");
    assert!(notes.contains("text only we show"), "the words nobody asked about are ours alone:\n{notes}");
    assert_eq!(out.failed, out.total, "{notes}");
}

#[test]
fn seventh_03_what_only_we_show_and_what_we_colour_or_size_differently_fails() {
    let body = r##"<p style="margin:0;font-size:14px;line-height:20px;color:#aa0000">Red words</p><div style="width:50px;height:10px;background:#00aa00"></div>"##;
    let text = |size: f32, colour: &str| serde_json::json!({"text": "Red words", "x": 0.0, "y": 2.0, "w": 66.2, "h": 16.0, "size": size, "color": colour});
    let green = serde_json::json!({"x": 0.0, "y": 20.0, "w": 50.0, "h": 10.0, "tag": "div", "bg": "#00aa00", "border": [0, 0, 0, 0]});
    let right = judged(body, serde_json::json!({"height": 30, "images": [], "texts": [text(14., "#aa0000")], "paints": [green]}));
    assert_eq!(right.failed, 0, "{:?}", right.notes);
    let out = judged(body, serde_json::json!({"height": 60, "images": [], "texts": [text(18., "#0000aa")], "paints": []}));
    let notes = out.notes.join("\n");
    for wanted in ["14 px, the browser has 18 px", "#aa0000, the browser has #0000aa", "a box only we paint: Some(00aa00)", "content ends at 30, the browser's at 60"] {
        assert!(notes.contains(wanted), "{wanted}:\n{notes}");
    }
    let hidden = judged(body, serde_json::json!({"height": 30, "images": [], "texts": [], "paints": [green]}));
    assert!(hidden.notes.join("\n").contains(r#"text only we show: "redwords""#), "{:?}", hidden.notes);
}

// 1. Hybrid and MJML columns.

fn column(css: &str, text: &str) -> String {
    format!(
        r#"<div style="display:inline-block;vertical-align:top;{css}">{TABLE} width="100%"><tr><td style="font-size:14px;line-height:20px;text-align:left">{text}</td></tr></table></div>"#
    )
}

#[test]
fn review_01_hybrid_columns_that_hold_a_table_sit_side_by_side() {
    let laid = lay(&format!(
        r#"{TABLE} width="600"><tr><td style="font-size:0;text-align:center">{}{}</td></tr></table>"#,
        column("width:100%;max-width:50%", "Left column"),
        column("width:100%;max-width:50%", "Right column")
    ));
    let (left, right) = (laid.text("Left column"), laid.text("Right column"));
    near("left column", left.x, 0.);
    near("right column", right.x, 300.);
    near("one row", right.y, left.y);
}

#[test]
fn review_01_hybrid_columns_keep_their_own_uneven_widths() {
    let laid = lay(&format!(
        r#"{TABLE} width="600"><tr><td style="font-size:0;text-align:left">{}{}</td></tr></table>"#,
        column("width:100%;max-width:160px", "Narrow"),
        column("width:100%;max-width:360px", "The wide side of the pair")
    ));
    let (narrow, wide) = (laid.text("Narrow"), laid.text("The wide side"));
    near("narrow column", narrow.x, 0.);
    near("wide column starts after 160 pixels, not after half", wide.x, 160.);
    near("one row", wide.y, narrow.y);
}

#[test]
fn review_01_hybrid_columns_in_a_div_parent_sit_side_by_side() {
    let laid = lay(&format!(
        r#"<div style="width:600px;font-size:0">{}{}</div>"#,
        column("width:100%;max-width:300px", "First in a div"),
        column("width:100%;max-width:300px", "Second in a div")
    ));
    near("second column", laid.text("Second in a div").x, 300.);
    near("one row", laid.text("Second in a div").y, laid.text("First in a div").y);
}

#[test]
fn review_01_mjml_columns_follow_their_media_rule() {
    let one = |text: &str| {
        format!(
            r#"<div class="mj-column-per-50 mj-outlook-group-fix" style="font-size:0;text-align:left;direction:ltr;display:inline-block;vertical-align:top;width:100%">{TABLE} width="100%"><tr><td style="font-size:13px;line-height:20px">{text}</td></tr></table></div>"#
        )
    };
    let html = format!(
        r#"<!DOCTYPE html><html><head><style>@media only screen and (min-width:480px) {{ .mj-column-per-50 {{ width:50% !important; max-width:50%; }} }}</style></head><body style="margin:0"><div style="margin:0 auto;max-width:600px">{TABLE} width="100%"><tr><td style="direction:ltr;font-size:0;padding:0;text-align:center">{}{}</td></tr></table></div></body></html>"#,
        one("Mjml one"),
        one("Mjml two")
    );
    let laid = lay_with(&html, gate::WIDTH, &sized);
    let (one, two) = (laid.text("Mjml one"), laid.text("Mjml two"));
    near("first column", one.x, 40.);
    near("second column", two.x, 340.);
    near("one row", two.y, one.y);
}

// 2. Margins inside a painted box.

#[test]
fn review_02_a_child_margin_is_applied_once_inside_a_painted_parent() {
    let laid = lay(
        r#"<div style="width:600px"><div style="background:#ffd1dc;width:400px;padding:10px"><div style="margin:20px;height:50px;background:#b5179e"></div></div><div style="font-size:14px;line-height:20px">After</div></div>"#,
    );
    rect("pink box", laid.paint(0xffd1dc), [0., 0., 420., 110.]);
    rect("its child", laid.paint(0xb5179e), [30., 30., 360., 50.]);
    near("what follows", laid.text("After").y, 110.);
    near("page", laid.page.height, 130.);
}

#[test]
fn review_02_a_margin_leaves_a_painted_parent_without_padding() {
    let laid = lay(
        r#"<div style="width:600px"><div style="background:#d8f3dc"><div style="margin:24px;height:30px;background:#2d6a4f"></div></div><div style="font-size:14px;line-height:20px">After</div></div>"#,
    );
    // The child's vertical margins collapse through the parent: it paints
    // only the child's own height.
    rect("parent", laid.paint(0xd8f3dc), [0., 24., 600., 30.]);
    rect("child", laid.paint(0x2d6a4f), [24., 24., 552., 30.]);
    near("what follows", laid.text("After").y, 78.);
    near("page", laid.page.height, 98.);
}

#[test]
fn review_02_max_width_limits_the_content_box() {
    let laid = lay(
        r#"<div style="width:600px"><div style="background:#cfe8ff;max-width:300px;padding:20px;font-size:14px;line-height:20px">Limited</div></div>"#,
    );
    rect("limited box", laid.paint(0xcfe8ff), [0., 0., 340., 60.]);
}

// 3. Collapsing margins.

#[test]
fn review_03_sibling_margins_collapse_inside_a_cell() {
    let laid = lay(&format!(
        r#"{TABLE} width="600"><tr><td style="font-size:14px;line-height:20px"><p style="margin:20px 0">First paragraph</p><p style="margin:20px 0">Second paragraph</p></td></tr></table>"#
    ));
    near("first", laid.text("First paragraph").y, 20.);
    near("second is 20 pixels below, not 40", laid.text("Second paragraph").y, 60.);
    near("page", laid.page.height, 100.);
}

#[test]
fn review_03_the_larger_of_two_margins_wins_in_cards_and_columns() {
    let laid = lay(
        r#"<div style="width:600px;font-size:14px;line-height:20px"><div style="background:#fff1c1;padding:10px;border:1px solid #c9a227"><p style="margin:12px 0 30px">Card one</p><p style="margin:18px 0 12px">Card two</p></div><div style="display:inline-block;width:280px;vertical-align:top"><p style="margin:12px 0">Column one</p><p style="margin:12px 0">Column two</p></div></div>"#,
    );
    let (one, two) = (laid.text("Card one"), laid.text("Card two"));
    near("card: first", one.y, 11. + 12.);
    near("card: 30 wins over 18", two.y - one.y, 20. + 30.);
    near("column", laid.text("Column two").y - laid.text("Column one").y, 20. + 12.);
}

// 4. Pictures and the widths around them.

#[test]
fn review_04_a_picture_does_not_widen_a_percentage_cell() {
    let laid = lay(&format!(
        r#"{TABLE} width="600"><tr><td width="30%"><img src="cid:300x200" width="300" alt="" style="display:block;width:100%;max-width:100%;height:auto"></td><td width="70%" style="font-size:14px;line-height:20px">Beside the picture</td></tr></table>"#
    ));
    rect("picture", laid.pictures()[0], [0., 0., 180., 120.]);
    near("text column", laid.text("Beside the picture").x, 180.);
}

#[test]
fn review_04_max_width_caps_a_retina_picture() {
    let laid = lay(&format!(
        r#"{TABLE} width="600"><tr><td style="padding:20px"><img src="cid:600x400" width="600" height="400" alt="" style="display:block;max-width:300px;height:auto"></td></tr></table>"#
    ));
    rect("picture", laid.pictures()[0], [20., 20., 300., 200.]);
}

// 5. What a picture paints.

#[test]
fn review_05_a_picture_paints_its_own_box_and_no_more() {
    let laid = lay(&format!(
        r##"{TABLE} width="600"><tr><td style="padding:20px 0;text-align:center"><img src="cid:200x50" width="200" height="50" alt="" style="background:#dddddd;border:4px solid #e63946;padding:6px"></td></tr></table>"##
    ));
    let paint = laid.paint(0xdddddd);
    near("width", paint.w, 220.);
    near("height", paint.h, 70.);
    near("centred", paint.x, 190.);
    assert_eq!(paint.border, [4.; 4]);
    rect("picture", laid.pictures()[0], [paint.x + 10., paint.y + 10., 200., 50.]);
}

// 6. Buttons.

#[test]
fn review_06_a_bulletproof_button_keeps_its_width_and_line_height_in_a_sized_hero() {
    let laid = lay(&format!(
        r##"{TABLE} width="600"><tr><td height="300" bgcolor="#264653" style="text-align:center"><a href="https://example.test/go" style="background:#e76f51;border:1px solid #f4a261;color:#ffffff;display:inline-block;font-size:13px;font-weight:bold;line-height:40px;text-align:center;text-decoration:none;width:200px">Show me how</a></td></tr></table>"##
    ));
    let button = laid.paint(0xe76f51);
    near("width", button.w, 202.);
    near("height", button.h, 42.);
    near("centred", button.x, 199.);
    assert!((120. ..=138.).contains(&button.y), "in the middle of the hero: {}", button.y);
    rect("hero", laid.paint(0x264653), [0., 0., 600., 300.]);
    let label = laid.text("Show me how");
    assert!(label.ink[0] > button.x && label.ink[0] + label.ink[2] < button.x + button.w, "the label is inside");
}

#[test]
fn review_06_a_button_table_without_align_stays_left() {
    let laid = lay(&format!(
        r##"{TABLE} width="600"><tr><td style="padding:20px">{TABLE} class="button"><tr><td>{TABLE}><tr><td style="background:#2199e8;border:2px solid #2199e8"><a href="https://example.test/a" style="color:#fefefe;display:inline-block;font-size:16px;font-weight:bold;line-height:1.3;padding:8px 16px;text-decoration:none">Stay left</a></td></tr></table></td></tr></table></td></tr></table>"##
    ));
    let button = laid.paint(0x2199e8);
    near("left edge", button.x, 20.);
    assert!(button.w < 160., "sized to its label: {}", button.w);
}

// 7. Stepped nested tables.

#[test]
fn review_07_every_nested_table_keeps_its_own_width() {
    let colours = [0xf1faee, 0xa8dadc, 0x74b3ce, 0x457b9d, 0x2b5876, 0x1d3557];
    let widths = [600., 528., 456., 384., 312., 240.];
    let mut html = format!(
        r##"{TABLE} width="240" style="background:#1d3557"><tr><td style="font-size:13px;line-height:18px;color:#ffffff">Innermost</td></tr></table>"##
    );
    for k in (0..5).rev() {
        html = format!(
            r##"{TABLE} width="{}" style="background:#{:06x}"><tr><td style="padding:12px 0 12px 36px">{html}</td></tr></table>"##,
            widths[k], colours[k]
        );
    }
    let laid = lay(&html);
    for k in 0..6 {
        let paint = laid.paint(colours[k]);
        near(&format!("table {k} width"), paint.w, widths[k]);
        near(&format!("table {k} left edge"), paint.x, 36. * k as f32);
    }
}

// 8. Pictures on a line.

#[test]
fn review_08_inline_pictures_flow_on_one_line() {
    let icons: String = (0..4)
        .map(|k| format!(r#"<a href="https://example.test/s{k}"><img src="cid:32x32" width="32" height="32" alt="" style="border:0"></a> "#))
        .collect();
    let laid = lay(&format!(
        r#"{TABLE} width="600"><tr><td style="padding:20px;font-size:14px;line-height:20px">{icons}</td></tr></table>"#
    ));
    let pictures = laid.pictures();
    assert_eq!(pictures.len(), 4);
    for pair in pictures.windows(2) {
        near("one line", pair[1].y, pair[0].y);
        assert!(pair[1].x >= pair[0].x + 32. && pair[1].x <= pair[0].x + 40., "{} then {}", pair[0].x, pair[1].x);
    }
}

// 9. Borders and frames.

#[test]
fn review_09_borders_and_wrappers_are_painted() {
    let laid = lay(&format!(
        r##"<div style="background-color:#f6f4ed;padding:20px 0">{TABLE} width="600" align="center" style="background:#ffffff"><tr><td width="50%" valign="top" style="padding:10px;font-size:14px;line-height:20px"><p style="margin:0 0 10px">Two runs</p>{TABLE} width="100%"><tr><td style="border:2px solid #bc4749;padding:10px">Bordered cell</td></tr></table></td><td width="50%" valign="top" style="padding:10px;font-size:14px;line-height:20px">Other column</td></tr><tr><td colspan="2" style="padding:10px"><div style="background:#f2e8cf;border:3px solid #386641;padding:12px">{TABLE} width="100%"><tr><td style="font-size:14px;line-height:20px">In a bordered div</td></tr></table></div></td></tr><tr><td colspan="2" style="padding:10px;background:#a7c957">{TABLE} width="100%" style="background:#fefae0;border-radius:12px;border:1px solid #6a994e"><tr><td style="padding:14px;font-size:14px;line-height:20px">Rounded table</td></tr></table></td></tr></table></div>"##
    ));
    // The outer wrapper spans the pane, as MJML's does.
    let wrapper = laid.paint(0xf6f4ed);
    near("wrapper width", wrapper.w, gate::WIDTH);
    near("wrapper height", wrapper.h, laid.page.height);
    let cell = laid
        .page
        .items
        .iter()
        .find(|i| i.kind == Kind::Paint && i.style.stroke[0] == Some(0xbc4749))
        .expect("the bordered cell is painted");
    assert_eq!(cell.border, [2.; 4]);
    near("bordered cell width", cell.w, 280.);
    let framed = laid.paint(0xf2e8cf);
    assert_eq!(framed.border, [3.; 4]);
    near("framed div width", framed.w, 580.);
    let rounded = laid.paint(0xfefae0);
    assert_eq!(rounded.border, [1.; 4]);
    near("radius", rounded.style.radius, 12.);
    near("rounded table width", rounded.w, 580.);
}

// 10. Direction.

#[test]
fn review_10_direction_reverses_hybrid_columns() {
    let laid = lay(&format!(
        r#"{TABLE} width="600"><tr><td style="direction:rtl;font-size:0">{}{}</td></tr></table>"#,
        column("width:280px;direction:ltr", "First in source"),
        column("width:280px;direction:ltr", "Second in source")
    ));
    near("first column is on the right", laid.text("First in source").x, 320.);
    near("second column is to its left", laid.text("Second in source").x, 40.);
}

#[test]
fn review_10_an_aligned_table_keeps_its_width_and_a_plain_rtl_table_stays_left() {
    let laid = lay(&format!(
        r##"{TABLE} width="600"><tr><td style="padding:10px">{TABLE} align="right" width="360" style="background:#9bf6ff"><tr><td style="font-size:14px;line-height:20px">Aligned right</td></tr></table></td></tr></table><table dir="rtl" cellpadding="0" cellspacing="0" border="0" style="background:#bdb2ff"><tr><td style="font-size:14px;line-height:20px;padding:8px">One</td><td style="font-size:14px;line-height:20px;padding:8px">Two</td></tr></table>"##
    ));
    let aligned = laid.paint(0x9bf6ff);
    near("its own width", aligned.w, 360.);
    near("at the right", aligned.x, 230.);
    let plain = laid.paint(0xbdb2ff);
    near("a table without a width stays at the left of a left-to-right body", plain.x, 0.);
    assert!(plain.w < 200., "sized to its content: {}", plain.w);
    assert!(laid.text("One").x > laid.text("Two").x, "its cells run right to left");
}

// 11. The colour of text.

#[test]
fn review_11_an_author_colour_stays_on_buttons_and_over_pictures() {
    let laid = lay(&format!(
        r##"{TABLE} width="600"><tr><td style="background:#2199e8"><a href="https://example.test/a" style="color:#fefefe;display:inline-block;padding:8px 16px;text-decoration:none">Brand button</a></td></tr><tr><td background="https://example.test/hero.png" style="color:#ffffff">Over a picture</td></tr><tr><td style="background:#ffffff;color:#ffffff">Invisible</td></tr><tr><td style="background:#101010;color:#111111">Unreadable</td></tr><tr><td>Plain words</td></tr><tr><td style="color:#f4f4f4">Pale on paper</td></tr></table>"##
    ));
    for paper in [LIGHT_PAPER, DARK_PAPER] {
        assert_eq!(laid.leaf("Brand button").style.ink(paper), 0xfefefe, "white stays on the brand colour");
        assert_eq!(laid.leaf("Over a picture").style.ink(paper), 0xffffff, "nobody measures contrast against a picture");
        assert_eq!(laid.leaf("Invisible").style.ink(paper), 0x000000, "text nobody could see is made readable");
        assert_eq!(laid.leaf("Unreadable").style.ink(paper), 0xffffff);
    }
    // On the reader's own paper the theme decides.
    assert_eq!(laid.leaf("Plain words").style.ink(LIGHT_PAPER), 0x2c2a31);
    assert_eq!(laid.leaf("Plain words").style.ink(DARK_PAPER), 0xe0dce8);
    assert_eq!(laid.leaf("Pale on paper").style.ink(LIGHT_PAPER), 0x2c2a31);
    assert_eq!(laid.leaf("Pale on paper").style.ink(DARK_PAPER), 0xf4f4f4);
}

// 12. Typography and resets.

#[test]
fn review_12_headings_follow_an_authored_weight() {
    let laid = lay(
        r#"<div style="width:600px"><h1 style="font-weight:normal;font-size:30px;line-height:36px;margin:0">Normal heading words</h1><div style="font-size:30px;line-height:36px">Normal heading words</div><h2 style="font-size:30px;line-height:36px;margin:0">Normal heading words</h2></div>"#,
    );
    let runs: Vec<&Item> = laid.page.items.iter().filter(|i| i.kind == Kind::Text).collect();
    assert_eq!(runs.len(), 3);
    assert_eq!(laid.leaves[runs[0].leaf - 1].weight(), 400);
    assert!(laid.leaves[runs[2].leaf - 1].weight() >= 700);
    near("as wide as plain text", runs[0].ink[2], runs[1].ink[2]);
    assert!(runs[2].ink[2] > runs[0].ink[2] + 4., "a bold heading is wider");
}

#[test]
fn review_12_border_none_resets_and_padding_is_not_clamped() {
    let laid = lay_with(
        &format!(
            r##"<!DOCTYPE html><html><body bgcolor="#dee2e6" style="margin:0"><center style="background:#e9ecef;padding:20px 0">{TABLE} width="600" style="background:#ffffff"><tr><td style="padding:48px;text-align:left;font-size:14px;line-height:20px"><div style="border:3px solid #d00000;border:0 none;background:#ffe5d9">Reset border</div></td></tr></table></center></body></html>"##
        ),
        gate::WIDTH,
        &sized,
    );
    let body = &laid.page.items[0];
    assert_eq!(body.style.own_bg, Some(0xdee2e6), "the body background is painted first");
    rect("body", body, [0., 0., gate::WIDTH, laid.page.height]);
    rect("center", laid.paint(0xe9ecef), [0., 0., gate::WIDTH, 156.]);
    let reset = laid.paint(0xffe5d9);
    assert_eq!(reset.border, [0.; 4]);
    rect("48 pixels of padding", reset, [40. + 48., 20. + 48., 504., 20.]);
}

// 13. Direction overrides.

#[test]
fn review_13_bidi_overrides_never_reach_text_buttons_or_alt_text() {
    let controls = ['\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}'];
    let all: String = controls.iter().collect();
    let laid = lay(&format!(
        "{TABLE} width=\"600\"><tr><td><a href=\"https://example.test/x\">invoice\u{202e}fdp.exe</a> and {all}words</td></tr><tr><td><a href=\"https://example.test/y\" style=\"display:inline-block;background:#2199e8;color:#ffffff;padding:8px 16px;text-decoration:none\">Open \u{2066}\u{202d}report\u{2069}{all}</a></td></tr><tr><td><img src=\"cid:10x10\" width=\"10\" height=\"10\" alt=\"logo\u{202b}{all}x\"></td></tr></table>"
    ));
    for leaf in &laid.leaves {
        for c in controls {
            assert!(!leaf.label.contains(c), "U+{:04X} in the label {:?}", c as u32, leaf.label);
            assert!(!leaf.text.contains(c), "U+{:04X} in the text {:?}", c as u32, leaf.text);
        }
    }
    assert!(laid.leaf("invoice").label.contains("invoicefdp.exe"), "{:?}", laid.leaf("invoice").label);
    assert_eq!(laid.leaf("Open").label, "Open report");
    assert_eq!(laid.leaf("logo").label, "logox");
}

// 14. Pictures that arrive later.

#[test]
fn review_14_a_picture_of_known_size_reserves_its_room_before_it_loads() {
    let html = format!(
        r#"{TABLE} width="600"><tr><td><img src="https://example.test/hero.png" width="600" height="" alt="" style="width:100%;max-width:600px;height:auto;display:block"></td></tr><tr><td style="font-size:14px;line-height:20px">Below the picture</td></tr></table>"#
    );
    let body = format!(r#"<!DOCTYPE html><html><body style="margin:0">{html}</body></html>"#);
    // Size known from an earlier load: the text is where it will stay.
    let known = lay_with(&body, gate::WIDTH, &|_| Picture::Sized(600., 300.));
    near("text below a known picture", known.text("Below the picture").y, 300.);
    // Declared width and height reserve as well.
    let declared = lay_with(&body.replace(r#"height="""#, r#"height="300""#).replace("height:auto;", ""), gate::WIDTH, &|_| Picture::Unknown);
    near("text below a declared picture", declared.text("Below the picture").y, 300.);
    // A picture that failed says so in a place of its own.
    let failed = lay_with(&body, gate::WIDTH, &|_| Picture::Failed);
    let place = failed.pictures()[0];
    assert!(place.w >= 100. && place.h >= 20., "{}x{}", place.w, place.h);
    // A blocked picture of unknown size takes no room.
    let absent = lay_with(&body, gate::WIDTH, &|_| Picture::Absent);
    near("text without the picture", absent.text("Below the picture").y, 0.);
}

#[test]
fn review_14_a_picture_inside_the_message_says_its_size_in_its_first_bytes() {
    use base64::Engine;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&600u32.to_be_bytes());
    png.extend_from_slice(&300u32.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0]);
    let src = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(&png));
    assert_eq!(engine::data_size(&src), Some((600., 300.)));
    assert_eq!(engine::data_size("https://example.test/a.png"), None);
    assert_eq!(engine::data_size("data:image/png;base64,AAAA"), None);
}

// What must stay true.

#[test]
fn a_background_attribute_survives_the_sanitizer_as_an_inert_identifier() {
    let sources = |copy: &str| -> Vec<String> {
        let (_, leaves) = tree::parse(copy).unwrap();
        leaves.iter().filter(|l| !l.src.is_empty()).map(|l| l.src.clone()).collect()
    };
    let cell = |src: &str| format!(r#"<table><tr><td background="{src}">Words</td></tr></table>"#);
    let copy = crate::provider::mime::picture_html(&cell("https://example.test/cell.png"));
    assert!(copy.contains(r#"background="picture:"#), "{copy}");
    assert!(!copy.contains("example.test"), "the copy names no address: {copy}");
    assert_eq!(sources(&copy), ["https://example.test/cell.png"]);
    // A copy stored by an earlier version has the identifier alone.
    assert_eq!(sources(&copy.replace("picture:", "")), ["https://example.test/cell.png"]);
    // What the policy doesn't allow is still dropped, and a sender can't write an identifier.
    for src in ["cell.png", "//example.test/cell.png", "http://example.test/cell.png", "javascript:alert(1)", "picture:aHR0cHM6Ly9leGFtcGxlLnRlc3QvYS5wbmc"] {
        let copy = crate::provider::mime::picture_html(&format!(r#"{}<img src="https://example.test/a.png">"#, cell(src)));
        assert!(!copy.contains("background="), "{src}: {copy}");
    }
}

#[test]
fn every_source_is_a_leaf_the_picture_policy_decides_about() {
    let html = format!(
        r##"<!DOCTYPE html><html><body style="margin:0;background-image:url(https://example.test/body.png)">{TABLE} width="600"><tr><td background="https://example.test/cell.png" style="color:#ffffff">Words<!--[if gte mso 9]><v:rect><v:fill type="tile" src="https://vml.example.test/fill.png" /></v:rect><![endif]--></td></tr><tr><td style="background:url('https://example.test/css.png') no-repeat"><img src="https://example.test/img.png" width="20" height="20" alt="x"><img src="http://plain.example.test/insecure.png" alt=""></td></tr></table></body></html>"##
    );
    let copy = crate::provider::mime::picture_html(&html);
    assert!(!copy.contains("vml.example.test"), "markup for Outlook is not carried over");
    let (_, leaves) = tree::parse(&copy).unwrap();
    let mut sources: Vec<&str> = leaves.iter().filter(|l| !l.src.is_empty()).map(|l| l.src.as_str()).collect();
    sources.sort();
    assert_eq!(
        sources,
        [
            "https://example.test/body.png",
            "https://example.test/cell.png",
            "https://example.test/css.png",
            "https://example.test/img.png",
        ],
        "the layout names every source and loads none"
    );
    // A page is laid out without a single picture being resolved.
    let mut asked = std::cell::Cell::new(0);
    let laid = lay_with(&html, gate::WIDTH, &|_| {
        asked.set(asked.get() + 1);
        Picture::Absent
    });
    assert!(*asked.get_mut() > 0);
    assert!(laid.pictures().iter().all(|p| p.w == 0. && p.h == 0.) || laid.pictures().is_empty());
}

#[test]
fn hostile_nesting_falls_back_without_deep_recursion() {
    let deep = |n: usize| format!("{}words{}", r#"<div style="padding:1px">"#.repeat(n), "</div>".repeat(n));
    assert!(tree::parse(&deep(97)).is_none(), "nesting past the limit shows rich text instead");
    assert!(tree::parse(&deep(20_000)).is_none());
    let tables = |n: usize| format!("{}words{}", "<table><tr><td>".repeat(n), "</td></tr></table>".repeat(n));
    assert!(tree::parse(&tables(5_000)).is_none());
    // The deepest tree that is accepted lays out on an ordinary test stack.
    let (tree, leaves) = tree::parse(&tables(31)).expect("31 nested tables are laid out");
    let mut shaper = gate::shaper(&root());
    let page = engine::layout(&tree, &leaves, &mut shaper, &sized, gate::WIDTH);
    assert_eq!(page.items.iter().filter(|i| i.kind == Kind::Text).count(), 1);
    let (tree, leaves) = tree::parse(&deep(96)).expect("96 nested blocks are laid out");
    let page = engine::layout(&tree, &leaves, &mut shaper, &sized, gate::WIDTH);
    assert!(page.height > 190.);
}

#[test]
fn budgets_send_oversized_mail_to_rich_text() {
    let boxes = "<div style=\"margin:0\"><p>x</p></div>".repeat(2_100);
    assert!(tree::parse(&boxes).is_none(), "too many boxes");
    let leaves = "<p style=\"margin:0\">x</p>".repeat(600);
    assert!(tree::parse(&leaves).is_none(), "too many runs of text");
    let spacers = "<div style=\"height:1px\"></div>".repeat(5_000) + "<p>x</p>";
    assert!(tree::parse(&spacers).is_none(), "too much empty markup");
    // Empty markup under that limit is still bounded: what is over is dropped.
    let some = "<div style=\"height:1px\"></div>".repeat(2_000) + "<p>x</p>";
    let (tree, _) = tree::parse(&some).expect("laid out");
    assert!(tree.root.children.len() <= 1_100, "{}", tree.root.children.len());
    let long = format!("<p style=\"margin:0\">{}</p>", "word ".repeat(crate::rich::MAX_LEN / 5 + 10));
    assert!(tree::parse(&long).is_none(), "too much text");
}

#[test]
fn the_largest_newsletter_the_reader_takes_lays_out_quickly() {
    // As large as the reader copy may be, and as senders make it: markup for
    // Outlook, a long stylesheet and tracking attributes around a few
    // hundred runs of text in nested tables.
    let row = |k: usize| {
        format!(
            r##"<!--[if mso]><table role="presentation" width="600" cellpadding="0" cellspacing="0"><tr><td style="padding:12px 16px;font-family:Arial,sans-serif;font-size:13px;line-height:19px">{}</td></tr></table><![endif]--><tr data-track="{}"><td width="30%" valign="top" style="padding:12px 16px;border-bottom:1px solid #e5e5e5;background-color:#fafafa;font-family:Arial,Helvetica,sans-serif;font-size:13px;line-height:19px;color:#333333;mso-line-height-rule:exactly;-webkit-text-size-adjust:100%">Item {k}</td><td width="70%" valign="top" style="padding:12px 16px;border-bottom:1px solid #e5e5e5;font-family:Arial,Helvetica,sans-serif;font-size:13px;line-height:19px;color:#333333;mso-line-height-rule:exactly;-webkit-text-size-adjust:100%">{TABLE} width="100%" style="border-collapse:collapse;mso-table-lspace:0pt;mso-table-rspace:0pt"><tr><td style="padding:0 0 6px;font-weight:bold;color:#111111">A product name of some length {k}</td></tr><tr><td style="padding:0;color:#666666">Delivered on a day, in a box, to a door.</td></tr></table></td></tr>"##,
            "Outlook only. ".repeat(60),
            "0123456789abcdef".repeat(40)
        )
    };
    let rows: String = (0..160).map(row).collect();
    let sheet: String = (0..1_500).map(|k| format!(".unused-{k} {{ margin:0 auto; padding:{k}px; color:#333333 }}\n")).collect();
    let html = format!(
        r##"<!DOCTYPE html><html><head><style>{sheet}</style></head><body style="margin:0;background:#f2f2f2">{TABLE} width="600" align="center" style="background:#ffffff">{rows}</table></body></html>"##
    );
    assert!(html.len() > 400_000 && html.len() <= crate::pictures::HTML_LIMIT, "{} bytes", html.len());
    // Anything larger is not laid out at all: the reader shows its rich text.
    let start = std::time::Instant::now();
    assert!(crate::provider::mime::picture_html(&html.repeat(3)).is_empty());
    assert!(start.elapsed().as_millis() < 50, "{:?}", start.elapsed());
    let start = std::time::Instant::now();
    let copy = crate::provider::mime::picture_html(&html);
    let cleaned = start.elapsed();
    assert!(copy.len() > 80_000 && copy.len() <= crate::pictures::HTML_LIMIT, "{} bytes", copy.len());
    let mut shaper = gate::shaper(&root());
    let mut best = std::time::Duration::MAX;
    let mut items = 0;
    for _ in 0..5 {
        let start = std::time::Instant::now();
        let (tree, leaves) = tree::parse(&copy).expect("within the budgets");
        let page = engine::layout(&tree, &leaves, &mut shaper, &sized, gate::WIDTH);
        best = best.min(start.elapsed());
        items = page.items.len();
    }
    println!("{} bytes, cleaned to {} in {cleaned:?}, {items} items laid out in {best:?} (best of five)", html.len(), copy.len());
    assert!(items > 600);
    // About 100 ms in a release build. The debug build only has to finish.
    let limit = if cfg!(debug_assertions) { 5_000 } else { 250 };
    assert!(best.as_millis() < limit, "{best:?}");
}

#[test]
fn a_pane_of_any_width_gets_a_page_that_fits_it() {
    let html = std::fs::read_to_string(root().join("docs/design/rendering/corpus/cerberus-hybrid.html")).unwrap();
    let mut shaper = gate::shaper(&root());
    for width in [320., 480., 680., 1200.] {
        let (page, _) = gate::page(&html, &mut shaper, width).unwrap();
        let right = page.items.iter().map(|i| i.x + i.w).fold(0f32, f32::max);
        assert!(right <= width + 1., "at {width} the page reaches {right}");
        assert!(page.height > 400.);
    }
}

#[test]
fn colours_are_the_same_in_both_themes_wherever_the_author_painted() {
    let html = std::fs::read_to_string(root().join("docs/design/rendering/corpus/cerberus-hybrid.html")).unwrap();
    let copy = crate::provider::mime::picture_html(&html);
    let (_, leaves) = tree::parse(&copy).unwrap();
    let mut authored = 0;
    for leaf in leaves.iter().filter(|l| l.src.is_empty()) {
        let s = &leaf.style;
        if s.bg.is_some() || s.over_image {
            authored += 1;
            // The same, unless the dark theme had to lighten text that was
            // too dim to read on the author's dark surface.
            let (light, dark) = (s.ink(LIGHT_PAPER), s.ink(DARK_PAPER));
            let lifted = s.bg.is_some_and(|bg| tree::contrast(light, bg) < s.wanted() && tree::contrast(dark, bg) >= tree::contrast(light, bg));
            assert!(light == dark || lifted, "{:?}: #{light:06x} and #{dark:06x}", leaf.label);
        }
    }
    assert!(authored > 10);
}

/// Arial at weight 900 is Arial Black on Windows, a face with taller
/// metrics. A bold heading laid out after such a run keeps its own leading.
#[test]
fn a_heavier_face_seen_first_does_not_lend_its_metrics_to_bold_text() {
    use super::text::{Font, Shaper};
    let system = || Shaper::new(parley::fontique::Collection::new(Default::default()), &[], 1.);
    let font = |weight| Font {
        family: "Arial".into(),
        size: 18.,
        weight,
        ..Default::default()
    };
    let alone = system().metrics(&font(700)).factor(18., 18.);
    let mut shaper = system();
    shaper.metrics(&font(900));
    let after = shaper.metrics(&font(700)).factor(18., 18.);
    assert!((alone - after).abs() < 0.001, "bold line-height factor alone {alone:.3}, after a black run {after:.3}");
}

// Seventh review.

const BARE: &str = r#"<table cellpadding="0" cellspacing="0" border="0""#;

fn finite(page: &Page) -> bool {
    page.height.is_finite()
        && page.items.iter().all(|i| {
            [i.x, i.y, i.w, i.h, i.factor, i.style.size]
                .iter()
                .chain(&i.ink)
                .chain(&i.border)
                .all(|v| v.is_finite())
        })
}

#[test]
fn seventh_02_percentage_columns_that_ask_for_everything_keep_finite_geometry() {
    let inner = format!(r#"{BARE}><tr><td width="100%">a</td><td>b</td></tr></table>"#);
    let mid = format!(r#"{BARE}><tr><td width="1%">{inner}</td><td>c</td></tr></table>"#);
    let laid = lay(&format!(r#"{BARE}><tr><td>{mid}</td><td>zed</td><td>why</td></tr></table>"#));
    assert!(finite(&laid.page), "a coordinate is not a number");
    for word in ["zed", "why"] {
        let item = laid.text(word);
        let right = item.ink[0] + item.ink[2];
        assert!(item.ink[0] >= 0. && right <= gate::WIDTH + 1., "{word} from {} to {right}", item.ink[0]);
    }
}

#[test]
fn seventh_02_random_markup_always_lays_out_with_finite_geometry() {
    let mut shaper = gate::shaper(&root());
    let mut seed: u64 = 0x9e3779b97f4a7c15;
    let mut rnd = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let tags = [
        "div", "table", "tr", "td", "th", "span", "a", "p", "center", "font", "img", "br", "li", "ul", "ol",
        "blockquote", "h1", "pre", "b", "tbody",
    ];
    let props = [
        "width:", "height:", "padding:", "margin:", "font-size:", "line-height:", "letter-spacing:", "max-width:",
        "min-width:", "min-height:", "border:", "border-width:", "border-spacing:", "float:", "display:",
        "text-align:", "direction:", "white-space:", "vertical-align:", "border-radius:", "box-sizing:", "overflow:",
        "visibility:", "background:", "word-break:", "font:",
    ];
    let values = [
        "0", "-5px", "1e30px", "4096px", "100%", "1000%", "-1000%", "10em", "100em", "0.0001px", "auto",
        "inline-block", "table-cell", "table", "block", "left", "right", "center", "rtl", "nowrap", "8", "0.1", "nan",
        "inf", "3.4e38", "calc(100% - 10px)", "1px solid red", "border-box", "hidden", "#ff0000 url(https://e.test/x)",
        "table-row", "none", "pre", "break-all", "900 99em/0 monospace",
    ];
    let attrs = [
        "width=\"", "height=\"", "colspan=\"", "rowspan=\"", "cellpadding=\"", "cellspacing=\"", "align=\"", "dir=\"",
        "size=\"",
    ];
    let avals = ["0", "65535", "100%", "1%", "99999999", "-1", "64", "center", "rtl", "auto", "7", "1e9", "50%"];
    for iteration in 0..600 {
        let mut html = String::new();
        let mut open: Vec<&str> = vec![];
        for _ in 0..10 + rnd(300) {
            match rnd(10) {
                0..=4 => {
                    let tag = tags[rnd(tags.len())];
                    let mut style = String::new();
                    for _ in 0..rnd(5) {
                        style.push_str(props[rnd(props.len())]);
                        style.push_str(values[rnd(values.len())]);
                        style.push(';');
                    }
                    let mut a = String::new();
                    for _ in 0..rnd(3) {
                        a.push(' ');
                        a.push_str(attrs[rnd(attrs.len())]);
                        a.push_str(avals[rnd(avals.len())]);
                        a.push('"');
                    }
                    let extra = match tag {
                        "img" => format!(r#" src="cid:{}x{}""#, rnd(3000), rnd(3000)),
                        "a" => r#" href="https://e.test/""#.to_string(),
                        _ => String::new(),
                    };
                    html.push_str(&format!(r#"<{tag}{a}{extra} style="{style}">"#));
                    if !matches!(tag, "img" | "br") {
                        open.push(tag);
                    }
                }
                5..=7 => html.push_str(["word ", "مرحبا ", "x", "&nbsp;", "loooooooooooooooooooooooong ", "a\n  b\t"][rnd(6)]),
                _ => {
                    if let Some(t) = open.pop() {
                        html.push_str(&format!("</{t}>"));
                    }
                }
            }
        }
        let copy = crate::provider::mime::picture_html(&html);
        let Some((tree, leaves)) = tree::parse(&copy) else {
            continue;
        };
        let page = engine::layout(&tree, &leaves, &mut shaper, &sized, [240., 680., 1200.][iteration % 3]);
        assert!(finite(&page), "case {iteration} has a coordinate that is not a number:\n{html}");
        assert_eq!(page.repaired, 0, "case {iteration} produced a number that had to be repaired:\n{html}");
    }
}

#[test]
fn seventh_04_preformatted_text_keeps_its_lines_its_spaces_and_a_fixed_pitch() {
    let laid = lay(concat!(
        r#"<div style="font-family:Arial;font-size:16px;line-height:22px;padding:16px"><p>Build report</p>"#,
        "<pre style=\"padding:12px;background:#edf1f4;font:14px monospace\">def send(job):\n    if job.ready:\n",
        "        return \"ok\"\n\nNAME      TIME\ncompile   12s\ntest       4s</pre><p>All checks passed.</p></div>"
    ));
    let leaf = laid.leaf("def send");
    assert_eq!(
        leaf.label,
        "def send(job):\n    if job.ready:\n        return \"ok\"\n\nNAME      TIME\ncompile   12s\ntest       4s"
    );
    assert_eq!(leaf.style.family(), "monospace");
    assert_eq!(leaf.style.size, 14.);
    let item = laid.text("def send");
    let line = item.h / 7.;
    assert!(item.nowrap && (15. ..=18.).contains(&line), "seven lines, each {line} tall");
    // The panel is its seven lines and 12 px of padding on each side.
    near("panel height", laid.paint(0xedf1f4).h, item.h + 24.);
    // A line longer than the pane wraps there: the page is not widened,
    // which would shrink the whole message to fit it.
    let wide = lay(&format!("<pre>{}</pre>", "x".repeat(300)));
    let long = wide.text("xxx");
    assert!(!long.nowrap && long.h > 30. && long.x + long.w <= gate::WIDTH + 0.5, "{} by {}", long.w, long.h);
    // `pre-wrap` keeps the line breaks and still wraps.
    let wrapped = lay(&format!("<div style=\"white-space:pre-wrap;width:200px\">first\nsecond {}</div>", "word ".repeat(40)));
    assert!(wrapped.leaf("first").label.starts_with("first\nsecond"), "{:?}", wrapped.leaf("first").label);
    assert!(wrapped.text("first").h > 40. && wrapped.text("first").w <= 201.);
}

#[test]
fn seventh_05_text_over_a_blocked_background_picture_is_judged_against_what_is_painted() {
    let html = r##"<!DOCTYPE html><html><body><table width="600"><tr><td background="https://e.test/hero.jpg" style="padding:20px;font-size:16px">Headline over a hero picture</td></tr><tr><td background="https://e.test/dark.jpg" bgcolor="#102030" style="color:#ffffff">White on a fallback colour</td></tr></table></body></html>"##;
    let blocked = lay_with(html, gate::WIDTH, &|_| Picture::Absent);
    let headline = blocked.text("Headline");
    assert!(headline.bare, "the picture behind the headline is not painted");
    let ink = headline.style.ink_on(DARK_PAPER, !headline.bare);
    assert!(tree::contrast(ink, DARK_PAPER) >= 3., "#{ink:06x} on the dark pane");
    assert_eq!(headline.style.ink_on(LIGHT_PAPER, !headline.bare), 0x2c2a31);
    let fallback = blocked.text("White on a fallback");
    assert_eq!(fallback.style.ink_on(DARK_PAPER, !fallback.bare), 0xffffff, "the author's colour stays on the author's fallback");
    // Once the picture is painted, the author's colours stand again.
    let shown = lay_with(html, gate::WIDTH, &|leaf| if leaf.style.is_backdrop { Picture::Sized(600., 200.) } else { Picture::Absent });
    let headline = shown.text("Headline");
    assert!(!headline.bare);
    assert_eq!(headline.style.ink_on(DARK_PAPER, !headline.bare), 0x000000);
}

#[test]
fn seventh_05_a_link_that_only_inherits_a_colour_keeps_the_link_colour() {
    let laid = lay(concat!(
        r#"<div style="font-size:9px;line-height:12px;color:#777777">You received this update. "#,
        r#"<a href="https://example.test/leave">Unsubscribe</a></div>"#,
        r#"<p style="color:#777777"><a href="https://example.test/a" style="color:#cc0000">Authored red</a></p>"#,
    ));
    assert_eq!(laid.leaf("Unsubscribe").style.link_fg, None, "grey is the paragraph's colour, not the link's");
    assert_eq!(laid.leaf("Authored red").style.link_fg, Some(0xcc0000));
}

#[test]
fn seventh_06_a_font_size_compounded_through_nesting_stays_in_range() {
    let deep = |css: &str, depth: usize| lay(&format!("{}big text here{}", format!(r#"<div style="{css}">"#).repeat(depth), "</div>".repeat(depth)));
    for depth in [3, 20, 45] {
        let laid = deep("font-size:10em", depth);
        assert_eq!(laid.leaf("big text").style.size, 160., "depth {depth}");
        assert!(finite(&laid.page));
    }
    assert_eq!(deep("font-size:1000%;padding:2em", 30).leaf("big text").style.size, 160.);
    assert_eq!(deep("font-size:0.5em", 30).leaf("big text").style.size, 1.);
    // A size of nothing is the usual way to hide a preheader. It shows nothing.
    let hidden = lay(r#"<p>Micro<span style="font-size:0">HIDDEN</span>soft</p><div style="font-size:0px">GONE<div style="font-size:14px">Back</div></div>"#);
    assert!(hidden.leaves.iter().all(|l| !l.label.contains("HIDDEN") && !l.label.contains("GONE")));
    assert_eq!(hidden.leaf("Back").style.size, 14.);
}

#[test]
fn seventh_07_a_flood_of_line_breaks_does_not_make_an_endless_page() {
    let laid = lay(&format!("<table><tr><td>first{}last</td></tr></table>", "<br>".repeat(100_000)));
    assert!(laid.text("last").y > laid.text("first").y);
    assert!(laid.page.height < 4000., "{} px of empty lines", laid.page.height);
}

#[test]
fn seventh_09_break_all_fills_each_line_like_the_browser() {
    let url = format!("https://files.example.test/share/{}", "aB27fZ90".repeat(19));
    let laid = lay(&format!(
        r#"<div style="font-family:Arial;font-size:16px;line-height:22px;padding:16px"><p>Your file is ready.</p><div style="overflow-wrap:anywhere;word-break:break-all"><a href="{url}">{url}</a></div><p>Thanks</p></div>"#
    ));
    let item = laid.text("https://files");
    near("three lines of 22", item.h, 66.);
    assert!(laid.leaf("https://files").style.break_all);
    // Without `break-all` the browser also breaks after the last slash first.
    let normal = lay(&format!(r#"<div style="font-size:16px;line-height:22px;padding:16px;overflow-wrap:anywhere">{url}</div>"#));
    near("four lines of 22", normal.text("https://files").h, 88.);
}

#[test]
fn seventh_10_a_right_to_left_list_number_carries_its_direction() {
    let laid = lay(r#"<div dir="rtl" lang="ar"><ol><li>افتح الحساب الآن</li><li>ادفع قبل الجمعة</li></ol></div><ol><li>Left to right</li></ol>"#);
    let markers: Vec<&str> = laid.page.items.iter().filter(|i| i.kind == Kind::Marker).map(|i| i.marker.as_str()).collect();
    // A right-to-left mark makes the full stop follow the digit on its left.
    assert_eq!(markers, ["\u{200f}1.", "\u{200f}2.", "1."]);
}

fn markers(page: &Page) -> Vec<&str> {
    page.items
        .iter()
        .filter(|i| i.kind == Kind::Marker)
        .map(|i| i.marker.as_str())
        .collect()
}

/// A stored copy says no number a list cannot count on from: the sanitizer
/// leaves one out that is too far from nothing, and the list starts at one.
#[test]
fn a_list_starts_at_the_number_the_sanitizer_lets_through() {
    let two = |start: &str| {
        lay(&format!(
            r#"<ol start="{start}"><li>One</li><li>Two</li></ol>"#
        ))
    };
    for (start, shown) in [
        ("1000000000", ["1000000000.", "1000000001."]),
        ("-1000000000", ["-1000000000.", "-999999999."]),
        ("1000000001", ["1.", "2."]),
        ("9223372036854775807", ["1.", "2."]),
    ] {
        assert_eq!(markers(&two(start).page), shown, "{start}");
    }
}

/// The parser counts on by itself, should such a number reach it: without
/// the check the second starts over at the lowest one, and a build that
/// checks its sums stops.
#[test]
fn ol_start_i64_max_does_not_overflow_in_tree_parse() {
    let (tree, leaves) =
        tree::parse(r#"<ol start="9223372036854775807"><li>One</li><li>Two</li></ol>"#)
            .expect("the page is read");
    let page = engine::layout(
        &tree,
        &leaves,
        &mut gate::shaper(&root()),
        &sized,
        gate::WIDTH,
    );
    assert_eq!(
        markers(&page),
        ["9223372036854775807.", "9223372036854775807."]
    );
}

// Eighth review.

#[test]
fn eighth_01_a_link_inside_a_sentence_that_may_break_anywhere_stays_a_link() {
    let laid = lay(r#"<div style="word-break:break-all;font-size:16px;line-height:22px">Download <a href="https://files.example.test/invoice">your invoice</a> today</div><div style="word-break:break-all"><a href="https://files.example.test/alone">https://files.example.test/alone</a></div><div style="word-break:break-all;line-height:22px">No link here at all</div>"#);
    let mixed = laid.leaf("Download");
    assert!(mixed.text.contains("](https://files.example.test/invoice)"), "{:?}", mixed.text);
    assert!(!mixed.plain(), "a sentence with a link in it is rich text, so the link can be followed");
    // A link on its own, and words with no link, are still plain runs that break anywhere.
    let alone = laid.leaf("https://files.example.test/alone");
    assert!(alone.plain() && alone.breaks());
    assert!(laid.leaf("No link here").plain());
}

/// A message with the place of every character, as the pointer finds it.
fn pointed(body: &str) -> (Laid, super::select::Map) {
    let html = format!(r#"<!DOCTYPE html><html><body style="margin:0;padding:0;font-family:sans-serif">{body}</body></html>"#);
    let copy = crate::provider::mime::picture_html(&html);
    let (tree, leaves) = tree::parse(&copy).expect("the message is laid out");
    let mut shaper = gate::shaper(&root());
    let mut shaped = std::collections::HashMap::new();
    let page = engine::layout_again(&tree, &leaves, &mut shaper, &sized, gate::WIDTH, &mut shaped);
    let map = super::select::Map::new(&page, &leaves, &mut shaped);
    (Laid { page, leaves }, map)
}

#[test]
fn eighth_03_every_link_says_where_it_leads_under_the_pointer() {
    let (laid, map) = pointed(
        r#"<table cellpadding="0" cellspacing="0"><tr><td><a href="https://shop.example.test/go" style="display:block;background:#123456;padding:10px 24px;color:#ffffff;text-decoration:none;line-height:20px">Shop the sale</a></td></tr><tr><td style="padding:12px 0;font-size:14px;line-height:20px">Read <a href="https://shop.example.test/terms">the terms</a> before you order.</td></tr><tr><td><a href="https://shop.example.test/lookbook"><img src="cid:200x100" width="200" height="100" alt="Lookbook" style="display:block"></a></td></tr></table>"#,
    );
    // The box of a button is the link, beside its words too.
    let button = laid.paint(0x123456);
    assert_eq!(map.link_at(button.x + 3., button.y + 3.), "https://shop.example.test/go");
    assert_eq!(map.link_at(button.x + button.w - 3., button.y + button.h - 3.), "https://shop.example.test/go");
    // In a sentence only the words of the link are.
    let sentence = laid.text("Read");
    let y = sentence.y + sentence.h / 2.;
    let under: Vec<(f32, &str)> = (0..300).map(|k| sentence.x + k as f32).map(|x| (x, map.link_at(x, y))).collect();
    assert_eq!(under[2].1, "");
    let linked: Vec<f32> = under.iter().filter(|u| !u.1.is_empty()).map(|u| u.0).collect();
    assert!(linked.len() > 40 && linked.len() < 90, "{} pixels of the line are a link", linked.len());
    assert!(under.iter().all(|u| u.1.is_empty() || u.1 == "https://shop.example.test/terms"));
    // The stretch is the words of the link, and nothing else.
    let (from, to) = (map.place(linked[0] + 1., y).unwrap(), map.place(linked[linked.len() - 1], y).unwrap());
    assert_eq!(map.text(from, to), "the terms");
    assert_eq!(map.link_at(linked[linked.len() - 1] + 12., y), "");
    assert!(map.text_at(sentence.x + 5., y) && !map.text_at(sentence.x + 5., sentence.y + sentence.h + 300.));
    // A linked picture.
    let picture = laid.page.items.iter().find(|i| i.kind == Kind::Image).unwrap();
    assert_eq!(map.link_at(picture.x + 100., picture.y + 50.), "https://shop.example.test/lookbook");
}

#[test]
fn eighth_05_one_selection_runs_through_the_whole_message() {
    let (laid, map) = pointed(
        r#"<p style="font-size:16px;line-height:22px;margin:0">Your receipt, in full.</p><table cellpadding="4" cellspacing="0" style="font-size:14px;line-height:20px"><tr><td width="200">Blue kettle</td><td width="100">19.00</td></tr><tr><td>Tea towels</td><td>7.50</td></tr></table><p style="font-size:14px;line-height:20px;margin:0">Thank you <b>very</b> much.</p>"#,
    );
    let (first, last) = map.all().unwrap();
    assert_eq!(map.text(first, last), "Your receipt, in full.\nBlue kettle\t19.00\nTea towels\t7.50\nThank you very much.");
    // Backwards is the same text.
    assert_eq!(map.text(last, first), map.text(first, last));
    // From the middle of one run to the middle of another, three rows down.
    let (kettle, thanks) = (laid.text("Blue kettle"), laid.text("Thank you"));
    let from = map.place(kettle.x + 34., kettle.y + 10.).unwrap();
    let to = map.place(thanks.x + 40., thanks.y + 10.).unwrap();
    let got = map.text(from, to);
    assert!(got.starts_with("kettle\t19.00\nTea towels\t7.50\nThank") && got.len() < 40, "{got:?}");
    // One rectangle for each line that has selected text on it.
    let marks = map.marks(from, to, 0., 100_000.);
    assert_eq!(marks.len(), 5, "{marks:?}");
    assert!(marks.iter().all(|m| m[2] > 0. && m[3] >= 20.));
    assert!(marks[0][0] > kettle.x + 20. && (marks[4][0] - thanks.x).abs() < 1. && marks[4][2] < 60.);
    // A point under the last line is the end of the message, and one above the first its start.
    assert_eq!(map.place(300., 5000.), Some(last));
    assert_eq!(map.place(0., -40.), Some(first));
    // A second press takes the word.
    let (a, b) = map.word(kettle.x + 45., kettle.y + 10.).unwrap();
    assert_eq!(map.text(a, b), "kettle");
    assert!(map.word(300., 5000.).is_none());
}

#[test]
fn eighth_05_text_read_from_the_right_is_selected_from_the_right() {
    let (laid, map) = pointed(r#"<div dir="rtl" style="font-size:16px;line-height:24px">مرحبا بكم في المتجر</div>"#);
    let run = laid.text("مرحبا");
    let y = run.y + 12.;
    let whole = map.text(map.place(run.x + run.w + 4., y).unwrap(), map.place(run.x - 4., y).unwrap());
    assert_eq!(whole, "مرحبا بكم في المتجر");
    // The first word is at the right end of the line.
    let (a, b) = map.word(run.x + run.w - 12., y).unwrap();
    assert_eq!(map.text(a, b), "مرحبا");
}

#[test]
fn eighth_14_each_line_of_a_long_address_gets_its_own_underline() {
    let html = std::fs::read_to_string(root().join("docs/design/rendering/corpus/seventh-06-url.html")).unwrap();
    let copy = crate::provider::mime::picture_html(&html);
    let (tree, leaves) = tree::parse(&copy).unwrap();
    let mut shaper = gate::shaper(&root());
    let mut shaped = std::collections::HashMap::new();
    let page = engine::layout_again(&tree, &leaves, &mut shaper, &sized, gate::WIDTH, &mut shaped);
    let item = page.items.iter().find(|i| i.kind == Kind::Text && leaves[i.leaf - 1].breaks()).unwrap();
    let metrics = shaper.metrics(&engine::font(&item.style));
    let rules = super::select::Map::rules(item, &leaves[item.leaf - 1], shaped.get_mut(&item.leaf).unwrap(), metrics);
    let lines = (item.h / 22.).round() as usize;
    assert!(lines >= 2 && rules.len() == lines, "{} lines, {} underlines", lines, rules.len());
    for (n, rule) in rules.iter().enumerate() {
        let top = item.y + n as f32 * 22.;
        assert!(rule[1] > top + 14. && rule[1] + rule[3] <= top + 22., "line {n} at {top}: {rule:?}");
        assert!(rule[0] >= item.x - 0.5 && rule[0] + rule[2] <= item.x + item.w + 0.5 && rule[3] >= 1.);
    }
    assert!(rules[0][2] > rules[lines - 1][2] + 20., "the last line is shorter: {rules:?}");
}

#[test]
fn eighth_06_a_link_coloured_like_the_words_around_it_keeps_that_colour() {
    let legal = |link: &str| {
        lay(&format!(
            r#"<div style="font-size:9px;line-height:12px;color:#777777">All rights reserved. <a {link}href="https://example.test/leave">Unsubscribe</a></div>"#
        ))
    };
    // The author coloured the link, with the same grey as the footer.
    assert_eq!(legal(r#"style="color:#777777" "#).leaf("Unsubscribe").style.link_fg, Some(0x777777));
    // What is inside the link coloured it.
    let inside = lay(r#"<p style="color:#777777"><a href="https://example.test/a"><span style="color:#777777">Inside</span></a></p>"#);
    assert_eq!(inside.leaf("Inside").style.link_fg, Some(0x777777));
    // Nobody coloured the link: it only inherits.
    assert_eq!(legal("").leaf("Unsubscribe").style.link_fg, None);
}

#[test]
fn eighth_06_the_gate_excuses_a_link_colour_only_when_the_browser_used_its_own() {
    let body = r#"<p style="margin:0;font-size:14px;line-height:20px;color:#777777"><a href="https://example.test/a">Leave</a></p>"#;
    let ink = lay(body).text("Leave").ink;
    let text = |colour: &str| serde_json::json!({"text": "Leave", "x": ink[0], "y": ink[1], "w": ink[2], "h": ink[3], "size": 14, "color": colour, "link": true});
    let reference = |colour: &str| serde_json::json!({"height": 20, "images": [], "texts": [text(colour)], "paints": []});
    // The browser's own link colour against the reader's: the reader's choice.
    let own = judged(body, reference("#0000ee"));
    assert_eq!(own.failed, 0, "{:?}", own.notes);
    // The browser shows the author's grey and the reader does not know it.
    let grey = judged(body, reference("#777777"));
    assert!(grey.notes.join("\n").contains("the browser has #777777"), "{:?}", grey.notes);
}

#[test]
fn eighth_08_preformatted_text_is_smaller_only_when_nobody_set_a_size() {
    let size = |html: &str| lay(html).leaf("x = 1").style.size;
    assert_eq!(size("<pre>x = 1</pre>"), 13.);
    assert_eq!(size(r#"<div style="font-size:16px"><pre>x = 1</pre></div>"#), 16.);
    assert_eq!(size(r#"<div style="font-size:20px"><div><pre>x = 1</pre></div></div>"#), 20.);
    // A size in percent is not a set length: the smaller default still applies.
    assert_eq!(size(r#"<div style="font-size:150%"><pre>x = 1</pre></div>"#), 19.5);
    assert_eq!(size(r#"<pre style="font-size:11px">x = 1</pre>"#), 11.);
}

#[test]
fn eighth_09_small_text_on_the_dark_pane_is_lifted_to_be_read_and_keeps_its_hue() {
    let laid = lay(r#"<div style="font-size:9px;color:#777777">Small grey</div><div style="font-size:12px;color:#8b0000">Small red</div><div style="font-size:30px;color:#777777">Large grey</div><div style="font-size:12px;color:#cfd8dc">Already light</div>"#);
    let ink = |needle: &str, paper: u32| laid.leaf(needle).style.ink_on(paper, true);
    let grey = ink("Small grey", DARK_PAPER);
    assert!(tree::contrast(grey, DARK_PAPER) >= 4.5, "#{grey:06x}: {}", tree::contrast(grey, DARK_PAPER));
    assert!(grey < 0xb0b0b0 && grey >> 16 == grey & 0xff, "still a mid grey: #{grey:06x}");
    let red = ink("Small red", DARK_PAPER);
    assert!(tree::contrast(red, DARK_PAPER) >= 4.5, "#{red:06x}: {}", tree::contrast(red, DARK_PAPER));
    let (r, g, b) = (red >> 16, red >> 8 & 0xff, red & 0xff);
    assert!(r > g + 60 && r > b + 60, "still red: #{red:06x}");
    // Large text needs less, and what could be read is not touched.
    assert_eq!(ink("Large grey", DARK_PAPER), 0x777777);
    assert_eq!(ink("Already light", DARK_PAPER), 0xcfd8dc);
    // On the light pane the author's colours are the author's.
    assert_eq!(ink("Small grey", LIGHT_PAPER), 0x777777);
    assert_eq!(ink("Small red", LIGHT_PAPER), 0x8b0000);
}

#[test]
fn eighth_11_a_flood_of_lines_inside_preformatted_text_is_capped_too() {
    for flood in ["\n".repeat(100_000), "<br>".repeat(100_000), "\r\n".repeat(50_000)] {
        let laid = lay(&format!("<pre>first{flood}last</pre>"));
        let label = &laid.leaf("first").label;
        assert!(label.ends_with("last") && label.len() < 200, "{} characters", label.len());
        assert!(laid.page.height < 1000., "{} px of empty lines", laid.page.height);
    }
    // A few empty lines are the author's.
    assert_eq!(lay("<pre>a\n\n\nb</pre>").leaf("a").label, "a\n\n\nb");
}

#[test]
fn eighth_13_hostile_tables_lay_out_without_tripping_an_assertion() {
    let mut shaper = gate::shaper(&root());
    let mut seed: u64 = 0x2545f4914f6cdd1d;
    let mut rnd = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let sizes = [
        "1%", "100%", "1000%", "0.0001%", "1e30px", "3.4e38px", "-1e30px", "0", "1e38%", "99999999px", "inf", "nan", "50%", "1px",
    ];
    for iteration in 0..1500 {
        let mut html = String::new();
        let depth = 1 + rnd(5);
        for _ in 0..depth {
            let s = |rnd: &mut dyn FnMut(usize) -> usize| sizes[rnd(sizes.len())];
            html.push_str(&format!(
                r#"<table width="{}" cellspacing="{}" cellpadding="{}" style="width:{};max-width:{};min-width:{};border-spacing:{}"><tr>"#,
                s(&mut rnd), s(&mut rnd), s(&mut rnd), s(&mut rnd), s(&mut rnd), s(&mut rnd), s(&mut rnd)
            ));
            for _ in 0..rnd(3) {
                html.push_str(&format!(
                    r#"<td width="{}" colspan="{}" style="padding:{};font-size:{};line-height:{};letter-spacing:{}">side</td>"#,
                    s(&mut rnd), 1 + rnd(70000), s(&mut rnd), s(&mut rnd), s(&mut rnd), s(&mut rnd)
                ));
            }
            html.push_str(&format!(r#"<td width="{}" height="{}" style="width:{};height:{};margin:{}">cell "#, s(&mut rnd), s(&mut rnd), s(&mut rnd), s(&mut rnd), s(&mut rnd)));
        }
        html.push_str(r#"<img src="cid:300x200" width="100%" style="max-width:1e30px"><pre>z</pre>"#);
        for _ in 0..depth {
            html.push_str("</td></tr></table>");
        }
        let copy = crate::provider::mime::picture_html(&html);
        let Some((tree, leaves)) = tree::parse(&copy) else {
            continue;
        };
        // In a debug build an assertion in the engine would stop here.
        let page = engine::layout(&tree, &leaves, &mut shaper, &sized, [240., 680., 1200.][iteration % 3]);
        assert_eq!(page.repaired, 0, "case {iteration} produced a number that had to be repaired:\n{html}");
    }
}

// Ninth review.

#[test]
fn ninth_01_a_message_of_linked_pictures_has_links_and_no_text() {
    let (laid, map) = pointed(
        r#"<a href="https://x.test/go"><img src="cid:600x400" width="600" height="400" style="display:block"></a><a href="https://x.test/box" style="display:block;background:#123456;height:40px"></a>"#,
    );
    // Nothing to select, and that stops no link.
    assert!(map.place(300., 200.).is_none() && map.all().is_none() && map.word(300., 200.).is_none());
    assert!(!map.text_at(300., 200.));
    let picture = laid.pictures()[0];
    assert_eq!(map.link_at(picture.x + 300., picture.y + 200.), "https://x.test/go");
    let button = laid.paint(0x123456);
    assert_eq!(map.link_at(button.x + 5., button.y + 20.), "https://x.test/box");
    assert_eq!(map.link_at(button.x + 5., button.y + button.h + 30.), "");
    // Both are stops for the keyboard, in the order they are read.
    let mut stops: Vec<&str> = map.stops().iter().map(|s| s.link.as_str()).collect();
    stops.dedup();
    assert_eq!(stops, ["https://x.test/go", "https://x.test/box"]);
}

#[test]
fn ninth_02_a_long_address_in_a_sentence_that_breaks_anywhere_does_not_widen_the_table() {
    let url = format!("https://files.example.test/{}", "a1b2c3d4e5".repeat(18));
    let laid = lay(&format!(
        r#"<table width="600" cellpadding="0" cellspacing="0" style="width:600px"><tr><td style="word-break:break-all;font-size:14px;line-height:20px">Or paste: <a href="{url}">{url}</a></td></tr></table>"#
    ));
    // Wider than the pane would be shown smaller: it is not.
    let right = laid.page.items.iter().map(|i| i.x + i.w).fold(0f32, f32::max);
    assert!(right <= 600.5, "the message is {right} px wide");
    let run = laid.text("Or paste");
    assert!(run.w <= 600.5 && run.h >= 60., "{} by {}", run.w, run.h);
    // Text with no link in it that breaks anywhere asked for one letter already.
    let plain = lay(&format!(
        r#"<table width="600" cellpadding="0" cellspacing="0" style="width:600px"><tr><td style="word-break:break-all;font-size:14px;line-height:20px">{url}</td></tr></table>"#
    ));
    assert!(plain.page.items.iter().map(|i| i.x + i.w).fold(0f32, f32::max) <= 600.5);
}

/// A paragraph of `count` links, mapped: the map, and how many link ranges
/// were looked at to give every character its link.
fn many_links(count: usize) -> (super::select::Map, usize) {
    let links: String = (0..count).map(|n| format!(r#"<a href="https://x.test/{n}">l{n}</a> "#)).collect();
    let html = format!(r#"<!DOCTYPE html><html><body style="margin:0"><p style="font-size:14px;line-height:20px">{links}</p></body></html>"#);
    let copy = crate::provider::mime::picture_html(&html);
    let (tree, leaves) = tree::parse(&copy).expect("the message is laid out");
    let mut shaper = gate::shaper(&root());
    let mut shaped = std::collections::HashMap::new();
    let page = engine::layout_again(&tree, &leaves, &mut shaper, &sized, gate::WIDTH, &mut shaped);
    super::select::PROBES.with(|probes| probes.set(0));
    let map = super::select::Map::new(&page, &leaves, &mut shaped);
    (map, super::select::PROBES.with(|probes| probes.get()))
}

#[test]
fn ninth_07_twice_the_links_cost_about_twice_the_work() {
    let (map, probes) = many_links(500);
    assert_eq!(map.stops().len(), 500);
    let (map, twice) = many_links(1000);
    let stops = map.stops();
    assert_eq!(stops.len(), 1000);
    assert_eq!((stops[0].link.as_str(), stops[0].label.as_str()), ("https://x.test/0", "l0"));
    assert_eq!((stops[999].link.as_str(), stops[999].label.as_str()), ("https://x.test/999", "l999"));
    // Every link is found where it is painted.
    let last = &stops[999];
    assert_eq!(map.link_at(last.rect[0] + last.rect[2] / 2., last.rect[1] + last.rect[3] / 2.), "https://x.test/999");
    // Counted, not timed: a walk over every link for every character would be four times the work.
    assert!(probes > 0 && twice < probes * 3, "{probes} lookups for 500 links and {twice} for 1000");
}

#[test]
fn ninth_07_a_character_finds_its_link_among_twenty_thousand_by_halves() {
    // More links than a laid out message can hold: the search itself.
    let count = 20_000;
    let ranges: Vec<(usize, usize, u32)> = (0..count).map(|n| (n * 10, n * 10 + 6, n as u32 + 1)).collect();
    super::select::PROBES.with(|probes| probes.set(0));
    for at in 0..count * 10 {
        let link = super::select::link_of(&ranges, at);
        let wanted = if at % 10 < 6 { (at / 10) as u32 + 1 } else { 0 };
        assert_eq!(link, wanted, "character {at}");
    }
    let probes = super::select::PROBES.with(|probes| probes.get());
    assert!(probes <= count * 10 * 16, "{probes} lookups for {} characters", count * 10);
    // Twice the links and twice the characters: a little over twice the lookups.
    let double: Vec<(usize, usize, u32)> = (0..count * 2).map(|n| (n * 10, n * 10 + 6, n as u32 + 1)).collect();
    super::select::PROBES.with(|probes| probes.set(0));
    for at in 0..count * 20 {
        super::select::link_of(&double, at);
    }
    let twice = super::select::PROBES.with(|probes| probes.get());
    assert!(twice < probes * 3, "{probes} lookups, then {twice} for twice as many");
}

#[test]
fn ninth_08_text_on_the_authors_own_dark_surface_is_made_readable_too() {
    let laid = lay(r##"<div style="background:#1b1b1b;font-size:12px;color:#555555">Dim grey</div><div style="background:#1b1b1b;font-size:12px;color:#8b0000">Dim red</div><div style="background:#1b1b1b;font-size:30px;color:#777777">Large grey</div><div style="background:#1b1b1b;font-size:12px;color:#eeeeee">Light</div><div style="background:#f4f4f4;font-size:12px;color:#999999">Grey on light</div>"##);
    let ink = |needle: &str, paper: u32| laid.leaf(needle).style.ink_on(paper, true);
    // In the dark theme dim text on the author's dark surface is lifted.
    let grey = ink("Dim grey", DARK_PAPER);
    assert!(tree::contrast(grey, 0x1b1b1b) >= 4.5, "#{grey:06x}: {}", tree::contrast(grey, 0x1b1b1b));
    assert!(grey >> 16 == grey & 0xff && grey < 0xd0d0d0, "still a grey: #{grey:06x}");
    let red = ink("Dim red", DARK_PAPER);
    assert!(tree::contrast(red, 0x1b1b1b) >= 4.5, "#{red:06x}");
    let (r, g, b) = (red >> 16, red >> 8 & 0xff, red & 0xff);
    assert!(r > g + 60 && r > b + 60, "still red: #{red:06x}");
    // In the light theme the author's colours are the author's, as the browser shows them.
    assert_eq!((ink("Dim grey", LIGHT_PAPER), ink("Dim red", LIGHT_PAPER)), (0x555555, 0x8b0000));
    for paper in [LIGHT_PAPER, DARK_PAPER] {
        // Large text needs less, and what could be read is the author's.
        assert_eq!(ink("Large grey", paper), 0x777777);
        assert_eq!(ink("Light", paper), 0xeeeeee);
        // A light surface of the author's is left to the author.
        assert_eq!(ink("Grey on light", paper), 0x999999);
    }
}

#[test]
fn ninth_09_the_empty_end_of_a_links_last_line_is_not_the_link() {
    let html = std::fs::read_to_string(root().join("docs/design/rendering/corpus/seventh-06-url.html")).unwrap();
    let copy = crate::provider::mime::picture_html(&html);
    let (tree, leaves) = tree::parse(&copy).unwrap();
    let mut shaper = gate::shaper(&root());
    let mut shaped = std::collections::HashMap::new();
    let page = engine::layout_again(&tree, &leaves, &mut shaper, &sized, gate::WIDTH, &mut shaped);
    let item = page.items.iter().find(|i| i.kind == Kind::Text && leaves[i.leaf - 1].breaks()).unwrap();
    let href = leaves[item.leaf - 1].link.clone();
    let metrics = shaper.metrics(&engine::font(&item.style));
    let rules = super::select::Map::rules(item, &leaves[item.leaf - 1], shaped.get_mut(&item.leaf).unwrap(), metrics);
    let map = super::select::Map::new(&page, &leaves, &mut shaped);
    let last = rules[rules.len() - 1];
    assert!(rules.len() >= 2 && last[2] + 20. < rules[0][2], "the last line is short: {rules:?}");
    let y = item.y + item.h - 11.;
    // On the words of the last line, and on a full line above it.
    assert_eq!(map.link_at(last[0] + last[2] / 2., y), href);
    assert_eq!(map.link_at(item.x + item.w / 2., item.y + 11.), href);
    // Beside the end of the last line there is nothing to click.
    assert_eq!(map.link_at(last[0] + last[2] + 10., y), "");
    assert_eq!(map.link_at(item.x + item.w - 2., y), "");
    // It is still text there: a drag from it selects to the end.
    assert!(map.text_at(item.x + item.w - 2., y));
}

#[test]
fn ninth_10_marks_written_on_a_letter_are_never_parted_from_it() {
    let words = "مَرْحَبًا بِكُمْ";
    let (laid, map) = pointed(&format!(r#"<div dir="rtl" style="font-size:20px;line-height:30px">{words}</div>"#));
    let run = laid.page.items.iter().find(|i| i.kind == Kind::Text).unwrap();
    let y = run.y + 15.;
    let (first, _) = map.all().unwrap();
    let mark = |c: char| ('\u{064b}'..='\u{0652}').contains(&c);
    let mut ends = std::collections::BTreeSet::new();
    let mut x = run.x;
    while x < run.x + run.w {
        let chosen = map.text(first, map.place(x, y).unwrap());
        assert!(words.starts_with(&chosen), "{chosen:?} is not the start of the line");
        let rest = &words[chosen.len()..];
        assert!(!rest.chars().next().is_some_and(mark), "a selection ended between a letter and its mark: {chosen:?}");
        ends.insert(chosen.len());
        x += 1.;
    }
    assert!(ends.len() >= 6, "the pointer found only {} places", ends.len());
    // A second press takes the word with every mark on it.
    let (a, b) = map.word(run.x + run.w - 14., y).unwrap();
    assert_eq!(map.text(a, b), "مَرْحَبًا");
}

#[test]
fn ninth_10_a_link_of_arabic_and_latin_words_is_one_link() {
    let (laid, map) = pointed(r#"<div dir="rtl" style="font-size:16px;line-height:24px">اضغط <a href="https://x.test/a">هنا now</a> للمتابعة</div>"#);
    let stops = map.stops();
    assert_eq!(stops.len(), 1);
    assert_eq!((stops[0].link.as_str(), stops[0].label.as_str()), ("https://x.test/a", "هنا now"));
    let run = laid.text("اضغط");
    let y = run.y + 12.;
    let mut words = std::collections::BTreeSet::new();
    let mut x = run.x;
    while x < run.x + run.w {
        if !map.link_at(x, y).is_empty() {
            let (a, b) = map.word(x, y).unwrap();
            words.insert(map.text(a, b));
        }
        x += 1.;
    }
    words.remove(" ");
    assert_eq!(words.into_iter().collect::<Vec<_>>(), ["now", "هنا"]);
}

#[test]
fn ninth_11_a_relative_size_on_preformatted_text_is_of_its_smaller_default() {
    let size = |html: &str| lay(html).leaf("x = 1").style.size;
    // 150% and 1.5em of the 13 px a browser gives fixed-pitch text.
    assert_eq!(size(r#"<pre style="font-size:150%">x = 1</pre>"#), 19.5);
    assert_eq!(size(r#"<div><pre style="font-size:1.5em">x = 1</pre></div>"#), 19.5);
    // Around it they are no set length either.
    assert_eq!(size(r#"<div style="font-size:1.5em"><pre>x = 1</pre></div>"#), 19.5);
    // A length is: the default gives way, and a relative size is of that length.
    assert_eq!(size(r#"<div style="font-size:20px"><pre style="font-size:150%">x = 1</pre></div>"#), 30.);
    assert_eq!(size(r#"<div style="font-size:12pt"><pre>x = 1</pre></div>"#), 16.);
}

#[test]
fn ninth_12_lines_of_nothing_but_spaces_are_empty_lines() {
    for flood in ["\n \n".repeat(100_000), " \t \n".repeat(100_000), "\r\n   ".repeat(60_000)] {
        let laid = lay(&format!("<pre>first{flood}last</pre>"));
        let label = &laid.leaf("first").label;
        assert!(label.trim_end().ends_with("last") && label.len() < 200, "{} characters", label.len());
        assert!(laid.page.height < 1000., "{} px of empty lines", laid.page.height);
    }
    // Spaces that indent a line are the author's.
    assert_eq!(lay("<pre>a\n    b\n\n  c</pre>").leaf("a").label, "a\n    b\n\n  c");
}

#[test]
fn ninth_14_marks_that_turn_text_around_never_reach_an_address() {
    for mark in ['\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}'] {
        let href = format!("https://x.test/{mark}gpj.exe");
        assert_eq!(crate::rich::url(&href).as_deref(), Some("https://x.test/gpj.exe"), "U+{:04X}", mark as u32);
    }
    let laid = lay("<p><a href=\"https://x.test/a\u{202e}gpj.exe\">Open the file</a></p>");
    let leaf = laid.leaf("Open the file");
    assert!(!leaf.link.contains('\u{202e}') && !leaf.text.contains('\u{202e}'), "{:?} {:?}", leaf.link, leaf.text);
}

#[test]
fn ninth_15_what_is_selected_stays_on_the_same_words_when_the_page_changes() {
    let body = r#"<!DOCTYPE html><html><body style="margin:0"><p style="font-size:16px;line-height:22px">Above the picture</p><img src="cid:600x300" width="600" style="display:block"><table><tr><td style="font-size:14px;line-height:20px">Blue kettle and towels</td></tr></table></body></html>"#;
    let copy = crate::provider::mime::picture_html(body);
    let (tree, leaves) = tree::parse(&copy).unwrap();
    let mut shaper = gate::shaper(&root());
    let mut shaped = std::collections::HashMap::new();
    // Before the picture is there.
    let absent = |_: &Leaf| Picture::Absent;
    let page = engine::layout_again(&tree, &leaves, &mut shaper, &absent, gate::WIDTH, &mut shaped);
    let before = super::select::Map::new(&page, &leaves, &mut shaped);
    let run = page.items.iter().find(|i| i.kind == Kind::Text && leaves[i.leaf - 1].label.contains("kettle")).unwrap();
    let (a, b) = before.word(run.x + 45., run.y + 10.).unwrap();
    assert_eq!(before.text(a, b), "kettle");
    let was = before.marks(a, b, 0., 100_000.);
    // The picture arrives, and the pane is narrower.
    let page = engine::layout_again(&tree, &leaves, &mut shaper, &sized, 420., &mut shaped);
    let after = super::select::Map::new(&page, &leaves, &mut shaped);
    assert_eq!(after.text(a, b), "kettle");
    let now = after.marks(a, b, 0., 100_000.);
    assert_eq!((was.len(), now.len()), (1, 1));
    assert!(now[0][1] > was[0][1] + 150. && (now[0][2] - was[0][2]).abs() < 0.5, "{was:?} then {now:?}");
}

#[test]
fn ninth_16_a_long_selection_is_painted_where_it_is_in_view() {
    // A message holds at most 2,000 lines as written, so the lines here
    // are wrapped ones: large words, two to a line, in one paragraph.
    let words = "abcd ".repeat(12_000);
    let (laid, map) = pointed(&format!(r#"<div style="font-size:100px;line-height:100px">{words}</div>"#));
    let lines = (laid.page.height / 100.).round() as usize;
    assert!(lines > 4500, "the paragraph has {lines} lines");
    let (first, last) = map.all().unwrap();
    // Near the end of the message, past where a list of every line used to stop.
    let bottom = laid.page.height - 2000.;
    let top = bottom - 1000.;
    let marks = map.marks(first, last, top, bottom);
    assert!(marks.len() >= 9 && marks.len() <= 13, "{} lines are painted", marks.len());
    assert!(marks.iter().all(|m| m[1] + m[3] >= top && m[1] <= bottom && m[2] > 0.));
    // Out of view nothing is painted, and what is copied is all of it.
    assert!(map.marks(first, last, laid.page.height + 5000., laid.page.height + 6000.).is_empty());
    let text = map.text(first, last);
    assert!(text.starts_with("abcd abcd ") && text.trim_end().len() == words.trim_end().len(), "{} characters", text.len());
    assert!(!map.empty(first, last) && map.empty(first, first));
}

// Tenth review.

#[test]
fn tenth_10_a_second_press_takes_a_word_as_unicode_tells_words_apart() {
    let (laid, map) = pointed(r#"<p style="font-size:16px;line-height:22px;margin:0">The kettle's price is 19.00 for naïve buyers</p>"#);
    let run = laid.text("kettle");
    let y = run.y + 11.;
    let mut words = std::collections::BTreeSet::new();
    let mut x = run.x + 1.;
    while x < run.x + run.w {
        if let Some((a, b)) = map.word(x, y) {
            words.insert(map.text(a, b));
        }
        x += 2.;
    }
    // An apostrophe inside a word, a number with its point and a letter with an accent are one word each.
    for word in ["The", "kettle's", "price", "19.00", "naïve", "buyers"] {
        assert!(words.contains(word), "{word:?} is not among {words:?}");
    }
    assert!(!words.contains("kettle") && !words.contains("19") && !words.contains("na"), "{words:?}");
}

#[test]
fn eleventh_13_a_second_press_takes_an_arabic_word_with_its_marks_beside_latin_ones() {
    // Arabic words with marks written on their letters, Latin words and a
    // number in one line that is read from right to left.
    let line = "قال مُحَمَّدٌ hello إنَّ العَرَبِيَّةَ جميلة 19.00 naïve";
    let (laid, map) = pointed(&format!(r#"<div dir="rtl" style="font-size:18px;line-height:28px">{line}</div>"#));
    let run = laid.page.items.iter().find(|i| i.kind == Kind::Text).unwrap();
    let y = run.y + 14.;
    let mut words = std::collections::BTreeSet::new();
    let mut x = run.x;
    while x < run.x + run.w {
        if let Some((a, b)) = map.word(x, y) {
            words.insert(map.text(a, b));
        }
        x += 1.;
    }
    // Every word is taken whole, whichever way it is read, with every mark on it.
    for word in ["قال", "مُحَمَّدٌ", "hello", "إنَّ", "العَرَبِيَّةَ", "جميلة", "19.00", "naïve"] {
        assert!(words.contains(word), "{word:?} is not among {words:?}");
    }
    // Nothing is taken in part, and nothing across the turn from one direction to the other.
    let mark = |c: char| ('\u{064b}'..='\u{0652}').contains(&c);
    for word in &words {
        let whole = line.split(' ').any(|w| w == word) || word.chars().all(char::is_whitespace);
        assert!(whole, "{word:?} is not a word of the line");
        assert!(!word.chars().next().is_some_and(mark), "{word:?} starts with a mark parted from its letter");
    }
}
