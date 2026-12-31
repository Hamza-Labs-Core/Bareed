//! The To, Cc and Bcc fields, typed into with the real software renderer (still headless)
//! so that widths, wrapping and the caret are those a user sees.

use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Clipboard, Platform, PointerEventButton, WindowAdapter, WindowEvent};

thread_local! { static CLIP: RefCell<String> = const { RefCell::new(String::new()) }; }

mod changes;
mod delegated;

struct Headless;
impl Platform for Headless {
    fn create_window_adapter(&self) -> std::result::Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
    fn set_clipboard_text(&self, text: &str, _: Clipboard) {
        CLIP.with_borrow_mut(|c| *c = text.into());
    }
    fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
        matches!(clipboard, Clipboard::DefaultClipboard).then(|| CLIP.with_borrow(Clone::clone))
    }
}

struct Draft {
    win: ComposeWindow,
    id: u64,
    _ui: Desktop,
    _host: HostGuard,
}

impl Draft {
    fn new(init: DraftInit, rtl: bool, dark: bool, width: f32, height: f32, scale_factor: f32) -> Self {
        slint::platform::set_platform(Box::new(Headless)).ok();
        crate::i18n::register_bundled_fonts();
        let ui = Desktop::new().unwrap();
        ui.set_rtl(rtl);
        ui.set_dark(dark);
        let (host, _, _) = install_controlled_host(&ui);
        let id = open_draft(init, None);
        pop_out_session(id);
        let win = draft_window(id);
        win.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        win.window().set_size(slint::LogicalSize::new(width, height));
        win.show().unwrap();
        win.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
        let draft = Self { win, id, _ui: ui, _host: host };
        // Slint can only be told the language once there is a component.
        slint::select_bundled_translation(crate::i18n::current_lang().slint_code()).unwrap();
        draft.tick();
        draft
    }
    fn to(to: &str, rtl: bool) -> Self {
        Self::new(DraftInit { to: to.into(), body: String::new(), ..sample_init("a1", "imap") }, rtl, false, 640., 480., 1.)
    }
    fn tick(&self) {
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            self.win.window().take_snapshot().unwrap();
        }
    }
    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.win.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.win.window().dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    }
    fn repeat(&self, key: Key) {
        self.win.window().dispatch_event(WindowEvent::KeyPressRepeated { text: key.into() });
        slint::platform::update_timers_and_animations();
    }
    fn type_text(&self, text: &str) {
        for c in text.chars() {
            self.key(c.to_string());
        }
        self.tick();
    }
    fn paste(&self, text: &str) {
        CLIP.with_borrow_mut(|c| *c = text.into());
        self.with_control("v");
    }
    fn with_control(&self, key: impl Into<SharedString>) {
        self.win.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
        self.key(key);
        self.win.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        self.tick();
    }
    /// Home and End leave the caret alone on macOS. Cmd with an arrow moves it there, and
    /// Slint calls that key Control.
    fn to_line(&self, end: bool) {
        match (cfg!(target_os = "macos"), end) {
            (true, false) => self.with_control(Key::LeftArrow),
            (true, true) => self.with_control(Key::RightArrow),
            (false, false) => self.key(Key::Home),
            (false, true) => self.key(Key::End),
        }
        self.tick();
    }
    fn to_line_start(&self) {
        self.to_line(false);
    }
    fn to_line_end(&self) {
        self.to_line(true);
    }
    fn part(&self, id: &str) -> ElementHandle {
        ElementHandle::find_by_element_id(&self.win, &format!("RecipientField::{id}")).next().unwrap()
    }
    fn click_at(&self, e: &ElementHandle, x: f32, button: PointerEventButton) {
        let p = e.absolute_position();
        let position = slint::LogicalPosition::new(p.x + x, p.y + e.size().height / 2.);
        self.win.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        self.win.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        self.tick();
    }
    fn focus(&self) {
        self.click_at(&self.part("holder"), 5., PointerEventButton::Left);
    }
    fn chips(&self) -> Vec<String> {
        with_session(self.id, |s| s.committed_recipients[0].clone()).unwrap()
    }
    fn typed(&self) -> String {
        let kept = with_session(self.id, |s| s.recipient_inputs[0].clone()).unwrap();
        assert_eq!(self.part("input").accessible_value().unwrap(), kept, "the input shows what is kept");
        kept
    }
    fn announced(&self) -> bool {
        ElementHandle::find_by_accessible_label(&self.win, "Recipient b@example.com selected. Press Backspace to remove.")
            .next()
            .is_some()
    }
    fn assert_input_in_view(&self) {
        let (field, input) = (self.part("scroll"), self.part("holder"));
        let (top, y) = (field.absolute_position().y, input.absolute_position().y);
        assert!(y >= top && y + input.size().height <= top + field.size().height, "input {y} in field {top} {:?}", field.size());
    }
}

#[test]
fn typing_after_a_paste_goes_on_at_its_end() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    d.focus();
    d.paste("ann@example.com, bob@example.com, cat@example.com");
    assert_eq!(d.typed(), "cat@example.com");
    d.type_text(", dan@example.com,");
    assert_eq!(d.chips(), ["ann@example.com", "bob@example.com", "cat@example.com", "dan@example.com"]);
    assert_eq!(d.typed(), "");
}

#[test]
fn typing_after_a_pasted_list_ending_with_a_comma_starts_afresh() {
    let _lock = lock_ui_test();
    // Once with nothing typed before, once after a first address: the kept text is "" both times.
    let d = Draft::to("", false);
    d.focus();
    d.paste("ann@example.com, bob@example.com,");
    assert_eq!(d.typed(), "");
    d.type_text("dan@example.com,");
    assert_eq!(d.chips(), ["ann@example.com", "bob@example.com", "dan@example.com"]);
    d.paste("eve@example.com;");
    d.type_text("fay@example.com");
    assert_eq!(d.typed(), "fay@example.com");
    assert_eq!(d.chips().last().unwrap(), "eve@example.com");
}

#[test]
fn backspace_after_a_paste_corrects_the_last_address() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    d.focus();
    d.paste("ann@example.com, bob@example.com, cat@example.com");
    d.key(Key::Backspace);
    d.key(Key::Backspace);
    d.tick();
    assert_eq!(d.typed(), "cat@example.c");
    assert_eq!(d.chips(), ["ann@example.com", "bob@example.com"]);
}

#[test]
fn held_backspace_never_deletes_recipients() {
    let _lock = lock_ui_test();
    let d = Draft::to("a@example.com, b@example.com", false);
    d.focus();
    d.type_text("xy");
    d.win.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Backspace.into() });
    for _ in 0..12 {
        d.repeat(Key::Backspace);
    }
    assert_eq!((d.typed().as_str(), d.chips().len()), ("", 2));
    assert!(!d.announced(), "a held key stops at the addresses");
    d.key(Key::Backspace);
    d.repeat(Key::Backspace);
    d.tick();
    assert!(d.announced());
    let chip = ElementHandle::find_by_accessible_label(&d.win, "b@example.com")
        .find(|e| e.accessible_role() == Some(AccessibleRole::ListItem))
        .unwrap();
    assert_eq!(chip.accessible_item_selected(), Some(true));
    assert_eq!(d.chips().len(), 2);
    d.key(Key::Backspace);
    d.repeat(Key::Backspace);
    d.repeat(Key::Backspace);
    assert_eq!(d.chips(), ["a@example.com"]);
    // A click highlights too, and Delete removes.
    d.tick();
    let chip = ElementHandle::find_by_accessible_label(&d.win, "a@example.com")
        .find(|e| e.accessible_role() == Some(AccessibleRole::ListItem))
        .unwrap();
    d.click_at(&chip, 60., PointerEventButton::Left);
    d.key(Key::Delete);
    assert!(d.chips().is_empty());
}

#[test]
fn a_long_address_fills_the_row_and_scrolls_with_the_caret() {
    let _lock = lock_ui_test();
    for (rtl, long) in [(false, "x"), (true, "x"), (true, "س")] {
        let d = Draft::to("first.person@example.com", rtl);
        d.focus();
        let field = d.part("scroll").size().width;
        let room = d.part("holder").size().width;
        let chip = ElementHandle::find_by_element_id(&d.win, "RecipientChipBar::rc-chip").next().unwrap();
        assert!((room + chip.size().width + 23. - field).abs() < 1., "fills the row: {room} of {field}");
        assert_eq!(d.part("holder").absolute_position().y, chip.absolute_position().y);

        d.type_text("margaret.longsurname@northern-company.example.com");
        let (holder, input) = (d.part("holder"), d.part("input"));
        assert!(holder.absolute_position().y > chip.absolute_position().y, "a row of its own");
        assert!((holder.size().width + 18. - field).abs() < 1.);
        assert!(input.size().width <= holder.size().width, "all of it shows");

        d.type_text(&long.repeat(120));
        let shows = |end: bool| {
            let (holder, input) = (d.part("holder"), d.part("input"));
            let (h, i) = (holder.absolute_position().x, input.absolute_position().x);
            assert!(input.size().width > holder.size().width);
            // The end of Arabic letters is on their left, but these follow a Latin address.
            if end { i + input.size().width <= h + holder.size().width } else { i >= h }
        };
        if long == "x" {
            assert!(shows(true) && !shows(false));
            d.to_line_start();
            assert!(shows(false) && !shows(true));
            d.to_line_end();
            assert!(shows(true) && !shows(false));
        }
        d.assert_input_in_view();
    }
}

#[test]
fn many_recipients_scroll_inside_the_field() {
    let _lock = lock_ui_test();
    let many = (0..54).map(|i| format!("person.number{i}@example.com")).collect::<Vec<_>>().join(", ");
    let d = Draft::to(&many, false);
    d.focus();
    d.assert_input_in_view();
    let field = d.part("scroll");
    assert!(field.size().height <= 125.);
    let subject = ElementHandle::find_by_accessible_label(&d.win, "Subject").find(|e| e.size().width > 100.).unwrap();
    assert!(subject.absolute_position().y >= field.absolute_position().y + field.size().height);
    d.type_text("one.more@example.com,");
    assert_eq!(d.chips().len(), 55);
    d.assert_input_in_view();
    // The highlighted address is scrolled to as well.
    for _ in 0..55 {
        d.key(Key::LeftArrow);
    }
    d.tick();
    // Only what is in view is found.
    let seen: Vec<_> = ElementHandle::find_by_element_id(&d.win, "RecipientChipBar::rc-chip")
        .map(|e| (e.accessible_label().unwrap(), e.accessible_item_selected().unwrap(), e.absolute_position().y))
        .collect();
    assert_eq!((seen[0].0.as_str(), seen[0].1), ("person.number0@example.com", true), "{seen:?} in {:?}", field.absolute_position());
    assert!(seen[0].2 >= field.absolute_position().y);
    // Typing goes on at the end of the list, also after the wheel moved the text out of view.
    d.type_text("a");
    d.assert_input_in_view();
    let top = field.absolute_position();
    let position = slint::LogicalPosition::new(top.x + 100., top.y + 50.);
    for _ in 0..20 {
        d.win.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: 60. });
        d.tick();
    }
    assert!(ElementHandle::find_by_accessible_label(&d.win, "person.number0@example.com").next().is_some());
    d.type_text("b");
    assert_eq!(d.typed(), "ab");
    d.assert_input_in_view();
}

#[test]
fn the_field_has_a_menu_a_clear_button_and_a_placeholder() {
    let _lock = lock_ui_test();
    let d = Draft::to("", false);
    assert_eq!(d.part("input").accessible_placeholder_text().unwrap(), "Recipients");
    d.focus();
    d.type_text("ann@example.com");
    d.click_at(&d.part("holder"), 20., PointerEventButton::Right);
    let item = |name: &str| ElementHandle::find_by_accessible_label(&d.win, name).next();
    for name in ["Undo", "Redo", "Cut", "Copy", "Paste", "Select All"] {
        assert!(item(name).is_some(), "{name}");
    }
    assert_eq!(d.typed(), "ann@example.com", "opening the menu keeps the text");
    let choose = |name: &str| {
        // Unlike `absolute_position`, this click knows where the menu is.
        item(name).unwrap().mock_single_click(PointerEventButton::Left);
        d.tick();
    };
    choose("Select All");
    d.click_at(&d.part("holder"), 20., PointerEventButton::Right);
    choose("Cut");
    assert_eq!(d.typed(), "");
    d.click_at(&d.part("holder"), 20., PointerEventButton::Right);
    choose("Paste");
    assert_eq!(d.typed(), "ann@example.com");
    d.click_at(&d.part("clear"), 9., PointerEventButton::Left);
    assert_eq!(d.typed(), "");
    d.type_text("bob@example.com,");
    assert_eq!(d.chips(), ["bob@example.com"]);
    // Straight after an address is typed, Backspace goes to it.
    d.key(Key::Backspace);
    d.key(Key::Backspace);
    assert!(d.chips().is_empty());
}

/// Pictures for review: BAREED_COMPOSE_SHOTS names the folder they go to.
#[test]
fn compose_shots() {
    let Some(out) = std::env::var_os("BAREED_COMPOSE_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&out).unwrap();
    // Slow in a debug build: the second variable picks one look, so that all can be made side by side.
    let only = std::env::var("BAREED_COMPOSE_SHOTS_LOOK").unwrap_or_default();
    for (theme, dark, rtl) in
        [("en-light", false, false), ("en-dark", true, false), ("ar-light", false, true), ("ar-dark", true, true)]
    {
        if !theme.contains(&only) {
            continue;
        }
        let _lang = crate::i18n::test_support::ScopedLang::new(if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En });
        let save = |d: &Draft, name: &str| {
            d.tick();
            let p = d.win.window().take_snapshot().unwrap();
            let file = out.join(format!("{name}-{theme}.png"));
            image::save_buffer(file, p.as_bytes(), p.width(), p.height(), image::ColorType::Rgba8).unwrap();
        };
        let draft = |to: &str, h: f32| {
            let (subject, body) = if rtl {
                ("موعد الاجتماع", "مرحباً،\nنلتقي الساعة 10 صباحاً في المكتب.")
            } else {
                ("Meeting time", "Hello,\nLet's meet at 10 in the office.")
            };
            let init = DraftInit {
                to: to.into(),
                subject: subject.into(),
                body: body.into(),
                default_rtl: rtl,
                ..sample_init("a1", "imap")
            };
            Draft::new(init, rtl, dark, if h < 500. { 640. } else { 900. }, h, 2.)
        };
        let three = "first.person@example.com, second.person@example.com, third.person@example.com";
        save(&draft("", 600.), "empty");
        let d = draft(three, 600.);
        d.focus();
        save(&d, "three");
        d.key(Key::Backspace);
        save(&d, "selected");
        let d = draft("first.person@example.com, second.person@example.com", 480.);
        d.focus();
        d.type_text("margaret.longsurname@northern-company.example.com");
        save(&d, "long");
        d.type_text(&".and.more".repeat(9));
        save(&d, "longer");
        let many = (0..54).map(|i| format!("person.number{i}@example.com")).collect::<Vec<_>>().join(", ");
        let d = draft(&many, 480.);
        save(&d, "many-unfocused");
        d.focus();
        save(&d, "many");
        let d = draft(three, 600.);
        d.focus();
        d.type_text("ann@example.com");
        d.click_at(&d.part("holder"), 20., PointerEventButton::Right);
        save(&d, "menu");
    }
}
