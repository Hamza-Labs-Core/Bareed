//! The folder pane as Outlook's: its right-click menus per folder type,
//! dimmed commands with their reasons, the dialogs and jobs they lead to,
//! Favorites, Sort A to Z, drops and the keyboard.
use super::*;
use crate::workspace::folders::*;
use slint::platform::{update_timers_and_animations, Key, PointerEventButton, WindowEvent};

fn english() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En)
}
/// Inbox, Trash and Archive, and Projects (with Projects/2026) and Clients.
fn pane() -> View {
    let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
    for id in ["Projects", "Projects/2026", "Clients"] {
        v.w.accounts[0].folders.push((id.into(), id.into(), String::new(), false));
    }
    let mut config = v.store.config("a").unwrap();
    for id in ["Projects", "Projects/2026", "Clients"] {
        config["folders"].as_array_mut().unwrap().push(json!({"id":id,"name":id,"role":""}));
    }
    v.store.save_config("a", &config).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v
}
fn at(v: &View, id: &str) -> String {
    format!("folder:{}", v.w.sidebar().iter().position(|f| f.0 == id).unwrap_or_else(|| panic!("no {id}")))
}
fn menu(v: &mut View, id: &str) -> Vec<FolderAction> {
    let target = if id.is_empty() { "account".to_owned() } else { at(v, id) };
    v.w.folder_context(&target)
}
fn ids(items: &[FolderAction]) -> Vec<String> {
    items.iter().map(|m| m.id.to_string()).collect()
}
fn find<'a>(items: &'a [FolderAction], id: &str) -> &'a FolderAction {
    items.iter().find(|m| m.id == id).unwrap_or_else(|| panic!("no {id} in {:?}", ids(items)))
}
fn run(v: &mut View, id: &str, action: &str) -> std::result::Result<FolderOutcome, String> {
    let target = if id.is_empty() { "account".to_owned() } else { at(v, id) };
    assert!(!v.w.folder_context(&target).is_empty());
    v.w.folder_command(action, &v.ui).map_err(|e| e.to_string())
}

#[test]
fn menus_follow_outlooks_order_per_folder_type() {
    let _l = english();
    let mut v = pane();
    let own = menu(&mut v, "Projects");
    assert_eq!(
        ids(&own),
        [NEW_SUBFOLDER, RENAME, DELETE, EMPTY, MARK_READ, MOVE, COPY, ADD_FAVORITE, SORT, PROPERTIES]
    );
    assert!(own.iter().all(|m| m.enabled));
    // Groups as Outlook's: edit, contents, place, Favorites, Properties.
    let dividers: Vec<_> = own.iter().filter(|m| m.divider).map(|m| m.id.to_string()).collect();
    assert_eq!(dividers, [EMPTY, MOVE, ADD_FAVORITE, PROPERTIES]);
    // A folder with no subfolders has nothing to sort.
    let leaf = menu(&mut v, "Projects/2026");
    assert!(!find(&leaf, SORT).enabled);
    assert_eq!(find(&leaf, SORT).tip, "This folder has no subfolders.");
    // Deleted Items: Recover deleted items, before Properties.
    let trash = menu(&mut v, "Trash");
    assert_eq!(ids(&trash)[ids(&trash).len() - 2..], [RECOVER, PROPERTIES]);
    assert_eq!(find(&trash, RECOVER).tip, "Recovering deleted items needs a Microsoft account.");
    assert!(!ids(&menu(&mut v, "Inbox")).contains(&RECOVER.to_owned()));
    // The account: Outlook's account menu.
    assert_eq!(ids(&menu(&mut v, "")), [NEW_FOLDER, SORT_ALL, MARK_READ, ACCOUNT_SETTINGS]);
    // Favorites rows also move up and down in Favorites.
    let fav = v.w.folder_context("favorite:0");
    assert!(ids(&fav).contains(&REMOVE_FAVORITE.to_owned()));
    assert!(!find(&fav, FAVORITE_UP).enabled && find(&fav, FAVORITE_DOWN).enabled);
}

#[test]
fn special_folders_and_views_are_dimmed_with_a_reason_never_hidden() {
    let _l = english();
    let mut v = pane();
    for id in ["Inbox", "Trash", "Archive"] {
        let m = menu(&mut v, id);
        for cmd in [RENAME, DELETE, MOVE] {
            assert!(!find(&m, cmd).enabled, "{id} {cmd}");
            assert_eq!(find(&m, cmd).tip, "Outlook keeps this special folder in place.");
        }
        for cmd in [NEW_SUBFOLDER, EMPTY, MARK_READ, COPY, PROPERTIES] {
            assert!(find(&m, cmd).enabled, "{id} {cmd}");
        }
    }
    // Bareed's views are no folders of their own.
    for id in ["@star", "@draft", "@scheduled", "@snoozed"] {
        let m = menu(&mut v, id);
        for cmd in [NEW_SUBFOLDER, RENAME, DELETE, EMPTY, MARK_READ, MOVE, COPY] {
            assert_eq!(find(&m, cmd).tip, "This is a view, not a folder of its own.", "{id} {cmd}");
        }
        assert!(m.iter().any(|a| a.enabled && (a.id == ADD_FAVORITE || a.id == REMOVE_FAVORITE)), "{id}");
    }
    // A dimmed command does nothing but say why.
    assert_eq!(run(&mut v, "Inbox", RENAME).unwrap_err(), "Outlook keeps this special folder in place.");
    assert_eq!(v.ui.get_form(), "");
}

#[test]
fn provider_limits_dim_what_the_provider_cannot_do() {
    let _l = english();
    let mut v = pane();
    // Microsoft: Outbox stays in place; Deleted Items can be recovered.
    v.w.accounts[0].provider = "outlook".into();
    v.w.accounts[0].folders.push(("ob".into(), "Outbox".into(), String::new(), false));
    assert!(find(&menu(&mut v, "Trash"), RECOVER).enabled);
    assert!(!find(&menu(&mut v, "ob"), DELETE).enabled);
    // Gmail: no labels nest under its system labels.
    v.w.accounts[0].provider = "imap".into();
    v.w.accounts[0].gmail = true;
    assert_eq!(find(&menu(&mut v, "Inbox"), NEW_SUBFOLDER).tip, "Gmail can't nest labels under its system labels.");
    assert!(find(&menu(&mut v, "Projects"), NEW_SUBFOLDER).enabled);
    v.w.accounts[0].gmail = false;
    // Proton Bridge labels have no subfolders and stay out of folders.
    v.w.accounts[0].provider = "proton".into();
    v.w.accounts[0].folders.push(("Labels/Red".into(), "Labels/Red".into(), "label".into(), false));
    let label = menu(&mut v, "Labels/Red");
    assert_eq!(find(&label, NEW_SUBFOLDER).tip, "Proton labels can't have subfolders.");
    assert_eq!(find(&label, MOVE).tip, "Proton labels can't move into folders.");
    assert!(find(&label, RENAME).enabled && find(&label, DELETE).enabled);
    // Native Proton copies no folders and empties Trash and Spam only.
    v.w.accounts[0].provider = "proton-native".into();
    let own = menu(&mut v, "Projects");
    assert_eq!(find(&own, COPY).tip, "Proton Mail can't copy folders.");
    assert_eq!(find(&own, EMPTY).tip, "Proton Mail empties only Trash and Spam.");
}

#[test]
fn commands_open_outlooks_dialogs_and_queue_the_provider_jobs() {
    let _l = english();
    let mut v = pane();
    // Create new subfolder.
    run(&mut v, "Projects", NEW_SUBFOLDER).unwrap();
    assert_eq!(v.ui.get_form(), NEW_SUBFOLDER_FORM);
    assert!(v.w.submit("Create", &v.ui).is_err(), "a name is needed");
    v.w.fields[0].value = "Q1".into();
    let job = v.w.submit("Create", &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"folder","body":{"name":"Q1","parent":"Projects"}}));
    // Rename: the folder's own name, under the same parent.
    run(&mut v, "Projects/2026", RENAME).unwrap();
    assert_eq!(v.ui.get_form(), RENAME_FORM);
    assert_eq!(v.w.fields[0].value, "2026");
    v.w.fields[0].value = "Year".into();
    let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"folder-rename","body":{"id":"Projects/2026","name":"Year"}}));
    // Delete folder confirms first; IMAP moves it into Trash, as Outlook
    // moves it into Deleted Items.
    run(&mut v, "Clients", DELETE).unwrap();
    assert_eq!(v.ui.get_form(), DELETE_FORM);
    let status = crate::bidi::strip_bidi_controls(&v.ui.get_status());
    assert!(status.contains("delete \"Clients\" and move all its contents into the Deleted Items"), "{status}");
    let job = v.w.submit("Delete", &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"folder-delete","body":{"id":"Clients","permanent":false}}));
    // Move: never into itself or its own subfolders.
    run(&mut v, "Projects", MOVE).unwrap();
    assert_eq!(v.ui.get_form(), MOVE_FORM);
    let choices: Vec<String> = v.w.fields[0].choice_keys.iter().map(|k| k.to_string()).collect();
    assert!(choices.contains(&"Clients".to_owned()) && choices.contains(&"Inbox".to_owned()));
    assert!(!choices.contains(&"Projects".to_owned()) && !choices.contains(&"Projects/2026".to_owned()));
    v.w.fields[0].value = "Clients".into();
    let job = v.w.submit("Move", &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"folder-move","body":{"id":"Projects","parent":"Clients"}}));
    // Copy folder may go to the top of the mailbox.
    run(&mut v, "Projects/2026", COPY).unwrap();
    assert_eq!(v.w.fields[0].choice_keys.row_data(0).unwrap(), "");
    v.w.fields[0].value = v.w.fields[0].choices.row_data(0).unwrap();
    let job = v.w.submit("Copy", &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"folder-copy","body":{"id":"Projects/2026","parent":""}}));
    // Empty folder confirms as the ribbon's does, for this folder.
    run(&mut v, "Trash", EMPTY).unwrap();
    assert_eq!(v.ui.get_form(), "Empty folder");
    let job = v.w.submit("Permanently delete", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "ribbon-delete");
    assert_eq!(job["body"], json!({"folder":"Trash","empty":true,"purge":true}));
    // Mark all as read, Properties: straight to work.
    assert_eq!(run(&mut v, "Clients", MARK_READ).unwrap().job.unwrap(), json!({"op":"mark-folder-read","body":{"folders":["Clients"]}}));
    let all = run(&mut v, "", MARK_READ).unwrap().job.unwrap();
    assert_eq!(all["body"]["folders"], json!(["Inbox", "Archive", "Projects", "Projects/2026", "Clients"]));
    assert_eq!(run(&mut v, "Inbox", PROPERTIES).unwrap().job.unwrap(), json!({"op":"folder-properties","body":{"folder":"Inbox"}}));
    // A menu is taken once: a second command from it is stale.
    assert!(v.w.folder_command(MARK_READ, &v.ui).unwrap().job.is_none());
}

#[test]
fn microsoft_deletes_into_deleted_items_and_recovers() {
    let _l = english();
    let mut v = pane();
    v.w.accounts[0].provider = "outlook".into();
    v.w.accounts[0].folders.push(("Trash / Old".into(), "Trash / Old".into(), String::new(), false));
    run(&mut v, "Projects", DELETE).unwrap();
    assert_eq!(
        crate::bidi::strip_bidi_controls(&v.ui.get_status()),
        "Are you sure you want to delete \"Projects\" and move all its contents into the Deleted Items folder?"
    );
    assert_eq!(v.w.submit("Delete", &v.ui).unwrap().unwrap()["body"]["permanent"], false);
    // A folder already in Deleted Items goes for good.
    run(&mut v, "Trash / Old", DELETE).unwrap();
    assert_eq!(v.w.submit("Delete", &v.ui).unwrap().unwrap()["body"]["permanent"], true);
    run(&mut v, "Trash", RECOVER).unwrap();
    assert_eq!(v.w.submit("Restore", &v.ui).unwrap().unwrap(), json!({"op":"recover-deleted"}));
}

#[test]
fn microsofts_own_folders_stay_in_place_with_the_reason() {
    let _l = english();
    let mut v = pane();
    v.w.accounts[0].provider = "outlook".into();
    for id in ["Conversation History", "Sync Issues", "Sync Issues / Conflicts", "Scheduled", "RSS Feeds"] {
        v.w.accounts[0].folders.push((id.into(), id.into(), String::new(), false));
    }
    for id in ["Conversation History", "Sync Issues", "Sync Issues / Conflicts", "Scheduled", "RSS Feeds"] {
        let m = menu(&mut v, id);
        for cmd in [RENAME, DELETE, MOVE] {
            assert!(!find(&m, cmd).enabled, "{id} {cmd}");
            assert_eq!(find(&m, cmd).tip, "Outlook keeps this special folder in place.");
        }
    }
    // A folder of the user's that only starts the same way is theirs.
    assert!(find(&menu(&mut v, "Projects"), DELETE).enabled);
}

#[test]
fn imap_deletes_into_trash_and_gmail_says_mail_stays_in_all_mail() {
    let _l = english();
    let mut v = pane();
    v.w.accounts[0].provider = "imap".into();
    run(&mut v, "Projects", DELETE).unwrap();
    assert_eq!(
        crate::bidi::strip_bidi_controls(&v.ui.get_status()),
        "Are you sure you want to delete \"Projects\" and move all its contents into the Deleted Items folder?"
    );
    assert_eq!(v.w.submit("Delete", &v.ui).unwrap().unwrap()["body"]["permanent"], false);
    // A folder already in Trash goes for good, and says so.
    v.w.accounts[0].folders.push(("Trash/Old".into(), "Trash/Old".into(), String::new(), false));
    run(&mut v, "Trash/Old", DELETE).unwrap();
    assert!(crate::bidi::strip_bidi_controls(&v.ui.get_status()).contains("permanently delete"));
    assert_eq!(v.w.submit("Delete", &v.ui).unwrap().unwrap()["body"]["permanent"], true);
    // Gmail labels go, their mail stays: say so, not "cannot be undone".
    v.w.accounts[0].gmail = true;
    run(&mut v, "Projects", DELETE).unwrap();
    assert_eq!(
        crate::bidi::strip_bidi_controls(&v.ui.get_status()),
        "Delete \"Projects\"? Its messages are not deleted: they stay in All Mail."
    );
}

#[test]
fn favorites_add_reorder_remove_and_persist() {
    let _l = english();
    let mut v = pane();
    let account = v.w.current().id.clone();
    let out = run(&mut v, "Clients", ADD_FAVORITE).unwrap();
    let saved = out.save.unwrap();
    let (acct, ids): (String, Vec<String>) = serde_json::from_str(saved.strip_prefix("favorite-folders:").unwrap()).unwrap();
    assert_eq!(acct, account);
    assert_eq!(ids.last().unwrap(), "Clients");
    let shown: Vec<String> = v.ui.get_favorites().iter().map(|f| f.id.to_string()).collect();
    assert_eq!(shown.last().unwrap(), "Clients");
    // Up in Favorites, from its own menu.
    let last = format!("favorite:{}", shown.len() - 1);
    v.w.folder_context(&last);
    let out = v.w.folder_command(FAVORITE_UP, &v.ui).unwrap();
    let (_, ids): (String, Vec<String>) = serde_json::from_str(out.save.unwrap().strip_prefix("favorite-folders:").unwrap()).unwrap();
    assert_eq!(ids[ids.len() - 2], "Clients");
    // Dragging a folder onto the first favorite pins it first.
    let projects = at(&v, "Projects");
    let out = v.w.drop_folder(&projects, "favorite:0", &v.ui).unwrap();
    assert!(out.job.is_none());
    let (_, ids): (String, Vec<String>) = serde_json::from_str(out.save.unwrap().strip_prefix("favorite-folders:").unwrap()).unwrap();
    assert_eq!(ids[0], "Projects");
    // Saved and read back as the app saves it.
    v.store.save_favorite_folders(&account, &ids).unwrap();
    assert_eq!(v.store.favorite_folders(&account).unwrap().unwrap(), ids);
    let out = run(&mut v, "Projects", REMOVE_FAVORITE).unwrap();
    let (_, ids): (String, Vec<String>) = serde_json::from_str(out.save.unwrap().strip_prefix("favorite-folders:").unwrap()).unwrap();
    assert!(!ids.contains(&"Projects".to_owned()));
    assert!(!v.ui.get_favorites().iter().any(|f| f.id == "Projects"));
}

#[test]
fn sort_a_to_z_orders_subfolders_and_persists() {
    let _l = english();
    let mut v = pane();
    v.w.accounts[0].folders.push(("Projects/1999".into(), "Projects/1999".into(), String::new(), false));
    let order = |v: &View| v.w.sidebar().into_iter().map(|f| f.0).filter(|f| !f.starts_with('@')).collect::<Vec<_>>();
    assert_eq!(order(&v)[4..], ["Projects", "Projects/2026", "Clients", "Projects/1999"]);
    let out = run(&mut v, "", SORT_ALL).unwrap();
    // The account's own folders, A to Z, each still in its place.
    assert_eq!(order(&v)[4..], ["Clients", "Projects/2026", "Projects", "Projects/1999"]);
    assert!(find(&menu(&mut v, ""), SORT_ALL).checked);
    run(&mut v, "Projects", SORT).unwrap();
    assert_eq!(order(&v)[4..], ["Clients", "Projects/1999", "Projects", "Projects/2026"]);
    let account = v.w.current().id.clone();
    let saved = run(&mut v, "Projects", SORT).unwrap().save.unwrap();
    let (acct, list): (String, Vec<String>) = serde_json::from_str(saved.strip_prefix("folder-sort:").unwrap()).unwrap();
    assert_eq!((acct.as_str(), list.as_slice()), (account.as_str(), &["".to_owned()][..]));
    let _ = out;
    v.store.save_folder_sort(&account, &list).unwrap();
    assert_eq!(v.store.folder_sort(&account).unwrap().unwrap(), list);
    v.store.remove_account(&account).unwrap();
    assert!(v.store.folder_sort(&account).unwrap().is_none());
}

#[test]
fn drops_move_folders_and_messages() {
    let _l = english();
    let mut v = pane();
    let (clients, projects, child, inbox) = (at(&v, "Clients"), at(&v, "Projects"), at(&v, "Projects/2026"), at(&v, "Inbox"));
    let out = v.w.drop_folder(&clients, &projects, &v.ui).unwrap();
    assert_eq!(out.job.unwrap(), json!({"op":"folder-move","body":{"id":"Clients","parent":"Projects"}}));
    // To the top, by the account.
    let out = v.w.drop_folder(&child, "account", &v.ui).unwrap();
    assert_eq!(out.job.unwrap(), json!({"op":"folder-move","body":{"id":"Projects/2026","parent":""}}));
    assert!(v.w.drop_folder(&projects, &child, &v.ui).unwrap_err().to_string().contains("inside itself"));
    assert!(v.w.drop_folder(&inbox, &projects, &v.ui).is_err(), "Inbox stays in place");
    // Already there: nothing.
    assert!(v.w.drop_folder(&child, &projects, &v.ui).unwrap().job.is_none());
    // Messages: moved as Move moves them (undoable), or copied with Ctrl.
    let archive = at(&v, "Archive");
    v.w.begin_row_drag(0, &v.ui);
    let job = v.w.drop_rows(0, &archive, false, &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "mail");
    assert_eq!(job["id"], "a");
    assert_eq!(job["body"]["type"], "move");
    assert_eq!(job["body"]["value"], "Archive");
    v.w.begin_row_drag(0, &v.ui);
    let job = v.w.drop_rows(0, &archive, true, &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"copy-message","id":"a","body":{"value":"Archive"}}));
    // Onto its own folder: nothing; and a drop with nothing picked up does nothing.
    v.w.begin_row_drag(0, &v.ui);
    assert!(v.w.drop_rows(0, &inbox, false, &v.ui).unwrap().is_none());
    assert!(v.w.drop_rows(0, &archive, false, &v.ui).unwrap().is_none());
}

#[test]
fn a_drag_moves_the_message_picked_up_even_when_new_mail_arrives_meanwhile() {
    let _l = english();
    let mut v = pane();
    assert_eq!(v.rows(), ["a"]);
    v.w.begin_row_drag(0, &v.ui);
    // New mail lands at the top of the list while the row is held.
    v.store.ingest("a", "new", message("Urgent", "Zed", "2026-12-10T09:00:00Z", "<new@x>", ""), &[]).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.rows(), ["new", "a"]);
    let shown_before = v.w.selected_id.clone();
    let job = v.w.drop_rows(0, &at(&v, "Archive"), false, &v.ui).unwrap().unwrap();
    assert_eq!(job["id"], "a", "the message picked up, not the one now in its place");
    // The drop opens nothing.
    assert_eq!(v.w.selected_id, shown_before);
}

fn shown(v: &View) {
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1500, 900));
    update_timers_and_animations();
}
fn row(v: &View, label: &str) -> slint::LogicalPosition {
    let el = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&v.ui, label)
        .find(|e| e.size().height >= 30.)
        .unwrap_or_else(|| panic!("no row {label}"));
    let p = el.absolute_position();
    slint::LogicalPosition::new(p.x + 60., p.y + 16.)
}

#[test]
fn right_click_menu_key_and_shift_f10_open_the_folder_menu() {
    let _l = english();
    for rtl in [false, true] {
        let v = pane();
        v.ui.set_rtl(rtl);
        v.ui.global::<crate::Dir>().set_rtl(rtl);
        let targets = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let log = targets.clone();
        v.ui.on_folder_context(move |t| {
            log.borrow_mut().push(t.to_string());
            ModelRc::new(VecModel::from(vec![
                FolderAction { id: "Rename".into(), text: "Rename".into(), enabled: true, ..Default::default() },
                FolderAction { id: "Delete folder".into(), text: "Delete folder".into(), enabled: false, tip: "Kept".into(), ..Default::default() },
            ]))
        });
        let taken = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let log = taken.clone();
        v.ui.on_folder_command(move |c| log.borrow_mut().push(c.to_string()));
        let keys = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let log = keys.clone();
        v.ui.on_folder_key(move |t, k| log.borrow_mut().push(format!("{t} {k}")));
        v.ui.on_select_folder(|_| {});
        shown(&v);
        let projects = at(&v, "Projects");
        // Right-click.
        let position = row(&v, "Projects");
        let button = PointerEventButton::Right;
        v.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        update_timers_and_animations();
        assert_eq!(v.ui.get_folder_menu().row_count(), 2);
        assert_eq!(targets.borrow().last().unwrap(), &projects);
        // The dimmed command is not taken; Escape closes the menu.
        press_keys(&v, &[Key::DownArrow.into(), Key::Return.into()]);
        assert!(taken.borrow().is_empty());
        assert_eq!(v.ui.get_folder_menu().row_count(), 2);
        press_keys(&v, &[Key::Escape.into()]);
        assert_eq!(v.ui.get_folder_menu().row_count(), 0);
        // The keys stay with the pane: Shift+F10 and the Menu key open it.
        press_keys(&v, &[Key::Shift.into(), Key::F10.into()]);
        assert_eq!(v.ui.get_folder_menu().row_count(), 2);
        press_keys(&v, &[Key::Return.into()]);
        assert_eq!(*taken.borrow(), ["Rename"]);
        assert_eq!(v.ui.get_folder_menu().row_count(), 0);
        press_keys(&v, &[Key::Menu.into()]);
        assert_eq!(v.ui.get_folder_menu().row_count(), 2);
        press_keys(&v, &[Key::Escape.into()]);
        assert!(targets.borrow().iter().all(|t| *t == projects), "{:?}", targets.borrow());
        // F2 renames, Delete deletes; Down goes to the next folder.
        press_keys(&v, &[Key::F2.into()]);
        press_keys(&v, &[Key::Delete.into()]);
        press_keys(&v, &[Key::DownArrow.into(), Key::F2.into()]);
        let next = at(&v, "Projects/2026");
        // A screen reader hears the folder the keys moved to.
        let fkeys = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::fkeys").next().unwrap();
        let name = v.ui.get_folders().iter().find(|f| f.id == "Projects/2026").unwrap().name;
        assert_eq!(fkeys.accessible_label().unwrap(), name);
        assert_eq!(*keys.borrow(), [format!("{projects} F2"), format!("{projects} Delete"), format!("{next} F2")]);
        // A left click opens the folder and gives the keys back to the message
        // list, so Delete there never asks to delete the folder.
        let button = PointerEventButton::Left;
        v.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        update_timers_and_animations();
        press_keys(&v, &[Key::Delete.into()]);
        press_keys(&v, &[Key::F2.into()]);
        assert_eq!(keys.borrow().len(), 3, "{:?}", keys.borrow());
        v.ui.hide().unwrap();
    }
}

#[test]
fn dragging_in_the_pane_drops_on_the_folder_under_the_pointer() {
    let _l = english();
    let v = pane();
    let drops = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let log = drops.clone();
    v.ui.on_drop_folder(move |from, onto| log.borrow_mut().push(format!("{from} > {onto}")));
    let log = drops.clone();
    v.ui.on_drop_rows(move |r, onto, copy| log.borrow_mut().push(format!("row {r} > {onto} {copy}")));
    let picked = Rc::new(std::cell::Cell::new(0));
    let log = picked.clone();
    v.ui.on_select_folder(move |_| log.set(log.get() + 1));
    shown(&v);
    drag(&v, row(&v, "Clients"), row(&v, "Projects"));
    update_timers_and_animations();
    assert_eq!(*drops.borrow(), [format!("{} > {}", at(&v, "Clients"), at(&v, "Projects"))]);
    // A drag is no click.
    assert_eq!(picked.get(), 0);
    assert_eq!(v.ui.get_drag_kind(), "");
    v.ui.hide().unwrap();
}

#[test]
fn arabic_menus_are_translated() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let mut v = pane();
    let m = menu(&mut v, "Inbox");
    assert_eq!(find(&m, NEW_SUBFOLDER).text, "إنشاء مجلد فرعي جديد");
    assert_eq!(find(&m, RENAME).text, "إعادة تسمية");
    assert_eq!(find(&m, RENAME).tip, "يُبقي Outlook هذا المجلد الخاص في مكانه.");
    assert_eq!(find(&m, MARK_READ).text, "وضع علامة مقروء على الكل");
    for item in m.iter().chain(menu(&mut v, "").iter()) {
        assert!(!item.text.is_ascii(), "untranslated {}", item.id);
    }
}

#[test]
fn sample_mailbox_folder_jobs_rename_move_copy_delete_and_mark_read() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "sample",
        &json!({"id":"sample","provider":"sample","folders":[
            {"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Trash","name":"Trash","role":"trash"},
            {"id":"Projects","name":"Projects","role":""},{"id":"Projects / 2026","name":"Projects / 2026","role":""}]}),
    )
    .unwrap();
    let run = |op: &str, body: Value| crate::jobs::execute(&s, "sample", json!({"op":op,"body":body}));
    let names = || -> Vec<String> {
        s.config("sample").unwrap()["folders"].as_array().unwrap().iter().map(|f| val(f, "/id")).collect()
    };
    run("folder", json!({"name":"Q1","parent":"Projects"})).unwrap();
    assert!(names().contains(&"Projects / Q1".to_owned()));
    // A renamed folder stays in Favorites, and stays sorted.
    s.save_favorite_folders("sample", &["Projects / 2026".into(), "Inbox".into()]).unwrap();
    s.save_folder_sort("sample", &["Projects".into()]).unwrap();
    let done = run("folder-rename", json!({"id":"Projects","name":"Work"})).unwrap();
    assert_eq!(done["renamed"], json!({"Projects":"Work","Projects / 2026":"Work / 2026","Projects / Q1":"Work / Q1"}));
    assert_eq!(s.favorite_folders("sample").unwrap().unwrap(), ["Work / 2026", "Inbox"]);
    assert_eq!(s.folder_sort("sample").unwrap().unwrap(), ["Work"]);
    assert!(names().contains(&"Work / 2026".to_owned()) && !names().iter().any(|n| n.starts_with("Projects")));
    run("folder-move", json!({"id":"Work / 2026","parent":""})).unwrap();
    assert!(names().contains(&"2026".to_owned()));
    assert!(run("folder-move", json!({"id":"Work","parent":"Work / Q1"})).is_err());
    run("folder-copy", json!({"id":"2026","parent":"Work"})).unwrap();
    assert!(names().contains(&"Work / 2026".to_owned()) && names().contains(&"2026".to_owned()));
    run("folder-delete", json!({"id":"Work","permanent":true})).unwrap();
    assert!(!names().iter().any(|n| n.starts_with("Work")));
    assert!(run("folder-rename", json!({"id":"2026","name":" "})).is_err());
    // Mark all as read, and the folder's Properties.
    for i in 0..3 {
        let mut m = message(&format!("M{i}"), "Ann", "2026-12-09T09:00:00Z", &format!("<m{i}@x>"), "");
        m["size"] = json!(2048);
        s.ingest("sample", &format!("m{i}"), m, &[]).unwrap();
    }
    let props = run("folder-properties", json!({"folder":"Inbox"})).unwrap();
    assert_eq!((props["total"].as_u64(), props["unread"].as_u64()), (Some(3), Some(3)));
    assert_eq!(crate::bidi::strip_bidi_controls(props["note"].as_str().unwrap()), "Inbox: 3 items, 3 unread.");
    let read = run("mark-folder-read", json!({"folders":["Inbox"]})).unwrap();
    assert_eq!(read["note"], "Marked 3 messages as read.");
    let props = run("folder-properties", json!({"folder":"Inbox"})).unwrap();
    assert_eq!(props["unread"], 0);
}

#[test]
fn two_thousand_folders_open_their_menus_and_dialogs_quickly() {
    let _l = english();
    let mut v = pane();
    // 1,800 subfolders of one folder, and a chain 200 deep.
    let mut ids: Vec<String> = (0..1800).map(|i| format!("Projects/{i:04}")).collect();
    let mut deep = "Clients".to_owned();
    for i in 0..200 {
        deep = format!("{deep}/{i}");
        ids.push(deep.clone());
    }
    for id in &ids {
        v.w.accounts[0].folders.push((id.clone(), id.clone(), String::new(), false));
    }
    v.w.folder_sort.insert(v.w.current().id.clone(), vec!["Projects".into(), String::new()]);
    let started = std::time::Instant::now();
    v.w.refresh(&v.ui).unwrap();
    let projects = menu(&mut v, "Projects");
    assert!(find(&projects, SORT).enabled);
    let leaf = menu(&mut v, &deep);
    assert!(!find(&leaf, SORT).enabled);
    run(&mut v, "Clients", MOVE).unwrap();
    let choices = v.w.fields[0].choice_keys.row_count();
    assert!(choices > 1800 && choices < ids.len(), "{choices}");
    v.w.close_form(&v.ui);
    let err = v.w.drop_folder(&at(&v, "Clients"), &at(&v, &deep), &v.ui).unwrap_err();
    assert!(err.to_string().contains("inside itself"));
    assert_eq!(v.w.folder_descendants("Clients").len(), 200);
    assert_eq!(v.w.folder_parent(&deep).unwrap(), deep.rsplit_once('/').unwrap().0);
    // Each of these once walked every folder for every folder: minutes at
    // this size. Now the tree is built once for the whole list.
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(5), "took {took:?}");
}

#[test]
fn the_pane_follows_renamed_and_deleted_folders() {
    let mut v = pane();
    let account = v.w.current().id.clone();
    v.w.favorite_folders.insert(account.clone(), vec!["Projects/2026".into(), "Inbox".into()]);
    v.w.folder_sort.insert(account.clone(), vec!["Projects".into()]);
    v.w.folder = "Projects/2026".into();
    let folders = |ids: &[&str]| -> Vec<Value> { ids.iter().map(|id| json!({"id":id})).collect() };
    v.w.folders_changed(&account, &json!({
        "folders": folders(&["Inbox", "Work", "Work/2026"]),
        "renamed": {"Projects":"Work","Projects/2026":"Work/2026"},
    }));
    assert_eq!(v.w.folder, "Work/2026");
    assert_eq!(v.w.favorite_folders[&account], ["Work/2026", "Inbox"]);
    assert_eq!(v.w.folder_sort[&account], ["Work"]);
    v.w.refresh(&v.ui).unwrap();
    assert!(v.ui.get_favorites().iter().any(|f| f.id == "Work/2026"));
    // Deleted while shown: back to the Inbox. Another account's change is not ours.
    v.w.folders_changed("other", &json!({"folders": []}));
    assert_eq!(v.w.folder, "Work/2026");
    v.w.folders_changed(&account, &json!({"folders": folders(&["Inbox", "Work"])}));
    assert_eq!(v.w.folder, "Inbox");
}
