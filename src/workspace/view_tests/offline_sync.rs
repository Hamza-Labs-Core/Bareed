//! The panel for changes made offline: what it shows of every mailbox, its keys and
//! its colours in high contrast.
use super::account_switcher::{
    found, inked, key, labelled, listening, middle, mirrored, one, pixel, sides, tap,
    under_the_pointer,
};
use super::*;
use crate::bidi::safe_identity;
use crate::i18n::{test_support::ScopedLang, Lang};
use crate::store::organizer_queue::{MutationKind, OrganizerKind, OrganizerMutation, Resolution};
use slint::platform::Key;
use std::cell::RefCell;

/// The colours a system says it uses in high contrast.
pub(super) struct Palette {
    pub dark: bool,
    pub window: [f32; 3],
    pub ink: [f32; 3],
    pub highlight: [f32; 3],
    pub highlighted_text: [f32; 3],
}
pub(super) const PALETTES: [Palette; 2] = [
    Palette {
        dark: true,
        window: [4., 8., 12.],
        ink: [255., 255., 255.],
        highlight: [255., 210., 0.],
        highlighted_text: [0., 0., 0.],
    },
    Palette {
        dark: false,
        window: [255., 250., 239.],
        ink: [0., 0., 0.],
        highlight: [0., 60., 140.],
        highlighted_text: [255., 255., 255.],
    },
];
fn contrasted(v: &View, p: &Palette) {
    let colors = v.ui.global::<crate::Colors>();
    let rgb = |c: [f32; 3]| slint::Color::from_rgb_u8(c[0] as u8, c[1] as u8, c[2] as u8);
    colors.set_window(rgb(p.window));
    colors.set_foreground(rgb(p.ink));
    colors.set_highlight(rgb(p.highlight));
    colors.set_highlighted_text(rgb(p.highlighted_text));
    v.ui.set_dark(p.dark);
    colors.set_high_contrast(true);
    settled(v);
}

/// Two Microsoft mailboxes and the store both are in.
fn two() -> (View, Arc<Store>) {
    let v = View::new(false, &[]);
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(dir.path()).unwrap());
    for (id, email) in [("a", "me@x.test"), ("b", "other@x.test")] {
        s.save_config(id, &json!({"id":id,"email":email,"provider":"outlook","folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]})).unwrap();
    }
    let mut v = View { _tmp: dir, ..v };
    v.w.accounts = s.accounts().unwrap();
    v.w.contact_store = Some(s.clone());
    v.w.refresh(&v.ui).unwrap();
    (v, s)
}
/// Queues an edited task, and says the server has another version if `theirs` is one.
fn edited(s: &Store, account: &str, id: &str, title: &str, theirs: Option<&str>) -> String {
    let task = |title: &str, tag: &str| json!({"id":id,"title":title,"@odata.etag":tag});
    s.save_item(account, "tasks", task("Before", "1")).unwrap();
    let request = json!({"op":"organizer","kind":"tasks","id":id,"body":{"title":title}});
    let change = OrganizerMutation::new(
        account,
        "outlook",
        OrganizerKind::Tasks,
        MutationKind::Update,
        id,
        request,
    );
    let operation = change.operation_id.clone();
    s.queue_organizer(
        change.based_on(&task("Before", "1")),
        Some(task(title, "1")),
    )
    .unwrap();
    if let Some(theirs) = theirs {
        let sequence = s
            .organizer_queue(account)
            .unwrap()
            .iter()
            .find(|m| m.operation_id == operation)
            .unwrap()
            .sequence;
        s.conflict_organizer(account, sequence, Some(&task(theirs, "2")))
            .unwrap();
    }
    operation
}

#[test]
fn conflict_count_survives_restart_and_account_switch() {
    let _l = ScopedLang::new(Lang::En);
    let (mut v, s) = two();
    edited(&s, "a", "x", "Mine", Some("Theirs"));
    edited(&s, "b", "y", "Mine too", Some("Theirs too"));
    edited(&s, "b", "z", "Waits", None);
    listening(&v, 1500, 900);
    for account in [0, 1] {
        v.w.account = account;
        v.w.refresh(&v.ui).unwrap();
        settled(&v);
        let pill = one(&v, "Desktop::sync-pill");
        assert_eq!(
            pill.accessible_label().unwrap(),
            "2 sync conflicts",
            "{account}"
        );
        // The rail says which page they are on.
        assert_eq!(found(&v, "Desktop::conflict-dot").len(), 1, "{account}");
    }
    // Another start of the program finds the same in the store.
    let (mut again, _) = two();
    again.w.contact_store = Some(s.clone());
    again.w.refresh(&again.ui).unwrap();
    listening(&again, 1500, 900);
    assert_eq!(
        one(&again, "Desktop::sync-pill")
            .accessible_label()
            .unwrap(),
        "2 sync conflicts"
    );
    // One is settled, and the change that only waits is not counted as another.
    let settled_one = s.organizer_conflicts("a").unwrap()[0].operation_id.clone();
    s.resolve_organizer("a", &settled_one, Resolution::Server)
        .unwrap();
    again.w.refresh(&again.ui).unwrap();
    settled(&again);
    assert_eq!(
        one(&again, "Desktop::sync-pill")
            .accessible_label()
            .unwrap(),
        "1 sync conflict"
    );
}

#[test]
fn the_panel_asks_once_and_names_the_mailbox_of_the_conflict() {
    let _l = ScopedLang::new(Lang::En);
    let (mut v, s) = two();
    let operation = edited(&s, "b", "y", "Mine", Some("Theirs"));
    v.w.refresh(&v.ui).unwrap();
    listening(&v, 1500, 900);
    let asked = Rc::new(RefCell::new(vec![]));
    let log = asked.clone();
    v.ui.on_resolve_conflict(move |account, id, choice| {
        log.borrow_mut()
            .push([account, id, choice].map(String::from))
    });
    tap(&v, &one(&v, "Desktop::sync-pill"));
    let go = "OfflineSyncPanel::resolve-button";
    tap(&v, &one(&v, go));
    assert!(asked.borrow().is_empty(), "nothing is chosen for the user");
    tap(&v, &one(&v, "OfflineSyncPanel::keep-mine"));
    tap(&v, &one(&v, go));
    assert_eq!(
        asked.borrow().as_slice(),
        [["b".to_owned(), operation.clone(), "local".to_owned()]]
    );
    // The mailbox shown is another one. A second click while the first is under way does nothing.
    let job =
        v.w.resolve_conflict("b", &operation, "local", &v.ui)
            .unwrap()
            .unwrap();
    assert_eq!(
        (&job["op"], &job["account"]),
        (&json!("resolve-conflict"), &json!("b"))
    );
    assert_eq!(job["body"], json!({"operation":operation,"choice":"local"}));
    assert!(v
        .w
        .resolve_conflict("b", &operation, "server", &v.ui)
        .unwrap()
        .is_none());
    v.w.conflict_resolved(Err("It did not work".into()), &v.ui);
    assert_eq!(v.ui.get_status(), "It did not work");
    s.resolve_organizer("b", &operation, Resolution::Server)
        .unwrap();
    v.w.conflict_resolved(Ok(json!({"ok":true})), &v.ui);
    assert_eq!(v.ui.get_status(), "Conflict resolved.");
    settled(&v);
    assert!(found(&v, "OfflineSyncPanel::card").is_empty());
}

#[test]
fn offline_sync_panel_high_contrast_rtl_and_accessibility() {
    for palette in &PALETTES {
        let _l = ScopedLang::new(Lang::En);
        let (mut v, s) = two();
        edited(&s, "a", "x", "Mine", Some("Theirs"));
        v.w.refresh(&v.ui).unwrap();
        listening(&v, 1500, 900);
        tap(&v, &one(&v, "Desktop::sync-pill"));
        contrasted(&v, palette);
        let Palette {
            ink,
            highlight,
            highlighted_text,
            ..
        } = *palette;
        // The words of a choice, past its round mark and inside its border.
        let words = |id: &str| {
            let [left, top, right, bottom] = sides(&one(&v, id));
            [left + 34., top + 4., right - 8., bottom - 4.]
        };
        let choices =
            ["keep-mine", "keep-server", "save-copy"].map(|id| format!("OfflineSyncPanel::{id}"));
        let paper = {
            let picture = v.ui.window().take_snapshot().unwrap();
            let [left, top, ..] = sides(&one(&v, &choices[0]));
            pixel(&picture, left + 4., top + 17.)
        };
        for id in &choices {
            inked(
                &v.ui.window().take_snapshot().unwrap(),
                id,
                words(id),
                ink,
                paper,
            );
            for (how, picture) in under_the_pointer(&v, &one(&v, id)) {
                inked(
                    &picture,
                    &format!("{id} {how}"),
                    words(id),
                    highlighted_text,
                    highlight,
                );
            }
        }
        // The buttons that stand alone.
        for id in [
            "OfflineSyncPanel::closer",
            "OfflineSyncPanel::resolve-button",
        ] {
            v.ui.window()
                .dispatch_event(slint::platform::WindowEvent::PointerExited);
            tap(&v, &one(&v, &choices[0]));
            for (how, picture) in under_the_pointer(&v, &one(&v, id)) {
                let at = middle(&one(&v, id));
                let inner = [at.x - 9., at.y - 9., at.x + 9., at.y + 9.];
                inked(
                    &picture,
                    &format!("{id} {how}"),
                    inner,
                    highlighted_text,
                    highlight,
                );
            }
        }
    }
    // What a screen reader is told, and the keys.
    let _l = ScopedLang::new(Lang::En);
    let (mut v, s) = two();
    edited(&s, "a", "x", "Mine", Some("Theirs"));
    v.w.refresh(&v.ui).unwrap();
    listening(&v, 1500, 900);
    tap(&v, &one(&v, "Desktop::sync-pill"));
    for label in [
        "Offline sync",
        "Keep my version",
        "Keep server version",
        "Save my version as a copy",
    ] {
        assert_eq!(labelled(&v, label), 1, "{label}");
    }
    // Text from outside is kept apart from the words around it.
    let (mine, theirs) = (safe_identity("Mine"), safe_identity("Theirs"));
    for label in [
        format!("Which version to keep for {mine}"),
        format!("Local (offline): {mine}"),
        format!("Server: {theirs}"),
    ] {
        assert_eq!(labelled(&v, &label), 1, "{label}");
    }
    let mine = one(&v, "OfflineSyncPanel::keep-mine");
    assert_eq!(mine.accessible_checked(), Some(false));
    tap(&v, &mine);
    assert_eq!(
        one(&v, "OfflineSyncPanel::keep-mine").accessible_checked(),
        Some(true)
    );
    key(&v, Key::Escape);
    assert!(!v.ui.get_sync_open());
    // In Arabic it stands at the left, and its words are Arabic.
    drop(_l);
    let _l = ScopedLang::new(Lang::Ar);
    let (mut v, s) = two();
    crate::i18n::apply_ui_lang(&v.ui);
    edited(&s, "a", "x", "موعد 12", Some("موعد 13"));
    v.w.refresh(&v.ui).unwrap();
    listening(&v, 1500, 900);
    mirrored(&v, true);
    tap(&v, &one(&v, "Desktop::sync-pill"));
    let [left, _, right, _] = sides(&one(&v, "Desktop::docked-sync"));
    assert!(left < 1. && right < 400., "{left} {right}");
    assert_eq!(labelled(&v, "إبقاء نسختي"), 1);
    let [mine, closer] =
        ["keep-mine", "closer"].map(|id| middle(&one(&v, &format!("OfflineSyncPanel::{id}"))).x);
    assert!(closer < mine, "the button that closes it is at the left");
}

#[test]
fn a_narrow_window_shows_the_panel_over_the_panes() {
    let _l = ScopedLang::new(Lang::En);
    let (mut v, s) = two();
    edited(&s, "a", "x", "Mine", Some("Theirs"));
    v.w.refresh(&v.ui).unwrap();
    listening(&v, 900, 700);
    tap(&v, &one(&v, "Desktop::sync-pill"));
    assert_eq!(
        (
            found(&v, "Desktop::floating-sync").len(),
            found(&v, "Desktop::docked-sync").len()
        ),
        (1, 0)
    );
    key(&v, Key::Escape);
    assert!(found(&v, "Desktop::floating-sync").is_empty());
}

#[test]
fn delete_conflict_hides_copy_choice_and_rejects_copy_resolution() {
    let _l = ScopedLang::new(Lang::En);
    let (mut v, s) = two();
    let task = |title: &str, tag: &str| json!({"id":"x","title":title,"@odata.etag":tag});
    s.save_item("a", "tasks", task("Before", "1")).unwrap();
    let change = OrganizerMutation::new(
        "a",
        "outlook",
        OrganizerKind::Tasks,
        MutationKind::Delete,
        "x",
        json!({"op":"organizer","kind":"tasks","id":"x","remove":true}),
    );
    let operation = change.operation_id.clone();
    s.queue_organizer(change.based_on(&task("Before", "1")), None)
        .unwrap();
    let sequence = s.organizer_queue("a").unwrap()[0].sequence;
    s.conflict_organizer("a", sequence, Some(&task("Theirs", "2")))
        .unwrap();
    v.w.refresh(&v.ui).unwrap();
    listening(&v, 1500, 900);
    tap(&v, &one(&v, "Desktop::sync-pill"));
    assert!(found(&v, "OfflineSyncPanel::save-copy").is_empty());
    for (at, id) in ["keep-mine", "keep-server"].into_iter().enumerate() {
        let choice = one(&v, &format!("OfflineSyncPanel::{id}"));
        assert_eq!(choice.accessible_item_index(), Some(at), "{id}");
        assert_eq!(choice.accessible_item_count(), Some(2), "{id}");
    }
    // Nor does it go by another way: the deletion stays a conflict.
    assert!(!matches!(
        v.w.resolve_conflict("a", &operation, "copy", &v.ui),
        Ok(Some(_))
    ));
    assert!(s
        .resolve_organizer("a", &operation, Resolution::Copy)
        .is_err());
    assert_eq!(s.organizer_conflicts("a").unwrap().len(), 1);
    assert_eq!(s.organizer_queue("a").unwrap().len(), 1);
    s.resolve_organizer("a", &operation, Resolution::Server)
        .unwrap();
    assert_eq!(s.record("a", "tasks", "x").unwrap()["title"], "Theirs");
}
