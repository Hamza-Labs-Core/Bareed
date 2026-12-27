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
        let name = v.ui.get_fields().row_data(0).unwrap().label;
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

/// A folder of 60 messages, more than fit in the list.
fn long_folder() -> View {
    let mail: Vec<(String, Value)> = (0..60)
        .map(|i| (format!("m{i:02}"), message(&format!("Item {i}"), "Ann", "2026-12-09T09:00:00Z", &format!("<m{i}@x>"), "")))
        .collect();
    let mail: Vec<(&str, Value)> = mail.iter().map(|(id, m)| (id.as_str(), m.clone())).collect();
    View::new(false, &mail)
}

/// The message list keeps its bar at its own edge: on the left in Arabic.
#[test]
fn the_message_list_has_its_bar_at_the_end_of_the_lines() {
    for rtl in [false, true] {
        let v = long_folder();
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(1400, 700));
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

/// Turns the wheel over the middle of `e` to the end of what it shows.
fn to_the_end(v: &View, e: &ElementHandle) {
    let (at, size) = (e.absolute_position(), e.size());
    let position = slint::LogicalPosition::new(at.x + size.width / 2., at.y + size.height / 2.);
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -20_000. });
    // The wheel moves the content over 180 ms.
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(40));
        slint::platform::update_timers_and_animations();
    }
    settled(v);
}

/// Scrolled to the end of a long folder, then a short one: its rows are in
/// view, not above an empty list.
#[test]
fn a_list_that_gets_shorter_comes_back_into_view() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = long_folder();
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1400, 700));
    dressed(&v, false, false);
    assert!(v.ui.get_rows().row_count() > 30);
    let list = ElementHandle::find_by_element_id(&v.ui, "Desktop::list-scroll").next().expect("the list");
    // The test window finds only the rows in view.
    let rows = || -> Vec<ElementHandle> { ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").collect() };
    let labels = || -> Vec<_> { rows().iter().filter_map(|r| r.accessible_label()).collect() };
    let (top, before, at_first) = (list.absolute_position().y, rows()[0].absolute_position().y, labels());
    assert!((before - top).abs() < 40., "the first row at {before}, the list at {top}");
    to_the_end(&v, &list);
    assert!(!at_first.is_empty() && labels().iter().all(|l| !at_first.contains(l)), "the list did not scroll: {at_first:?}, then {:?}", labels());
    let few: Vec<_> = v.ui.get_rows().iter().take(3).collect();
    v.ui.set_rows(model(few));
    settled(&v);
    let now: Vec<f32> = rows().iter().map(|r| r.absolute_position().y).collect();
    assert!(now.len() == 3 && (now[0] - before).abs() < 1., "three rows left, in view at {now:?}, the first belongs at {before}");
    v.ui.hide().unwrap();
}

/// The same for a form that loses most of its fields.
#[test]
fn a_form_that_gets_shorter_comes_back_into_view() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = View::new(false, &[("a", message("First", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
    v.command("Add account").unwrap();
    v.w.submit("Advanced setup", &v.ui).unwrap();
    v.w.fields[0].value = "IMAP / SMTP".into();
    v.w.submit("Continue", &v.ui).unwrap();
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(900, 520));
    dressed(&v, false, false);
    let form = || ElementHandle::find_by_element_id(&v.ui, "Desktop::form-scroll").next().expect("the form");
    let name = v.ui.get_fields().row_data(0).unwrap().label;
    // How far below the top of the form its first field is, while it is in view.
    let first = || {
        let field = ElementHandle::find_by_accessible_label(&v.ui, &name).next()?;
        Some(field.absolute_position().y - form().absolute_position().y)
    };
    let before = first().expect("the first field");
    to_the_end(&v, &form());
    assert!(first().is_none_or(|y| y < before - 100.), "the form did not scroll");
    let few: Vec<_> = v.ui.get_fields().iter().take(2).collect();
    v.ui.set_fields(model(few));
    settled(&v);
    assert!(first().is_some_and(|y| (y - before).abs() < 1.), "two fields left, the first at {:?} instead of {before}", first());
    v.ui.hide().unwrap();
}

#[test]
fn wheel_and_keyboard_reveal_request_more_mail_near_the_end() {
    for rtl in [false, true] {
        let v = long_folder();
        let requested = Rc::new(std::cell::Cell::new(false));
        let seen = requested.clone();
        v.ui.on_cmd(move |action| {
            if action == "Load more mail" {
                seen.set(true);
            }
        });
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(1400, 700));
        dressed(&v, false, rtl);
        assert!(!requested.get());
        if rtl {
            v.w.reveal(PAGE - 1, &v.ui);
            settled(&v);
        } else {
            let list = ElementHandle::find_by_element_id(&v.ui, "Desktop::list-scroll")
                .next()
                .unwrap();
            to_the_end(&v, &list);
        }
        assert!(requested.get(), "rtl {rtl}");
        v.ui.hide().unwrap();
    }
}
