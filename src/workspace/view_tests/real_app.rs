//! Throwaway: the whole app in a real window, with every size printed while a
//! long folder list opens and closes in Sweep. Never to be merged.
use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle as Element};
use i_slint_core::item_tree::{ItemTree, ItemTreeRc};
use i_slint_core::layout::Orientation;
use i_slint_core::window::WindowInner;
use slint::platform::{Key, WindowEvent};
use slint::winit_030::{winit::window::Window, WinitWindowAccessor};
use std::cell::Cell;
use std::time::{Duration, Instant};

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

fn sizes(ui: &Desktop, win: &Window) -> String {
    let (at, outer, inner) = (win.outer_position().unwrap(), win.outer_size(), win.inner_size());
    let window = ui.window();
    let known = window.size();
    let inner_window = WindowInner::from_pub(window);
    let item = inner_window.window_item().unwrap();
    let (width, height) = (item.as_pin_ref().width().get(), item.as_pin_ref().height().get());
    let tree = inner_window.component();
    let tree = ItemTreeRc::borrow_pin(&tree);
    let h = tree.as_ref().layout_info(Orientation::Horizontal);
    let v = tree.as_ref().layout_info(Orientation::Vertical);
    let place = |id: &str| {
        Element::find_by_element_id(ui, id).next().map(|e| {
            let (p, s) = (e.absolute_position(), e.size());
            format!("{},{} {}x{}", p.x, p.y, s.width, s.height)
        })
    };
    format!(
        "outer {},{} {}x{} | inner {}x{} | Slint {}x{} at {} | item {width}x{height} | \
         min {}x{} max {}x{} preferred {}x{} | maximised {} focus {} | card {:?} | list {:?} | form height {}",
        at.x, at.y, outer.width, outer.height, inner.width, inner.height, known.width, known.height, window.scale_factor(),
        h.min, v.min, h.max, v.max, h.preferred, v.preferred, win.is_maximized(), win.has_focus(),
        place("Desktop::formcard"), place("PickerOverlay::panel"), ui.get_form_height(),
    )
}

/// Prints the sizes each time one of them changes.
async fn watch(ui: &Desktop, win: &Window, what: &str, ms: u64) {
    let start = Instant::now();
    let mut last = String::new();
    while start.elapsed() < Duration::from_millis(ms) {
        let now = sizes(ui, win);
        if now != last {
            println!("[{what} +{} ms] {now}", start.elapsed().as_millis());
            last = now;
        }
        pause(15).await;
    }
}

/// A picture of the real screen, taken by another program.
async fn shoot(name: &str) {
    let out = std::path::PathBuf::from(std::env::var_os("BAREED_EXPERIMENT").unwrap());
    let file = out.join(format!("{name}.png"));
    let script = std::env::current_dir().unwrap().join("experiment/shot.ps1");
    let mut child = std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .arg(&file)
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if let Some(status) = child.try_wait().unwrap() {
            println!("picture {name}: {status}");
            return;
        }
        pause(100).await;
    }
    let _ = child.kill();
    println!("picture {name}: took too long");
}

fn key(ui: &Desktop, text: SharedString) {
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
}

fn click(ui: &Desktop, e: &Element) {
    let (p, s) = (e.absolute_position(), e.size());
    let position = slint::LogicalPosition::new(p.x + s.width / 2., p.y + s.height / 2.);
    let button = slint::platform::PointerEventButton::Left;
    println!("click at {position:?}");
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
}

async fn drive(ui: Desktop) {
    let win = ui.window().winit_window().await.unwrap();
    println!("monitor {:?}", win.current_monitor().map(|m| (m.size(), m.position(), m.scale_factor())));
    watch(&ui, &win, "started", 3000).await;
    crate::with_state(|w| w.pick(0, &ui).unwrap());
    pause(1500).await;
    let mut broke = false;
    for maximised in [false, true] {
        for tab in ["server", "local"] {
            let at = format!("{}{tab}", if maximised { "maximised-" } else { "" });
            ui.window().set_maximized(maximised);
            pause(1500).await;
            crate::with_state(|w| {
                w.command("Sweep", &ui).unwrap();
                let s = w.sweep.as_mut().unwrap();
                s.server_label = Some("Outlook".into());
                s.tab = tab.into();
                w.sync_sweep_ui(&ui);
            });
            watch(&ui, &win, &format!("{at}: dialog"), 1000).await;
            let real = (win.outer_size(), win.outer_position().unwrap());
            println!("{at}: tab {}, {} folders", ui.get_sweep_tab(), ui.get_sweep_destinations().row_count());
            shoot(&format!("{at}-1-before")).await;
            let (label, id) = if tab == "server" { ("Move to", "sweep-server-dest") } else { ("Destination folder", "sweep-local-dest") };
            let label = crate::i18n::tr_str(label);
            let field = Element::find_by_accessible_label(&ui, &label).find(|e| e.accessible_role() == Some(AccessibleRole::Combobox));
            match &field {
                Some(e) => click(&ui, e),
                None => println!("{at}: the field is not in view"),
            }
            watch(&ui, &win, &format!("{at}: just clicked"), 300).await;
            if ui.get_open_combo_id() != id {
                println!("{at}: the click opened {:?}; opened without it", ui.get_open_combo_id());
                ui.set_open_combo_id(id.into());
            }
            watch(&ui, &win, &format!("{at}: open"), 2000).await;
            shoot(&format!("{at}-2-open")).await;
            for text in ["1", "2"] {
                key(&ui, text.into());
            }
            watch(&ui, &win, &format!("{at}: typed"), 1000).await;
            shoot(&format!("{at}-3-typed")).await;
            let open = (win.outer_size(), win.outer_position().unwrap());
            broke |= open != real;
            key(&ui, Key::Return.into());
            watch(&ui, &win, &format!("{at}: chosen"), 1000).await;
            shoot(&format!("{at}-4-chosen")).await;
            crate::with_state(|w| w.close_form(&ui));
            watch(&ui, &win, &format!("{at}: closed"), 1000).await;
        }
    }
    println!("RESULT: the real window {}", if broke { "CHANGED with the list open" } else { "kept its size and place" });
    use std::io::Write;
    std::io::stdout().flush().unwrap();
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
        std::thread::sleep(Duration::from_secs(280));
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
    let arguments: [std::ffi::OsString; 4] = ["--data-dir".into(), profile.path().into(), "--lang".into(), "ar".into()];
    crate::start_with_args(arguments.into_iter()).unwrap();
}
