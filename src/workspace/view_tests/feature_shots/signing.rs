//! Signatures: the settings, the form of an account, and the editor.
use super::super::website_shots::{save, size};
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    use crate::compose_pane as compose;
    let rtl = theme.starts_with("ar");
    let (work, text, short) = if rtl {
        ("العمل", "ريم الورقي\nمديرة المرسم\nهاتف 123 555 0100", "مختصر")
    } else {
        ("Work", "Mira Alderfen\nStudio lead, Fernline\nPhone 555 0100", "Short")
    };
    for (name, text) in [(work, text), (short, text.lines().next().unwrap())] {
        let done = crate::jobs::execute(&v.store, "a", json!({"op":"signature","body":{"save":{"name":name,"text":text}}})).unwrap();
        v.w.account_setting_saved("a", "signature", &done, &v.ui);
    }
    v.command("Settings").unwrap();
    v.run(Lane::List);
    // Down to the section, which is below the first screen. Only what is in
    // view can be found, so look for it one step at a time.
    let note = "How new messages, replies and forwards start, in every mailbox. Signatures are under Accounts.";
    let place = || {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&v.ui, &crate::i18n::tr_str(note))
            .next().map(|e| e.absolute_position().y)
    };
    let scroll = |delta_y: f32| {
        let position = slint::LogicalPosition::new(700., 450.);
        v.ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
        v.ui.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled { position, delta_x: 0., delta_y });
        // The wheel moves the page over 180 ms.
        for _ in 0..7 {
            std::thread::sleep(std::time::Duration::from_millis(40));
            slint::platform::update_timers_and_animations();
        }
        settled(v);
    };
    settled(v);
    for _ in 0..30 {
        if place().is_some() { break; }
        scroll(-300.);
    }
    scroll(160. - place().expect("the Writing section"));
    let place = place().expect("the Writing section, still in view");
    assert!((60. ..600.).contains(&place), "the Writing section is at {place}");
    save(v.ui.window(), out, &format!("writing-settings-{theme}"));
    v.w.account_setting("Signature", 0, &v.ui).unwrap();
    save(v.ui.window(), out, &format!("signature-form-{theme}"));
    v.w.close_form(&v.ui);

    compose::install(&v.ui, compose::ComposeHostCallbacks::simple(std::rc::Rc::new(|_, _, _, _, _| unreachable!())));
    let account = v.w.accounts[0].clone();
    let saved = account.signature.all().into_iter().next();
    let id = compose::signing::edit(&account, saved, crate::pictures::ReceivingProvider::Generic, Some(&v.w));
    let win = compose::draft_window(id);
    size(win.window(), 2.);
    save(win.window(), out, &format!("signature-editor-{theme}"));
    win.hide().unwrap();
    compose::uninstall_for_test();
}
