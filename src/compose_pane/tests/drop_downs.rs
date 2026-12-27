//! The drop-downs around a message being written: a pick leaves the text as it
//! was, and the keyboard with it.

use super::empty_clicks::{body, desktop, draft, Writing};
use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use i_slint_core::window::{PopupWindowLocation, WindowInner};
use slint::platform::{update_timers_and_animations, PointerEventButton, WindowEvent};
use slint::LogicalPosition;

fn font(id: u64) -> String {
    with_session(id, |s| s.doc.active_format().font_family).unwrap()
}
fn size(id: u64) -> u16 {
    with_session(id, |s| s.doc.active_format().font_size).unwrap()
}
fn press<W: Writing>(w: &W, key: impl Into<SharedString>) {
    let text = key.into();
    w.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    w.window().dispatch_event(WindowEvent::KeyReleased { text });
    update_timers_and_animations();
}
fn combo<W: Writing>(w: &W, label: &str) -> ElementHandle {
    let found = ElementHandle::find_by_accessible_label(w, label)
        .find(|e| e.accessible_role() == Some(AccessibleRole::Combobox));
    found.unwrap_or_else(|| panic!("no drop-down {label}"))
}
fn click_on<W: Writing>(w: &W, e: &ElementHandle) {
    let (p, s) = (e.absolute_position(), e.size());
    w.click(LogicalPosition::new(
        p.x + s.width / 2.,
        p.y + s.height / 2.,
    ));
}
/// Opens the list of a drop-down with the mouse.
fn open_list<W: Writing>(w: &W, label: &str) {
    click_on(w, &combo(w, label));
    assert_eq!(combo(w, label).accessible_expanded(), Some(true), "{label}");
}
fn row<W: Writing>(w: &W, choice: &str) -> ElementHandle {
    let found = ElementHandle::find_by_element_id(w, "DropDown::row")
        .find(|r| r.accessible_label().as_deref() == Some(choice));
    found.unwrap_or_else(|| panic!("{choice} is not in view"))
}
/// Clicks a choice in the open list. `absolute_position` is the place inside
/// the list; this click knows where in the window the list is.
fn pick<W: Writing>(w: &W, choice: &str) {
    row(w, choice).mock_single_click(PointerEventButton::Left);
    update_timers_and_animations();
}
/// Where the open list starts in the window.
fn list_top<W: Writing>(w: &W) -> f32 {
    let window = WindowInner::from_pub(w.window());
    let popups = window.active_popups();
    match popups.last().expect("an open list").location {
        PopupWindowLocation::ChildWindow(at) => at.y,
        PopupWindowLocation::TopLevel(_) => panic!("the list has a window of its own"),
    }
}
/// A message in its own window.
fn window(height: u32) -> (u64, ComposeWindow) {
    let id = open_draft(draft(), None);
    pop_out_session(id);
    let win = draft_window(id);
    win.window()
        .set_size(slint::PhysicalSize::new(1000, height));
    win.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    update_timers_and_animations();
    (id, win)
}

/// The editor keeps only fonts it knows: one that is offered has to be one.
#[test]
fn every_font_on_offer_can_be_used() {
    for font in crate::signature::FONTS {
        assert_eq!(
            crate::rich_editor::sanitize_font_family(font).as_deref(),
            Some(font)
        );
    }
}

#[test]
fn a_font_picked_with_the_keys_leaves_the_selected_text() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let (id, win) = window(700);
    win.click_in("Message body");
    win.with_control("a");
    open_list(&win, "Font");
    press(&win, Key::DownArrow);
    assert_eq!(font(id), "", "only highlighted");
    // Enter is held down a little long.
    let enter = SharedString::from(Key::Return);
    win.window().dispatch_event(WindowEvent::KeyPressed {
        text: enter.clone(),
    });
    for _ in 0..3 {
        win.window().dispatch_event(WindowEvent::KeyPressRepeated {
            text: enter.clone(),
        });
    }
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text: enter });
    update_timers_and_animations();
    assert_eq!(body(id), "Hello");
    assert_eq!(font(id), "Alexandria");
    assert_eq!(combo(&win, "Font").accessible_expanded(), Some(false));
    // The text has the keyboard, and is still selected.
    win.type_text("Bye");
    assert_eq!(body(id), "Bye");
}

#[test]
fn after_a_pick_with_the_mouse_typing_goes_on_in_the_message() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let (id, win) = window(700);
    for (n, (label, choice)) in [
        ("Font", "Arial"),
        ("Font size", "18"),
        ("Proofing language", "English"),
    ]
    .iter()
    .enumerate()
    {
        // Later than a double click, which would select the last word typed.
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(500));
        win.click_in("Message body");
        open_list(&win, label);
        pick(&win, choice);
        assert_eq!(
            combo(&win, label).accessible_expanded(),
            Some(false),
            "{label}"
        );
        win.type_text("x y");
        assert_eq!(
            body(id).matches("x y").count(),
            n + 1,
            "{label}: {:?}",
            body(id)
        );
        assert_eq!(
            combo(&win, label).accessible_value().as_deref(),
            Some(*choice)
        );
    }
    assert_eq!((font(id).as_str(), size(id)), ("Arial", 18));
}

#[test]
fn escape_leaves_the_font_as_it_was() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let (id, win) = window(700);
    win.click_in("Message body");
    win.with_control("a");
    let before = with_session(id, |s| s.doc.revision()).unwrap();
    open_list(&win, "Font");
    press(&win, Key::DownArrow);
    press(&win, Key::Escape);
    assert_eq!(font(id), "");
    assert_eq!(
        combo(&win, "Font").accessible_value().as_deref(),
        Some("Default")
    );
    assert_eq!(with_session(id, |s| s.doc.revision()).unwrap(), before);
    assert_eq!(body(id), "Hello");
}

/// Tab picks too, and the keyboard stays in the toolbar, one field further.
#[test]
fn tab_goes_from_the_font_to_its_size() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let (id, win) = window(700);
    win.click_in("Message body");
    win.with_control("a");
    open_list(&win, "Font");
    // The letter goes to the second font with it.
    press(&win, "a");
    press(&win, "a");
    press(&win, Key::Tab);
    assert_eq!(font(id), "Arial");
    press(&win, Key::F4);
    assert_eq!(combo(&win, "Font size").accessible_expanded(), Some(true));
    press(&win, Key::Escape);
    assert_eq!(body(id), "Hello");
}

/// Nine sizes, eight of them in view, also where the window has no room below.
#[test]
fn a_long_list_near_the_edge_shows_the_highlighted_choice() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    for near_the_edge in [false, true] {
        let (id, win) = window(700);
        win.click_in("Message body");
        win.with_control("a");
        let mut height = 700;
        if near_the_edge {
            let field = combo(&win, "Font size");
            height = (field.absolute_position().y + field.size().height) as u32 + 60;
            win.window()
                .set_size(slint::PhysicalSize::new(1000, height));
            update_timers_and_animations();
        }
        open_list(&win, "Font size");
        for (key, choice) in [(Key::End, "36"), (Key::Home, "10")] {
            press(&win, key);
            update_timers_and_animations();
            let row = row(&win, choice);
            let (inside, tall) = (row.absolute_position().y, row.size().height);
            assert!(
                inside >= 0. && inside + tall <= 8. * tall + 8.,
                "{choice} at {inside} of the list"
            );
            let top = list_top(&win) + inside;
            assert!(
                top >= 0. && top + tall <= height as f32,
                "{choice} at {top} of {height}"
            );
        }
        press(&win, Key::End);
        update_timers_and_animations();
        pick(&win, "36");
        assert_eq!(size(id), 36, "window {height} high");
        assert_eq!(body(id), "Hello");
    }
}

#[test]
fn a_refused_account_is_not_shown_as_chosen() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    let account = |id: u64| with_session(id, |s| s.account.clone()).unwrap();
    let label = |place: usize| with_session(id, |s| s.accounts[place].label.clone()).unwrap();
    let choose = |choice: &str| {
        open_list(&ui, "From account");
        pick(&ui, choice);
    };
    choose(&label(1));
    assert_eq!(account(id), "acct2");
    assert_eq!(
        combo(&ui, "From account").accessible_value().as_deref(),
        Some(label(1).as_str())
    );

    // The first account is being removed, so the message can't go back to it.
    assert!(begin_account_removal("a1"));
    choose(&label(0));
    finish_account_removal("a1", false);
    let status = with_session(id, |s| s.status.clone()).unwrap();
    assert!(status.contains("being removed"), "{status:?}");
    assert_eq!(account(id), "acct2");
    assert_eq!(
        combo(&ui, "From account").accessible_value().as_deref(),
        Some(label(1).as_str())
    );
}

#[test]
fn typing_after_a_pick_goes_to_the_message_and_not_to_another_account() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    crate::drop_down::install(&ui.global::<crate::DropDownKeys>());
    let id = open_draft(draft(), None);
    let (first, second) = with_session(id, |s| {
        // The letters typed below start the name of the first one.
        s.accounts[0].label = "home@example.test".into();
        s.static_models_rev += 1;
        (s.accounts[0].label.clone(), s.accounts[1].label.clone())
    })
    .unwrap();
    refresh_session(id);
    update_timers_and_animations();
    let account = |id: u64| with_session(id, |s| s.account.clone()).unwrap();
    open_list(&ui, "From account");
    pick(&ui, &second);
    ui.type_text("h m ");
    assert_eq!(account(id), "acct2");
    assert!(body(id).contains("h m "), "{:?}", body(id));

    // Opened and left with Escape, the box has the keyboard: still nothing changes.
    open_list(&ui, "From account");
    press(&ui, Key::Escape);
    ui.type_text("h");
    assert_eq!(account(id), "acct2");
    let shown = combo(&ui, "From account").accessible_value();
    assert_eq!(shown.as_deref(), Some(second.as_str()));
    assert_ne!(first, second);
}

#[test]
fn a_size_that_is_not_in_the_list_stays_until_one_is_chosen() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    for closer in [Key::Return, Key::Tab] {
        let (id, win) = window(700);
        win.click_in("Message body");
        with_session(id, |s| {
            s.doc.select_all();
            s.doc.set_font_size(Some(11));
        });
        refresh_session(id);
        update_timers_and_animations();
        assert_eq!(
            combo(&win, "Font size").accessible_value().as_deref(),
            Some("11")
        );
        let before = with_session(id, |s| s.doc.revision()).unwrap();
        open_list(&win, "Font size");
        let keys: Vec<_> = ElementHandle::find_by_element_id(&win, "DropDown::list-keys").collect();
        assert_eq!(keys.len(), 1);
        assert_eq!(
            keys[0].accessible_label().as_deref(),
            Some("Font size"),
            "nothing is highlighted"
        );
        assert_eq!(keys[0].accessible_item_selected(), Some(false));
        press(&win, closer);
        assert_eq!(combo(&win, "Font size").accessible_expanded(), Some(false));
        assert_eq!(size(id), 11);
        assert_eq!(with_session(id, |s| s.doc.revision()).unwrap(), before);
        // The first arrow down starts at the top.
        open_list(&win, "Font size");
        press(&win, Key::DownArrow);
        press(&win, Key::Return);
        assert_eq!(size(id), 10);
        assert_eq!(body(id), "Hello");
    }
}

#[test]
fn a_selection_in_two_fonts_keeps_them_when_nothing_is_chosen() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let fonts = |id: u64| {
        with_session(id, |s| {
            let spans = s.doc.blocks()[0].spans.iter();
            spans
                .filter_map(|span| span.style.font_family.clone())
                .collect::<Vec<_>>()
        })
        .unwrap()
    };
    for closer in [SharedString::from(Key::Return), " ".into(), Key::Tab.into()] {
        let (id, win) = window(700);
        win.click_in("Message body");
        with_session(id, |s| {
            for (from, to, font) in [(0, 2, "Arial"), (2, 5, "Georgia")] {
                s.doc.set_selection(DocSelection {
                    anchor: DocPos::new(0, from),
                    focus: DocPos::new(0, to),
                });
                s.doc.set_font_family(Some(font.to_owned()));
            }
            s.doc.select_all();
        });
        refresh_session(id);
        update_timers_and_animations();
        assert_eq!(fonts(id), ["Arial", "Georgia"]);
        open_list(&win, "Font");
        press(&win, closer);
        assert_eq!(fonts(id), ["Arial", "Georgia"]);
        assert_eq!(body(id), "Hello");
    }
}

#[test]
fn size_and_language_are_picked_with_the_keys_and_a_font_from_an_arabic_keyboard() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let (id, win) = window(700);
    win.click_in("Message body");
    win.with_control("a");
    // The key of "g" writes "\u{644}" on an Arabic keyboard.
    for (label, typed) in [
        ("Font", SharedString::from("\u{644}")),
        ("Font size", Key::DownArrow.into()),
        ("Proofing language", Key::DownArrow.into()),
    ] {
        open_list(&win, label);
        press(&win, typed);
        press(&win, Key::Return);
        assert_eq!(
            combo(&win, label).accessible_expanded(),
            Some(false),
            "{label}"
        );
        assert_eq!(body(id), "Hello", "{label}");
    }
    assert_eq!((font(id).as_str(), size(id)), ("Georgia", 16));
    assert_eq!(with_session(id, |s| s.spell_lang.as_key()).unwrap(), "en");
    // The selected text has the keyboard again.
    win.type_text("Bye");
    assert_eq!(body(id), "Bye");
}

#[test]
fn paragraph_style_keyboard_pick_keeps_body_focus() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let (id, win) = window(800);
    win.click_in("Message body");
    win.with_control("a");
    open_list(&win, "Paragraph style");
    press(&win, Key::DownArrow);
    press(&win, Key::Return);
    assert_eq!(
        with_session(id, |s| s.doc.blocks()[0].kind),
        Some(BlockKind::Heading(1))
    );
    win.type_text("New");
    assert_eq!(body(id), "New");
}
