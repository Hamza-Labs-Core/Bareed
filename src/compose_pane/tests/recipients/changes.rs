//! Who a message goes to changes only by what is seen and done in the recipient field itself.
//! Most of these come from the independent review of the field.

use super::*;
use i_slint_core::window::WindowAdapterInternal;
use slint::platform::software_renderer::SoftwareRenderer;
use slint::platform::Renderer;
use std::cell::Cell;
use std::rc::Weak;

thread_local! { static SHOWN: Cell<u32> = const { Cell::new(0) }; }

/// Like the winit backend on Windows/macOS: the system draws the menu, no Slint popup, no focus change.
struct SysMenuWindow { window: slint::Window, renderer: SoftwareRenderer, size: Cell<slint::PhysicalSize> }
impl WindowAdapter for SysMenuWindow {
    fn window(&self) -> &slint::Window {
        &self.window
    }
    fn renderer(&self) -> &dyn Renderer { &self.renderer }
    fn size(&self) -> slint::PhysicalSize { self.size.get() }
    fn set_size(&self, size: slint::WindowSize) {
        let sf = self.window.scale_factor();
        self.size.set(size.to_physical(sf));
        self.window.dispatch_event(WindowEvent::Resized { size: size.to_logical(sf) });
    }
    fn internal(&self, _: i_slint_core::InternalToken) -> Option<&dyn WindowAdapterInternal> { Some(self) }
}
impl WindowAdapterInternal for SysMenuWindow {
    fn show_native_popup_menu(&self, _: vtable::VRc<i_slint_core::menus::MenuVTable>, _: slint::LogicalPosition) -> bool {
        SHOWN.with(|s| s.set(s.get() + 1));
        true
    }
}
struct SysMenu;
impl Platform for SysMenu {
    fn create_window_adapter(&self) -> std::result::Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(Rc::new_cyclic(|w: &Weak<SysMenuWindow>| SysMenuWindow {
            window: slint::Window::new(w.clone()),
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::NewBuffer),
            size: Cell::new(slint::PhysicalSize::new(640, 480)),
        }))
    }
    fn set_clipboard_text(&self, text: &str, _: Clipboard) { CLIP.with_borrow_mut(|c| *c = text.into()); }
    fn clipboard_text(&self, c: Clipboard) -> Option<String> {
        matches!(c, Clipboard::DefaultClipboard).then(|| CLIP.with_borrow(Clone::clone))
    }
}


/// A search result for what is typed in `field`, as the worker delivers it.
fn suggest(d: &Draft, field: i32, query: &str, who: &[&str]) {
    with_session(d.id, |s| s.pending_ac_gen = Some(77));
    deliver(d, field, query, who);
}
fn deliver(d: &Draft, field: i32, query: &str, who: &[&str]) {
    let items = who.iter().map(|a| (a.split('@').next().unwrap().to_owned(), a.to_string(), true)).collect();
    on_autocomplete_results(77, "a1", field, query, items, None);
    d.tick();
}
fn list_open(d: &Draft) -> bool {
    with_session(d.id, |s| s.recipients.autocomplete_field >= 0).unwrap()
}
fn focused_field(d: &Draft) -> i32 {
    with_session(d.id, |s| s.recipients.focused_field).unwrap()
}
fn combined(d: &Draft, fi: usize) -> String {
    with_session(d.id, |s| s.combined_recipient(fi)).unwrap()
}
fn refused(d: &Draft) -> bool {
    with_session(d.id, |s| s.has_invalid_recipients()).unwrap()
}
fn raw_key(d: &Draft, key: impl Into<SharedString>) {
    // Two keys taken from the queue in one go: no change handlers in between.
    let text = key.into();
    d.win.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    d.win.window().dispatch_event(WindowEvent::KeyReleased { text });
}
fn subject(d: &Draft) -> ElementHandle {
    ElementHandle::find_by_accessible_label(&d.win, "Subject").find(|e| e.size().width > 100.).unwrap()
}
fn body(d: &Draft) -> ElementHandle {
    ElementHandle::find_by_element_id(&d.win, "ComposePane::body-keys").next().unwrap()
}
fn chip(d: &Draft, address: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(&d.win, address)
        .find(|e| e.accessible_role() == Some(AccessibleRole::ListItem))
        .unwrap()
}

fn leave_after_menu(system: bool) {
    let _lock = lock_ui_test();
    if system {
        slint::platform::set_platform(Box::new(SysMenu)).unwrap();
    }
    let d = Draft::to("", false);
    d.focus();
    d.type_text("ann");
    d.click_at(&d.part("holder"), 20., PointerEventButton::Right);
    assert_eq!(SHOWN.with(Cell::get), system as u32);
    if !system {
        d.key(Key::Escape);
        d.tick();
    }
    assert_eq!((focused_field(&d), d.typed().as_str()), (0, "ann"), "the menu leaves the text alone");
    suggest(&d, 0, "ann", &["joann@example.com"]);
    assert!(list_open(&d));
    d.click_at(&subject(&d), 40., PointerEventButton::Left);
    assert_eq!((focused_field(&d), list_open(&d)), (-1, false));
    d.type_text("Hi");
    d.key(Key::Return);
    d.tick();
    assert_eq!(combined(&d, 0), "ann", "Enter in the subject changed the recipients");
    assert!(refused(&d));
}

#[test]
fn leaving_the_field_after_the_system_menu() {
    leave_after_menu(true);
}

#[test]
fn leaving_the_field_after_the_slint_menu() {
    leave_after_menu(false);
}

#[test]
fn leaving_the_field_with_the_menu_open() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    d.focus();
    d.type_text("ann@example.com");
    d.click_at(&d.part("holder"), 20., PointerEventButton::Right);
    // Beside the menu: the first click only closes it, and the field goes on.
    d.click_at(&subject(&d), 500., PointerEventButton::Left);
    assert_eq!((focused_field(&d), d.typed().as_str()), (0, "ann@example.com"));
    d.click_at(&subject(&d), 500., PointerEventButton::Left);
    assert_eq!((focused_field(&d), list_open(&d)), (-1, false));
    assert_eq!(d.chips(), ["ann@example.com"]);
}

#[test]
fn enter_in_the_message_after_pasting_from_the_system_menu() {
    let _lock = lock_ui_test();
    slint::platform::set_platform(Box::new(SysMenu)).unwrap();
    let d = Draft::to("", false);
    d.focus();
    d.click_at(&d.part("holder"), 20., PointerEventButton::Right);
    d.paste("ann@example.com"); // what the menu's Paste does
    suggest(&d, 0, "ann@example.com", &["joann@example.com", "ann@example.com"]);
    d.click_at(&body(&d), 60., PointerEventButton::Left);
    d.type_text("Hello");
    d.key(Key::Return);
    d.type_text("there");
    assert_eq!(with_session(d.id, |s| s.doc.to_plain_text()).unwrap(), "Hello\nthere");
    assert_eq!(combined(&d, 0), "ann@example.com");
}

#[test]
fn a_finished_address_gets_no_suggestions() {
    let _lock = lock_ui_test();
    for key in [Key::Return, Key::Tab] {
        let d = Draft::to("", false);
        d.focus();
        d.type_text("ann@example.com,");
        suggest(&d, 0, "ann@example.com", &["joann@example.com"]);
        assert!(!list_open(&d));
        d.key(key);
        d.tick();
        assert_eq!(d.chips(), ["ann@example.com"]);
        // The next one gets its own.
        d.focus();
        d.type_text("jo");
        suggest(&d, 0, "jo", &["joann@example.com"]);
        d.key(key);
        d.tick();
        assert_eq!(d.chips(), ["ann@example.com", "joann@example.com"]);
    }
}

#[test]
fn a_complete_address_goes_in_as_typed() {
    let _lock = lock_ui_test();
    for key in [Key::Return, Key::Tab] {
        for who in [&["joann@example.com"][..], &["joann@example.com", "ann@example.com"]] {
            let d = Draft::to("", false);
            d.focus();
            d.type_text("ann@example.com");
            suggest(&d, 0, "ann@example.com", who);
            assert!(list_open(&d));
            // The list opened under a resting pointer.
            handle_hover_autocomplete(d.id, 0);
            d.key(key);
            d.tick();
            assert_eq!(d.chips(), ["ann@example.com"], "{who:?}");
            assert!(!list_open(&d));
        }
        // Typed on before the next result came.
        let d = Draft::to("", false);
        d.focus();
        d.type_text("ann");
        suggest(&d, 0, "ann", &["joann@example.com"]);
        d.type_text("@example.com");
        d.key(key);
        d.tick();
        assert_eq!(d.chips(), ["ann@example.com"]);
    }
}

#[test]
fn a_suggestion_replaces_a_complete_address_when_picked() {
    let _lock = lock_ui_test();
    let d = Draft::to("bob@example.com", false);
    d.focus();
    d.type_text("ann@example.com");
    suggest(&d, 0, "ann@example.com", &["joann@example.com", "leann@example.com"]);
    d.key(Key::DownArrow);
    d.key(Key::Return);
    d.tick();
    assert_eq!(d.chips(), ["bob@example.com", "joann@example.com"]);
    d.focus();
    d.type_text("ann@example.com");
    suggest(&d, 0, "ann@example.com", &["joann@example.com", "leann@example.com"]);
    let row = ElementHandle::find_by_accessible_label(&d.win, "leann leann@example.com").next().unwrap();
    d.click_at(&row, 60., PointerEventButton::Left);
    assert_eq!(d.chips(), ["bob@example.com", "joann@example.com", "leann@example.com"]);
}

#[test]
fn hiding_cc_never_changes_or_hides_who_is_in_it() {
    let _lock = lock_ui_test();
    let d = Draft::to("bob@example.com", false);
    let toggle = || {
        let label = if with_session(d.id, |s| s.show_cc_bcc).unwrap() { "Hide Cc/Bcc" } else { "Cc/Bcc" };
        d.click_at(&ElementHandle::find_by_accessible_label(&d.win, label).next().unwrap(), 10., PointerEventButton::Left);
        with_session(d.id, |s| s.show_cc_bcc).unwrap()
    };
    assert!(toggle());
    let cc = || ElementHandle::find_by_element_id(&d.win, "RecipientField::holder").nth(1).unwrap();
    d.click_at(&cc(), 5., PointerEventButton::Left);
    d.type_text("ann@example.com");
    suggest(&d, 1, "ann@example.com", &["joann@example.com"]);
    assert!(list_open(&d));
    assert!(toggle(), "it holds a recipient, so it stays");
    assert!(!list_open(&d));
    assert!(!with_session(d.id, |s| s.status.is_empty()).unwrap(), "and says why");
    d.click_at(&body(&d), 60., PointerEventButton::Left);
    d.type_text("Hello");
    d.key(Key::Return);
    assert_eq!(combined(&d, 1), "ann@example.com");

    // Text that is no address keeps it open too.
    handle_remove_recipient(d.id, 1, "ann@example.com");
    d.tick();
    d.click_at(&cc(), 5., PointerEventButton::Left);
    d.type_text("ann");
    assert!(toggle());
    assert_eq!(combined(&d, 1), "ann");
    handle_remove_recipient(d.id, 1, "ann");
    d.tick();
    d.click_at(&cc(), 5., PointerEventButton::Left);
    assert_eq!(focused_field(&d), 1);
    assert!(!toggle(), "empty, it hides");
    assert_eq!(focused_field(&d), -1);
    suggest(&d, 1, "", &["joann@example.com"]);
    d.key(Key::Return);
    assert_eq!((combined(&d, 0).as_str(), combined(&d, 1).as_str()), ("bob@example.com", ""));
}

#[test]
fn suggestions_do_not_outlive_the_field() {
    let _lock = lock_ui_test();
    let open = || {
        let d = Draft::to("", false);
        d.focus();
        d.type_text("ann");
        suggest(&d, 0, "ann", &["joann@example.com"]);
        assert!(list_open(&d));
        d
    };
    let closed = |d: &Draft, how: &str| {
        assert!(!list_open(d), "{how}");
        // A result still on its way, and Enter elsewhere.
        deliver(d, 0, "ann", &["joann@example.com"]);
        assert!(!list_open(d), "{how}: late result");
    };
    let d = open();
    d.click_at(&subject(&d), 40., PointerEventButton::Left);
    closed(&d, "clicked elsewhere");
    d.key(Key::Return);
    assert_eq!(combined(&d, 0), "ann");

    let d = open();
    d.win.window().dispatch_event(WindowEvent::WindowActiveChanged(false));
    d.tick();
    closed(&d, "another window");
    d.win.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    d.key(Key::Return);
    assert_eq!(combined(&d, 0), "ann");

    let d = open();
    d.key(Key::Escape);
    d.tick();
    closed(&d, "Escape");
    d.key(Key::Return);
    assert_eq!(combined(&d, 0), "ann");

    // From one field straight to the next, whichever of them says so first.
    let d = open();
    handle_action(d.id, "toggle-cc-bcc", "");
    handle_recipient_focus(d.id, 1, true);
    handle_recipient_focus(d.id, 0, false);
    closed(&d, "the next field");
    assert_eq!((focused_field(&d), d.chips()), (1, vec!["ann".to_owned()]));
}

#[test]
fn a_long_address_among_the_suggestions_always_shows_its_domain() {
    let _lock = lock_ui_test();
    let addresses = [
        ("ann@evil-domain.test".to_owned(), true),
        (format!("ann.{}@evil-domain.test", "security.bank.example.team.".repeat(8).trim_end_matches('.')), true),
        // The end of a domain is what counts.
        (format!("ann@{}evil-domain.test", "security.bank.example.".repeat(12)), false),
    ];
    for rtl in [false, true] {
        for (field, name) in [(0, "to"), (1, "cc"), (2, "bcc")] {
            let mut whole = None;
            for (address, fits) in &addresses {
                let d = Draft::to("", rtl);
                if field > 0 {
                    handle_action(d.id, "toggle-cc-bcc", "");
                    d.tick();
                }
                handle_recipient_focus(d.id, field, true);
                handle_field_edited(d.id, name, "ann");
                suggest(&d, field, "ann", &[address.as_str()]);
                assert!(list_open(&d), "{name}");
                let one = |id: &str| {
                    let e = ElementHandle::find_by_element_id(&d.win, id).next().unwrap();
                    (e.absolute_position().x, e.absolute_position().x + e.size().width)
                };
                let [tail, domain] = ["AddressLine::tail", "AddressLine::whole"].map(one);
                let near = |a: f32, b: f32| (a - b).abs() < 1.;
                assert!(tail.0 >= 0. && tail.1 <= 640., "{name} {address}: {tail:?}");
                assert!(near(domain.1, tail.1), "{name} {address}: its end shows: {domain:?} in {tail:?}");
                assert_eq!(near(domain.0, tail.0), *fits, "{name} {address}: {domain:?} in {tail:?}");
                if *fits {
                    let width = tail.1 - tail.0;
                    assert!(width > 50. && near(*whole.get_or_insert(width), width), "{name} {address}: {width}");
                }
                // What is picked is the whole address.
                handle_pick_autocomplete(d.id, field as usize, address);
                assert!(combined(&d, field as usize).contains(address.as_str()));
            }
        }
    }
}

#[test]
fn a_long_address_on_a_recipient_always_shows_its_domain() {
    let _lock = lock_ui_test();
    let addresses = [
        ("ann@evil-domain.test".to_owned(), true),
        (format!("ann.{}@evil-domain.test", "security.bank.example.team".repeat(2)), true),
        // The end of a domain is what counts.
        (format!("ann@{}evil-domain.test", "security.bank.example.".repeat(4)), false),
    ];
    for rtl in [false, true] {
        let mut whole = None;
        for (address, fits) in &addresses {
            let d = Draft::to(address, rtl);
            let one = |id: &str| ElementHandle::find_by_element_id(&d.win, id).next().unwrap();
            let sides = |e: &ElementHandle| (e.absolute_position().x, e.absolute_position().x + e.size().width);
            let chip = one("RecipientChipBar::rc-chip");
            assert_eq!(chip.accessible_label().as_deref(), Some(address.as_str()), "read out whole");
            let (chip, text) = (sides(&chip), sides(&one("RecipientChipBar::rc-text")));
            let (tail, domain) = (sides(&one("AddressLine::tail")), sides(&one("AddressLine::whole")));
            let near = |a: f32, b: f32| (a - b).abs() < 1.;
            assert!(chip.1 - chip.0 <= 240. && text.0 > chip.0 && text.1 < chip.1, "{address}: {text:?} in {chip:?}");
            assert!(tail.0 >= text.0 - 1. && tail.1 <= text.1 + 1., "{address}: {tail:?} in {text:?}");
            assert!(near(domain.1, tail.1), "{address}: its end shows: {domain:?} in {tail:?}");
            assert_eq!(near(domain.0, tail.0), *fits, "{address}: {domain:?} in {tail:?}");
            if *fits {
                let width = tail.1 - tail.0;
                assert!(width > 50. && near(*whole.get_or_insert(width), width), "{address}: {width}");
            }
        }
    }
}

#[test]
fn suggestions_stay_with_their_draft_in_the_pane() {
    let _lock = lock_ui_test();
    slint::platform::set_platform(Box::new(Headless)).ok();
    let ui = Desktop::new().unwrap();
    let (_host, _, _) = install_controlled_host(&ui);
    let typing = |id: u64| {
        handle_recipient_focus(id, 0, true);
        handle_field_edited(id, "to", "ann");
        with_session(id, |s| s.pending_ac_gen = Some(77));
        let who = vec![("joann".to_owned(), "joann@example.com".to_owned(), true)];
        on_autocomplete_results(77, "a1", 0, "ann", who, None);
        assert_eq!(with_session(id, |s| s.recipients.autocomplete_field).unwrap(), 0);
    };
    let left = |id: u64, how: &str| {
        let now = with_session(id, |s| {
            (s.recipients.focused_field, s.recipients.autocomplete_field, s.pending_ac_gen, s.combined_recipient(0))
        });
        assert_eq!(now.unwrap(), (-1, -1, None, "ann".to_owned()), "{how}");
        assert!(!handle_recipient_key(id, 0, &char::from(Key::Return).to_string(), false, false, false));
    };
    let empty = || DraftInit { to: String::new(), ..sample_init("a1", "imap") };
    let first = open_draft(empty(), None);
    typing(first);
    let second = open_draft(empty(), None);
    left(first, "a new draft");
    typing(second);
    focus_inline_session(first);
    left(second, "another tab");
    let third = open_draft(empty(), None);
    typing(third);
    hide_inline_temporarily();
    left(third, "back to the mail");
    let fourth = open_draft(empty(), None);
    typing(fourth);
    pop_out_session(fourth);
    left(fourth, "a window of its own");

    // The other account's people are not this one's.
    let fifth = open_draft(empty(), None);
    typing(fifth);
    handle_switch_account(fifth, 1);
    let now = with_session(fifth, |s| (s.account.clone(), s.recipients.autocomplete_field, s.pending_ac_gen));
    assert_eq!(now.unwrap(), ("acct2".to_owned(), -1, None));
}

#[test]
fn pasted_lists_go_to_everyone_or_are_refused() {
    let _lock = lock_ui_test();
    // The last says whether it is clear enough to send as it is.
    let cases: &[(&str, &[&str], bool)] = &[
        ("ann@example.com; bob@example.com, cat@example.com ;dan@example.com", &["ann", "bob", "cat", "dan"], true),
        ("\"Doe, Ann\" <ann@example.com>, \"O'Neil; Bob\" <bob@example.com>", &["ann", "bob"], true),
        ("سارة أحمد <ann@example.com>؛ علي <bob@example.com>", &["ann", "bob"], true),
        ("سارة أحمد <ann@example.com>, \"علي، حسن\" <bob@example.com>", &["ann", "bob"], true),
        ("ann@example.com، bob@example.com", &["ann", "bob"], true),
        ("ann@example.com\r\nbob@example.com\r\ncat@example.com\r\n", &["ann", "bob", "cat"], true),
        ("ann@example.com\nbob@example.com", &["ann", "bob"], true),
        ("Ann <ann@example.com>\nBob <bob@example.com>", &["ann", "bob"], true),
        ("ann@example.com\tbob@example.com", &["ann", "bob"], true),
        ("Ann Lee\tann@example.com\nBob Ray\tbob@example.com", &["ann", "bob"], false),
        ("ann@example.com bob@example.com", &["ann", "bob"], true),
        ("ann@example.com،", &["ann"], true),
        ("ann@example.com, ANN@example.com, bob@example.com", &["ann", "bob"], true),
        ("ann@example.com <ann@example.com>\nbob@example.com (Bob)", &["ann", "bob"], true),
        ("ann@example.com, bob@, cat@example.com", &["ann", "bob", "cat"], false),
        ("Doe, Ann <ann@example.com>, bob@example.com", &["ann", "bob"], false),
        ("mailto:ann@example.com, <bob@example.com>", &["ann", "bob"], false),
        ("(ann@example.com), bob@example.com", &["ann", "bob"], false),
        ("bob@example.com, (ann@example.com)", &["bob", "ann"], false),
        ("bob@example.com (ann@example.com)", &["bob", "ann"], false),
        ("ann@example.com\nbob", &["ann", "bob"], false),
        ("ann@example.com, \"bob@example.com, cat@example.com", &["ann", "bob", "cat"], false),
        ("ann@example.com, <bob@example.com, cat@example.com", &["ann", "bob", "cat"], false),
        ("Team: ann@example.com, bob@example.com;", &["ann", "bob"], false),
    ];
    let mut bad = Vec::new();
    for (text, names, clear) in cases {
        let d = Draft::to("", false);
        d.focus();
        d.paste(text);
        let all = combined(&d, 0);
        for n in *names {
            if !all.to_lowercase().contains(n) {
                bad.push(format!("lost {n} of {text:?}"));
            }
        }
        if refused(&d) == *clear {
            bad.push(format!("{text:?} refused: {} ({:?} + {:?})", !clear, d.chips(), d.typed()));
        }
        if *clear {
            let to: Vec<_> = crate::provider::mime::recipients(&all).unwrap().into_iter().map(|r| r.1).collect();
            let want: Vec<_> = names.iter().map(|n| format!("{n}@example.com")).collect();
            if to != want {
                bad.push(format!("{text:?} goes to {to:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    // A name with the Arabic comma in it is still one person.
    let d = Draft::to("", false);
    d.focus();
    d.paste("علي، حسن <bob@example.com>");
    d.key(Key::Return);
    assert_eq!(d.chips(), ["علي، حسن <bob@example.com>"]);
}

#[test]
fn text_that_is_no_recipient_is_never_sent_without() {
    let _lock = lock_ui_test();
    for (typed, ok) in [
        ("bob@example.com", true),
        ("bob@example.com،", true),
        ("", true),
        ("bob", false),
        ("bob@", false),
        ("(bob@example.com)", false),
        ("()", false),
        ("\"\"", false),
        ("bob@example.com (cat@example.com)", false),
    ] {
        let d = Draft::to("ann@example.com", false);
        d.focus();
        for c in typed.chars() {
            raw_key(&d, c.to_string());
        }
        d.with_control(Key::Return);
        let (status, sending) = with_session(d.id, |s| (s.status.clone(), s.is_frozen())).unwrap();
        assert_eq!(sending, ok, "{typed:?}: {status}");
        assert!(ok || !status.is_empty());
    }
}

#[test]
fn a_paste_in_the_middle_and_over_a_selection() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    d.focus();
    d.type_text("bob@example.com");
    for _ in 0..12 {
        d.key(Key::LeftArrow);
    }
    d.paste("ann@example.com, cat@example.com, ");
    assert!(refused(&d) && combined(&d, 0).contains("bob"), "nothing of it is lost: {}", combined(&d, 0));
    let d = Draft::to("", false);
    d.focus();
    d.type_text("bob@example.com");
    d.to_line_start();
    d.paste("ann@example.com, cat@example.com, ");
    assert_eq!(combined(&d, 0), "ann@example.com, cat@example.com, bob@example.com");
    d.with_control("a");
    d.paste("dan@example.com, eve@example.com");
    assert_eq!(combined(&d, 0), "ann@example.com, cat@example.com, dan@example.com, eve@example.com");
}

#[test]
fn a_held_key_that_removed_an_address_stops_there() {
    let _lock = lock_ui_test();
    for (key, at_end) in [(Key::Backspace, true), (Key::Delete, false)] {
        let d = Draft::to("a@example.com, b@example.com", false);
        d.focus();
        d.type_text("cat@example.com");
        d.to_line(at_end);
        d.click_at(&chip(&d, "a@example.com"), 60., PointerEventButton::Left);
        d.win.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        for _ in 0..5 {
            d.repeat(key);
        }
        d.win.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        d.tick();
        assert_eq!((d.chips(), d.typed().as_str()), (vec!["b@example.com".to_owned()], "cat@example.com"));
        // Pressed anew it works on the text again.
        d.key(key);
        d.tick();
        assert_eq!(d.typed().len(), "cat@example.com".len() - 1);
    }
}

#[test]
fn arrows_at_the_start_of_typed_text() {
    let _lock = lock_ui_test();
    for rtl in [false, true] {
        let d = Draft::to("ann@example.com", rtl);
        d.focus();
        d.type_text("bob@example.com");
        d.to_line_start();
        d.key(Key::RightArrow);
        d.tick();
        assert_eq!(chip(&d, "ann@example.com").accessible_item_selected(), Some(false), "rtl={rtl}");
        d.type_text("Z");
        assert_eq!(d.typed(), "bZob@example.com");
        d.to_line_start();
        d.key(Key::LeftArrow);
        d.tick();
        assert_eq!(chip(&d, "ann@example.com").accessible_item_selected(), Some(true), "rtl={rtl}");
        d.key(Key::RightArrow);
        d.tick();
        assert_eq!(chip(&d, "ann@example.com").accessible_item_selected(), Some(false), "rtl={rtl}");
    }
}

#[test]
fn undo_never_changes_the_recipients() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    d.focus();
    d.paste("ann@example.com, bob@example.com, cat@example.com");
    for key in ["z", "y"] {
        d.with_control(key);
        assert_eq!(d.chips(), ["ann@example.com", "bob@example.com"]);
        d.typed();
    }
}

#[test]
fn removals_queued_together() {
    let _lock = lock_ui_test();
    let d = Draft::to("a@example.com, b@example.com, c@example.com, d@example.com", false);
    d.focus();
    for _ in 0..4 {
        raw_key(&d, Key::Backspace);
    }
    d.tick();
    assert_eq!(d.chips(), ["a@example.com", "b@example.com"]);
}

#[test]
fn a_saved_draft_opens_with_the_same_recipients() {
    let _lock = lock_ui_test();
    for (to, clear) in [
        ("\"Doe, Ann\" <ann@example.com>, سارة <bob@example.com>; cat@example.com", true),
        ("ann@example.com, bob", false),
    ] {
        let d = Draft::to(to, false);
        d.focus();
        d.click_at(&subject(&d), 40., PointerEventButton::Left);
        assert_eq!(combined(&d, 0), to.replace(';', ","));
        assert_eq!(refused(&d), !clear);
    }
}

#[test]
fn backspace_while_composing_leaves_the_recipients() {
    use i_slint_core::input::{InternalKeyEvent, KeyEventType};
    let _lock = lock_ui_test();
    let d = Draft::to("ann@example.com", false);
    d.focus();
    let mut e = InternalKeyEvent::default();
    e.event_type = KeyEventType::UpdateComposition;
    e.preedit_text = "سار".into();
    d.win.window().dispatch_event(WindowEvent::internal(e));
    d.tick();
    d.key(Key::Backspace);
    d.key(Key::Backspace);
    d.tick();
    assert_eq!(d.chips(), ["ann@example.com"]);
}

#[test]
fn three_recipients_take_one_row_and_a_long_list_has_a_scroll_bar() {
    let _lock = lock_ui_test();
    let three = "first.person@example.com, second.person@example.com, third.person@example.com";
    let init = DraftInit { to: three.into(), body: String::new(), ..sample_init("a1", "imap") };
    let d = Draft::new(init, false, false, 900., 600., 1.);
    d.focus();
    assert_eq!(d.part("scroll").size().height, 32.);
    d.type_text("dan@example.com");
    assert!(d.part("scroll").size().height > 50.);

    for rtl in [false, true] {
        let many = (0..54).map(|i| format!("person.number{i}@example.com")).collect::<Vec<_>>().join(", ");
        let d = Draft::to(&many, rtl);
        d.focus();
        let thumb = d.part("thumb");
        let (p, size) = (thumb.absolute_position(), thumb.size());
        let button = PointerEventButton::Left;
        let at = |y: f32| slint::LogicalPosition::new(p.x + size.width / 2., y);
        let from = p.y + size.height / 2.;
        d.win.window().dispatch_event(WindowEvent::PointerMoved { position: at(from) });
        d.win.window().dispatch_event(WindowEvent::PointerPressed { position: at(from), button });
        d.win.window().dispatch_event(WindowEvent::PointerMoved { position: at(from - 200.) });
        d.win.window().dispatch_event(WindowEvent::PointerReleased { position: at(from - 200.), button });
        d.tick();
        assert_eq!(chip(&d, "person.number0@example.com").accessible_item_index(), Some(0), "rtl={rtl}");
    }
}

#[test]
fn space_after_comma() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    d.focus();
    d.type_text("ann@example.com, ");
    suggest(&d, 0, "ann@example.com", &["joann@example.com"]);
    d.key(Key::Return);
    d.tick();
    assert_eq!(d.chips(), ["ann@example.com"]);
}

#[test]
fn keys_queued_together() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    d.focus();
    for c in "ann@example.com".chars() { raw_key(&d, c.to_string()); }
    raw_key(&d, Key::Return);
    for c in "bob@example.com".chars() { raw_key(&d, c.to_string()); }
    d.tick();
    assert_eq!((d.chips(), d.typed()), (vec!["ann@example.com".to_owned()], "bob@example.com".to_owned()));
}

#[test]
fn keys_queued_together_comma() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    d.focus();
    for c in "ann@example.com,bob@example.com;cat@example.com".chars() { raw_key(&d, c.to_string()); }
    d.tick();
    assert_eq!(combined(&d, 0), "ann@example.com, bob@example.com, cat@example.com");
}

#[test]
fn switching_windows_and_fields() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    d.focus();
    d.type_text("ann@example.com");
    d.win.window().dispatch_event(WindowEvent::WindowActiveChanged(false)); d.tick();
    d.win.window().dispatch_event(WindowEvent::WindowActiveChanged(true)); d.tick();
    d.type_text("bob@example.com");
    assert_eq!(combined(&d, 0), "ann@example.com, bob@example.com");
    d.key(Key::Tab); d.tick();
    assert_eq!(d.chips().len(), 2);
}

/// Random typing, pasting, moving and removing against a simple model: nobody disappears unasked.
#[test]
fn random_walk() {
    let _lock = lock_ui_test();
    let mut seed = 0x9E37_79B9u64;
    let mut rnd = move |n: usize| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed % n as u64) as usize };
    for round in 0..12 {
        let d = Draft::to("", round % 2 == 1);
        d.focus();
        let mut want: Vec<String> = Vec::new();
        let mut n = 0;
        for _ in 0..25 {
            let mut fresh = |k: usize| (0..k).map(|_| { n += 1; format!("p{n}@example.com") }).collect::<Vec<_>>();
            match rnd(6) {
                0 => { let v = fresh(1); d.type_text(&v[0]); d.type_text([",", ";"][rnd(2)]); want.extend(v); }
                1 => { let v = fresh(1); d.type_text(&v[0]); d.key(Key::Return); d.tick(); want.extend(v); }
                2 => { let k = 1 + rnd(5); let v = fresh(k); d.paste(&v.join([", ", ";", " ; "][rnd(3)])); want.extend(v); d.type_text(","); }
                3 => { let v = fresh(3); d.type_text(&v[0]); d.to_line_start(); d.paste(&format!("{}, {},", v[1], v[2])); want.push(v[1].clone()); want.push(v[2].clone()); want.push(v[0].clone()); d.key(Key::Return); d.tick(); }
                4 if !want.is_empty() => { d.key(Key::Backspace); d.key(Key::Backspace); want.pop(); d.tick(); }
                5 => { d.with_control("z"); if rnd(2) == 0 { d.with_control("y"); } }
                _ => {}
            }
            assert_eq!(combined(&d, 0), want.join(", "), "round {round}");
            assert_eq!(d.typed(), "");
        }
    }
}
