//! Throwaway: the whole app in a real window, moved through the shapes a
//! window can have while a long folder list opens and closes in Sweep, with
//! real mouse and keyboard input. Never to be merged.
use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle as Element};
use i_slint_core::item_tree::{ItemTree, ItemTreeRc};
use i_slint_core::layout::Orientation;
use i_slint_core::window::WindowInner;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::platform::{Key, WindowEvent};
use slint::winit_030::{winit::window::Window, WinitWindowAccessor};
use std::cell::Cell;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ACCOUNT: &str = "mine";

async fn pause(ms: u64) {
    let over = Rc::new(Cell::new(None));
    std::future::poll_fn(move |cx| match over.get() {
        Some(true) => std::task::Poll::Ready(()),
        Some(false) => std::task::Poll::Pending,
        None => {
            over.set(Some(false));
            let (over, waker) = (over.clone(), cx.waker().clone());
            slint::Timer::single_shot(Duration::from_millis(ms), move || {
                over.set(Some(true));
                waker.wake();
            });
            std::task::Poll::Pending
        }
    })
    .await
}

/// One movement of a hand on the real mouse or keyboard.
enum Act {
    Move(i32, i32),
    Button(bool),
    Key(u16, bool),
}
fn act(a: &Act) {
    let mut input = INPUT::default();
    match *a {
        Act::Move(x, y) => {
            unsafe { SetCursorPos(x, y) };
            return;
        }
        Act::Button(down) => {
            input.r#type = INPUT_MOUSE;
            input.Anonymous.mi = MOUSEINPUT { dwFlags: if down { MOUSEEVENTF_LEFTDOWN } else { MOUSEEVENTF_LEFTUP }, ..Default::default() };
        }
        Act::Key(key, down) => {
            input.r#type = INPUT_KEYBOARD;
            let arrow = matches!(key, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_LWIN);
            let flags = (if down { 0 } else { KEYEVENTF_KEYUP }) | (if arrow { KEYEVENTF_EXTENDEDKEY } else { 0 });
            input.Anonymous.ki = KEYBDINPUT { wVk: key, dwFlags: flags, ..Default::default() };
        }
    }
    if unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) } != 1 {
        println!("Windows did not take the input");
    }
}
/// From a thread of its own, as a window being sized keeps the thread of the app.
async fn hands(acts: Vec<Act>) {
    let time = 40 * acts.len() as u64;
    std::thread::spawn(move || {
        for a in &acts {
            act(a);
            std::thread::sleep(Duration::from_millis(30));
        }
    });
    pause(time + 100).await;
}
async fn press(keys: &[u16]) {
    let down = keys.iter().map(|k| Act::Key(*k, true));
    hands(down.chain(keys.iter().rev().map(|k| Act::Key(*k, false))).collect()).await;
}
fn on_screen(hwnd: HWND, x: f32, y: f32) -> (i32, i32) {
    let mut at = POINT { x: x as i32, y: y as i32 };
    unsafe { ClientToScreen(hwnd, &mut at) };
    (at.x, at.y)
}

fn wide(r: &RECT) -> (i32, i32) {
    (r.right - r.left, r.bottom - r.top)
}
fn rect(r: &RECT) -> String {
    format!("{},{} {}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top)
}
fn outer(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) };
    r
}
fn work_area() -> RECT {
    let mut r = RECT::default();
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut r).cast(), 0) };
    r
}

struct App {
    ui: Desktop,
    win: std::sync::Arc<Window>,
    hwnd: HWND,
    out: std::path::PathBuf,
    wrong: Cell<usize>,
    pictures: Cell<usize>,
}

impl App {
    /// Every size there is, and what does not fit together in them.
    fn sizes(&self) -> (String, Vec<String>) {
        let (ui, win) = (&self.ui, &self.win);
        let (mut client, mut place) = (RECT::default(), WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() });
        unsafe {
            GetClientRect(self.hwnd, &mut client);
            GetWindowPlacement(self.hwnd, &mut place);
        }
        let inner = win.inner_size();
        let window = ui.window();
        let (known, scale) = (window.size(), window.scale_factor());
        let inner_window = WindowInner::from_pub(window);
        let item = inner_window.window_item().unwrap();
        let (width, height) = (item.as_pin_ref().width().get(), item.as_pin_ref().height().get());
        let tree = inner_window.component();
        let tree = ItemTreeRc::borrow_pin(&tree);
        let h = tree.as_ref().layout_info(Orientation::Horizontal);
        let v = tree.as_ref().layout_info(Orientation::Vertical);
        // The renderer gives its surface the size Slint knows each time it draws.
        let surface = crate::compose_pane::DRAWN.with(|d| d.get());
        let element = |id: &str| {
            Element::find_by_element_id(ui, id).next().map(|e| {
                let (p, s) = (e.absolute_position(), e.size());
                format!("{},{} {}x{}", p.x, p.y, s.width, s.height)
            })
        };
        let told = format!(
            "outer {} | client {:?} | winit {}x{} | Slint {}x{} at {scale} | drawn {surface:?} | item {width}x{height} | saved normal {} | \
             min {}x{} max {}x{} preferred {}x{} | maximised {} focus {} | card {:?} | list {:?} | form height {}",
            rect(&outer(self.hwnd)), wide(&client), inner.width, inner.height, known.width, known.height, rect(&place.rcNormalPosition),
            h.min, v.min, h.max, v.max, h.preferred, v.preferred, win.is_maximized(), win.has_focus(),
            element("Desktop::formcard"), element("PickerOverlay::panel"), ui.get_form_height(),
        );
        let (w, h) = wide(&client);
        let mut wrong = vec![];
        for (name, (x, y)) in [
            ("winit", (inner.width as f32, inner.height as f32)),
            ("Slint", (known.width as f32, known.height as f32)),
            ("the drawn surface", (surface.0 as f32, surface.1 as f32)),
            ("the layout", (width * scale, height * scale)),
        ] {
            if (x - w as f32).abs() > 1.5 || (y - h as f32).abs() > 1.5 {
                wrong.push(format!("{name} has {x}x{y}, the client area is {w}x{h}"));
            }
        }
        (told, wrong)
    }

    /// Prints the sizes each time one of them changes.
    async fn watch(&self, what: &str, ms: u64) {
        let start = Instant::now();
        let mut last = String::new();
        while start.elapsed() < Duration::from_millis(ms) {
            for event in crate::compose_pane::TOLD.with(|t| std::mem::take(&mut *t.borrow_mut())) {
                println!("[{what} +{} ms] event {event}", start.elapsed().as_millis());
            }
            let (now, _) = self.sizes();
            if now != last {
                println!("[{what} +{} ms] {now}", start.elapsed().as_millis());
                last = now;
            }
            pause(15).await;
        }
    }

    fn mismatch(&self, step: &str, why: &str) {
        self.wrong.set(self.wrong.get() + 1);
        println!("MISMATCH [{step}] {why}");
    }

    /// After a step, when all is at rest: the sizes, a picture of the real
    /// screen, and whether what it shows is what Slint would draw.
    async fn look(&self, step: &str, ms: u64) {
        self.watch(step, ms).await;
        for why in self.sizes().1 {
            self.mismatch(step, &why);
        }
        let (width, height, screen) = screen();
        let number = self.pictures.get() + 1;
        self.pictures.set(number);
        let file = self.out.join(format!("{number:03}-{}.png", step.replace([' ', ':', ','], "-")));
        if let Err(e) = image::save_buffer(&file, &screen, width as u32, height as u32, image::ColorType::Rgb8) {
            println!("no picture of {step}: {e}");
        }
        let (left, top) = on_screen(self.hwnd, 0., 0.);
        let Ok(drawn) = self.ui.window().take_snapshot() else {
            println!("Slint drew nothing for {step}");
            return;
        };
        // Its drawing counted as done what the window has yet to show.
        unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
        self.ui.window().request_redraw();
        let mut client = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut client) };
        let (w, h) = wide(&client);
        let mut bands = vec![];
        for band in 0..10 {
            let (mut all, mut other) = (0u32, 0u32);
            for y in (h * band / 10..h * (band + 1) / 10).step_by(2) {
                for x in (0..w).step_by(2) {
                    let (sx, sy) = (left + x, top + y);
                    if sx < 0 || sy < 0 || sx >= width || sy >= height {
                        continue;
                    }
                    all += 1;
                    let at = 3 * (sy * width + sx) as usize;
                    let same = x < drawn.width() as i32 && y < drawn.height() as i32 && {
                        let p = drawn.as_slice()[(y * drawn.width() as i32 + x) as usize];
                        [p.r, p.g, p.b].iter().zip(&screen[at..at + 3]).all(|(a, b)| a.abs_diff(*b) <= 24)
                    };
                    other += u32::from(!same);
                }
            }
            bands.push(if all == 0 { 0 } else { other * 100 / all });
        }
        println!("[{step}] painted otherwise, in percent from top to bottom: {bands:?}");
        if bands.iter().any(|b| *b >= 10) {
            self.mismatch(step, &format!("the screen does not show what Slint draws: {bands:?}"));
        }
        pause(60).await;
    }

    async fn click(&self, x: f32, y: f32) {
        let scale = self.ui.window().scale_factor();
        let (x, y) = on_screen(self.hwnd, x * scale, y * scale);
        println!("click at {x},{y} on the screen");
        hands(vec![Act::Move(x - 3, y), Act::Move(x, y), Act::Button(true), Act::Button(false)]).await;
    }

    fn set_rect(&self, r: &RECT) {
        let (w, h) = wide(r);
        unsafe { SetWindowPos(self.hwnd, std::ptr::null_mut(), r.left, r.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    /// Gives the window a shape, the way a person does if Windows plays along.
    async fn shape(&self, shape: &str, normal: &RECT) {
        let before = outer(self.hwnd);
        let work = work_area();
        let mut how = "";
        match shape {
            "maximised" => {
                self.ui.invoke_chrome("maximize".into());
                pause(800).await;
                how = "the button";
                if !self.win.is_maximized() {
                    how = "ShowWindow";
                    unsafe { ShowWindow(self.hwnd, SW_MAXIMIZE) };
                }
            }
            "half" => {
                press(&[VK_LWIN, VK_LEFT]).await;
                pause(900).await;
                how = "Win+Left";
                let half = RECT { right: work.left + (work.right - work.left) / 2, ..work };
                if wide(&outer(self.hwnd)).1 < wide(&work).1 - 20 {
                    how = "SetWindowPos";
                    self.set_rect(&half);
                }
            }
            "tall" => {
                let full = |app: &App| wide(&outer(app.hwnd)).1 >= wide(&work).1 - 20;
                if !full(self) {
                    how = "a double click on the top edge";
                    let (x, y) = on_screen(self.hwnd, wide(&before).0 as f32 / 2., 1.);
                    let twice = [true, false, true, false].map(Act::Button);
                    hands([Act::Move(x, y + 1), Act::Move(x, y)].into_iter().chain(twice).collect()).await;
                    pause(900).await;
                }
                if !full(self) {
                    println!("a double click on the top edge left it at {}", rect(&outer(self.hwnd)));
                    how = "Win+Shift+Up";
                    press(&[VK_LWIN, VK_SHIFT, VK_UP]).await;
                    pause(900).await;
                }
                if !full(self) {
                    how = "SetWindowPos";
                    self.set_rect(&RECT { top: work.top, bottom: work.bottom, ..before });
                }
            }
            _ => {
                if self.win.is_maximized() {
                    how = "the button";
                    self.ui.invoke_chrome("maximize".into());
                } else {
                    how = "SW_RESTORE";
                    unsafe { ShowWindow(self.hwnd, SW_RESTORE) };
                }
                pause(800).await;
                if wide(&outer(self.hwnd)) != wide(normal) {
                    println!("{how} left it at {}", rect(&outer(self.hwnd)));
                    how = "SetWindowPos";
                    self.set_rect(normal);
                }
            }
        }
        pause(500).await;
        println!("SHAPE {shape}, by {how}: {} -> {}", rect(&before), rect(&outer(self.hwnd)));
    }

    fn sweep(&self, tab: &str) {
        crate::with_state(|w| {
            if let Err(e) = w.command("Sweep", &self.ui) {
                println!("Sweep did not open: {e}");
            }
            if let Some(s) = w.sweep.as_mut() {
                s.server_label = Some("Outlook".into());
                s.tab = tab.into();
            }
            w.sync_sweep_ui(&self.ui);
        });
    }

    /// Opens the list of folders and says whether it is open.
    async fn open_list(&self, step: &str, tab: &str, by: &str) {
        let (label, id) = if tab == "server" { ("Move to", "sweep-server-dest") } else { ("Destination folder", "sweep-local-dest") };
        let label = crate::i18n::tr_str(label);
        let field = Element::find_by_accessible_label(&self.ui, &label).find(|e| e.accessible_role() == Some(AccessibleRole::Combobox));
        let Some(field) = field else {
            self.mismatch(step, "the field is not in view");
            return;
        };
        let (p, s) = (field.absolute_position(), field.size());
        self.click(p.x + s.width / 2., p.y + s.height / 2.).await;
        if by == "keyboard" {
            // The click and Escape leave the keyboard on the field.
            press(&[VK_ESCAPE]).await;
            pause(200).await;
            println!("{step}: after Escape the open list is {:?}, the form {:?}", self.ui.get_open_combo_id(), self.ui.get_form());
            press(&[VK_DOWN]).await;
        }
        if self.ui.get_open_combo_id() != id {
            println!("{step}: by {by} the open list is {:?}; opened without it", self.ui.get_open_combo_id());
            self.ui.set_open_combo_id(id.into());
        }
        pause(100).await;
        if Element::find_by_element_id(&self.ui, "PickerOverlay::panel").next().is_none() {
            self.mismatch(step, "the list is not open");
        }
    }

    fn key(&self, text: SharedString) {
        self.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.ui.window().dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn close(&self) {
        crate::with_state(|w| w.close_form(&self.ui));
    }

    /// The window must be where it was before the list opened.
    fn stayed(&self, step: &str, before: &RECT) {
        let now = outer(self.hwnd);
        if rect(&now) != rect(before) {
            self.mismatch(step, &format!("the window went from {} to {}", rect(before), rect(&now)));
        }
    }
}

/// The real screen, three bytes for a pixel.
fn screen() -> (i32, i32, Vec<u8>) {
    unsafe {
        let (width, height) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let dc = GetDC(std::ptr::null_mut());
        let copy = CreateCompatibleDC(dc);
        let bitmap = CreateCompatibleBitmap(dc, width, height);
        let old = SelectObject(copy, bitmap as _);
        BitBlt(copy, 0, 0, width, height, dc, 0, 0, SRCCOPY);
        SelectObject(copy, old);
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        GetDIBits(copy, bitmap, 0, height as u32, pixels.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
        DeleteObject(bitmap as _);
        DeleteDC(copy);
        ReleaseDC(std::ptr::null_mut(), dc);
        (width, height, pixels.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect())
    }
}

async fn drive(ui: Desktop) {
    let win = ui.window().winit_window().await.unwrap();
    let RawWindowHandle::Win32(handle) = win.window_handle().unwrap().as_raw() else { panic!("no window") };
    let hwnd = handle.hwnd.get() as HWND;
    let out = std::path::PathBuf::from(std::env::var_os("BAREED_EXPERIMENT").unwrap());
    let app = App { ui, win, hwnd, out, wrong: Cell::new(0), pictures: Cell::new(0) };
    println!("\nmonitor {:?}, work area {}", app.win.current_monitor().map(|m| (m.size(), m.scale_factor())), rect(&work_area()));
    unsafe { SetForegroundWindow(hwnd) };
    app.look("started", 2500).await;
    crate::with_state(|w| {
        if let Err(e) = w.pick(0, &app.ui) {
            println!("no message chosen: {e}");
        }
    });
    app.look("message shown", 1200).await;
    let normal = outer(hwnd);
    for (n, shape) in ["normal", "maximised", "restored", "half", "restored", "tall", "restored"].into_iter().enumerate() {
        if n > 0 {
            app.shape(shape, &normal).await;
            app.look(&format!("{n} {shape}"), 200).await;
        }
        for tab in ["server", "local"] {
            for by in ["mouse", "keyboard"] {
                let step = |what: &str| format!("{n} {shape} {tab} {by} {what}");
                app.sweep(tab);
                app.look(&step("1 dialog"), 400).await;
                let before = outer(hwnd);
                app.open_list(&step("2 open"), tab, by).await;
                app.look(&step("2 open"), 600).await;
                app.stayed(&step("2 open"), &before);
                press(&[0x31]).await;
                app.look(&step("3 typed"), 250).await;
                app.stayed(&step("3 typed"), &before);
                app.key(Key::Return.into());
                app.look(&step("4 chosen"), 300).await;
                app.stayed(&step("4 chosen"), &before);
                app.close();
                app.watch(&step("5 closed"), 150).await;
            }
        }
    }
    // The window gets another shape while the list is open.
    for shape in ["maximised", "half", "tall"] {
        let step = |what: &str| format!("while open {shape} {what}");
        app.sweep("server");
        pause(300).await;
        app.open_list(&step("1 open"), "server", "mouse").await;
        app.look(&step("1 open"), 400).await;
        app.shape(shape, &normal).await;
        app.look(&step("2 changed"), 400).await;
        app.shape("restored", &normal).await;
        app.look(&step("3 restored"), 400).await;
        app.close();
        pause(200).await;
    }
    println!("RESULT: went through every case, {} mismatches in {} steps", app.wrong.get(), app.pictures.get());
    use std::io::Write;
    let _ = std::io::stdout().flush();
    std::process::exit(0);
}

#[test]
fn the_real_app_with_a_long_folder_list() {
    if std::env::var_os("BAREED_EXPERIMENT").is_none() {
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let mut folders = vec![
        json!({"id": "Inbox", "name": "Inbox", "role": "inbox"}),
        json!({"id": "Trash", "name": "Trash", "role": "trash"}),
        json!({"id": "Archive", "name": "Archive", "role": "archive"}),
    ];
    folders.extend((0..400).map(|i| {
        let name = if i % 2 == 0 { format!("Projects/Clients of the north/Letters and contracts {i}") } else { format!("المشاريع/عملاء الشمال/المراسلات والعقود {i}") };
        json!({"id": format!("f{i}"), "name": name, "role": ""})
    }));
    let store = Store::open_profile(profile.path(), true).unwrap();
    store
        .save_config(ACCOUNT, &json!({"id": ACCOUNT, "email": "me@example.test", "provider": "sample", "folders": folders}))
        .unwrap();
    for i in 0..12 {
        store
            .ingest(ACCOUNT, &format!("m{i}"), message(&format!("Made up letter {i}"), "Shop", &format!("2026-12-{:02}T09:00:00Z", 10 + i), &format!("<{i}@x>"), ""), &[])
            .unwrap();
    }
    drop(store);
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(570));
        println!("RESULT: took too long");
        std::process::exit(3);
    });
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(200));
        let (tell, hear) = std::sync::mpsc::channel();
        let asked = slint::invoke_from_event_loop(move || {
            let ready = crate::STATE.with(|s| s.try_borrow().is_ok_and(|s| s.as_ref().is_some_and(|w| !w.entries.is_empty())));
            let ui = crate::RULES_UI.with(|c| c.borrow().as_ref().and_then(|weak| weak.upgrade()));
            if let (true, Some(ui)) = (ready, ui) {
                slint::spawn_local(drive(ui)).unwrap();
                let _ = tell.send(());
            }
        });
        if asked.is_ok() && hear.recv().is_ok() {
            return;
        }
    });
    let lang = std::env::var_os("BAREED_EXPERIMENT_LANG").unwrap_or("ar".into());
    let arguments: [std::ffi::OsString; 4] = ["--data-dir".into(), profile.path().into(), "--lang".into(), lang];
    crate::start_with_args(arguments.into_iter()).unwrap();
}
