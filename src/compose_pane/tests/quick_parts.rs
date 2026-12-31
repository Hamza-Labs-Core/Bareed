use super::super::quick_parts::{categories, decode, encode, insert, matching, summary, Summary};
use super::*;
use crate::rich_editor::blocks;

fn formatted() -> ClipboardPayload {
    let mut doc = RichDocument::from_plain_text("Kind regards");
    doc.select_all();
    doc.toggle_bold();
    doc.set_selection(DocSelection::collapsed(DocPos::new(0, 12)));
    doc.insert_table().unwrap();
    for (i, text) in [(1, "Item"), (2, "Price"), (3, "Paper"), (4, "12")] {
        doc.try_replace_range_in_block(i, 0, 0, text).unwrap();
    }
    doc.set_selection(DocSelection::collapsed(DocPos::new(5, 0)));
    doc.insert_picture("logo", "Our logo", Some(20), Some(10));
    doc.select_all();
    doc.copy()
}

#[test]
fn a_quick_part_keeps_formatting_tables_and_pictures() {
    let payload = formatted();
    let raw = encode(&payload, "  Sales\u{202e}\n ", |id| {
        assert_eq!(id, "logo");
        Some(("logo.png".into(), tiny_png_bytes()))
    })
    .unwrap();
    let back = decode(&raw);
    assert_eq!(back.category, "Sales");
    assert!(blocks::same(&back.payload.blocks, &payload.blocks));
    assert!(back.payload.blocks[0].style_at(1).bold);
    assert_eq!(back.payload.blocks[1].kind, BlockKind::TableHeader);
    assert_eq!(
        back.pictures,
        vec![("logo".to_owned(), "logo.png".to_owned(), tiny_png_bytes())]
    );
    let about = summary("Offer", &raw);
    assert!(about.table);
    assert_eq!(about.pictures, 1);
}

#[test]
fn templates_saved_as_text_before_still_open() {
    for raw in ["Hello\nthere", "{\"plain\":\"not one of ours\"}", "[1]"] {
        let part = decode(raw);
        assert_eq!(part.payload.plain, raw);
        assert!(part.payload.blocks.is_empty() && part.pictures.is_empty());
        assert_eq!(part.category, "");
    }
}

#[test]
fn a_missing_or_huge_picture_is_not_saved_without_a_word() {
    let payload = formatted();
    assert!(encode(&payload, "", |_| None).is_err());
    let huge = vec![0; super::super::quick_parts::MAX_PICTURE_BYTES + 1];
    let error = encode(&payload, "", |_| Some(("a.png".into(), huge.clone()))).unwrap_err();
    assert!(error.contains("5 MB"), "{error}");
}

#[test]
fn a_category_and_words_narrow_the_list() {
    let part = |name: &str, category: &str, plain: &str| Summary {
        name: name.into(),
        category: category.into(),
        plain: plain.into(),
        ..Default::default()
    };
    let all = [
        part("Offer", "Sales", "Our price list"),
        part("Thanks", "", "Thank you for the order"),
        part("ترحيب", "أهلا", "مرحبا بكم"),
    ];
    assert_eq!(categories(&all).len(), 2);
    let names = |category: Option<&str>, query: &str| -> Vec<String> {
        matching(&all, category, query)
            .into_iter()
            .map(|p| p.name.clone())
            .collect()
    };
    assert_eq!(names(None, "").len(), 3);
    assert_eq!(names(Some("Sales"), ""), ["Offer"]);
    assert_eq!(names(None, "PRICE list"), ["Offer"]);
    assert_eq!(names(None, "مرحبا"), ["ترحيب"]);
    assert!(names(Some("Sales"), "order").is_empty());
}

#[test]
fn inserting_one_brings_its_picture_as_a_file_of_the_message() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _, _) = install_controlled_host(&ui);
    let raw = encode(&formatted(), "", |_| {
        Some(("logo.png".into(), tiny_png_bytes()))
    })
    .unwrap();
    let id = open_draft(sample_init("a1", "imap"), None);
    with_session(id, |s| s.doc = RichDocument::new());
    for _ in 0..2 {
        assert!(insert(id, &raw));
    }
    with_session(id, |s| {
        s.doc.select_all();
        let ids = s.doc.copy().picture_ids();
        assert_eq!(ids.len(), 2, "each has a picture of its own");
        assert_ne!(ids[0], ids[1]);
        for id in &ids {
            assert!(s.files.iter().any(|f| f.id == *id), "{id} has no file");
        }
        assert!(s.doc.blocks().iter().any(|b| b.cell.is_some()));
        assert!(s.doc.blocks()[0].style_at(1).bold);
    })
    .unwrap();
}
