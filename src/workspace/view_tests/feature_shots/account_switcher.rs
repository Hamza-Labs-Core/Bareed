//! The account switcher: with a few mailboxes in every state of their sync, with more than
//! it has room for, and with the providers it can add.
use super::super::website_shots::save;
use super::super::*;
use i_slint_backend_testing::ElementHandle;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::ComponentHandle;
use std::path::Path;

fn tap(v: &View, id: &str) {
    let button = PointerEventButton::Left;
    let e = ElementHandle::find_by_element_id(&v.ui, id).next();
    let e = e.unwrap_or_else(|| panic!("no {id}"));
    let (p, s) = (e.absolute_position(), e.size());
    let position = slint::LogicalPosition::new(p.x + s.width / 2., p.y + s.height / 2.);
    for event in [
        WindowEvent::PointerMoved { position },
        WindowEvent::PointerPressed { position, button },
        WindowEvent::PointerReleased { position, button },
        // The pointer goes away, so that nothing is lit up under it.
        WindowEvent::PointerExited,
    ] {
        v.ui.window().dispatch_event(event);
    }
    settled(v);
}

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    let names = if theme.starts_with("ar") {
        [
            "ريم الحداد",
            "مرسم الضوء",
            "المعرض",
            "فريق السوسن",
            "البيت",
            "النادي",
            "الأرشيف",
        ]
    } else {
        [
            "Mira Lowe",
            "Studio North",
            "Exhibition",
            "Fernline team",
            "Home",
            "Book club",
            "Old mail",
        ]
    };
    let first = v.w.accounts[0].clone();
    let mailbox = |i: usize| {
        let (email, provider, unread) = [
            ("mira@example.com", "imap", 12),
            ("studio@example.org", "outlook", 0),
            ("exhibition@fastmail.example", "imap", 128),
            ("team@fernline.example", "proton-native", 3),
            ("home@example.net", "google", 1),
            ("books@example.org", "imap", 0),
            ("archive@example.net", "imap", 7),
        ][i];
        let mut a = first.clone();
        a.id = format!("shot-{i}");
        a.email = email.into();
        a.provider = provider.into();
        a.sender_name = names[i].into();
        for f in a.folders.iter().filter(|f| f.2 == "inbox") {
            a.folder_unread.insert(f.0.clone(), unread);
        }
        a
    };
    v.w.accounts = (0..4).map(mailbox).collect();
    v.w.syncing.insert("shot-1".into(), 1);
    v.w.sync_note.insert("shot-2".into(), SyncNote::Offline);
    v.w.sync_note
        .insert("shot-3".into(), SyncNote::Failed(String::new()));
    v.w.show_account_names(&v.ui);
    v.w.show_sync_state(&v.ui);
    settled(v);
    tap(v, "Desktop::acct");
    assert!(v.ui.get_switcher_open());
    save(v.ui.window(), out, &format!("account-switcher-{theme}"));
    tap(v, "AccountSwitcher::add-button");
    assert!(v.ui.get_switcher_add_view());
    save(v.ui.window(), out, &format!("account-switcher-add-{theme}"));
    v.ui.set_switcher_open(false);
    settled(v);

    v.w.accounts = (0..7).map(mailbox).collect();
    v.w.show_account_names(&v.ui);
    v.ui.set_combined_inbox(true);
    settled(v);
    tap(v, "Desktop::acct");
    save(
        v.ui.window(),
        out,
        &format!("account-switcher-many-{theme}"),
    );
    v.ui.set_switcher_open(false);
    settled(v);
}
