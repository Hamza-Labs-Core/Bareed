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

fn contains(b: MaximizeBounds, strip: f32, scale: f32, x: i32, y: i32) -> bool {
    let (x, y) = (x as f32, y as f32);
    x >= b.x * scale && x < (b.x + b.width) * scale
        && y >= b.y.max(strip) * scale && y < (b.y + b.height) * scale
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Button {
    hovered: bool,
    pressed: bool,
}

enum Event {
    Enter,
    Down,
    Up,
    Leave,
}

impl Button {
    fn update(&mut self, event: Event) -> bool {
        self.hovered = !matches!(event, Event::Leave);
        match event {
            Event::Enter => (),
            Event::Down => self.pressed = true,
            Event::Up => return std::mem::take(&mut self.pressed),
            Event::Leave => self.pressed = false,
        }
        false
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
    let max = w == HTMAXBUTTON as usize;
    let event = match msg {
        WM_NCHITTEST => {
            let mut point = POINT { x: l as i16 as i32, y: (l >> 16) as i16 as i32 };
            if let Some(ui) = (*ptr).ui.upgrade() {
                // Read Slint's live binding on demand, including after RTL, DPI
                // or layout changes. Client origin also accounts for the shadow.
                if ScreenToClient(hwnd, &mut point) != 0 && contains(
                    ui.get_maximize_bounds(), ui.get_resize_strip(),
                    ui.window().scale_factor(), point.x, point.y,
                ) {
                    return HTMAXBUTTON as isize;
                }
            }
            return DefSubclassProc(hwnd, msg, w, l);
        }
        WM_NCMOUSEMOVE if max => Event::Enter,
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if max => Event::Down,
        WM_NCLBUTTONUP if max => Event::Up,
        WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_CANCELMODE | WM_KILLFOCUS => Event::Leave,
        _ => return DefSubclassProc(hwnd, msg, w, l),
    };
    let previous = (*ptr).button.get();
    let mut button = previous;
    let toggle = button.update(event);
    (*ptr).button.set(button);
    if let Some(ui) = (*ptr).ui.upgrade() {
        if button.hovered && !previous.hovered {
            TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_NONCLIENT | TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            });
        }
        if previous != button {
            ui.set_maximize_hovered(button.hovered);
            ui.set_maximize_pressed(button.pressed);
        }
        if toggle {
            ui.invoke_chrome("maximize".into());
        }
    }
    if max && matches!(msg, WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK | WM_NCLBUTTONUP) {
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
                    4., scale, x, y,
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
        assert!(!contains(b.clone(), 4., 1.25, 43, 4));
        assert!(contains(b, 4., 1.25, 43, 5));
    }

    #[test]
    fn only_release_inside_after_a_press_toggles() {
        let mut button = Button::default();
        assert!(!button.update(Event::Down));
        assert!(button.pressed && button.hovered);
        assert!(button.update(Event::Up));
        assert!(!button.pressed && button.hovered);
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
