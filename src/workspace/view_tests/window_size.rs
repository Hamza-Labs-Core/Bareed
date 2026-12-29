//! Nothing that opens over the main window may change its size, nor the size
//! of what is in it: a dialog in the middle of that then goes out of sight.
use super::*;
use i_slint_backend_testing::ElementHandle as Element;
use i_slint_core::window::WindowInner;
use slint::platform::{
    software_renderer::{RepaintBufferType, SoftwareRenderer},
    Key, LayoutConstraints, Platform, Renderer, WindowAdapter, WindowEvent, WindowProperties,
};
use slint::{LogicalPosition, LogicalSize, PhysicalSize, SharedString, Window};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

/// Hidden rows over a window with a menu bar, as the windows of Bareed have for
/// macOS, without and with a place of their own. Like those windows it says
/// itself what size it would like: Slint would ask for room for the rows if not.
mod probe {
    slint::slint! {
        #[edition = "1.19"]
        component Unplaced inherits Rectangle {
            in property <[string]> rows;
            VerticalLayout { visible: false; for row in root.rows: Text { text: row; } }
        }
        component Placed inherits Rectangle {
            in property <[string]> rows;
            VerticalLayout { x: 0px; y: 0px; visible: false; for row in root.rows: Text { text: row; } }
        }
        export component OverlayProbe inherits Window {
            preferred-width: 1180px; preferred-height: 740px;
            min-width: 870px; min-height: 510px;
            in property <[string]> rows;
            in property <int> kind;
            in property <bool> app-menu;
            out property <length> content: all.height;
            if root.app-menu: MenuBar { Menu { title: "Probe"; MenuItem { title: "Quit"; } } }
            all := Rectangle { }
            if root.kind == 1: Unplaced { rows: root.rows; }
            if root.kind == 2: Placed { rows: root.rows; }
        }
    }
}

thread_local! { static ASKED: Cell<LayoutConstraints> = Cell::new(LayoutConstraints::default()); }

/// Notes what a window asks for, where the winit backend would pass it on.
struct Asking {
    window: Window,
    renderer: SoftwareRenderer,
    size: Cell<PhysicalSize>,
}
impl WindowAdapter for Asking {
    fn window(&self) -> &Window {
        &self.window
    }
    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }
    fn size(&self) -> PhysicalSize {
        self.size.get()
    }
    fn set_size(&self, size: slint::WindowSize) {
        let scale = self.window.scale_factor();
        self.size.set(size.to_physical(scale));
        self.window.dispatch_event(WindowEvent::Resized { size: size.to_logical(scale) });
    }
    fn update_window_properties(&self, properties: WindowProperties<'_>) {
        ASKED.set(properties.layout_constraints());
    }
}
struct AskingPlatform;
impl Platform for AskingPlatform {
    fn create_window_adapter(&self) -> std::result::Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(Rc::new_cyclic(|w: &Weak<Asking>| Asking {
            window: Window::new(w.clone()),
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::ReusedBuffer),
            size: Cell::new(PhysicalSize::new(1180, 740)),
        }))
    }
}

fn asked(window: &Window) -> LayoutConstraints {
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.take_snapshot().unwrap();
    }
    WindowInner::from_pub(window).update_window_properties();
    ASKED.get()
}

/// 400 folders inside others, every second name in Arabic.
fn folders() -> Vec<SharedString> {
    (0..400)
        .map(|i| {
            if i % 2 == 0 {
                format!("Projects/Clients of the northern office/Contracts, invoices and receipts/Letters from before the move {i}")
            } else {
                format!("المشاريع/عملاء المكتب الشمالي/العقود والفواتير والإيصالات/المراسلات السابقة للانتقال {i}")
            }
            .into()
        })
        .collect()
}

fn find(v: &View, label: &str, role: i_slint_backend_testing::AccessibleRole) -> Option<Element> {
    Element::find_by_accessible_label(&v.ui, label).find(|e| e.accessible_role() == Some(role))
}
/// A choice in the open list, if it is in view.
fn choice(v: &View, label: &str) -> Option<Element> {
    find(v, label, i_slint_backend_testing::AccessibleRole::ListItem)
}
fn bounds(e: &Element) -> (LogicalPosition, LogicalSize) {
    (e.absolute_position(), e.size())
}
fn middle(e: &Element) -> LogicalPosition {
    let (p, s) = bounds(e);
    LogicalPosition::new(p.x + s.width / 2., p.y + s.height / 2.)
}
fn by_id(v: &View, id: &str) -> Element {
    Element::find_by_element_id(&v.ui, id).next().unwrap_or_else(|| panic!("no {id}"))
}

/// Sweep, in the language of the test.
fn sweep() -> View {
    let mut v = setup_account_view("sample", false, false, false);
    // Slint can only be told the language once there is a component.
    crate::i18n::apply_ui_lang(&v.ui);
    v.ui.show().unwrap();
    v.command("Sweep").unwrap();
    v.ui.set_sweep_destinations(model(folders()));
    v.ui.set_sweep_action_needs_folder(true);
    v
}

/// What is in the window is as large as the window itself.
fn assert_fills(v: &View, what: &str) {
    let window = v.ui.window();
    let size = window.size().to_logical(window.scale_factor());
    let content = by_id(v, "Desktop::shortcuts").size();
    assert!(
        (content.width - size.width).abs() < 1. && (content.height - size.height).abs() < 1.,
        "{what}: {content:?} in a window of {size:?}"
    );
}

/// Slint counts an element without a place in the least size of its parent. The
/// window asks for no more, as it gives its own `min-height` and
/// `preferred-height`, but the layout that holds what is in a window with a menu
/// bar gives it that size.
#[test]
fn hidden_rows_without_a_place_make_the_content_larger_than_the_window() {
    slint::platform::set_platform(Box::new(AskingPlatform)).unwrap();
    let ui = probe::OverlayProbe::new().unwrap();
    ui.set_rows(model(folders()));
    ui.show().unwrap();
    let before = asked(ui.window());
    let (least, liked) = (before.min.unwrap(), before.preferred);
    assert_eq!((least.width, least.height), (870., 510.));
    assert_eq!((liked.width, liked.height), (1180., 740.));
    let height = ui.window().size().to_logical(ui.window().scale_factor()).height;
    assert_eq!(ui.get_content(), height);
    ui.set_kind(1);
    assert_eq!(asked(ui.window()), before);
    assert!(ui.get_content() > height + 2000., "{} in {height}", ui.get_content());
    ui.set_kind(2);
    assert_eq!(asked(ui.window()), before);
    assert_eq!(ui.get_content(), height);
}

#[test]
fn no_list_or_menu_changes_the_size_of_the_window_or_of_its_content() {
    slint::platform::set_platform(Box::new(AskingPlatform)).unwrap();
    crate::i18n::register_bundled_fonts();
    for (lang, rtl) in [(crate::i18n::Lang::En, false), (crate::i18n::Lang::Ar, true)] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let v = sweep();
        assert_eq!(v.ui.get_rtl(), rtl);
        v.ui.set_sweep_folder_choices(model(folders()));
        v.ui.set_sweep_has_server(true);
        let names = folders();
        let stays = |what: &str, open: &dyn Fn(), close: &dyn Fn()| {
            let before = asked(v.ui.window());
            assert_fills(&v, &format!("before {what}, right to left: {rtl}"));
            open();
            assert_eq!(asked(v.ui.window()), before, "{what}, right to left: {rtl}");
            assert_fills(&v, &format!("{what}, right to left: {rtl}"));
            close();
            assert_eq!(asked(v.ui.window()), before, "{what} closed, right to left: {rtl}");
            assert_fills(&v, &format!("{what} closed, right to left: {rtl}"));
        };
        let listed = || {
            settled(&v);
            assert!(choice(&v, &names[0]).is_some(), "the list is not open");
        };
        for (tab, id) in [("local", "sweep-local-dest"), ("local", "sweep-folder"), ("server", "sweep-server-dest")] {
            v.ui.set_sweep_tab(tab.into());
            settled(&v);
            stays(id, &|| { v.ui.set_open_combo_id(id.into()); listed(); }, &|| v.ui.set_open_combo_id("".into()));
        }
        v.ui.set_form("New rule".into());
        let field = |label: &str, editable| Field { choices: model(folders()), editable_choices: editable, ..field(label, String::new()) };
        v.ui.set_fields(model(vec![field("Folder", false), field("Header", true)]));
        settled(&v);
        stays("a folder of a rule", &|| { v.ui.set_open_combo_id("field-0".into()); listed(); }, &|| v.ui.set_open_combo_id("".into()));
        stays("a header of a rule", &|| { v.ui.set_rule_picker_open_index(1); listed(); }, &|| v.ui.set_rule_picker_open_index(-1));
        v.ui.set_form("".into());
        let covered = || {
            settled(&v);
            assert!(v.ui.get_maximize_covered(), "the menu is not open");
        };
        stays("a menu of a message", &|| { v.ui.set_mail_menu(model(folders())); covered(); }, &|| v.ui.set_mail_menu(model(vec![])));
        let commands = || folders().into_iter().map(|text| FolderAction { id: "Rename".into(), text, enabled: true, ..Default::default() }).collect::<Vec<_>>();
        stays("a menu of a folder", &|| { v.ui.set_folder_menu(model(commands())); covered(); }, &|| v.ui.set_folder_menu(model(vec![])));
        stays("a menu of the ribbon", &|| { v.ui.set_flyout(model(folders())); covered(); }, &|| v.ui.set_flyout(model(vec![])));
        v.ui.hide().unwrap();
    }
}

#[test]
fn tab_and_backtab_reveal_sweep_fields() {
    crate::i18n::register_bundled_fonts();
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        for scale_factor in [1., 1.5] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let v = sweep();
            v.ui.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
            v.ui.window().set_size(LogicalSize::new(870., 510.));
            settled(&v);
            for key in [Key::Tab, Key::Backtab] {
                let mut fields = std::collections::HashSet::new();
                for _ in 0..100 {
                    press_keys(&v, &[key.into()]);
                    settled(&v);
                    let label = v.ui.get_sweep_focus_label();
                    if label.is_empty() { continue; }
                    let field = find(&v, label.as_str(), i_slint_backend_testing::AccessibleRole::Combobox).unwrap();
                    let (p, s) = bounds(&field);
                    let (top, area) = bounds(&by_id(&v, "Desktop::form-scroll"));
                    assert!(p.y >= top.y - 0.5 && p.y + s.height <= top.y + area.height + 0.5, "{label} at {p:?}");
                    fields.insert(label.to_string());
                    if fields.len() == 5 { break; }
                }
                assert_eq!(fields.len(), 5, "{fields:?}");
            }
            v.ui.hide().unwrap();
        }
    }
}

/// From a click on the field to the folder chosen, in small windows too.
#[test]
fn a_folder_is_chosen_from_a_long_list_inside_the_window() {
    crate::i18n::register_bundled_fonts();
    for (width, height, scale_factor, lang) in [
        (870., 510., 1., crate::i18n::Lang::En),
        (870., 510., 1.5, crate::i18n::Lang::Ar),
        (1180., 740., 1., crate::i18n::Lang::Ar),
        (1180., 740., 1.5, crate::i18n::Lang::En),
    ] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let at = format!("{width}x{height} at {scale_factor}, {lang:?}");
        let v = sweep();
        v.ui.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        v.ui.window().set_size(LogicalSize::new(width, height));
        settled(&v);
        let picked = Rc::new(RefCell::new(vec![]));
        let result = picked.clone();
        v.ui.on_sweep_change(move |key, value| result.borrow_mut().push((key.to_string(), value.to_string())));
        let name = crate::i18n::tr_str("Destination folder");
        let combo = || find(&v, &name, i_slint_backend_testing::AccessibleRole::Combobox);
        // Near the top of the form. Without it the names below are not those in
        // the window, and no scrolling would find them.
        let first = crate::i18n::tr_str("Folder");
        assert!(find(&v, &first, i_slint_backend_testing::AccessibleRole::Combobox).is_some(), "{at}: no field {first}");
        let card = by_id(&v, "Desktop::formcard");
        // In a small window the field is further down the form, which scrolls
        // above the lines and buttons at the foot of the dialog.
        let in_view = || {
            combo().is_some_and(|c| {
                let ((form, room), (field, size)) = (bounds(&by_id(&v, "Desktop::form-scroll")), bounds(&c));
                field.y >= form.y && field.y + size.height <= form.y + room.height
            })
        };
        for _ in 0..40 {
            if in_view() { break; }
            let position = middle(&card);
            v.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
            v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -60. });
            // The wheel moves the form over 180 ms.
            for _ in 0..6 {
                std::thread::sleep(Duration::from_millis(40));
                slint::platform::update_timers_and_animations();
            }
            settled(&v);
        }
        assert!(in_view(), "{at}: the field cannot be reached");
        let before = bounds(&card);
        let names = folders();
        let panel = || {
            let (p, s) = bounds(&by_id(&v, "PickerOverlay::panel"));
            assert!(p.x >= 0. && p.y >= 0. && p.x + s.width <= width && p.y + s.height <= height, "{at}: {p:?} {s:?}");
            assert_eq!(bounds(&by_id(&v, "Desktop::formcard")), before, "{at}: the dialog moved");
            (p, s)
        };
        let inside = |label: &str| {
            let (p, s) = panel();
            let y = middle(&choice(&v, label).unwrap_or_else(|| panic!("{at}: {label} is not in view"))).y;
            assert!(y > p.y && y < p.y + s.height, "{at}: {label} at {y}");
        };
        click(&v, middle(&combo().unwrap()));
        settled(&v);
        assert_eq!(v.ui.get_open_combo_id(), "sweep-local-dest", "{at}");
        assert_fills(&v, &at);
        inside(&names[0]);
        // Several folders at a time, not a slit.
        inside(&names[2]);
        press_keys(&v, &[Key::End.into()]);
        settled(&v);
        inside(&names[399]);
        for typed in ["1", "2", "3"] {
            press_keys(&v, &[typed.into()]);
        }
        settled(&v);
        inside(&names[123]);
        assert!(choice(&v, &names[122]).is_none(), "{at}: the filter let more through");
        press_keys(&v, &[Key::Return.into()]);
        settled(&v);
        assert_eq!(picked.borrow().as_slice(), [("local-dest".to_string(), "123".to_string())], "{at}");
        assert_eq!(v.ui.get_open_combo_id(), "", "{at}");
        assert_eq!(bounds(&by_id(&v, "Desktop::formcard")), before, "{at}");
        v.ui.hide().unwrap();
    }
}

/// Where the system has a window, and how large.
type Place = ((i32, i32), (u32, u32), bool);
fn place(window: &slint::winit_030::winit::window::Window) -> Place {
    let (at, size) = (window.outer_position().unwrap(), window.outer_size());
    ((at.x, at.y), (size.width, size.height), window.is_maximized())
}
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

/// Only the Windows step of the CI that sets `BAREED_REAL_WINDOW` runs it: it
/// needs a display, and a process in which no other test has a window.
#[test]
fn a_real_window_stays_as_it_is_when_a_list_opens() {
    if std::env::var_os("BAREED_REAL_WINDOW").is_none() {
        return;
    }
    crate::window_theme::select(false).unwrap();
    crate::i18n::register_bundled_fonts();
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let done = Rc::new(Cell::new(false));
    let finished = done.clone();
    let v = sweep();
    slint::spawn_local(async move {
        look(v).await;
        finished.set(true);
        slint::quit_event_loop().unwrap();
    })
    .unwrap();
    slint::Timer::single_shot(Duration::from_secs(90), || slint::quit_event_loop().unwrap());
    slint::run_event_loop().unwrap();
    assert!(done.get(), "nothing happened in 90 seconds");
    println!("the real window stayed as it was");
}

async fn look(v: View) {
    use slint::winit_030::WinitWindowAccessor;
    let names = folders();
    assert!(v.ui.get_rtl());
    let window = v.ui.window().winit_window().await.unwrap();
    for maximized in [false, true] {
        v.ui.window().set_maximized(maximized);
        pause(1500).await;
        let before = place(&window);
        let card = bounds(&by_id(&v, "Desktop::formcard"));
        println!("before: {before:?}, the dialog at {card:?}");
        assert_fills(&v, "before");
        assert_eq!(before.2, maximized, "the system did not maximise the window");
        v.ui.set_open_combo_id("sweep-local-dest".into());
        pause(1000).await;
        assert_eq!(place(&window), before, "with the list open");
        assert_eq!(bounds(&by_id(&v, "Desktop::formcard")), card, "the dialog moved");
        assert_fills(&v, "with the list open");
        let first = choice(&v, &names[0]).expect("the list is not open");
        first.invoke_accessible_default_action();
        pause(500).await;
        assert_eq!(v.ui.get_open_combo_id(), "");
        assert_eq!(place(&window), before, "after a choice");
    }
    // The same rows without a place do change what is in a window here, so what
    // was compared above can tell the difference.
    let probe = probe::OverlayProbe::new().unwrap();
    probe.set_rows(model(names));
    probe.show().unwrap();
    let window = probe.window().winit_window().await.unwrap();
    pause(1000).await;
    let before = (place(&window), probe.get_content());
    probe.set_kind(2);
    pause(1000).await;
    assert_eq!((place(&window), probe.get_content()), before, "rows with a place");
    probe.set_kind(1);
    pause(1000).await;
    let after = (place(&window), probe.get_content());
    println!("rows without a place: {before:?} became {after:?}");
    assert_eq!(after.0, before.0, "the window itself");
    assert!(after.1 > before.1 + 2000., "{before:?} {after:?}");
}
