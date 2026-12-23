//! Pictures of single features at 2x scale, for reviewing a change on screen.
//! Only the dedicated CI step sets `BAREED_FEATURE_SHOTS`. All mail is made up.
use super::website_shots::{mailbox, save};
use super::*;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::ComponentHandle;

#[test]
fn feature_shots() {
    let Some(out) = std::env::var_os("BAREED_FEATURE_SHOTS") else { return };
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    crate::i18n::register_bundled_fonts();
    for (theme, dark, rtl) in
        [("en-light", false, false), ("en-dark", true, false), ("ar-light", false, true), ("ar-dark", true, true)]
    {
        let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = mailbox(rtl, dark, 2.);
        picking(&mut v, &out, theme);
        v.ui.hide().unwrap();
    }
}

/// Three rows picked by their boxes, then dragged onto a folder that takes
/// them and onto the one they are in.
fn picking(v: &mut View, out: &std::path::Path, theme: &str) {
    v.w.pick(0, &v.ui).unwrap();
    v.w.tick_row(2, false, &v.ui).unwrap();
    v.w.tick_row(3, false, &v.ui).unwrap();
    save(v.ui.window(), out, &format!("pick-{theme}"));
    let middle = |id: &str, nth: usize| {
        let e = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, id).nth(nth).unwrap();
        let (p, s) = (e.absolute_position(), e.size());
        slint::LogicalPosition::new(p.x + s.width / 2., p.y + s.height / 2.)
    };
    let (from, onto, own) = (middle("Desktop::mailrow", 2), middle("Desktop::frow", 12), middle("Desktop::frow", 0));
    let send = |event| {
        v.ui.window().dispatch_event(event);
        slint::platform::update_timers_and_animations();
    };
    send(WindowEvent::PointerMoved { position: from });
    send(WindowEvent::PointerPressed { position: from, button: PointerEventButton::Left });
    v.w.begin_row_drag(2, &v.ui);
    for (position, name) in [(onto, "drag"), (own, "drag-here-already")] {
        send(WindowEvent::PointerMoved { position });
        send(WindowEvent::PointerMoved { position });
        v.w.drag_over(&v.ui.get_drop_on(), false, &v.ui);
        assert_eq!(v.ui.get_drop_ok(), name == "drag", "{name} in {theme}: {}", v.ui.get_drop_text());
        save(v.ui.window(), out, &format!("{name}-{theme}"));
    }
    send(WindowEvent::PointerExited);
    v.w.cancel_row_drag();
}
