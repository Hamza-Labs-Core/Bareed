//! Reading tools own a temporary plain-text view, never the stored message.
mod dictionary;
mod speech;
use crate::{i18n::tr, provider::net, Desktop};
use slint::ComponentHandle;
use speech::Control;
use std::sync::mpsc::Sender;

pub(super) fn open_link(ui: &Desktop, raw: &str) {
    match net::link_allowed(raw) {
        Ok(url) => ui.invoke_open_link(url.into()),
        Err(e) => {
            ui.set_status(e.message().into());
            ui.set_reader_note(e.message().into())
        }
    }
}

fn print_text(ui: &Desktop, text: &str) {
    let Some(root) = crate::DB.with(|db| db.borrow().as_ref().map(|s| s.root.clone())) else {
        ui.set_status(tr("Could not print the text.").into());
        ui.set_reader_note(tr("Could not print the text.").into());
        return;
    };
    let mut account = String::new();
    crate::with_state(|w| account = w.current().id.clone());
    let record = serde_json::json!({"subject":ui.get_subject().as_str(),"body":{"content":text}});
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let html = crate::print::render_message(&record, false);
        let note = crate::print::write_document(&root, &account, &html)
            .and_then(|path| crate::print::launch(&path))
            .unwrap_or_else(|_| tr("Could not print the text."));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_status(note.into());
            if ui.get_reader_open() {
                ui.set_reader_note(note.into())
            }
        });
    });
}

fn selection(text: &str, a: i32, b: i32) -> &str {
    text.get(a.min(b) as usize..a.max(b) as usize)
        .unwrap_or_default()
}

fn search_url(query: &str) -> Option<String> {
    if query.trim().is_empty() {
        return None;
    }
    let mut url = url::Url::parse("https://duckduckgo.com/").ok()?;
    url.query_pairs_mut().append_pair("q", query);
    Some(url.to_string())
}

pub(super) fn close(ui: &Desktop) {
    if ui.get_reader_open() {
        ui.invoke_reader_action("close".into(), 0, 0)
    }
}

pub(super) fn open(ui: &Desktop, name: &str, selected: &str) {
    let message = ui.get_body();
    if name == "Print selection" && !selected.is_empty() {
        print_text(ui, selected);
        return;
    }
    let source = if selected.is_empty() {
        message.as_str()
    } else {
        selected
    };
    if source.trim().is_empty() {
        ui.set_status(tr("No text to read.").into());
        return;
    }
    ui.set_reader_source(source.into());
    ui.set_reader_arabic(crate::bidi::is_rtl_paragraph(source, ui.get_body_rtl()));
    ui.set_reader_pack(dictionary::cached().is_some());
    ui.set_reader_open(true);
    ui.set_reader_note(
        if selected.is_empty() {
            tr("Reading the message")
        } else {
            tr("Reading the selection")
        }
        .into(),
    );
    match name {
        "Translate selection" => ui.invoke_reader_action("translate".into(), 0, 0),
        "Search selected text" if !selected.is_empty() => {
            ui.invoke_reader_action("search".into(), 0, selected.len() as i32)
        }
        _ => {}
    }
}

#[derive(Default)]
struct Player {
    channel: Option<Sender<Control>>,
    generation: i32,
}
impl Player {
    fn stop(&mut self, ui: &Desktop) {
        self.generation = self.generation.wrapping_add(1);
        ui.set_reader_generation(self.generation);
        if let Some(tx) = self.channel.take() {
            let _ = tx.send(Control::Stop);
        }
        ui.set_reader_playing(false);
        ui.set_reader_paused(false);
    }
    fn play(&mut self, ui: &Desktop, text: String) {
        self.stop(ui);
        let generation = self.generation;
        let weak = ui.as_weak();
        self.channel = Some(speech::start(
            text,
            ui.get_reader_arabic(),
            ui.get_reader_rate(),
            move |ok| {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if ui.get_reader_generation() == generation {
                        ui.set_reader_playing(false);
                        ui.set_reader_paused(false);
                        ui.set_reader_note(
                            if ok {
                                tr("Reading finished.")
                            } else {
                                tr("Local voice unavailable. Check installed voices.")
                            }
                            .into(),
                        );
                    }
                });
            },
        ));
        ui.set_reader_playing(true);
        ui.set_reader_note(tr("Reading aloud").into());
    }
}

pub(super) fn wire(ui: &Desktop) {
    ui.on_reader_hard_lines(|text| text.split('\n').count() as i32);
    ui.on_reader_words(|text, spacing| match spacing {
        1 => text.replace(' ', "  ").into(),
        2 => text.replace(' ', "   ").into(),
        _ => text,
    });
    let player = std::cell::RefCell::new(Player::default());
    let weak = ui.as_weak();
    ui.on_reader_action(move |name, a, b| {
        let Some(ui) = weak.upgrade().filter(|ui| ui.get_reader_open()) else {
            return;
        };
        let mut player = player.borrow_mut();
        let source = ui.get_reader_source();
        let selected = selection(&source, a, b);
        let translated = ui.get_reader_translation();
        let text = if ui.get_reader_replace()
            && !translated.is_empty()
            && matches!(name.as_str(), "copy" | "play")
        {
            translated.as_str()
        } else if selected.is_empty() {
            source.as_str()
        } else {
            selected
        };
        if !ui.get_reader_query().is_empty()
            && !matches!(name.as_str(), "confirm" | "cancel" | "close")
        {
            return;
        }
        match name.as_str() {
            "close" => {
                player.stop(&ui);
                ui.set_reader_query(Default::default());
                ui.set_reader_source(Default::default());
                ui.set_reader_translation(Default::default());
                ui.set_reader_note(Default::default());
                ui.set_reader_replace(false);
                ui.set_reader_rate(0);
                ui.set_reader_line(0);
                ui.set_reader_open(false);
            }
            "message" => {
                player.stop(&ui);
                ui.set_reader_source(ui.get_body());
                ui.set_reader_arabic(crate::bidi::is_rtl_paragraph(
                    &ui.get_body(),
                    ui.get_body_rtl(),
                ));
                ui.set_reader_translation(Default::default());
                ui.set_reader_note(tr("Reading the message").into());
            }
            "copy" => {
                ui.invoke_copy_text(text.into(), text.len() as i32);
                ui.set_reader_note(tr("Text copied.").into())
            }
            "print" => print_text(&ui, text),
            "print-message" => print_text(&ui, &ui.get_body()),
            "link" if !ui.get_junk_message() => open_link(&ui, selected.trim()),
            "search" if !selected.trim().is_empty() => {
                player.stop(&ui);
                ui.set_reader_query(selected.into());
                ui.set_reader_note(tr("Send this text to DuckDuckGo in your browser?").into());
            }
            "confirm" | "cancel" => {
                let query = ui.get_reader_query();
                ui.set_reader_query(Default::default());
                ui.set_reader_note(Default::default());
                if name == "confirm" {
                    if let Some(url) = search_url(&query) {
                        open_link(&ui, &url)
                    }
                }
            }
            "translate" => {
                let arabic = !crate::bidi::is_rtl_paragraph(text, ui.get_body_rtl());
                let translated =
                    dictionary::translate(text, arabic, dictionary::cached().as_deref());
                ui.set_reader_note(
                    if translated == text {
                        tr("No matching phrases in the local dictionary.")
                    } else {
                        tr("Local translation. Unmatched words stay unchanged.")
                    }
                    .into(),
                );
                ui.set_reader_translation(translated.into());
            }
            "original" => {
                ui.set_reader_replace(false);
                ui.set_reader_translation(Default::default());
                ui.set_reader_note(tr("Show original").into());
            }
            "download" if !ui.get_reader_pack() && !ui.get_reader_downloading() => {
                let Some(root) = crate::DB.with(|db| db.borrow().as_ref().map(|s| s.root.clone()))
                else {
                    return;
                };
                ui.set_reader_downloading(true);
                ui.set_reader_note(tr("Downloading the business phrase pack…").into());
                let weak = ui.as_weak();
                std::thread::spawn(move || {
                    let ok = dictionary::install(root);
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        ui.set_reader_downloading(false);
                        ui.set_reader_pack(ok);
                        if ui.get_reader_open() {
                            ui.set_reader_note(
                                if ok {
                                    tr("Business phrases installed.")
                                } else {
                                    tr("Could not install the phrase pack.")
                                }
                                .into(),
                            )
                        }
                    });
                });
            }
            "play" => player.play(&ui, text.to_owned()),
            "pause" if ui.get_reader_playing() => {
                let paused = !ui.get_reader_paused();
                if let Some(tx) = &player.channel {
                    let _ = tx.send(if paused {
                        Control::Pause
                    } else {
                        Control::Resume
                    });
                }
                ui.set_reader_paused(paused);
                ui.set_reader_note(
                    if paused {
                        tr("Reading paused.")
                    } else {
                        tr("Reading aloud")
                    }
                    .into(),
                );
            }
            "stop" => {
                player.stop(&ui);
                ui.set_reader_note(tr("Reading stopped.").into())
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{self, Lang};
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};
    use slint::platform::{Key, WindowEvent};
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn selection_is_in_bytes_and_must_end_on_character_boundaries() {
        assert_eq!(selection("aمرحباb", 11, 1), "مرحبا");
        for (start, end) in [(1, 2), (-1, 3), (0, 100), (0, 0)] {
            assert_eq!(selection("aمرحباb", start, end), "");
        }
        assert!(search_url(" \n").is_none());
    }

    #[test]
    fn bilingual_reading_tools_restore_the_message_and_require_fresh_consent() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

        // The focus ruler needs a rendered layout before the arrow keys move it.
        struct Headless;
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> std::result::Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError>
            {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))
            }
        }
        slint::platform::set_platform(Box::new(Headless)).unwrap();
        for lang in [Lang::En, Lang::Ar] {
            let _guard = i18n::test_support::ScopedLang::new(lang);
            i18n::register_bundled_fonts();
            let ui = Desktop::new().unwrap();
            i18n::apply_ui_lang(&ui);
            super::super::wire(&ui);
            ui.set_profile_loaded(true);
            ui.set_mode("Mail".into());
            ui.set_has_account(true);
            ui.set_subject("Mixed".into());
            let body = "Hello مرحبا ١٢:30 a+b@example.test &q=private\nsecond\nthird\nfourth\nfifth\nsixth";
            ui.set_body(body.into());
            ui.show().unwrap();
            ui.window().set_size(slint::LogicalSize::new(1200., 800.));
            let calls = Rc::new(RefCell::new(Vec::new()));
            let opened = calls.clone();
            ui.on_open_link(move |link| opened.borrow_mut().push(link.to_string()));
            let press = |key: Key| {
                let text: slint::SharedString = key.into();
                ui.window()
                    .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                ui.window()
                    .dispatch_event(WindowEvent::KeyReleased { text });
            };
            // Captions are also exposed as text nodes. Only the button activates the action.
            let button = |label: &str| {
                ElementHandle::find_by_accessible_label(&ui, label)
                    .find(|element| element.accessible_role() == Some(AccessibleRole::Button))
                    .unwrap_or_else(|| panic!("{lang:?}: missing button {label:?}"))
            };
            let click = |key: &'static str| button(tr(key)).invoke_accessible_default_action();
            ui.invoke_mail_command("Reading tools".into());
            assert!(ui.get_reader_open());
            assert_eq!(ui.get_reader_source(), body);
            click("Translate message");
            assert!(ui
                .get_reader_translation()
                .starts_with("مرحبا مرحبا ١٢:30 a+b@example.test"));
            click("Replace original");
            assert!(ui.get_reader_replace());
            click("Show alongside");
            assert!(!ui.get_reader_replace());
            click("Show original");
            assert!(ui.get_reader_translation().is_empty());
            ui.invoke_reader_action("translate".into(), 16, 6);
            assert_eq!(ui.get_reader_translation(), "hello");
            click("Show original");
            assert_eq!(ui.invoke_reader_words("One two".into(), 2), "One   two");

            // As in the reading-pane tests, settle deferred layout and focus changes
            // before moving the ruler, including after replacing the original text.
            let settle = || {
                for _ in 0..3 {
                    slint::platform::update_timers_and_animations();
                    ui.window().take_snapshot().unwrap();
                }
            };
            settle();
            for (count, next) in [(0, 1), (1, 3), (3, 5), (5, 0)] {
                let label = format!("{} {count}", tr("Line focus"));
                button(&label).invoke_accessible_default_action();
                settle();
                let expected = format!("{} {next}", tr("Line focus"));
                assert_eq!(
                    button(&expected).accessible_description().as_deref(),
                    Some(tr("Move with Up and Down"))
                );
                if next > 0 {
                    press(Key::DownArrow);
                    assert_eq!(
                        ui.get_reader_line(),
                        1,
                        "{lang:?}: Down with {next} focused lines"
                    );
                    press(Key::UpArrow);
                    assert_eq!(
                        ui.get_reader_line(),
                        0,
                        "{lang:?}: Up with {next} focused lines"
                    );
                }
            }
            ui.invoke_reader_action("search".into(), 0, body.len() as i32);
            assert!(calls.borrow().is_empty());
            assert_eq!(ui.get_reader_query(), body);
            click("Cancel");
            ui.invoke_reader_action("confirm".into(), 0, 0);
            assert!(calls.borrow().is_empty());
            ui.invoke_reader_action("search".into(), 0, body.len() as i32);
            click("Send to DuckDuckGo");
            ui.invoke_reader_action("confirm".into(), 0, 0);
            assert_eq!(calls.borrow().len(), 1);
            let url = url::Url::parse(&calls.borrow()[0]).unwrap();
            assert_eq!(url.host_str(), Some("duckduckgo.com"));
            assert_eq!(
                url.query_pairs().into_owned().collect::<Vec<_>>(),
                [("q".to_string(), body.to_string())]
            );
            open_link(&ui, "file:///private");
            open_link(&ui, "javascript:alert(1)");
            assert_eq!(calls.borrow().len(), 1);
            ui.invoke_reader_action("search".into(), 0, 5);
            super::super::forget(&ui);
            assert!(!ui.get_reader_open());
            assert!(ui.get_reader_query().is_empty());
            assert!(ui.get_reader_source().is_empty());
            assert_eq!(ui.get_body(), body);
            ui.hide().unwrap();
        }
    }
}
