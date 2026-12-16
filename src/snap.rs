//! Let Windows own Snap Layouts while Slint still draws the caption button.
//! For resizable windows Slint enables MAXIMIZE and winit sets WS_MAXIMIZEBOX
//! and WS_SIZEBOX (WS_THICKFRAME). Leave WM_NCCALCSIZE to winit, including
//! its frameless shadow and maximized monitor work-area handling.
use crate::{Desktop, MaximizeBounds};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{winit_030::WinitWindowAccessor, ComponentHandle};
use std::cell::Cell;
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ScreenToClient,
    UI::{
        Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

fn contains(b: MaximizeBounds, covered: bool, strip: f32, scale: f32, x: i32, y: i32) -> bool {
    // With no resize strip, extend through the title bar padding to the screen edge.
    let top = if strip == 0. { 0. } else { b.y.max(strip) };
    let (x, y) = (x as f32, y as f32);
    !covered && x >= b.x * scale && x < (b.x + b.width) * scale
        && y >= top * scale && y < (b.y + b.height) * scale
}

fn screen_point(l: isize) -> POINT {
    POINT { x: l as i16 as i32, y: (l >> 16) as i16 as i32 }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Button {
    hovered: bool,
    pressed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Enter,
    Down,
    Up,
    Leave,
}

fn classify(msg: u32, w: usize) -> (Option<Event>, bool) {
    let max = w == HTMAXBUTTON as usize;
    match msg {
        WM_NCMOUSEMOVE if max => (Some(Event::Enter), false),
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if max => (Some(Event::Down), true),
        WM_NCLBUTTONUP if max => (Some(Event::Up), true),
        WM_SHOWWINDOW if w == 0 => (Some(Event::Leave), false),
        WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_CANCELMODE | WM_KILLFOCUS
        | WM_MOUSEMOVE | WM_SIZE | WM_NCLBUTTONUP => (Some(Event::Leave), false),
        _ => (None, false),
    }
}

impl Button {
    fn update(&mut self, event: Event) -> bool {
        let toggle = event == Event::Up && self.pressed;
        match event {
            Event::Enter => self.hovered = true,
            Event::Down => *self = Self { hovered: true, pressed: true },
            Event::Up | Event::Leave => *self = Self::default(),
        }
        toggle
    }
}

struct State {
    ui: slint::Weak<Desktop>,
    button: Cell<Button>,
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
        let state = Box::new(State { ui: weak, button: Cell::default() });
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
        let mut point = screen_point(l);
        if let Some(ui) = (*ptr).ui.upgrade() {
            // Read live bindings after RTL, DPI or layout changes. Client origin
            // also accounts for the shadow.
            let strip = if ui.window().is_maximized() { 0. } else { ui.get_resize_strip() };
            if ScreenToClient(hwnd, &mut point) != 0 && contains(
                ui.get_maximize_bounds(), ui.get_maximize_covered(), strip,
                ui.window().scale_factor(), point.x, point.y,
            ) {
                return HTMAXBUTTON as isize;
            }
        }
    }
    let (event, swallow) = classify(msg, w);
    if let Some(event) = event {
        let previous = (*ptr).button.get();
        let mut button = previous;
        let toggle = button.update(event);
        if button.hovered && !previous.hovered {
            // Retry on the next move if Windows couldn't register a leave.
            button.hovered = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_NONCLIENT | TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            }) != 0;
        }
        if previous != button {
            (*ptr).button.set(button);
            if let Some(ui) = (*ptr).ui.upgrade() {
                ui.set_maximize_hovered(button.hovered);
                ui.set_maximize_pressed(button.pressed);
                if toggle {
                    // Run application code after leaving the native window procedure.
                    let weak = ui.as_weak();
                    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.invoke_chrome("maximize".into());
                        }
                    });
                }
            }
        }
    }
    if swallow {
        return 0;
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
        let point = screen_point(0xffce_ff9c_u32 as isize);
        assert_eq!((point.x, point.y), (-100, -50));
    }

    #[test]
    fn only_maximize_clicks_are_consumed() {
        let max = HTMAXBUTTON as usize;
        let caption = HTCAPTION as usize;
        for msg in [WM_NCLBUTTONDOWN, WM_NCLBUTTONDBLCLK] {
            assert_eq!(classify(msg, max), (Some(Event::Down), true));
            assert_eq!(classify(msg, caption), (None, false));
        }
        assert_eq!(classify(WM_NCLBUTTONUP, max), (Some(Event::Up), true));
        assert_eq!(classify(WM_NCLBUTTONUP, caption), (Some(Event::Leave), false));
        assert_eq!(classify(WM_NCMOUSEMOVE, max), (Some(Event::Enter), false));
        assert_eq!(classify(WM_NCMOUSEMOVE, caption), (Some(Event::Leave), false));
    }

    #[test]
    fn missed_leave_and_window_changes_cancel_without_consuming_messages() {
        for msg in [WM_MOUSEMOVE, WM_SIZE, WM_SHOWWINDOW, WM_NCMOUSELEAVE, WM_CANCELMODE, WM_KILLFOCUS] {
            assert_eq!(classify(msg, 0), (Some(Event::Leave), false));
        }
        assert_eq!(classify(WM_SHOWWINDOW, 1), (None, false));
    }

    #[test]
    fn only_release_inside_after_a_press_toggles() {
        let mut button = Button::default();
        assert!(!button.update(Event::Down));
        assert!(button.pressed && button.hovered);
        assert!(button.update(Event::Up));
        assert!(!button.pressed && !button.hovered);
        assert!(!button.update(Event::Up));
        button.update(Event::Down);
        button.update(Event::Leave);
        assert!(!button.hovered && !button.pressed);
        button.update(Event::Enter);
        assert!(!button.update(Event::Up));
        button.update(Event::Leave);
        assert!(!button.hovered);
    }
}
