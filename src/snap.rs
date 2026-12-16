//! Let Windows own Snap Layouts while Slint still draws the caption button.
//! For resizable windows Slint enables MAXIMIZE and winit sets WS_MAXIMIZEBOX
//! and WS_SIZEBOX (WS_THICKFRAME). Leave WM_NCCALCSIZE to winit, including
//! its frameless shadow and maximized monitor work-area handling.
use crate::{Desktop, MaximizeBounds};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{winit_030::WinitWindowAccessor, ComponentHandle};
use std::{cell::Cell, rc::Rc};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ScreenToClient,
    System::SystemServices::MK_LBUTTON,
    UI::{
        Controls::WM_MOUSELEAVE,
        Input::KeyboardAndMouse::{
            GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TME_NONCLIENT,
            TRACKMOUSEEVENT,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

fn dismiss_popups(window: &slint::Window) {
    // Native clicks bypass Slint's outside-click dismissal. In pinned Slint 1.19
    // neither Window nor the standard ComboBox exposes a public close action.
    // Keep the version-specific call here until a public API is available.
    slint::private_unstable_api::re_exports::WindowInner::from_pub(window).close_all_popups();
}

pub fn toggle_maximize(ui: &Desktop) {
    let window = ui.window();
    dismiss_popups(window);
    window.set_maximized(!window.is_maximized());
}

fn resize_strip(ui: &Desktop) -> f32 {
    if ui.window().is_maximized() { 0. } else { ui.get_resize_strip() }
}

fn contains(b: MaximizeBounds, covered: bool, strip: f32, scale: f32, x: i32, y: i32) -> bool {
    // With no resize strip, extend through the title bar padding to the screen edge.
    let top = if strip == 0. { 0. } else { b.y.max(strip) };
    let (x, y) = (x as f32, y as f32);
    !covered && x >= b.x * scale && x < (b.x + b.width) * scale
        && y >= top * scale && y < (b.y + b.height) * scale
}

fn message_point(l: isize) -> POINT {
    POINT { x: l as i16 as i32, y: (l >> 16) as i16 as i32 }
}

fn hit(ui: &Desktop, point: POINT) -> bool {
    contains(
        ui.get_maximize_bounds(), ui.get_maximize_covered(), resize_strip(ui),
        ui.window().scale_factor(), point.x, point.y,
    )
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Button {
    hovered: bool,
    // Only true while we own capture for a native maximize press.
    armed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Enter,
    Down,
    Up,
    OffButton,
    Leave,
}

#[derive(Debug, PartialEq)]
enum Request {
    TrackLeave,
    Capture,
}

fn classify(msg: u32, w: usize, armed: bool, inside: bool) -> (Option<Event>, bool) {
    let max = w == HTMAXBUTTON as usize;
    match msg {
        // winit counts every client button press and releases capture on the
        // last up. Keep overlapping clicks out of that count while we own it.
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if armed => (Some(Event::Leave), true),
        WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK
        | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MBUTTONDBLCLK
        | WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK if armed => (None, true),
        // Captured coordinates are client-relative, even outside the window.
        // A posted leave can describe an earlier boundary crossing.
        WM_NCMOUSELEAVE | WM_MOUSELEAVE if armed => (None, false),
        WM_MOUSEMOVE if armed => {
            let event = if w & MK_LBUTTON as usize == 0 {
                Event::Leave
            } else if inside {
                Event::Enter
            } else {
                Event::OffButton
            };
            (Some(event), true)
        }
        WM_LBUTTONUP if armed => (Some(if inside { Event::Up } else { Event::Leave }), true),
        WM_NCMOUSEMOVE if armed => (None, true),
        WM_NCLBUTTONUP if armed && !max => (Some(Event::Leave), true),
        WM_NCMOUSEMOVE if max => (Some(Event::Enter), false),
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if max => (Some(Event::Down), true),
        WM_NCLBUTTONUP if max => (Some(Event::Up), true),
        WM_SHOWWINDOW if w == 0 => (Some(Event::Leave), false),
        WM_NCMOUSEMOVE | WM_MOUSEMOVE => (Some(Event::OffButton), false),
        WM_NCMOUSELEAVE | WM_CANCELMODE | WM_KILLFOCUS | WM_CAPTURECHANGED
        | WM_ENTERSIZEMOVE | WM_SIZE | WM_NCLBUTTONUP | WM_LBUTTONUP => (Some(Event::Leave), false),
        _ => (None, false),
    }
}

impl Button {
    fn pressed(self) -> bool {
        self.armed && self.hovered
    }

    fn request(self, event: Event) -> Option<Request> {
        match event {
            Event::Down if !self.armed => Some(Request::Capture),
            Event::Enter if !self.armed && !self.hovered => Some(Request::TrackLeave),
            _ => None,
        }
    }

    fn update(&mut self, event: Event, acquired: bool) -> bool {
        if !acquired {
            *self = Self::default();
            return false;
        }
        let toggle = event == Event::Up && self.armed;
        match event {
            Event::Enter => self.hovered = true,
            Event::Down => *self = Self { hovered: true, armed: true },
            Event::OffButton => self.hovered = false,
            Event::Up | Event::Leave => *self = Self::default(),
        }
        toggle
    }
}

struct State {
    ui: slint::Weak<Desktop>,
    button: Cell<Button>,
    // A timer may outlive the HWND and its boxed subclass state.
    dismissal_pending: Rc<Cell<bool>>,
}

impl State {
    fn new(ui: slint::Weak<Desktop>) -> Self {
        Self { ui, button: Cell::default(), dismissal_pending: Rc::default() }
    }

    // Popup teardown and application callbacks can re-enter the window procedure.
    // Return whether a new timer was queued. Never coalesce maximize clicks.
    fn defer_action(&self, msg: u32, w: usize, event: Event, toggle: bool) -> bool {
        let resized = msg == WM_SIZE && matches!(w as u32, SIZE_MAXIMIZED | SIZE_RESTORED);
        if !toggle && !resized && msg != WM_ENTERSIZEMOVE && event != Event::Down {
            return false;
        }
        if !toggle && self.dismissal_pending.replace(true) {
            return false;
        }
        let pending = self.dismissal_pending.clone();
        let weak = self.ui.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if !toggle {
                pending.set(false);
            }
            if let Some(ui) = weak.upgrade() {
                if toggle {
                    ui.invoke_chrome("maximize".into());
                } else {
                    dismiss_popups(ui.window());
                }
            }
        });
        true
    }
}

pub fn install(ui: &Desktop) {
    let weak = ui.as_weak();
    // The native window may only be created after the event loop starts.
    let _ = slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(window) = ui.window().winit_window().await else { return };
        let Ok(handle) = window.window_handle() else { return };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
        let hwnd = handle.hwnd.get() as HWND;
        let state = Box::new(State::new(weak));
        unsafe {
            let ptr = Box::into_raw(state);
            if SetWindowSubclass(hwnd, Some(callback), 1, ptr as usize) == 0 {
                drop(Box::from_raw(ptr));
            }
        }
    });
}

unsafe extern "system" fn callback(
    hwnd: HWND, msg: u32, w: usize, l: isize, id: usize, data: usize,
) -> isize {
    // The subclass owns this allocation on the UI thread until WM_NCDESTROY.
    let ptr = data as *mut State;
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(callback), id);
        drop(Box::from_raw(ptr));
        return DefSubclassProc(hwnd, msg, w, l);
    }
    if msg == WM_NCHITTEST {
        let mut point = message_point(l);
        if let Some(ui) = (*ptr).ui.upgrade() {
            if ScreenToClient(hwnd, &mut point) != 0 && hit(&ui, point) {
                return HTMAXBUTTON as isize;
            }
        }
        return DefSubclassProc(hwnd, msg, w, l);
    }
    if msg == WM_CAPTURECHANGED && l as HWND == hwnd {
        return DefSubclassProc(hwnd, msg, w, l);
    }
    let previous = (*ptr).button.get();
    let inside = previous.armed && matches!(msg, WM_MOUSEMOVE | WM_LBUTTONUP)
        && (*ptr).ui.upgrade().is_some_and(|ui| hit(&ui, message_point(l)));
    let (event, swallow) = classify(msg, w, previous.armed, inside);
    if let Some(event) = event {
        let mut button = previous;
        let acquired = match previous.request(event) {
            Some(Request::Capture) => {
                // Never take over a client drag already owned by winit.
                GetCapture().is_null() && {
                    SetCapture(hwnd);
                    GetCapture() == hwnd
                }
            }
            Some(Request::TrackLeave) => TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_NONCLIENT | TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            }) != 0,
            None => true,
        };
        let toggle = button.update(event, acquired);
        (*ptr).defer_action(msg, w, event, toggle);
        if previous != button {
            (*ptr).button.set(button);
            if let Some(ui) = (*ptr).ui.upgrade() {
                ui.set_maximize_hovered(button.hovered);
                ui.set_maximize_pressed(button.pressed());
            }
            // ReleaseCapture synchronously sends WM_CAPTURECHANGED. Clear
            // our state first and always forward that message to winit.
            if previous.armed && !button.armed && msg != WM_CAPTURECHANGED && GetCapture() == hwnd {
                ReleaseCapture();
            }
        }
    }
    if swallow {
        // Handled X-button messages require TRUE.
        return matches!(msg, WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK) as isize;
    }
    DefSubclassProc(hwnd, msg, w, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_edges_at_each_scale_and_direction() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for left in [36., 1108.] {
                let hit = |x, y| contains(
                    MaximizeBounds { x: left, y: 4., width: 36., height: 32. },
                    false, 4., scale, x, y,
                );
                let x = (left * scale) as i32;
                let y = (4. * scale) as i32;
                let right = ((left + 36.) * scale) as i32;
                let bottom = (36. * scale) as i32;
                assert!(hit(x, y) && hit(right - 1, bottom - 1));
                assert!(!hit(x - 1, y) && !hit(right, y));
                assert!(!hit(x, y - 1) && !hit(x, bottom));
            }
        }
        let b = MaximizeBounds { x: 34., y: 3., width: 34., height: 32. };
        for (scale, left, top, right, bottom) in [(1.25, 43, 5, 85, 44), (1.5, 51, 6, 102, 53)] {
            let hit = |x, y| contains(b.clone(), false, 4., scale, x, y);
            assert!(hit(left, top) && hit(right - 1, bottom - 1));
            assert!(!hit(left - 1, top) && !hit(right, top));
            assert!(!hit(left, top - 1) && !hit(left, bottom));
            assert!(contains(b.clone(), false, 0., scale, left, 0));
            assert!(!contains(b.clone(), false, 0., scale, left, -1));
            assert!(!contains(b.clone(), true, 0., scale, left, 0));
            assert!(!contains(b.clone(), true, 4., scale, left, top));
        }
    }

    #[test]
    fn signed_screen_coordinates_on_secondary_monitors() {
        let point = message_point(0xffce_ff9c_u32 as isize);
        assert_eq!((point.x, point.y), (-100, -50));
    }

    const MAX: usize = HTMAXBUTTON as usize;
    const HELD: usize = MK_LBUTTON as usize;

    // Return (toggle, swallow) for a message with successful tracking/capture.
    fn send(button: &mut Button, msg: u32, w: usize, inside: bool) -> (bool, bool) {
        let (event, swallow) = classify(msg, w, button.armed, inside);
        let toggle = event.is_some_and(|e| button.update(e, true));
        (toggle, swallow)
    }

    #[test]
    fn only_maximize_clicks_are_consumed_without_capture() {
        let plain = |msg, w| classify(msg, w, false, false);
        let caption = HTCAPTION as usize;
        for msg in [WM_NCLBUTTONDOWN, WM_NCLBUTTONDBLCLK] {
            assert_eq!(plain(msg, MAX), (Some(Event::Down), true));
            assert_eq!(plain(msg, caption), (None, false));
        }
        assert_eq!(plain(WM_NCLBUTTONUP, MAX), (Some(Event::Up), true));
        assert_eq!(plain(WM_NCLBUTTONUP, caption), (Some(Event::Leave), false));
        assert_eq!(plain(WM_NCMOUSEMOVE, MAX), (Some(Event::Enter), false));
        assert_eq!(plain(WM_NCMOUSEMOVE, caption), (Some(Event::OffButton), false));
        assert_eq!(plain(WM_MOUSEMOVE, 0), (Some(Event::OffButton), false));
        assert_eq!(plain(WM_LBUTTONUP, 0), (Some(Event::Leave), false));
        assert_eq!(plain(WM_SHOWWINDOW, 1), (None, false));
    }

    #[test]
    fn overlapping_client_clicks_do_not_release_maximize_capture() {
        for (down, double, up) in [
            (WM_RBUTTONDOWN, WM_RBUTTONDBLCLK, WM_RBUTTONUP),
            (WM_MBUTTONDOWN, WM_MBUTTONDBLCLK, WM_MBUTTONUP),
            (WM_XBUTTONDOWN, WM_XBUTTONDBLCLK, WM_XBUTTONUP),
        ] {
            let mut button = Button::default();
            send(&mut button, WM_NCLBUTTONDOWN, MAX, true);
            for msg in [down, up, double, up] {
                assert_eq!(send(&mut button, msg, HELD, true), (false, true));
                assert!(button.pressed());
            }
            assert_eq!(send(&mut button, WM_LBUTTONUP, 0, true), (true, true));
            for msg in [down, up, double] {
                assert_eq!(send(&mut button, msg, 0, false), (false, false));
            }
        }
    }

    #[test]
    fn releasing_left_outside_first_never_sends_a_secondary_press_to_slint() {
        for down in [WM_RBUTTONDOWN, WM_MBUTTONDOWN, WM_XBUTTONDOWN] {
            let mut button = Button::default();
            send(&mut button, WM_NCLBUTTONDOWN, MAX, true);
            assert_eq!(send(&mut button, down, HELD, true), (false, true));
            assert_eq!(send(&mut button, WM_MOUSEMOVE, HELD, false), (false, true));
            assert_eq!(send(&mut button, WM_LBUTTONUP, 0, false), (false, true));
            // The other up may go to another window after ReleaseCapture.
            assert!(!button.armed && !button.hovered);
            assert_eq!(send(&mut button, WM_NCMOUSEMOVE, MAX, true), (false, false));
            assert!(button.hovered && !button.pressed());
        }
    }

    #[test]
    fn stray_client_left_press_is_consumed_and_cancels_maximize() {
        for msg in [WM_LBUTTONDOWN, WM_LBUTTONDBLCLK] {
            let mut button = Button::default();
            send(&mut button, WM_NCLBUTTONDOWN, MAX, true);
            assert_eq!(send(&mut button, msg, HELD, true), (false, true));
            assert!(!button.armed && !button.hovered);
            assert_eq!(send(&mut button, WM_LBUTTONUP, 0, true), (false, false));
            assert_eq!(send(&mut button, msg, HELD, true), (false, false));
        }
    }

    #[test]
    fn capture_loss_and_window_changes_cancel_without_consuming_messages() {
        for msg in [WM_CAPTURECHANGED, WM_SIZE, WM_SHOWWINDOW, WM_CANCELMODE, WM_KILLFOCUS] {
            let mut button = Button::default();
            send(&mut button, WM_NCLBUTTONDOWN, MAX, true);
            assert_eq!(send(&mut button, msg, 0, false), (false, false));
            assert!(!button.armed && !button.hovered);
            assert_eq!(send(&mut button, WM_LBUTTONUP, 0, true), (false, false));
        }
    }

    #[test]
    fn strip_shadow_and_outside_release_cannot_leave_a_press_armed() {
        let mut button = Button::default();
        send(&mut button, WM_NCLBUTTONDOWN, MAX, true);
        let inside = |y| contains(
            MaximizeBounds { x: 34., y: 3., width: 34., height: 32. },
            false, 4., 1., 50, y,
        );
        send(&mut button, WM_NCMOUSELEAVE, 0, false);
        assert_eq!(send(&mut button, WM_MOUSEMOVE, HELD, inside(2)), (false, true));
        send(&mut button, WM_MOUSELEAVE, 0, false);
        send(&mut button, WM_NCMOUSEMOVE, HTTOP as usize, false);
        for y in [-1, -50] {
            assert_eq!(send(&mut button, WM_MOUSEMOVE, HELD, inside(y)), (false, true));
            assert!(button.armed && !button.pressed());
        }
        assert_eq!(send(&mut button, WM_LBUTTONUP, 0, inside(-50)), (false, true));
        assert!(!button.armed && !button.hovered);
        assert_eq!(send(&mut button, WM_NCMOUSEMOVE, MAX, true), (false, false));
        assert!(button.hovered && !button.pressed());
        send(&mut button, WM_NCMOUSELEAVE, 0, false);
        assert!(!button.hovered);
    }

    #[test]
    fn captured_drag_suppresses_sibling_hover_and_toggles_once_on_return() {
        for down in [WM_NCLBUTTONDOWN, WM_NCLBUTTONDBLCLK] {
            let mut button = Button::default();
            send(&mut button, WM_NCMOUSEMOVE, MAX, true);
            assert_eq!(send(&mut button, down, MAX, true), (false, true));
            assert!(button.pressed());
            // Crossing a sibling or child can post leaves after re-entry.
            assert_eq!(send(&mut button, WM_MOUSEMOVE, HELD, false), (false, true));
            assert!(!button.pressed() && button.armed);
            assert_eq!(send(&mut button, WM_MOUSEMOVE, HELD, true), (false, true));
            send(&mut button, WM_NCMOUSELEAVE, 0, false);
            send(&mut button, WM_MOUSELEAVE, 0, false);
            assert!(button.pressed());
            assert_eq!(send(&mut button, WM_LBUTTONUP, 0, true), (true, true));
            assert!(!button.armed && !button.hovered);
            assert_eq!(send(&mut button, WM_NCLBUTTONUP, MAX, true), (false, true));
        }
    }

    #[test]
    fn release_uses_its_own_coordinates_and_missing_button_flag_cancels() {
        let mut button = Button::default();
        send(&mut button, WM_NCLBUTTONDOWN, MAX, true);
        assert_eq!(send(&mut button, WM_LBUTTONUP, 0, false), (false, true));
        send(&mut button, WM_NCLBUTTONDOWN, MAX, true);
        send(&mut button, WM_MOUSEMOVE, HELD, false);
        assert_eq!(send(&mut button, WM_LBUTTONUP, 0, true), (true, true));
        send(&mut button, WM_NCLBUTTONDOWN, MAX, true);
        assert_eq!(send(&mut button, WM_MOUSEMOVE, 0, true), (false, true));
        assert!(!button.armed && !button.hovered);
    }

    #[test]
    fn tracking_or_capture_failure_never_arms_the_button() {
        let mut button = Button::default();
        assert_eq!(button.request(Event::Enter), Some(Request::TrackLeave));
        assert_eq!(button.request(Event::Down), Some(Request::Capture));
        for event in [Event::Enter, Event::Down] {
            button.update(event, false);
            assert!(!button.hovered && !button.armed);
        }
        button.update(Event::Enter, true);
        assert_eq!(button.request(Event::Down), Some(Request::Capture));
        button.update(Event::Down, false);
        assert!(!button.hovered && !button.armed);
        button.update(Event::Down, true);
        button.update(Event::OffButton, true);
        assert_eq!(button.request(Event::Enter), None);
    }

    #[test]
    fn resize_bursts_queue_one_dismissal_per_turn_without_losing_clicks() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        let state = State::new(ui.as_weak());
        let clicks = Rc::new(Cell::new(0));
        ui.on_chrome({
            let clicks = clicks.clone();
            move |name| {
                assert_eq!(name, "maximize");
                clicks.set(clicks.get() + 1);
            }
        });
        for turn in 1..=2 {
            assert!(state.defer_action(WM_ENTERSIZEMOVE, 0, Event::Leave, false));
            for _ in 0..50 {
                assert!(!state.defer_action(WM_SIZE, SIZE_RESTORED as usize, Event::Leave, false));
            }
            assert!(state.defer_action(WM_LBUTTONUP, 0, Event::Up, true));
            assert!(!state.defer_action(WM_SIZE, SIZE_MAXIMIZED as usize, Event::Leave, false));
            assert!(state.dismissal_pending.get());
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
            assert!(!state.dismissal_pending.get());
            assert_eq!(clicks.get(), turn);
        }
    }

    #[test]
    fn native_press_resize_and_maximize_close_the_search_dropdown() {
        use crate::i18n;
        use i_slint_backend_testing::ElementHandle;
        let _lang = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        i18n::apply_ui_lang(&ui);
        ui.set_profile_loaded(true);
        ui.set_has_account(true);
        ui.set_search("example".into());
        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180., 800.));
        let combo = ElementHandle::find_by_accessible_label(&ui, "Search in")
            .next().expect("loaded mailbox shows the search scope selector");
        // Only the expanded dropdown shows the unselected scope.
        let open = || ElementHandle::find_by_accessible_label(&ui, "All folders").next().is_some();
        let state = State::new(ui.as_weak());
        assert!(!open());
        for (msg, w) in [
            (WM_NCLBUTTONDOWN, MAX),
            (WM_NCLBUTTONDBLCLK, MAX),
            (WM_ENTERSIZEMOVE, 0),
            (WM_SIZE, SIZE_MAXIMIZED as usize),
            (WM_SIZE, SIZE_RESTORED as usize),
        ] {
            combo.invoke_accessible_expand_action();
            assert!(open());
            let event = classify(msg, w, false, false).0.unwrap();
            assert!(state.defer_action(msg, w, event, false));
            assert!(open(), "dismissal must wait until the native callback returns");
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
            assert!(!open(), "dropdown still open after message {msg:#x}, wParam {w}");
            assert!(!ui.window().is_maximized());
        }
        // Keyboard and accessibility activation still use the direct chrome path.
        combo.invoke_accessible_expand_action();
        assert!(open(), "expanding Search in should show All folders");
        assert_eq!(resize_strip(&ui), 4.);
        toggle_maximize(&ui);
        assert!(!open(), "maximizing should dismiss the dropdown");
        assert!(ui.window().is_maximized());
        assert_eq!(resize_strip(&ui), 0.);
        toggle_maximize(&ui);
        assert_eq!(resize_strip(&ui), 4.);
    }
}
