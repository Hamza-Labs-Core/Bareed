use super::*;

#[test]
fn arabic_review_selects_exact_ranges_and_preserves_ignored_text() {
    let _lock = lock_ui_test();
    crate::i18n::set_lang(crate::i18n::Lang::Ar);
    let mut init = sample_init("a1", "imap");
    init.default_rtl = true;
    let mut s = DraftSession::from_init(1, init);
    s.doc = RichDocument::from_plain_text("مرحبا مرحبا هذه كتاب 123 a@example.org");
    s.review_action("grammar", "");
    assert!(!s.doc.selection.is_collapsed());
    s.review_action("grammar-ignore", "");
    s.review_action("review-fix", "");
    assert_eq!(
        s.doc.to_plain_text(),
        "مرحبا مرحبا هذا كتاب 123 a@example.org"
    );
    assert!(s.doc.blocks()[0].resolved_rtl(false));
    s.doc = RichDocument::from_plain_text("He are ready ,today");
    s.spell_lang = SpellLang::English;
    for _ in 0..3 {
        s.review_action("grammar", "");
        s.review_action("review-fix", "");
    }
    assert_eq!(s.doc.to_plain_text(), "He is ready, today");
}

#[test]
fn review_jumps_to_subject_contrast_and_unlabelled_rows() {
    let _lock = lock_ui_test();
    let mut s = DraftSession::from_init(1, sample_init("a1", "imap"));
    s.subject.clear();
    s.doc = RichDocument::from_plain_text("Name | Value");
    s.doc.select_all();
    s.doc.set_color(Some(0xeeeeee));
    s.review_action("style", "6");
    s.review_action("check-access", "");
    assert!(s.review.subject);
    s.subject = "Report".into();
    s.review_action("check-access", "");
    s.review_action("review-fix", "");
    // Each part between bars is a cell of its own now.
    for (i, text) in ["Name", "Value"].iter().enumerate() {
        assert_eq!(s.doc.blocks()[i].kind, BlockKind::TableHeader);
        assert_eq!(s.doc.blocks()[i].text, *text);
    }
    for i in 0..2 {
        s.review_action("check-access", "");
        s.review_action("review-fix", "");
        assert_eq!(s.doc.blocks()[i].spans[0].style.color, Some(0));
    }
    s.review_action("check-access", "");
    assert_eq!(s.status, i18n::tr("No accessibility issues found."));
}

#[test]
fn table_format_painter_and_alt_survive_draft_and_send_export() {
    let _lock = lock_ui_test();
    let mut s = DraftSession::from_init(1, sample_init("a1", "imap"));
    s.subject = "Report".into();
    s.doc = RichDocument::from_plain_text("Report");
    s.doc.select_all();
    s.review_action("style", "2");
    s.doc.toggle_bold();
    s.review_action("copy-format", "");
    s.review_action("insert-table", "");
    for (i, value) in [(1, "الاسم"), (2, "العدد"), (3, "Item"), (4, "123")] {
        s.doc.try_replace_range_in_block(i, 0, 0, value).unwrap();
    }
    s.doc.set_selection(DocSelection {
        anchor: DocPos::new(3, 0),
        focus: DocPos::new(3, 4),
    });
    s.review_action("apply-format", "");
    assert!(s.doc.blocks()[3].style_at(1).bold);
    s.doc
        .set_selection(DocSelection::collapsed(DocPos::new(5, 0)));
    s.doc.try_insert_picture("pic1", "", None, None).unwrap();
    s.review_action("check-access", "");
    assert_eq!(s.review.alt.as_deref(), Some(""));
    assert_eq!(s.doc.selection.anchor.block, 5);
    s.review_action("save-alt", "صورة 123");
    let mut draft = serde_json::json!({"attachments":[{"fileId":"pic1"}]});
    s.doc.save_to_draft(&mut draft);
    let reopened = RichDocument::try_open_from_draft("", &draft).unwrap();
    assert_eq!(reopened.blocks()[1].kind, BlockKind::TableHeader);
    crate::compose::finish(&mut draft).unwrap();
    let html = draft["html"].as_str().unwrap();
    for fragment in [
        "<h2",
        "<table",
        "<th",
        "<td",
        "الاسم",
        "Item",
        "alt=\"صورة 123\"",
        "cid:pic1@bareed",
    ] {
        assert!(html.contains(fragment), "{fragment}: {html}");
    }
}

#[test]
fn stale_alt_and_grammar_actions_cannot_change_other_text() {
    let _lock = lock_ui_test();
    let mut s = DraftSession::from_init(1, sample_init("a1", "imap"));
    s.doc = RichDocument::from_plain_text("he are");
    s.review_action("grammar", "");
    s.doc.select_all();
    s.doc.insert_text("replacement");
    s.review_action("review-fix", "");
    assert_eq!(s.doc.to_plain_text(), "replacement");
    s.doc
        .try_insert_picture("photo", "original", None, None)
        .unwrap();
    s.review_action("edit-alt", "");
    s.doc.select_all();
    s.review_action("save-alt", "wrong");
    assert!(s.doc.to_html().unwrap().contains("original"));
}
