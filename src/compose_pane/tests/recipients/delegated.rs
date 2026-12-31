//! Writing for a shared mailbox: the sender is part of the draft, changes with the
//! user's choice alone, and shows as what it is in high contrast and in Arabic.
use super::*;
use crate::store::mailboxes::SharedMailbox;

fn shared() -> SharedMailbox {
    SharedMailbox {
        id: "m1".into(),
        address: "sales@example.test".into(),
        name: "Sales".into(),
        ..Default::default()
    }
}
/// A draft to one person on a work account that has a shared mailbox open.
fn init(delegated: bool) -> DraftInit {
    let mut init = sample_init("a1", "outlook");
    init.to = "ann@example.test".into();
    init.subject = "Offer".into();
    init.body = "Hello".into();
    init.accounts[0].shared = vec![shared()];
    if delegated {
        init.draft_base = json!({"delegatedSender":{"owner":"sales@example.test","name":"Sales","mode":"as","mount":"m1"}});
    }
    init
}
fn sender(id: u64) -> Value {
    with_session(id, |s| s.draft_base["delegatedSender"].clone()).unwrap()
}
fn window(init: DraftInit, rtl: bool, dark: bool) -> Draft {
    Draft::new(init, rtl, dark, 900., 700., 1.)
}
fn part(d: &Draft, id: &str) -> ElementHandle {
    let mut all: Vec<_> =
        ElementHandle::find_by_element_id(&d.win, &format!("ComposeIdentityBar::{id}")).collect();
    assert_eq!(all.len(), 1, "{id}");
    all.remove(0)
}

#[test]
fn delegation_survives_autosave_restart_and_popout() {
    let _l = lock_ui_test();
    let d = window(init(true), false, false);
    handle_field_edited(d.id, "delegateMode", "onBehalf");
    let (saved, _) = with_session(d.id, |s| s.build_job("draft", true, None)).unwrap();
    assert_eq!(saved["body"]["delegatedSender"]["mode"], "onBehalf");
    drop(d);
    // Opened again after a restart, from what was saved.
    let mut again = init(false);
    again.draft_base = saved["body"].clone();
    let d = window(again, false, false);
    assert_eq!(sender(d.id), saved["body"]["delegatedSender"]);
    let (sent, _) = with_session(d.id, |s| s.build_job("send", false, None)).unwrap();
    assert_eq!(
        sent["body"]["delegatedSender"],
        saved["body"]["delegatedSender"]
    );
}

#[test]
fn sender_change_invalidates_send_approval() {
    let _l = lock_ui_test();
    let d = window(init(false), false, false);
    let approve = || with_session(d.id, |s| s.send_guard_approved = Some(1)).unwrap();
    let approved = || with_session(d.id, |s| s.send_guard_approved).unwrap();
    for (field, value) in [
        ("delegate", "m1"),
        ("delegateMode", "onBehalf"),
        ("delegate", ""),
    ] {
        approve();
        handle_field_edited(d.id, field, value);
        assert_eq!(approved(), None, "{field} {value}");
    }
    assert!(sender(d.id).is_null());
    // Something that is no choice changes nothing.
    approve();
    handle_field_edited(d.id, "delegate", "unknown");
    handle_field_edited(d.id, "delegateMode", "onBehalf");
    assert_eq!(approved(), Some(1));
    assert!(sender(d.id).is_null());
}

#[test]
fn forward_preserves_source_files_after_autosave() {
    let _l = lock_ui_test();
    let mut first = init(true);
    first.draft_base["forwardSource"] = json!("v1:shared:m1:source");
    first.draft_base["attachments"] =
        json!([{"fileId":"f1","name":"plan.txt","contentType":"text/plain","contentBytes":"aGk="}]);
    let d = window(first, false, false);
    handle_field_edited(d.id, "subject", "Fwd: Offer");
    let (saved, _) = with_session(d.id, |s| s.build_job("draft", true, None)).unwrap();
    let body = &saved["body"];
    assert_eq!(body["forwardSource"], "v1:shared:m1:source");
    assert_eq!(body["attachments"][0]["name"], "plan.txt");
    assert_eq!(body["delegatedSender"]["owner"], "sales@example.test");
}

#[test]
fn a_draft_for_a_closed_mailbox_is_not_sent() {
    let _l = lock_ui_test();
    slint::platform::set_platform(Box::new(Headless)).ok();
    let ui = Desktop::new().unwrap();
    let (_host, jobs, _) = install_controlled_host(&ui);
    let mut closed = init(true);
    closed.accounts[0].shared.clear();
    let id = open_draft(closed, None);
    submit_send_action(id, PendingSend::SendNow, None);
    assert!(jobs.borrow().iter().all(|j| j.2["op"] != "send"));
    assert_eq!(
        with_session(id, |s| s.status.clone()).unwrap(),
        "This shared mailbox is no longer open in Bareed."
    );
    assert_eq!(
        sender(id)["owner"],
        "sales@example.test",
        "it does not become the user's own message"
    );
}

#[test]
fn delegated_compose_high_contrast_and_rtl_accessibility() {
    type Color = [f32; 3];
    // Dark, then light: window, ink, highlight and the text on it.
    let palettes: [(bool, Color, Color, Color, Color); 2] = [
        (
            true,
            [4., 8., 12.],
            [255., 255., 255.],
            [255., 210., 0.],
            [0., 0., 0.],
        ),
        (
            false,
            [255., 250., 239.],
            [0., 0., 0.],
            [0., 60., 140.],
            [255., 255., 255.],
        ),
    ];
    for (dark, ground, ink, highlight, highlighted_text) in palettes {
        let _l = lock_ui_test();
        let d = window(init(true), false, dark);
        let colors = d.win.global::<crate::Colors>();
        let rgb = |c: Color| slint::Color::from_rgb_u8(c[0] as u8, c[1] as u8, c[2] as u8);
        colors.set_window(rgb(ground));
        colors.set_foreground(rgb(ink));
        colors.set_highlight(rgb(highlight));
        colors.set_highlighted_text(rgb(highlighted_text));
        colors.set_high_contrast(true);
        d.tick();
        for id in ["from-chip", "as-tab", "behalf-tab"] {
            let e = part(&d, id);
            let (p, s) = (e.absolute_position(), e.size());
            let position = slint::LogicalPosition::new(p.x + s.width / 2., p.y + s.height / 2.);
            let button = PointerEventButton::Left;
            for (how, event) in [
                ("hovered", WindowEvent::PointerMoved { position }),
                ("pressed", WindowEvent::PointerPressed { position, button }),
            ] {
                d.win.window().dispatch_event(event);
                d.tick();
                let picture = d.win.window().take_snapshot().unwrap();
                let at = |x: f32, y: f32| {
                    let c = picture.as_slice()[y as usize * picture.width() as usize + x as usize];
                    [c.r, c.g, c.b].map(f32::from)
                };
                // Inside the border, and the darkest or lightest of the words.
                assert_eq!(
                    at(p.x + 5., p.y + s.height / 2.),
                    highlight,
                    "{id} {how} {dark}"
                );
                let far = |c: Color| (0..3).map(|i| (c[i] - highlight[i]).abs()).sum::<f32>();
                let words = (p.x as u32 + 6..(p.x + s.width) as u32 - 6)
                    .flat_map(|x| {
                        (p.y as u32 + 5..(p.y + s.height) as u32 - 5).map(move |y| (x, y))
                    })
                    .map(|(x, y)| at(x as f32, y as f32))
                    .max_by(|a, b| far(*a).total_cmp(&far(*b)))
                    .unwrap();
                let off = (0..3)
                    .map(|i| (words[i] - highlighted_text[i]).abs())
                    .fold(0., f32::max);
                assert!(off < 60., "{id} {how} {dark}: {words:?}");
            }
            d.win.window().dispatch_event(WindowEvent::PointerExited);
            d.tick();
        }
    }
    for rtl in [false, true] {
        let _l = crate::i18n::test_support::ScopedLang::new(if rtl {
            crate::i18n::Lang::Ar
        } else {
            crate::i18n::Lang::En
        });
        let d = window(init(true), rtl, false);
        d.win.global::<crate::Dir>().set_rtl(rtl);
        d.tick();
        let from = part(&d, "from-chip");
        assert_eq!(from.accessible_role(), Some(AccessibleRole::Combobox));
        assert_eq!(from.accessible_label().unwrap(), crate::i18n::tr("From"));
        assert!(from
            .accessible_value()
            .unwrap()
            .contains("sales@example.test"));
        let [first, second] = ["as-tab", "behalf-tab"].map(|id| part(&d, id));
        assert_eq!(
            (
                first.accessible_item_selected(),
                second.accessible_item_selected()
            ),
            (Some(true), Some(false))
        );
        assert_eq!(
            first.absolute_position().x > second.absolute_position().x,
            rtl
        );
        assert!(part(&d, "header-preview")
            .accessible_label()
            .unwrap()
            .contains("sales@example.test"));
        second.invoke_accessible_default_action();
        d.tick();
        assert_eq!(sender(d.id)["mode"], "onBehalf");
        // Now the recipients see both addresses.
        assert!(part(&d, "header-preview")
            .accessible_label()
            .unwrap()
            .contains("a1@example.test"));
    }
}

#[test]
fn a_draft_that_lost_its_shared_sender_is_not_sent_from_the_users_address() {
    let _l = lock_ui_test();
    slint::platform::set_platform(Box::new(Headless)).ok();
    let ui = Desktop::new().unwrap();
    let (_host, jobs, _) = install_controlled_host(&ui);
    for lost in [
        json!({"senderKind":"delegated"}),
        json!({"senderKind":"delegated","delegatedSender":null}),
        json!({"delegatedSender":null}),
    ] {
        let mut first = init(false);
        first.draft_base = lost.clone();
        let id = open_draft(first, None);
        submit_send_action(id, PendingSend::SendNow, None);
        assert!(jobs.borrow().iter().all(|j| j.2["op"] != "send"), "{lost}");
        let (_, index, _) = with_session(id, |s| s.identities()).unwrap();
        assert_eq!(index, -1, "{lost}: no address is shown as chosen");
        // The user's own address is theirs to choose, and then it is sent.
        handle_field_edited(id, "delegate", "");
        let (job, _) = with_session(id, |s| s.build_job("send", false, None)).unwrap();
        for field in ["senderKind", "delegatedSender"] {
            assert!(job["body"].get(field).is_none(), "{lost} {field}");
        }
    }
}

#[test]
fn identity_popup_scrolls_beyond_six_items_and_reports_accessible_index() {
    let _l = lock_ui_test();
    let mut nine = init(false);
    nine.accounts[0].shared = (1..=8)
        .map(|n| SharedMailbox {
            id: format!("m{n}"),
            address: format!("box{n}@example.test"),
            name: format!("Box {n}"),
            ..Default::default()
        })
        .collect();
    let d = window(nine, false, false);
    part(&d, "from-chip").invoke_accessible_default_action();
    d.tick();
    // Rows scrolled out of the list are not found, so each is known by its number.
    let row = |at: usize| {
        ElementHandle::find_by_element_id(&d.win, "ComposeIdentityBar::identity-row")
            .find(|r| r.accessible_item_index() == Some(at))
    };
    // Where the first row is while the list is at its top.
    d.key(Key::Home);
    d.tick();
    let top = row(0).unwrap().absolute_position().y;
    let seen = |at: usize| {
        row(at).is_some_and(|r| {
            let y = r.absolute_position().y;
            y >= top - 0.5 && y + 52. <= top + 6. * 52. + 0.5
        })
    };
    assert!((0..6).all(seen), "six rows show at once");
    assert!(!(6..9).any(seen), "the others are scrolled to");
    let named = |at: usize| {
        let keys = part(&d, "list-keys");
        assert_eq!(keys.accessible_item_index(), Some(at));
        assert_eq!(keys.accessible_item_count(), Some(9));
        assert!(seen(at), "row {at} is in view");
        let row = row(at).unwrap();
        assert_eq!(row.accessible_item_count(), Some(9));
        assert_eq!(keys.accessible_label(), row.accessible_label(), "{at}");
    };
    named(0);
    for at in 1..9 {
        d.key(Key::DownArrow);
        d.tick();
        named(at);
    }
    // The list does not wrap, and End and Home go to its ends.
    d.key(Key::DownArrow);
    d.tick();
    named(8);
    d.key(Key::Home);
    d.tick();
    named(0);
    d.key(Key::End);
    d.tick();
    named(8);
    d.key(Key::UpArrow);
    d.key(Key::Return);
    d.tick();
    assert_eq!(sender(d.id)["mount"], "m8");
}

#[test]
fn an_empty_identity_list_neither_opens_nor_breaks_the_popup() {
    let _l = lock_ui_test();
    let d = window(init(false), false, false);
    part(&d, "from-chip").invoke_accessible_default_action();
    d.tick();
    d.key(Key::End);
    d.key(Key::Escape);
    d.tick();
    // The last mailbox closes, with the keys on the last row.
    let open = with_session(d.id, |s| s.accounts.clone()).unwrap();
    let mut closed = open.clone();
    closed[0].shared.clear();
    crate::compose_pane::update_mailboxes(&closed);
    d.tick();
    let bar = ElementHandle::find_by_element_id(&d.win, "ComposeIdentityBar::from-chip").count();
    assert_eq!(bar, 0, "there is nothing to choose from");
    // Back again, the list opens at the sender that is chosen.
    crate::compose_pane::update_mailboxes(&open);
    d.tick();
    part(&d, "from-chip").invoke_accessible_default_action();
    d.tick();
    let keys = part(&d, "list-keys");
    assert_eq!(keys.accessible_item_index(), Some(1));
    assert_eq!(keys.accessible_item_count(), Some(2));
}
