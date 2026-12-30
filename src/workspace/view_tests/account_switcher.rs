//! The account switcher under the account at the top of the folder pane: opening and
//! closing it, its keys, its menus, the way into account setup, and what of it is logged.
use super::super::account_switcher::account_provider_tag;
use super::*;
use i_slint_backend_testing::ElementHandle;
use slint::platform::{update_timers_and_animations, Key, PointerEventButton, WindowEvent};
use std::cell::RefCell;

type Log = Rc<RefCell<Vec<String>>>;

fn english() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En)
}

/// `n` made-up mailboxes, the first one shown. Mailbox `i` has `i` unread messages.
fn mailboxes(n: usize) -> View {
    let mut v = View::new(
        false,
        &[(
            "a",
            message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""),
        )],
    );
    let first = v.w.accounts[0].clone();
    v.w.accounts = (0..n)
        .map(|i| {
            let mut a = first.clone();
            a.id = format!("box-{i}");
            a.email = format!("box{i}@example.com");
            a.sender_name = format!("Person {i}");
            a.folder_unread = [("Inbox".to_owned(), i as u64)].into_iter().collect();
            a
        })
        .collect();
    let folder = (
        "Projects".to_owned(),
        "Projects".to_owned(),
        String::new(),
        false,
    );
    v.w.accounts[0].folders.push(folder);
    v.w.refresh(&v.ui).unwrap();
    v
}

/// The window on screen, with what it asks for noted instead of done.
fn listening(v: &View, width: u32, height: u32) -> Log {
    let log = Log::default();
    let note = |log: &Log| {
        let log = log.clone();
        move |line: String| log.borrow_mut().push(line)
    };
    let say = note(&log);
    v.ui.on_select_account(move |i| say(format!("account {i}")));
    let say = note(&log);
    v.ui.on_cmd(move |c| say(format!("cmd {c}")));
    let say = note(&log);
    v.ui.on_add_account_provider(move |p| say(format!("add {p}")));
    let say = note(&log);
    v.ui.on_switcher_opened(move |s| say(format!("opened {s}")));
    let say = note(&log);
    v.ui.on_folder_context(move |target| {
        say(format!("menu {target}"));
        ModelRc::new(VecModel::from(vec![FolderAction {
            id: "Sync now".into(),
            text: "Sync now".into(),
            enabled: true,
            ..Default::default()
        }]))
    });
    v.ui.on_select_folder(|_| {});
    let weak = v.ui.as_weak();
    v.ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
        let ui = weak.unwrap();
        crate::handle_shortcut(&ui, &text, ctrl, shift, alt, typing, |_| {}, |_| {})
    });
    v.ui.global::<crate::Keys>()
        .on_latin(|text| crate::keyboard_layout::normalize_shortcut_key(&text).into());
    v.ui.show().unwrap();
    v.ui.window()
        .set_size(slint::PhysicalSize::new(width, height));
    v.ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    settled(v);
    log
}

fn mirrored(v: &View, rtl: bool) {
    v.ui.set_rtl(rtl);
    v.ui.global::<crate::Dir>().set_rtl(rtl);
    settled(v);
}

fn found(v: &View, id: &str) -> Vec<ElementHandle> {
    ElementHandle::find_by_element_id(&v.ui, id).collect()
}

fn one(v: &View, id: &str) -> ElementHandle {
    let mut all = found(v, id);
    assert_eq!(all.len(), 1, "{id}");
    all.remove(0)
}

fn labelled(v: &View, label: &str) -> usize {
    ElementHandle::find_by_accessible_label(&v.ui, label).count()
}

/// Left, top, right and bottom.
fn sides(e: &ElementHandle) -> [f32; 4] {
    let (p, s) = (e.absolute_position(), e.size());
    [p.x, p.y, p.x + s.width, p.y + s.height]
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1.
}

fn middle(e: &ElementHandle) -> slint::LogicalPosition {
    let [left, top, right, bottom] = sides(e);
    slint::LogicalPosition::new((left + right) / 2., (top + bottom) / 2.)
}

fn hit(v: &View, position: slint::LogicalPosition, button: PointerEventButton) {
    for event in [
        WindowEvent::PointerMoved { position },
        WindowEvent::PointerPressed { position, button },
        WindowEvent::PointerReleased { position, button },
    ] {
        v.ui.window().dispatch_event(event);
    }
    settled(v);
}

fn tap(v: &View, e: &ElementHandle) {
    hit(v, middle(e), PointerEventButton::Left);
}

fn key(v: &View, text: impl Into<slint::SharedString>) {
    press_keys(v, &[text.into()]);
    settled(v);
}

fn chord(v: &View, letter: &str) {
    press_keys(v, &[Key::Control.into(), Key::Shift.into(), letter.into()]);
    settled(v);
}

fn open(v: &View) {
    tap(v, &one(v, "Desktop::acct"));
    assert!(v.ui.get_switcher_open());
}

/// What a screen reader is told of the place the keys are on.
fn place(v: &View) -> String {
    let root = one(v, "AccountSwitcher::root");
    crate::bidi::strip_bidi_controls(&root.accessible_label().unwrap())
}

fn taken(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.borrow_mut())
}

#[test]
fn closed_it_adds_one_name_to_the_window_and_repeats_none() {
    let _l = english();
    let v = mailboxes(3);
    listening(&v, 1500, 900);
    assert_eq!(labelled(&v, "Switch account"), 1);
    let acct = one(&v, "Desktop::acct");
    assert_eq!(acct.accessible_label().unwrap(), "Switch account");
    assert_eq!(acct.accessible_expandable(), Some(true));
    assert_eq!(acct.accessible_expanded(), Some(false));
    let told = crate::bidi::strip_bidi_controls(&acct.accessible_description().unwrap());
    assert_eq!(told, "Person 0, box0@example.com \u{b7} IMAP");
    assert!(found(&v, "AccountSwitcher::card").is_empty());
    // The list at the bottom of the pane stays as it was.
    for name in v.ui.get_account_names().iter() {
        assert_eq!(labelled(&v, &format!("Switch to {name}")), 1, "{name}");
        assert_eq!(
            labelled(&v, &format!("Account actions for {name}")),
            1,
            "{name}"
        );
        assert_eq!(labelled(&v, &name), 0, "{name}");
    }
    for name in [
        "Manage",
        "Back to accounts",
        "Add email account",
        "Fastmail",
        "Person 1",
    ] {
        assert_eq!(labelled(&v, name), 0, "{name}");
    }
    v.ui.hide().unwrap();
}

#[test]
fn the_account_shows_what_is_known_before_and_after_its_details_come() {
    let _l = english();
    let v = mailboxes(2);
    listening(&v, 1500, 900);
    let told = |v: &View| {
        let text = one(v, "Desktop::acct").accessible_description().unwrap();
        crate::bidi::strip_bidi_controls(&text)
    };
    v.ui.set_combined_inbox(true);
    settled(&v);
    assert_eq!(told(&v), "All inboxes, 2 connected accounts");
    v.ui.set_combined_inbox(false);
    v.ui.set_accounts_meta(model(vec![]));
    v.ui.set_account_name("someone@example.com".into());
    v.ui.set_account_provider("IMAP / SMTP".into());
    settled(&v);
    assert_eq!(told(&v), "someone@example.com, IMAP / SMTP");
    v.ui.hide().unwrap();
}

#[test]
fn a_click_opens_it_and_a_click_beside_it_closes_it() {
    let _l = english();
    for rtl in [false, true] {
        let v = mailboxes(3);
        let log = listening(&v, 1500, 900);
        mirrored(&v, rtl);
        open(&v);
        assert_eq!(taken(&log), ["opened pointer"]);
        assert_eq!(one(&v, "Desktop::acct").accessible_expanded(), Some(true));
        assert!(v.ui.get_maximize_covered());
        assert_eq!(found(&v, "AccountSwitcher::row").len(), 3);
        // On the account again, on an empty place, and with the other button.
        tap(&v, &one(&v, "Desktop::acct"));
        assert!(!v.ui.get_switcher_open());
        assert!(!v.ui.get_maximize_covered());
        let empty = slint::LogicalPosition::new(750., 700.);
        for button in [PointerEventButton::Left, PointerEventButton::Right] {
            open(&v);
            hit(&v, empty, button);
            assert!(!v.ui.get_switcher_open(), "{button:?}");
        }
        // Between its rows a click does nothing.
        open(&v);
        taken(&log);
        let [left, top, ..] = sides(&one(&v, "AccountSwitcher::card"));
        hit(
            &v,
            slint::LogicalPosition::new(left + 4., top + 4.),
            PointerEventButton::Left,
        );
        assert!(v.ui.get_switcher_open());
        assert!(taken(&log).is_empty());
        v.ui.hide().unwrap();
    }
}

#[test]
fn the_right_button_still_opens_the_menu_of_the_account() {
    let _l = english();
    let v = mailboxes(2);
    let log = listening(&v, 1500, 900);
    let at = middle(&one(&v, "Desktop::acct"));
    hit(&v, at, PointerEventButton::Right);
    assert_eq!(taken(&log), ["menu account"]);
    assert!(!v.ui.get_switcher_open());
    assert_eq!(v.ui.get_folder_menu().row_count(), 1);
    key(&v, Key::Escape);
    assert_eq!(v.ui.get_folder_menu().row_count(), 0);
    v.ui.hide().unwrap();
}

#[test]
fn a_folder_dropped_on_the_account_moves_and_opens_nothing() {
    let _l = english();
    let v = mailboxes(2);
    let log = listening(&v, 1500, 900);
    let drops = Log::default();
    let noted = drops.clone();
    v.ui.on_drop_folder(move |from, onto| noted.borrow_mut().push(format!("{from} > {onto}")));
    let folder = ElementHandle::find_by_accessible_label(&v.ui, "Projects")
        .find(|e| e.size().height >= 30.)
        .unwrap();
    let from = middle(&folder);
    drag(&v, from, middle(&one(&v, "Desktop::acct")));
    settled(&v);
    let dropped = drops.borrow().clone();
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert!(dropped[0].ends_with(" > account"), "{dropped:?}");
    assert!(!v.ui.get_switcher_open());
    assert!(!taken(&log).iter().any(|l| l.starts_with("opened")));
    v.ui.hide().unwrap();
}

#[test]
fn enter_and_space_open_it_from_the_folder_pane_which_gets_the_keys_back() {
    let _l = english();
    let v = mailboxes(2);
    let log = listening(&v, 1500, 900);
    let folder = ElementHandle::find_by_accessible_label(&v.ui, "Projects")
        .find(|e| e.size().height >= 30.)
        .unwrap();
    for opener in [Key::Return.into(), slint::SharedString::from(" ")] {
        tap(&v, &folder);
        key(&v, Key::Home);
        assert_eq!(v.ui.get_folder_at(), 0);
        taken(&log);
        key(&v, opener);
        assert!(v.ui.get_switcher_open());
        assert_eq!(taken(&log), ["opened folders"]);
        key(&v, Key::Escape);
        assert!(!v.ui.get_switcher_open());
        key(&v, Key::DownArrow);
        assert_eq!(v.ui.get_folder_at(), 1);
    }
    v.ui.hide().unwrap();
}

#[test]
fn the_shortcut_opens_and_closes_it_in_both_layouts() {
    let _l = english();
    let v = mailboxes(2);
    let log = listening(&v, 1500, 900);
    for letter in ["B", "b", "\u{644}\u{627}", "\u{644}\u{622}"] {
        chord(&v, letter);
        assert!(v.ui.get_switcher_open(), "{letter}");
        assert_eq!(taken(&log), ["opened shortcut"], "{letter}");
        chord(&v, letter);
        assert!(!v.ui.get_switcher_open(), "{letter}");
        assert!(taken(&log).is_empty(), "{letter}");
    }
    // Without the folder pane it has a place too.
    v.ui.set_show_folders(false);
    settled(&v);
    chord(&v, "B");
    let [left, top, right, bottom] = sides(&one(&v, "AccountSwitcher::card"));
    assert!(left >= 8. && top >= 8. && right <= 1492. && bottom <= 892.);
    key(&v, Key::Escape);
    assert!(!v.ui.get_switcher_open());
    v.ui.hide().unwrap();
}

#[test]
fn the_shortcut_waits_while_somebody_types_or_something_else_is_open() {
    let _l = english();
    let v = mailboxes(2);
    let log = listening(&v, 1500, 900);
    key(&v, Key::F3);
    chord(&v, "B");
    assert!(!v.ui.get_switcher_open(), "in the search box");
    key(&v, Key::Escape);
    v.ui.set_form("New folder".into());
    settled(&v);
    chord(&v, "B");
    assert!(!v.ui.get_switcher_open(), "over a form");
    v.ui.set_form("".into());
    v.ui.set_help_open(true);
    settled(&v);
    chord(&v, "B");
    assert!(!v.ui.get_switcher_open(), "over the shortcuts");
    v.ui.set_help_open(false);
    settled(&v);
    assert!(taken(&log).is_empty());
    chord(&v, "B");
    assert!(v.ui.get_switcher_open());
    v.ui.hide().unwrap();
}

#[test]
fn arrows_go_around_the_rows_and_tab_goes_through_everything() {
    let _l = english();
    let v = mailboxes(3);
    let log = listening(&v, 1500, 900);
    chord(&v, "B");
    taken(&log);
    // It starts on the mailbox that is shown.
    assert!(place(&v).starts_with("Person 0"), "{}", place(&v));
    for (press, wanted) in [
        (Key::DownArrow, "Person 1"),
        (Key::DownArrow, "Person 2"),
        (Key::DownArrow, "All inboxes"),
        (Key::UpArrow, "Person 2"),
        (Key::Home, "All inboxes"),
        (Key::End, "Person 2"),
        (Key::Tab, "Add account"),
        (Key::Tab, "Manage"),
        (Key::LeftArrow, "Add account"),
        (Key::RightArrow, "Manage"),
        (Key::UpArrow, "Person 2"),
        (Key::Tab, "Add account"),
        (Key::Tab, "Manage"),
        (Key::Tab, "All inboxes"),
        (Key::Backtab, "Manage"),
        (Key::DownArrow, "All inboxes"),
        (Key::DownArrow, "Person 0"),
        (Key::DownArrow, "Person 1"),
    ] {
        key(&v, press);
        assert!(
            place(&v).starts_with(wanted),
            "{press:?}: {} is not {wanted}",
            place(&v)
        );
    }
    assert_eq!(
        place(&v),
        "Person 1, box1@example.com, 1 unread \u{b7} IMAP"
    );
    // Moving picks nothing, and no key gets past the list.
    for quiet in ["x", "r", "?"] {
        key(&v, quiet);
    }
    key(&v, Key::Delete);
    key(&v, Key::F3);
    assert!(taken(&log).is_empty());
    assert!(v.ui.get_switcher_open());
    key(&v, Key::Return);
    assert_eq!(taken(&log), ["account 1"]);
    assert!(!v.ui.get_switcher_open());
    // Space does the same.
    chord(&v, "B");
    key(&v, Key::End);
    key(&v, " ");
    assert_eq!(taken(&log), ["opened shortcut", "account 2"]);
    assert!(!v.ui.get_switcher_open());
    v.ui.hide().unwrap();
}

#[test]
fn digits_pick_a_mailbox_and_zero_picks_all_of_them_once() {
    let _l = english();
    let v = mailboxes(3);
    let log = listening(&v, 1500, 900);
    let after = |digit: &str| {
        chord(&v, "B");
        taken(&log);
        key(&v, digit);
        let stayed = v.ui.get_switcher_open();
        if stayed {
            key(&v, Key::Escape);
        }
        (taken(&log), stayed)
    };
    assert_eq!(after("1"), (vec!["account 0".to_owned()], false));
    assert_eq!(after("3"), (vec!["account 2".to_owned()], false));
    assert_eq!(after("4"), (vec![], true));
    assert_eq!(after("0"), (vec!["cmd All inboxes".to_owned()], false));
    // The command would turn them off again.
    v.ui.set_combined_inbox(true);
    settled(&v);
    assert_eq!(after("0"), (vec![], false));
    chord(&v, "B");
    assert!(place(&v).starts_with("All inboxes"));
    key(&v, Key::Return);
    assert_eq!(taken(&log), ["opened shortcut"]);
    v.ui.set_combined_inbox(false);
    // Only Mail has all inboxes.
    v.ui.set_mode("Calendar".into());
    settled(&v);
    assert_eq!(after("0"), (vec![], true));
    assert_eq!(after("2"), (vec!["account 1".to_owned()], false));
    v.ui.hide().unwrap();
}

#[test]
fn a_click_on_a_row_picks_it() {
    let _l = english();
    for rtl in [false, true] {
        let v = mailboxes(3);
        let log = listening(&v, 1500, 900);
        mirrored(&v, rtl);
        open(&v);
        taken(&log);
        let rows = found(&v, "AccountSwitcher::row");
        let selected: Vec<_> = rows.iter().map(|r| r.accessible_item_selected()).collect();
        assert_eq!(selected, [Some(true), Some(false), Some(false)]);
        tap(&v, &rows[2]);
        assert_eq!(taken(&log), ["account 2"]);
        assert!(!v.ui.get_switcher_open());
        open(&v);
        tap(&v, &one(&v, "AccountSwitcher::all-inboxes"));
        assert_eq!(taken(&log), ["opened pointer", "cmd All inboxes"]);
        assert!(!v.ui.get_switcher_open());
        // A screen reader picks without the mouse.
        open(&v);
        taken(&log);
        found(&v, "AccountSwitcher::row")[1].invoke_accessible_default_action();
        settled(&v);
        assert_eq!(taken(&log), ["account 1"]);
        v.ui.hide().unwrap();
    }
}

#[test]
fn a_single_mailbox_has_no_row_for_all_of_them() {
    let _l = english();
    let v = mailboxes(1);
    let log = listening(&v, 1500, 900);
    open(&v);
    taken(&log);
    assert!(found(&v, "AccountSwitcher::all-inboxes").is_empty());
    assert_eq!(found(&v, "AccountSwitcher::row").len(), 1);
    key(&v, "0");
    assert!(taken(&log).is_empty());
    assert!(v.ui.get_switcher_open());
    v.ui.hide().unwrap();
}

#[test]
fn the_dots_of_a_row_open_its_menu_where_the_button_was() {
    let _l = english();
    for rtl in [false, true] {
        let v = mailboxes(3);
        let log = listening(&v, 1500, 900);
        mirrored(&v, rtl);
        open(&v);
        taken(&log);
        let dots = &found(&v, "AccountSwitcher::more")[1];
        let [left, _, right, bottom] = sides(dots);
        tap(&v, dots);
        assert_eq!(taken(&log), ["menu mailbox:1"]);
        assert!(!v.ui.get_switcher_open(), "one of them at a time");
        assert_eq!(v.ui.get_folder_menu().row_count(), 1);
        let item = ElementHandle::find_by_accessible_label(&v.ui, "Sync now")
            .find(|e| near(e.size().height, 32.))
            .unwrap();
        let [l, t, r, _] = sides(&item);
        // The menu has 6px around its rows.
        assert!(near(t - 6., bottom), "{t} {bottom}");
        if rtl {
            assert!(near(l - 6., left), "{l} {left}");
        } else {
            assert!(near(r + 6., right), "{r} {right}");
        }
        key(&v, Key::Escape);
        assert_eq!(v.ui.get_folder_menu().row_count(), 0);
        // The keyboard has it too, for the row it is on.
        chord(&v, "B");
        key(&v, Key::End);
        taken(&log);
        press_keys(&v, &[Key::Shift.into(), Key::F10.into()]);
        settled(&v);
        assert_eq!(taken(&log), ["menu mailbox:2"]);
        assert!(!v.ui.get_switcher_open());
        key(&v, Key::Escape);
        // And so has the right button.
        open(&v);
        taken(&log);
        let row = middle(&found(&v, "AccountSwitcher::row")[0]);
        hit(&v, row, PointerEventButton::Right);
        assert_eq!(taken(&log), ["menu mailbox:0"]);
        v.ui.hide().unwrap();
    }
}

#[test]
fn the_menu_keeps_its_mailbox_when_the_order_changes() {
    let _l = english();
    let mut v = mailboxes(3);
    assert!(!v.w.folder_context("mailbox:2").is_empty());
    v.w.accounts.swap(0, 2);
    let job = v.w.folder_command("Sync now", &v.ui).unwrap().job.unwrap();
    assert_eq!(job, json!({"op":"sync","account":"box-2"}));
}

const PROVIDERS: [(&str, &str); 6] = [
    ("gmail", "Gmail"),
    ("outlook", "Outlook"),
    ("proton", "Proton"),
    ("fastmail", "Fastmail"),
    ("icloud", "iCloud"),
    ("imap", "IMAP / SMTP"),
];

#[test]
fn add_account_offers_six_providers_in_place() {
    let _l = english();
    for rtl in [false, true] {
        let v = mailboxes(2);
        let log = listening(&v, 1500, 900);
        mirrored(&v, rtl);
        for (i, (id, name)) in PROVIDERS.into_iter().enumerate() {
            open(&v);
            tap(&v, &one(&v, "AccountSwitcher::add-button"));
            assert!(v.ui.get_switcher_add_view());
            assert!(found(&v, "AccountSwitcher::row").is_empty());
            let cards = found(&v, "AccountSwitcher::provider");
            assert_eq!(cards.len(), 6);
            assert_eq!(cards[i].accessible_label().unwrap(), name);
            // Two in a row, from the leading edge.
            let [x, y, ..] = sides(&cards[i]);
            let [x0, y0, ..] = sides(&cards[0]);
            assert!(near(y, y0 + (i / 2) as f32 * 60.), "{name}");
            assert_eq!(near(x, x0), i % 2 == 0, "{name}");
            assert!(i % 2 == 0 || (x < x0) == rtl, "{name}");
            taken(&log);
            tap(&v, &cards[i]);
            assert_eq!(taken(&log), [format!("add {id}")]);
            assert!(!v.ui.get_switcher_open());
        }
        // The next time it starts with the mailboxes.
        open(&v);
        assert!(!v.ui.get_switcher_add_view());
        v.ui.hide().unwrap();
    }
}

#[test]
fn the_providers_have_keys_and_a_way_back() {
    let _l = english();
    let v = mailboxes(2);
    let log = listening(&v, 1500, 900);
    chord(&v, "B");
    key(&v, Key::End);
    key(&v, Key::Tab);
    key(&v, Key::Return);
    assert!(v.ui.get_switcher_add_view());
    taken(&log);
    for (press, wanted) in [
        (Key::RightArrow, "Outlook"),
        (Key::DownArrow, "Fastmail"),
        (Key::DownArrow, "IMAP / SMTP"),
        (Key::DownArrow, "Back to accounts"),
        (Key::UpArrow, "IMAP / SMTP"),
        (Key::Home, "Gmail"),
        (Key::End, "IMAP / SMTP"),
        (Key::LeftArrow, "iCloud"),
        (Key::Backtab, "Fastmail"),
        (Key::Tab, "iCloud"),
    ] {
        key(&v, press);
        assert_eq!(place(&v), wanted, "{press:?}");
    }
    // A digit is for the mailboxes only.
    key(&v, "1");
    assert!(taken(&log).is_empty());
    // Escape goes back first, and closes then.
    key(&v, Key::Escape);
    assert!(v.ui.get_switcher_open() && !v.ui.get_switcher_add_view());
    assert_eq!(place(&v), "Add account");
    key(&v, Key::Return);
    key(&v, Key::DownArrow);
    key(&v, Key::Return);
    assert_eq!(taken(&log), ["add proton"]);
    assert!(!v.ui.get_switcher_open());
    // The button goes back too.
    open(&v);
    tap(&v, &one(&v, "AccountSwitcher::add-button"));
    tap(&v, &one(&v, "AccountSwitcher::back"));
    assert!(v.ui.get_switcher_open() && !v.ui.get_switcher_add_view());
    assert_eq!(found(&v, "AccountSwitcher::row").len(), 2);
    key(&v, Key::Escape);
    assert!(!v.ui.get_switcher_open());
    v.ui.hide().unwrap();
}

#[test]
fn manage_leads_to_accounts() {
    let _l = english();
    let v = mailboxes(2);
    let log = listening(&v, 1500, 900);
    open(&v);
    taken(&log);
    tap(&v, &one(&v, "AccountSwitcher::manage-button"));
    assert_eq!(taken(&log), ["cmd Accounts"]);
    assert!(!v.ui.get_switcher_open());
    v.ui.hide().unwrap();
}

#[test]
fn whatever_takes_its_place_closes_it() {
    let _l = english();
    let v = mailboxes(2);
    listening(&v, 1500, 900);
    type Change = fn(&Desktop);
    let changes: [(&str, Change, Change); 5] = [
        (
            "a form",
            |ui| ui.set_form("New folder".into()),
            |ui| ui.set_form("".into()),
        ),
        (
            "the shortcuts",
            |ui| ui.set_help_open(true),
            |ui| ui.set_help_open(false),
        ),
        (
            "another view",
            |ui| ui.set_mode("People".into()),
            |ui| ui.set_mode("Mail".into()),
        ),
        (
            "another mailbox",
            |ui| ui.set_account_name("other@example.com".into()),
            |_| {},
        ),
        (
            "the categories",
            |ui| ui.set_cat_manage_open(true),
            |ui| ui.set_cat_manage_open(false),
        ),
    ];
    for (what, change, undo) in changes {
        chord(&v, "B");
        assert!(v.ui.get_switcher_open(), "before {what}");
        change(&v.ui);
        settled(&v);
        assert!(!v.ui.get_switcher_open(), "{what}");
        undo(&v.ui);
        settled(&v);
    }
    v.ui.hide().unwrap();
}

#[test]
fn a_draft_beside_the_list_keeps_the_keyboard() {
    let _l = english();
    let v = mailboxes(3);
    let log = listening(&v, 1500, 900);
    let mut view = v.ui.get_compose_view();
    view.open = true;
    v.ui.set_compose_view(view);
    v.ui.set_compose_focus_ask("text".into());
    settled(&v);
    assert!(v.ui.get_keys_in_draft());
    // The shortcut is not for whoever writes.
    chord(&v, "B");
    assert!(!v.ui.get_switcher_open());
    // The mouse opens the list, whose keys are its own for as long as it is open.
    open(&v);
    taken(&log);
    key(&v, Key::DownArrow);
    assert!(place(&v).starts_with("Person 1"));
    key(&v, Key::Escape);
    assert!(!v.ui.get_switcher_open());
    assert!(v.ui.get_keys_in_draft(), "the draft has them again");
    chord(&v, "B");
    assert!(!v.ui.get_switcher_open());
    assert!(taken(&log).is_empty());
    v.ui.hide().unwrap();
}

#[test]
fn it_stands_under_the_account_and_is_mirrored_in_arabic() {
    for (lang, rtl) in [
        (crate::i18n::Lang::En, false),
        (crate::i18n::Lang::Ar, true),
    ] {
        let _l = crate::i18n::test_support::ScopedLang::new(lang);
        let v = mailboxes(3);
        listening(&v, 1500, 900);
        crate::i18n::apply_ui_lang(&v.ui);
        mirrored(&v, rtl);
        open(&v);
        let acct = sides(&one(&v, "Desktop::acct"));
        let card = sides(&one(&v, "AccountSwitcher::card"));
        assert!(near(card[1], acct[3] + 6.), "{card:?} {acct:?}");
        assert!(near(card[2] - card[0], 392.), "{card:?}");
        let edge = if rtl { 2 } else { 0 };
        assert!(near(card[edge], acct[edge]), "{card:?} {acct:?}");
        // From the leading edge: the badge, the unread mail, the dots.
        for i in 0..3 {
            let row = sides(&found(&v, "AccountSwitcher::row")[i]);
            let [badge, unread, more] = ["badge", "unread", "more"]
                .map(|id| middle(&found(&v, &format!("AccountSwitcher::{id}"))[i]).x);
            assert!(if rtl {
                badge > unread && unread > more
            } else {
                badge < unread && unread < more
            });
            assert!(near(row[3] - row[1], 61.));
        }
        let [add, manage] = ["add-button", "manage-button"]
            .map(|id| middle(&one(&v, &format!("AccountSwitcher::{id}"))).x);
        assert_eq!(add > manage, rtl);
        v.ui.hide().unwrap();
    }
}

#[test]
fn many_mailboxes_scroll_and_a_low_window_holds_it() {
    let _l = english();
    for (width, height) in [(1500, 900), (870, 510)] {
        let v = mailboxes(9);
        listening(&v, width, height);
        open(&v);
        let inside = |v: &View| {
            let [left, top, right, bottom] = sides(&one(v, "AccountSwitcher::card"));
            assert!(left >= 8. && top >= 8., "{left} {top}");
            assert!(
                right <= width as f32 - 8. && bottom <= height as f32 - 8.,
                "{right} {bottom}"
            );
            [top, bottom]
        };
        inside(&v);
        for (press, wanted) in [
            (Key::End, "Person 8"),
            (Key::Home, "All inboxes"),
            (Key::DownArrow, "Person 0"),
        ] {
            key(&v, press);
            assert!(place(&v).starts_with(wanted), "{press:?}");
        }
        key(&v, Key::End);
        let [top, _] = inside(&v);
        let footer = sides(&one(&v, "AccountSwitcher::add-button"))[1];
        let last = ElementHandle::find_by_accessible_label(&v.ui, "\u{2068}Person 8\u{2069}")
            .chain(ElementHandle::find_by_accessible_label(&v.ui, "Person 8"))
            .find(|e| near(e.size().height, 61.))
            .expect("the last mailbox is in the tree");
        let [_, y0, _, y1] = sides(&last);
        assert!(y0 > top && y1 <= footer, "{y0} {y1} {top} {footer}");
        v.ui.hide().unwrap();
    }
}

#[test]
fn high_contrast_uses_the_colours_of_the_system() {
    let _l = english();
    let v = mailboxes(2);
    listening(&v, 1500, 900);
    let colors = v.ui.global::<crate::Colors>();
    let rgb = slint::Color::from_rgb_u8;
    let (window, highlight) = (rgb(4, 8, 12), rgb(255, 210, 0));
    colors.set_window(window);
    colors.set_foreground(rgb(255, 255, 255));
    colors.set_highlight(highlight);
    colors.set_highlighted_text(rgb(0, 0, 0));
    colors.set_high_contrast(true);
    settled(&v);
    open(&v);
    let picture = v.ui.window().take_snapshot().unwrap();
    let at = |x: f32, y: f32| {
        let p = picture.as_slice()[y as usize * picture.width() as usize + x as usize];
        rgb(p.r, p.g, p.b)
    };
    let [left, top, ..] = sides(&one(&v, "AccountSwitcher::card"));
    assert_eq!(at(left + 6., top + 30.), window);
    let rows = found(&v, "AccountSwitcher::row");
    for (row, wanted) in rows.iter().zip([highlight, window]) {
        let [left, _, _, bottom] = sides(row);
        assert_eq!(at(left + 54., bottom - 6.), wanted);
    }
    v.ui.hide().unwrap();
}

#[test]
fn every_provider_has_a_short_name() {
    let _l = english();
    let v = mailboxes(1);
    for (provider, gmail, email, wanted) in [
        ("outlook", false, "a@example.com", "Outlook"),
        ("proton", false, "a@example.com", "Proton"),
        ("proton-native", false, "a@example.com", "Proton"),
        ("google", false, "a@example.com", "Gmail"),
        ("imap", true, "a@example.com", "Gmail"),
        ("imap", false, "a@Gmail.com", "Gmail"),
        ("imap", false, "a@googlemail.com", "Gmail"),
        ("imap", false, "a@fastmail.com", "Fastmail"),
        ("imap", false, "a@fastmail.fm", "Fastmail"),
        ("imap", false, "a@icloud.com", "iCloud"),
        ("imap", false, "a@me.com", "iCloud"),
        ("imap", false, "a@mac.com", "iCloud"),
        ("local", false, "", "Local"),
        ("imap", false, "a@notgmail.com", "IMAP"),
        ("imap", false, "a@example.com", "IMAP"),
        ("imap", false, "", "IMAP"),
    ] {
        let mut a = v.w.accounts[0].clone();
        a.provider = provider.into();
        a.gmail = gmail;
        a.email = email.into();
        assert_eq!(
            account_provider_tag(&a),
            wanted,
            "{provider} {gmail} {email}"
        );
    }
    // The long names, on the other pages, stay.
    assert_eq!(provider_label("imap"), "IMAP / SMTP");
    assert_eq!(provider_label("proton-native"), "Proton Mail");
}

#[test]
fn the_list_names_mailboxes_safely_and_keeps_the_reason_of_a_failure_out() {
    let _l = english();
    let mut v = mailboxes(4);
    let bare = |s: &str| crate::bidi::strip_bidi_controls(s);
    // The user's own name for a mailbox goes first, then the sender's, then the address.
    let mut prefs = crate::store::Mailboxes::default();
    prefs
        .labels
        .insert("box-0".into(), "Home \u{202e}10".into());
    for a in &mut v.w.accounts {
        a.mailboxes = Arc::new(prefs.clone());
    }
    v.w.accounts[2].sender_name.clear();
    v.w.accounts[3].sender_name = "\u{202e}".into();
    v.w.accounts[3].email = "@example.com".into();
    v.w.refresh(&v.ui).unwrap();
    let items: Vec<_> = v.ui.get_accounts_meta().iter().collect();
    let names: Vec<_> = items.iter().map(|i| bare(&i.display_name)).collect();
    assert_eq!(
        names,
        ["Home 10", "Person 1", "box2@example.com", "@example.com"]
    );
    assert!(items.iter().all(|i| !i.display_name.contains('\u{202e}')));
    assert_eq!(bare(&items[1].email), "box1@example.com");
    assert_eq!(items[1].initials, "P1");
    assert_eq!(items[3].initials, "@");
    assert_eq!(
        items.iter().map(|i| i.unread).collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(
        items[1].accent,
        v.ui.get_account_colors().row_data(1).unwrap()
    );
    assert!(items.iter().all(|i| i.sync_kind == 0));

    let kinds = |v: &View| -> Vec<i32> {
        v.ui.get_accounts_meta()
            .iter()
            .map(|i| i.sync_kind)
            .collect()
    };
    v.w.syncing.insert("box-1".into(), 1);
    v.w.sync_note.insert("box-2".into(), SyncNote::Offline);
    v.w.sync_note
        .insert("box-3".into(), SyncNote::Failed("canary reason".into()));
    v.w.show_sync_state(&v.ui);
    assert_eq!(kinds(&v), [0, 1, 2, 3]);
    let shown = format!("{:?}", v.ui.get_accounts_meta().iter().collect::<Vec<_>>());
    assert!(!shown.contains("canary"), "{shown}");
    // Working offline says so in the title bar; the list still follows each mailbox.
    v.ui.set_work_offline(true);
    v.w.syncing.clear();
    v.w.sync_note
        .insert("box-3".into(), SyncNote::Synced("10:00".into()));
    v.w.show_sync_state(&v.ui);
    assert_eq!(kinds(&v), [0, 0, 2, 0]);
}

#[test]
fn a_row_shows_how_its_sync_went() {
    let _l = english();
    let mut v = mailboxes(4);
    v.w.syncing.insert("box-1".into(), 1);
    v.w.sync_note.insert("box-2".into(), SyncNote::Offline);
    v.w.sync_note
        .insert("box-3".into(), SyncNote::Failed("canary reason".into()));
    v.w.show_sync_state(&v.ui);
    listening(&v, 1500, 900);
    open(&v);
    assert_eq!(found(&v, "AccountSwitcher::sync").len(), 3);
    let rows = found(&v, "AccountSwitcher::row");
    for (row, end) in rows
        .iter()
        .zip(["IMAP", "Syncing...", "Offline", "Sync failed"])
    {
        let told = row.accessible_description().unwrap();
        assert!(told.ends_with(end), "{told}");
    }
    v.ui.hide().unwrap();
}

#[test]
fn each_provider_opens_the_form_that_fits() {
    let _l = english();
    for (provider, form) in [
        ("gmail", "Google"),
        ("proton", "Proton Mail"),
        ("fastmail", "IMAP / SMTP"),
        ("icloud", "IMAP / SMTP"),
        ("imap", "IMAP / SMTP"),
    ] {
        let mut v = mailboxes(1);
        // An address from an earlier setup must not come back.
        v.w.setup_email = "earlier@example.com".into();
        assert!(
            v.w.add_account_provider(provider, &v.ui).unwrap().is_none(),
            "{provider}"
        );
        assert_eq!(v.ui.get_form(), form, "{provider}");
        assert!(
            v.w.fields.iter().all(|f| !f.value.contains("earlier")),
            "{provider}"
        );
        let host = match provider {
            "fastmail" => "imap.fastmail.com",
            "icloud" => "imap.mail.me.com",
            _ => "",
        };
        if form == "IMAP / SMTP" {
            assert_eq!(val(&v.w.setup, "/imapHost"), host, "{provider}");
        }
    }
    let mut v = mailboxes(1);
    assert!(v
        .w
        .add_account_provider("somewhere", &v.ui)
        .unwrap()
        .is_none());
    assert_eq!(v.ui.get_form(), "");
}

#[test]
fn outlook_signs_in_over_a_form_that_can_stop_it() {
    let _l = english();
    let mut v = mailboxes(1);
    let request = v.w.add_account_provider("outlook", &v.ui);
    let job = request.as_ref().unwrap().clone().unwrap();
    assert_eq!(
        job,
        json!({"op":"account","body":{"provider":"outlook","loginHint":""}})
    );
    assert_eq!(v.ui.get_form(), "Add account");
    // What the window does with such a job.
    assert!(v.w.begin_sign_in(&v.ui));
    assert!(v.w.sign_in.is_some());
    assert!(!v.ui.get_sign_in_status().is_empty());
    assert!(v.ui.get_form_actions().iter().any(|a| a == "Cancel"));
    assert!(v.w.submit("Cancel", &v.ui).unwrap().is_none());
    assert!(v.w.sign_in.is_none());
    assert_eq!(v.ui.get_form(), "");
    assert!(v.ui.get_sign_in_status().is_empty());
}

fn lines_of<'a>(log: &'a str, event: &str) -> Vec<&'a str> {
    let named = format!("event={event} ");
    log.lines().filter(|l| l.contains(&named)).collect()
}

#[test]
fn the_log_tells_what_happened_and_never_to_whom() {
    let _l = english();
    let tmp = tempfile::tempdir().unwrap();
    let log = crate::diagnostics::RedactedFileSubscriber::for_profile_at(
        tmp.path(),
        tracing::Level::TRACE,
    )
    .unwrap();
    let mut v = mailboxes(3);
    let mut prefs = crate::store::Mailboxes::default();
    prefs
        .labels
        .insert("canary-id-1".into(), "Canary Label".into());
    for (i, a) in v.w.accounts.iter_mut().enumerate() {
        a.id = format!("canary-id-{i}");
        a.email = format!("canary{i}@canary.example");
        a.sender_name = format!("Canary Sender {i}");
        a.mailboxes = Arc::new(prefs.clone());
    }
    tracing::subscriber::with_default(log, || {
        v.w.refresh(&v.ui).unwrap();
        for source in ["pointer", "folders", "shortcut", "canary source"] {
            v.w.switcher_opened(source);
        }
        v.ui.set_switcher_open(true);
        v.w.switch_account(1, &v.ui).unwrap();
        v.ui.set_switcher_open(false);
        v.w.switch_account(2, &v.ui).unwrap();
        v.w.command("All inboxes", &v.ui).unwrap();
        v.w.switch_account(9, &v.ui).unwrap();
        for (provider, _) in PROVIDERS {
            v.w.add_account_provider(provider, &v.ui).unwrap();
            v.w.close_form(&v.ui);
        }
        v.w.add_account_provider("canary provider", &v.ui).unwrap();
        v.w.sync_note.insert(
            "canary-id-0".into(),
            SyncNote::Failed("canary reason".into()),
        );
        v.w.show_sync_state(&v.ui);
    });
    let log = std::fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap();
    let opened = lines_of(&log, "mailbox.switcher.open");
    assert_eq!(opened.len(), 4, "{log}");
    for (line, source) in opened
        .iter()
        .zip(["pointer", "folders", "shortcut", "other"])
    {
        assert!(line.contains(&format!("source=\"{source}\"")), "{line}");
        assert!(line.contains("account_count=\"3\""), "{line}");
    }
    let switched = lines_of(&log, "mailbox.switch");
    assert_eq!(switched.len(), 3, "{log}");
    for (line, fields) in switched.iter().zip([
        [
            "source=\"switcher\"",
            "previous_index=\"0\"",
            "selected_index=\"1\"",
            "combined=\"false\"",
        ],
        [
            "source=\"sidebar\"",
            "previous_index=\"1\"",
            "selected_index=\"2\"",
            "was_combined=\"false\"",
        ],
        [
            "source=\"sidebar\"",
            "previous_index=\"2\"",
            "selected_index=\"2\"",
            " combined=\"true\"",
        ],
    ]) {
        for field in fields
            .into_iter()
            .chain(["provider_kind=\"imap\"", "elapsed_ms="])
        {
            assert!(line.contains(field), "{field}: {line}");
        }
    }
    let added = lines_of(&log, "mailbox.switcher.add_provider");
    assert_eq!(added.len(), 7, "{log}");
    for (line, kind) in added
        .iter()
        .zip(PROVIDERS.map(|p| p.0).into_iter().chain(["unknown"]))
    {
        assert!(
            line.contains(&format!("provider_kind=\"{kind}\"")),
            "{line}"
        );
    }
    assert!(
        !lines_of(&log, "mailbox.switcher.items").is_empty(),
        "{log}"
    );
    assert!(!log.to_lowercase().contains("canary"), "{log}");
    assert!(!log.contains('@'), "{log}");
}

#[test]
fn a_pick_tells_where_it_came_from_before_the_list_closes() {
    let _l = english();
    let v = mailboxes(2);
    listening(&v, 1500, 900);
    let seen = Log::default();
    for (i, by_list) in [(0, true), (1, false)] {
        let (weak, log) = (v.ui.as_weak(), seen.clone());
        v.ui.on_select_account(move |_| {
            let from = super::super::account_switcher::picked_in(&weak.unwrap());
            log.borrow_mut().push(from.to_owned());
        });
        if by_list {
            open(&v);
            tap(&v, &found(&v, "AccountSwitcher::row")[i]);
        } else {
            let name = v.ui.get_account_names().row_data(i).unwrap();
            let button =
                ElementHandle::find_by_accessible_label(&v.ui, &format!("Switch to {name}"))
                    .next()
                    .unwrap();
            tap(&v, &button);
        }
    }
    update_timers_and_animations();
    assert_eq!(taken(&seen), ["switcher", "sidebar"]);
    v.ui.hide().unwrap();
}
