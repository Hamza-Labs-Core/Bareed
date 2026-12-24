//! The scroll bar stands at the end of the lines, beside what it scrolls.
use super::*;
use i_slint_backend_testing::ElementHandle;
use slint::platform::WindowEvent;
use slint::ComponentHandle;

/// Left and right edge.
fn sides(e: &ElementHandle) -> (f32, f32) {
    let x = e.absolute_position().x;
    (x, x + e.size().width)
}

/// The fields of an account set up by hand, taller than the window.
#[test]
fn the_form_scrolls_by_a_bar_that_covers_no_field_in_either_direction() {
    for rtl in [false, true] {
        let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
        let _l = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = View::new(false, &[("a", message("First", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.command("Add account").unwrap();
        v.w.submit("Advanced setup", &v.ui).unwrap();
        v.w.fields[0].value = "IMAP / SMTP".into();
        v.w.submit("Continue", &v.ui).unwrap();
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(900, 520));
        dressed(&v, false, rtl);
        let form = ElementHandle::find_by_element_id(&v.ui, "Desktop::form-scroll").next().expect("the form");
        let (left, right) = sides(&form);
        let top = form.absolute_position().y;
        let bar = ElementHandle::find_by_element_type_name(&v.ui, "ScrollBar")
            .find(|b| {
                let (from, to) = sides(b);
                b.size().height > 100. && (b.absolute_position().y - top).abs() < 1. && to > left - 20. && from < right + 20.
            })
            .expect("the form's bar");
        let (from, to) = sides(&bar);
        assert!(if rtl { to <= left } else { from >= right }, "rtl {rtl}: the bar at {from}..{to} beside {left}..{right}");
        // The wheel over the bar moves the fields.
        let name = v.ui.get_fields().row_data(0).unwrap().name;
        let first = || {
            ElementHandle::find_by_accessible_label(&v.ui, &name).next().expect("the first field").absolute_position().y
        };
        let before = first();
        let position = slint::LogicalPosition::new((from + to) / 2., top + 60.);
        v.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -40. });
        slint::platform::update_timers_and_animations();
        assert!(first() < before - 20., "rtl {rtl}: the fields stay at {before}");
        v.ui.hide().unwrap();
    }
}

/// The message list keeps its bar at its own edge: on the left in Arabic.
#[test]
fn the_message_list_has_its_bar_at_the_end_of_the_lines() {
    for rtl in [false, true] {
        let v = View::new(false, &[("a", message("First", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(1400, 900));
        dressed(&v, false, rtl);
        let (left, right) = sides(&ElementHandle::find_by_element_id(&v.ui, "Desktop::list-scroll").next().expect("the list"));
        let there = ElementHandle::find_by_element_type_name(&v.ui, "ScrollBar").any(|b| {
            let (from, to) = sides(&b);
            b.size().height > 100. && if rtl { (from - left).abs() < 1. } else { (to - right).abs() < 1. }
        });
        assert!(there, "rtl {rtl}: no bar at the end of {left}..{right}");
        v.ui.hide().unwrap();
    }
}
