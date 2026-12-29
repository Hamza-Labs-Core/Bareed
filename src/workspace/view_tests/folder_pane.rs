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
        [NEW_SUBFOLDER, RENAME, DELETE, EMPTY, MARK_READ, CLEANUP, MOVE, COPY, ADD_FAVORITE, SORT, PROPERTIES]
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
    assert_eq!(
        ids(&menu(&mut v, "")),
        [
            "Sync now",
            NEW_FOLDER,
            SORT_ALL,
            MARK_READ,
            ACCOUNT_SETTINGS,
            "Remove account"
        ]
    );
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
        for cmd in [NEW_SUBFOLDER, RENAME, DELETE, EMPTY, MARK_READ, CLEANUP, MOVE, COPY, PROPERTIES] {
            assert!(!find(&m, cmd).enabled, "{id} {cmd}");
            assert_eq!(find(&m, cmd).tip, "This is a view, not a folder of its own.", "{id} {cmd}");
        }
        assert!(m.iter().any(|a| a.enabled && (a.id == ADD_FAVORITE || a.id == REMOVE_FAVORITE)), "{id}");
    }
    // A dimmed command does nothing but say why.
    assert_eq!(run(&mut v, "Inbox", RENAME).unwrap_err(), "Outlook keeps this special folder in place.");
    assert_eq!(v.ui.get_form(), "");
    // Properties on Bareed views is dimmed and the backend job also refuses raw @ views.
    for id in ["@draft", "@star", "@scheduled", "@snoozed"] {
        assert_eq!(run(&mut v, id, PROPERTIES).unwrap_err(), "This is a view, not a folder of its own.");
        let err = crate::jobs::execute(&v.store, "a", json!({"op":"folder-properties","body":{"folder":id}}))
            .unwrap_err()
            .to_string();
        assert!(!err.contains(id) && !err.contains("0 items"), "{id}: {err}");
    }
}

#[test]
fn provider_limits_dim_what_the_provider_cannot_do() {
    let _l = english();
    let mut v = pane();
    // Microsoft: Outbox stays in place; Deleted Items can be recovered.
    v.w.accounts[0].provider = "outlook".into();
    v.w.accounts[0].folders.push(("ch".into(), "Conversation History".into(), String::new(), false));
    assert!(find(&menu(&mut v, "Trash"), RECOVER).enabled);
    assert!(!find(&menu(&mut v, "ch"), DELETE).enabled);
    // Gmail: no labels nest under its system labels.
    v.w.accounts[0].provider = "imap".into();
    v.w.accounts[0].gmail = true;
    assert_eq!(find(&menu(&mut v, "Inbox"), NEW_SUBFOLDER).tip, "Gmail can't nest labels under its system labels.");
    assert!(find(&menu(&mut v, "Projects"), NEW_SUBFOLDER).enabled);
    v.w.accounts[0].gmail = false;
    // Proton Bridge labels carry `virtual: true` from imap::folders, yet remain
    // editable labels (Rename/Delete/Properties) while disallowing subfolders,
    // moving into folders, and physical-folder-only Empty / Mark all as read.
    v.w.accounts[0].provider = "proton".into();
    v.w.accounts[0].folders.push(("Labels/Red".into(), "Labels/Red".into(), "label".into(), true));
    let label = menu(&mut v, "Labels/Red");
    assert_eq!(find(&label, NEW_SUBFOLDER).tip, "Proton labels can't have subfolders.");
    assert_eq!(find(&label, MOVE).tip, "Proton labels can't move into folders.");
    for cmd in [EMPTY, MARK_READ, CLEANUP] {
        assert!(!find(&label, cmd).enabled, "Proton Bridge label {cmd} must stay disabled");
        assert_eq!(find(&label, cmd).tip, "This is a label, not a folder of its own.", "Proton Bridge label {cmd}");
    }
    for cmd in [RENAME, DELETE, PROPERTIES] {
        assert!(find(&label, cmd).enabled, "Proton Bridge label {cmd}");
    }
    // Native Proton copies no folders, empties Trash and Spam only, and treats
    // Starred (10) and All Mail (5) as views even when `virtual` is false.
    v.w.accounts[0].provider = "proton-native".into();
    v.w.accounts[0].folders.push(("10".into(), "Starred".into(), "starred".into(), false));
    v.w.accounts[0].folders.push(("5".into(), "All Mail".into(), "all".into(), false));
    let own = menu(&mut v, "Projects");
    assert_eq!(find(&own, COPY).tip, "Proton Mail can't copy folders.");
    assert_eq!(find(&own, EMPTY).tip, "Proton Mail empties only Trash and Spam.");
    for view_id in ["10", "5"] {
        let m = menu(&mut v, view_id);
        for cmd in [NEW_SUBFOLDER, RENAME, DELETE, EMPTY, MARK_READ, CLEANUP, MOVE, COPY, PROPERTIES] {
            assert!(!find(&m, cmd).enabled, "proton-native {view_id} {cmd}");
            assert_eq!(find(&m, cmd).tip, "This is a view, not a folder of its own.", "proton-native {view_id} {cmd}");
        }
    }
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
    assert_eq!(job, json!({"op":"folder","body":{"name":"Q1","parent":"Projects","undo":{}}}));
    // Rename: the folder's own name, under the same parent.
    run(&mut v, "Projects/2026", RENAME).unwrap();
    assert_eq!(v.ui.get_form(), RENAME_FORM);
    assert_eq!(v.w.fields[0].value, "2026");
    v.w.fields[0].value = "Year".into();
    let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"folder-rename","body":{"id":"Projects/2026","name":"Year","undo":{"name":"2026"}}}));
    // Delete folder confirms first; IMAP moves it into Trash, as Outlook
    // moves it into Deleted Items.
    run(&mut v, "Clients", DELETE).unwrap();
    assert_eq!(v.ui.get_form(), DELETE_FORM);
    let status = crate::bidi::strip_bidi_controls(&v.ui.get_status());
    assert!(status.contains("delete \"Clients\" and move all its contents into the Deleted Items"), "{status}");
    let job = v.w.submit("Delete", &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"folder-delete","body":{"id":"Clients","permanent":false,"undo":{"parent":""}}}));
    // Move: never into itself or its own subfolders.
    run(&mut v, "Projects", MOVE).unwrap();
    assert_eq!(v.ui.get_form(), MOVE_FORM);
    let choices: Vec<String> = v.w.fields[0].choice_keys.iter().map(|k| k.to_string()).collect();
    assert!(choices.contains(&"Clients".to_owned()) && choices.contains(&"Inbox".to_owned()));
    assert!(!choices.contains(&"Projects".to_owned()) && !choices.contains(&"Projects/2026".to_owned()));
    v.w.fields[0].value = "Clients".into();
    let job = v.w.submit("Move", &v.ui).unwrap().unwrap();
    assert_eq!(job, json!({"op":"folder-move","body":{"id":"Projects","parent":"Clients","undo":{"parent":""}}}));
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
    assert!(run(&mut v, "", MARK_READ).unwrap().job.is_none());
    assert_eq!(v.ui.get_form(), MARK_READ);
    assert!(v.w.submit("Cancel", &v.ui).unwrap().is_none());
    assert!(run(&mut v, "", MARK_READ).unwrap().job.is_none());
    let all = v.w.submit(MARK_READ, &v.ui).unwrap().unwrap();
    assert_eq!(all["account"], "a");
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
    // Recover lists what can come back first, then restores only what is picked.
    let out = run(&mut v, "Trash", RECOVER).unwrap();
    assert_eq!(out.job.unwrap(), json!({"op":"recover-list"}));
    v.w.recover_choices(&json!({"items":[
        {"id":"r1","subject":"New","from":"Bob","received":"2026-12-01T09:00:00Z"},
        {"id":"r2","subject":"","address":"ann@x.test","received":"2026-11-01T09:00:00Z"}]}), &v.ui);
    assert_eq!(v.ui.get_form(), RECOVER_FORM);
    let labels: Vec<String> = v.w.fields.iter().map(|f| crate::bidi::strip_bidi_controls(&f.label)).collect();
    assert_eq!(labels, ["New · Bob · 2026-12-01", "(No subject) · ann@x.test · 2026-11-01"]);
    v.w.fields[0].value = v.w.fields[0].choices.row_data(1).unwrap();
    assert_eq!(v.w.submit("Restore", &v.ui).unwrap().unwrap(), json!({"op":"recover-deleted","body":{"ids":["r2"]}}));
    v.w.recover_choices(&json!({"items":[{"id":"r1","subject":"New","from":"Bob","received":"2026-12-01T09:00:00Z"}]}), &v.ui);
    v.w.fields[0].value = v.w.fields[0].choices.row_data(1).unwrap();
    assert_eq!(v.w.submit("Restore", &v.ui).unwrap_err().to_string(), "Pick at least one item to restore.");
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
    // The account's own folders, A to Z, with each parent's subfolders kept directly under it.
    assert_eq!(order(&v)[4..], ["Clients", "Projects", "Projects/2026", "Projects/1999"]);
    assert!(find(&menu(&mut v, ""), SORT_ALL).checked);
    run(&mut v, "Projects", SORT).unwrap();
    assert_eq!(order(&v)[4..], ["Clients", "Projects", "Projects/1999", "Projects/2026"]);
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
    assert_eq!(out.job.unwrap(), json!({"op":"folder-move","body":{"id":"Clients","parent":"Projects","undo":{"parent":""}}}));
    // To the top, by the account.
    let out = v.w.drop_folder(&child, "account", &v.ui).unwrap();
    assert_eq!(out.job.unwrap(), json!({"op":"folder-move","body":{"id":"Projects/2026","parent":"","undo":{"parent":"Projects"}}}));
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
fn favorites_hold_folders_of_every_account_in_one_list() {
    let _l = english();
    let mut v = pane();
    // A second mailbox with its own pinned folder.
    let mut other = v.w.accounts[0].clone();
    other.id = "b".into();
    other.email = "two@example.com".into();
    other.folder_unread.insert("Clients".into(), 4);
    let mut config = v.store.config("a").unwrap();
    config["id"] = json!("b");
    config["email"] = json!("two@example.com");
    v.store.save_config("b", &config).unwrap();
    v.w.accounts.push(other);
    v.w.favorite_folders.insert("b".into(), vec!["Clients".into()]);
    v.w.refresh(&v.ui).unwrap();
    let favorites: Vec<_> = v.ui.get_favorites().iter().collect();
    let last = favorites.last().unwrap();
    assert_eq!(crate::bidi::strip_bidi_controls(&last.name), "Clients · two@example.com");
    assert_eq!(last.unread, 4);
    assert!(favorites.iter().filter(|f| f.name.contains("two@example.com")).count() == 1);
    // Its menu takes it out of Favorites, and the change is saved for that account.
    let target = format!("favorite:{}", favorites.len() - 1);
    assert_eq!(ids(&v.w.folder_context(&target)), [REMOVE_FAVORITE]);
    let out = v.w.folder_command(REMOVE_FAVORITE, &v.ui).unwrap();
    assert_eq!(out.save.as_deref(), Some(r#"favorite-folders:["b",[]]"#));
    assert_eq!(v.ui.get_favorites().row_count(), favorites.len() - 1);
    // Pinned again, a click opens that account at the folder.
    v.w.favorite_folders.insert("b".into(), vec!["Clients".into()]);
    v.w.favorite_folders.insert("a".into(), vec!["Inbox".into(), "Projects".into()]);
    v.w.refresh(&v.ui).unwrap();
    let favorites: Vec<_> = v.ui.get_favorites().iter().collect();
    v.w.pick_favorite_folder(favorites.len() - 1, &v.ui).unwrap();
    assert_eq!((v.w.current().id.as_str(), v.w.folder.as_str()), ("b", "Clients"));
    // From there, the first account's favorites are the others.
    let now: Vec<String> = v.ui.get_favorites().iter().map(|f| f.id.to_string()).collect();
    assert_eq!(now.iter().filter(|id| id.starts_with("account:0:")).collect::<Vec<_>>(), ["account:0:Inbox", "account:0:Projects"]);
}

#[test]
fn clean_up_moves_only_messages_quoted_whole_to_deleted_items_and_undo_brings_them_back() {
    let _l = english();
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "sample",
        &json!({"id":"sample","provider":"sample","folders":[
            {"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Trash","name":"Trash","role":"trash"}]}),
    )
    .unwrap();
    let put = |id: &str, at: &str, own: &str, parent: &str, body: &str, read: bool| {
        let mut m = message("Lunch", "Ann", at, own, parent);
        m["body"] = json!({"contentType":"html","content":body});
        m["isRead"] = json!(read);
        s.ingest("sample", id, m, &[]).unwrap();
    };
    put("m1", "2026-12-01T09:00:00Z", "<1@x>", "", "<p>Shall we have lunch at noon?</p>", true);
    put("m2", "2026-12-01T10:00:00Z", "<2@x>", "<1@x>",
        "<p>Yes, sounds good.</p><blockquote>On Monday Ann wrote:<br>&gt; Shall we have lunch at noon?</blockquote>", true);
    // Quoted whole as well, but unread: Clean up never moves it.
    put("m3", "2026-12-01T11:00:00Z", "<3@x>", "<2@x>", "<p>Yes, sounds good.</p>", false);
    put("m4", "2026-12-01T12:00:00Z", "<4@x>", "<3@x>", "<p>Great. Yes, sounds good.</p>", true);
    // A message nothing quotes stays.
    put("m5", "2026-12-02T09:00:00Z", "<5@x>", "", "<p>Unrelated</p>", true);
    let run = |op: &str, body: Value| crate::jobs::execute(&s, "sample", json!({"op":op,"body":body}));
    let preview = run("cleanup-preview", json!({"folder":"Inbox"})).unwrap();
    let ids: Vec<String> = preview["items"].as_array().unwrap().iter().map(|m| val(m, "/id")).collect();
    assert_eq!(ids, ["m1"]);
    assert_eq!(preview["note"], "1 message is quoted whole in a later reply. It goes to Deleted Items, not away.");
    // Listing moves nothing.
    assert_eq!(s.record("sample", "Mail", "m1").unwrap()["folder"], "Inbox");
    // Only messages still redundant move, and only to Deleted Items.
    let done = run("cleanup-folder", json!({"folder":"Inbox","ids":["m1","m3","m5"]})).unwrap();
    assert_eq!(done["note"], "Moved 1 redundant message to Deleted Items.");
    assert_eq!(done["undoable"], true);
    for (id, folder) in [("m1", "Trash"), ("m2", "Inbox"), ("m3", "Inbox"), ("m4", "Inbox"), ("m5", "Inbox")] {
        assert_eq!(s.record("sample", "Mail", id).unwrap()["folder"], folder, "{id}");
    }
    run("undo-mail", json!({})).unwrap();
    assert_eq!(s.record("sample", "Mail", "m1").unwrap()["folder"], "Inbox");
    assert!(run("cleanup-folder", json!({"folder":"Trash","ids":["m1"]})).is_err());
}

#[test]
fn a_renamed_folder_keeps_its_mail_and_rules_and_undo_puts_folders_back() {
    let _l = english();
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
    // Mail cached in the subfolder, as IMAP keeps it: by folder name and UID.
    let old_remote = crate::provider::imap::remote_key("Projects / 2026", 7, 42);
    let mut m = message("Budget", "Ann", "2026-12-09T09:00:00Z", "<b@x>", "");
    m["folder"] = json!("Projects / 2026");
    m["remote"] = json!(old_remote);
    s.ingest("sample", "m1", m, &[]).unwrap();
    s.bind_remote("sample", &old_remote, "m1").unwrap();
    s.set_cursor("sample", "Projects / 2026", &json!({"validity":7,"uidNext":43})).unwrap();
    let rule = json!({"name":"Budget","enabled":true,"conditions":[{"field":"subject","op":"contains","value":"Projects / 2026"}],
        "actions":[{"type":"move","value":"Projects / 2026"}]});
    run("rule", rule).unwrap();
    let rule_target = || s.rules("sample").unwrap()[0]["actions"][0]["value"].clone();

    // Rename: the mail moves along without downloading, and so does the rule.
    let done = run("folder-rename", json!({"id":"Projects","name":"Work","undo":{"name":"Projects"}})).unwrap();
    assert_eq!(done["undoable"], true);
    assert_eq!(done["rulesUpdated"], 1);
    assert_eq!(done["note"], "Updated 1 rule that names this folder.");
    let kept = s.record("sample", "Mail", "m1").unwrap();
    assert_eq!(kept["folder"], "Work / 2026");
    let new_remote = crate::provider::imap::remote_key("Work / 2026", 7, 42);
    assert_eq!(kept["remote"], new_remote.as_str());
    assert_eq!(s.remote_id("sample", &new_remote).unwrap().as_deref(), Some("m1"));
    assert_eq!(s.remote_id("sample", &old_remote).unwrap(), None);
    assert_eq!(s.folder_message_ids("sample", "Work / 2026").unwrap(), ["m1"]);
    let cursors = s.cursors("sample").unwrap();
    assert_eq!(cursors["Work / 2026"]["uidNext"], 43, "{cursors}");
    assert!(cursors["Projects / 2026"].is_null());
    assert_eq!(rule_target(), "Work / 2026");
    // The rule's condition text is not a folder: it stays.
    assert_eq!(s.rules("sample").unwrap()[0]["conditions"][0]["value"], "Projects / 2026");

    // Undo renames it back, and the mail and the rule follow again.
    let undone = run("undo-mail", json!({})).unwrap();
    assert_eq!(undone["folderUndone"], true);
    assert!(names().contains(&"Projects / 2026".to_owned()) && !names().contains(&"Work".to_owned()));
    assert_eq!(s.record("sample", "Mail", "m1").unwrap()["folder"], "Projects / 2026");
    assert_eq!(rule_target(), "Projects / 2026");
    assert!(run("undo-mail", json!({})).is_err(), "nothing more to undo");

    // Move, then Undo: back under its old parent.
    run("folder-move", json!({"id":"Projects / 2026","parent":"","undo":{"parent":"Projects"}})).unwrap();
    assert!(names().contains(&"2026".to_owned()));
    assert_eq!(s.record("sample", "Mail", "m1").unwrap()["folder"], "2026");
    run("undo-mail", json!({})).unwrap();
    assert!(names().contains(&"Projects / 2026".to_owned()) && !names().contains(&"2026".to_owned()));

    // A new folder goes again on Undo while it is empty...
    run("folder", json!({"name":"Q1","parent":"Projects","undo":{}})).unwrap();
    assert!(names().contains(&"Projects / Q1".to_owned()));
    run("undo-mail", json!({})).unwrap();
    assert!(!names().contains(&"Projects / Q1".to_owned()));
    // ...but never with mail in it.
    run("folder", json!({"name":"Q2","parent":"Projects","undo":{}})).unwrap();
    let mut m = message("Kept", "Bob", "2026-12-09T10:00:00Z", "<k@x>", "");
    m["folder"] = json!("Projects / Q2");
    s.ingest("sample", "m2", m, &[]).unwrap();
    let refused = run("undo-mail", json!({})).unwrap_err().to_string();
    assert_eq!(refused, "Mail is in this folder now, so it was kept.");
    assert!(names().contains(&"Projects / Q2".to_owned()));
    assert_eq!(s.record("sample", "Mail", "m2").unwrap()["folder"], "Projects / Q2");
    // A folder deleted for good has no Undo.
    let gone = run("folder-delete", json!({"id":"Projects / Q2","permanent":true,"undo":{"parent":"Projects"}})).unwrap();
    assert!(gone["undoable"].is_null());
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

#[test]
fn sort_folders_keeps_subtrees_attached_to_parents() {
    let _l = english();
    let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
    for id in ["Projects", "Projects/2026", "Projects/1999", "Clients", "Clients/Acme"] {
        v.w.accounts[0].folders.push((id.into(), id.into(), String::new(), false));
    }
    v.w.refresh(&v.ui).unwrap();
    let custom = |v: &View| {
        v.w.sidebar()
            .into_iter()
            .map(|f| f.0)
            .filter(|f| f.starts_with("Projects") || f.starts_with("Clients"))
            .collect::<Vec<_>>()
    };
    assert_eq!(custom(&v), ["Projects", "Projects/2026", "Projects/1999", "Clients", "Clients/Acme"]);
    run(&mut v, "", SORT_ALL).unwrap();
    assert_eq!(custom(&v), ["Clients", "Clients/Acme", "Projects", "Projects/2026", "Projects/1999"]);
    // Deeper grandchildren stay attached when sorting their parent's siblings.
    for id in ["Projects/2026/Q2", "Projects/2026/Q1"] {
        v.w.accounts[0].folders.push((id.into(), id.into(), String::new(), false));
    }
    *v.w.folder_tree.borrow_mut() = None;
    run(&mut v, "Projects", SORT).unwrap();
    assert_eq!(
        custom(&v),
        ["Clients", "Clients/Acme", "Projects", "Projects/1999", "Projects/2026", "Projects/2026/Q2", "Projects/2026/Q1"]
    );
}

#[test]
fn folder_destinations_exclude_gmail_and_proton_system_folders_and_views() {
    let _l = english();
    let mut v = pane();
    // Gmail: system folders and virtual views cannot be Move/Copy/drop targets.
    v.w.accounts[0].provider = "imap".into();
    v.w.accounts[0].gmail = true;
    v.w.accounts[0].folders.push(("[Gmail]/All Mail".into(), "All Mail".into(), "all".into(), true));
    for action in [MOVE, COPY] {
        run(&mut v, "Projects", action).unwrap();
        let choices: Vec<String> = v.w.fields[0].choice_keys.iter().map(|k| k.to_string()).collect();
        assert!(choices.contains(&"Clients".to_owned()), "Gmail {action}: {choices:?}");
        for forbidden in ["Inbox", "Trash", "Archive", "[Gmail]/All Mail"] {
            assert!(!choices.contains(&forbidden.to_owned()), "Gmail {action} included {forbidden}: {choices:?}");
        }
        v.w.close_form(&v.ui);
    }
    let err = v.w.drop_folder(&at(&v, "Projects"), &at(&v, "Inbox"), &v.ui).unwrap_err().to_string();
    assert_eq!(err, "Choose an available folder.");

    // Proton Bridge: system folders and labels cannot be targets.
    v.w.accounts[0].gmail = false;
    v.w.accounts[0].provider = "proton".into();
    v.w.accounts[0].folders.push(("Labels/Red".into(), "Labels/Red".into(), "label".into(), true));
    for action in [MOVE, COPY] {
        run(&mut v, "Projects", action).unwrap();
        let choices: Vec<String> = v.w.fields[0].choice_keys.iter().map(|k| k.to_string()).collect();
        assert!(choices.contains(&"Clients".to_owned()), "Proton Bridge {action}: {choices:?}");
        for forbidden in ["Inbox", "Trash", "Archive", "Labels/Red"] {
            assert!(!choices.contains(&forbidden.to_owned()), "Proton Bridge {action} included {forbidden}: {choices:?}");
        }
        v.w.close_form(&v.ui);
    }
    assert!(v.w.drop_folder(&at(&v, "Projects"), &at(&v, "Inbox"), &v.ui).is_err());

    // Native Proton: system folders and Starred/All Mail views (even with virtual=false) cannot be targets.
    v.w.accounts[0].provider = "proton-native".into();
    v.w.accounts[0].folders.push(("10".into(), "Starred".into(), "starred".into(), false));
    v.w.accounts[0].folders.push(("5".into(), "All Mail".into(), "all".into(), false));
    run(&mut v, "Projects", MOVE).unwrap();
    let choices: Vec<String> = v.w.fields[0].choice_keys.iter().map(|k| k.to_string()).collect();
    assert!(choices.contains(&"Clients".to_owned()), "Native Proton MOVE: {choices:?}");
    for forbidden in ["Inbox", "Trash", "Archive", "10", "5"] {
        assert!(!choices.contains(&forbidden.to_owned()), "Native Proton MOVE included {forbidden}: {choices:?}");
    }
    v.w.close_form(&v.ui);
    assert!(v.w.drop_folder(&at(&v, "Projects"), &at(&v, "Inbox"), &v.ui).is_err());
    assert!(v.w.drop_folder(&at(&v, "Projects"), &at(&v, "5"), &v.ui).is_err());
}

#[test]
fn offscreen_scrolled_folder_rows_do_not_hijack_drops_outside_viewport() {
    let _l = english();
    let mut v = pane();
    for i in 0..25 {
        let id = format!("Folder {i:02}");
        v.w.accounts[0].folders.push((id.clone(), id, String::new(), false));
    }
    v.w.refresh(&v.ui).unwrap();
    let drops = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let log = drops.clone();
    v.ui.on_drop_folder(move |from, onto| log.borrow_mut().push(format!("{from} > {onto}")));
    v.ui.on_select_folder(|_| {});
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1200, 560));
    update_timers_and_animations();

    let fkeys = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::fkeys").next().unwrap();
    let acct = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::acct").next().unwrap();
    let fk_pos = fkeys.absolute_position();
    let fk_size = fkeys.size();
    let acct_pos = acct.absolute_position();
    let acct_size = acct.size();

    // Scroll the folder pane down until a folder/favorite row is scrolled above `fkeys` (right behind `acct`).
    let mid_fkeys = slint::LogicalPosition::new(fk_pos.x + 60., fk_pos.y + fk_size.height / 2.);
    let acct_center = slint::LogicalPosition::new(acct_pos.x + 60., acct_pos.y + acct_size.height / 2.);
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: mid_fkeys });
    let overlaps_acct = || {
        i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::frow")
            .chain(i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::favrow"))
            .any(|e| {
                let p = e.absolute_position();
                p.y <= acct_center.y && acct_center.y < p.y + e.size().height
            })
    };
    for _ in 0..30 {
        if overlaps_acct() {
            break;
        }
        v.ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: mid_fkeys,
            delta_x: 0.,
            delta_y: -20.,
        });
        update_timers_and_animations();
    }
    assert!(overlaps_acct(), "expected a scrolled-off folder/favorite row behind acct");

    let offscreen_bottom_pos = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::frow")
        .find_map(|e| {
            let p = e.absolute_position();
            let cy = p.y + e.size().height / 2.;
            (cy >= fk_pos.y + fk_size.height && cy < 550.).then_some(slint::LogicalPosition::new(p.x + 60., cy))
        })
        .expect("expected a scrolled-off folder row below fkeys");

    // Pick a folder currently visible inside `fkeys`.
    let (visible_id, visible_pos) = v
        .ui
        .get_folders()
        .iter()
        .find_map(|f| {
            if !f.id.starts_with("Folder ") {
                return None;
            }
            i_slint_backend_testing::ElementHandle::find_by_accessible_label(&v.ui, &f.name)
                .filter(|e| e.size().height >= 30.)
                .find_map(|e| {
                    let p = e.absolute_position();
                    let cy = p.y + e.size().height / 2.;
                    (p.y >= fk_pos.y + 4. && p.y + e.size().height <= fk_pos.y + fk_size.height - 4.)
                        .then_some((f.id.to_string(), slint::LogicalPosition::new(p.x + 60., cy)))
                })
        })
        .expect("expected a visible Folder row inside fkeys");

    // 1. Dropping onto `acct` must target `"account"`, never the scrolled-off folder behind it.
    drag(&v, visible_pos, acct_center);
    update_timers_and_animations();
    assert_eq!(*drops.borrow(), [format!("{} > account", at(&v, &visible_id))]);

    // 2. Dropping over a scrolled-off row below `fkeys` (over the Accounts area) must NOT drop on that hidden row.
    drops.borrow_mut().clear();
    drag(&v, visible_pos, offscreen_bottom_pos);
    update_timers_and_animations();
    assert!(drops.borrow().is_empty(), "off-screen bottom row hijacked drop: {:?}", drops.borrow());
    assert_eq!(v.ui.get_drop_on(), "");
    v.ui.hide().unwrap();
}

#[test]
fn pointer_cancel_and_escape_cleanly_cancel_active_drags() {
    let _l = english();
    let mut v = pane();
    let drops = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let log = drops.clone();
    v.ui.on_drop_folder(move |from, onto| log.borrow_mut().push(format!("{from} > {onto}")));
    let log = drops.clone();
    v.ui.on_drop_rows(move |r, onto, copy| log.borrow_mut().push(format!("row {r} > {onto} {copy}")));
    let cancelled = Rc::new(std::cell::Cell::new(0));
    let log = cancelled.clone();
    v.ui.on_cancel_row_drag(move || log.set(log.get() + 1));
    let began = Rc::new(std::cell::Cell::new(0));
    let log = began.clone();
    v.ui.on_begin_row_drag(move |_| log.set(log.get() + 1));
    let picked = Rc::new(std::cell::Cell::new(0));
    let log = picked.clone();
    v.ui.on_select_folder(move |_| log.set(log.get() + 1));
    shown(&v);

    let clients = row(&v, "Clients");
    let projects = row(&v, "Projects");
    let button = PointerEventButton::Left;

    // 1. Folder drag cancelled by Escape while button is still held: clears state,
    // subsequent movement/release neither restarts drag nor drops nor clicks.
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: clients });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: clients, button });
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: projects });
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "folder");
    assert_eq!(v.ui.get_drop_on(), at(&v, "Projects"));
    press_keys(&v, &[Key::Escape.into()]);
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "");
    assert_eq!(v.ui.get_drop_on(), "");
    // Moving while still pressed and releasing must NOT restart or finish a drag.
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: clients });
    v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: projects, button });
    update_timers_and_animations();
    assert!(drops.borrow().is_empty(), "Escape-cancelled drag still dropped: {:?}", drops.borrow());
    assert_eq!(v.ui.get_drag_kind(), "");

    // 2. Folder drag cancelled by PointerExited (PointerEventKind.cancel): clears state,
    // and a follow-up click selects normally without triggering a move.
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: clients });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: clients, button });
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: projects });
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "folder");
    v.ui.window().dispatch_event(WindowEvent::PointerExited);
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "");
    assert_eq!(v.ui.get_drop_on(), "");
    assert!(drops.borrow().is_empty());
    // Stray click after cancel selects the folder normally and never moves anything.
    picked.set(0);
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: projects });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: projects, button });
    v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: projects, button });
    update_timers_and_animations();
    assert!(drops.borrow().is_empty(), "stray click after cancel triggered move: {:?}", drops.borrow());
    assert_eq!(picked.get(), 1);

    // 3. Message row drag cancelled by Escape and PointerExited clears UI and backend row_drag.
    let mailrow = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow")
        .next()
        .expect("mailrow");
    let mr = mailrow.absolute_position();
    let row_pos = slint::LogicalPosition::new(mr.x + 60., mr.y + 20.);
    let archive = row(&v, "Archive");
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: row_pos });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: row_pos, button });
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: archive });
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "row");
    assert_eq!(began.get(), 1);
    press_keys(&v, &[Key::Escape.into()]);
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "");
    assert_eq!(v.ui.get_drop_on(), "");
    assert_eq!(cancelled.get(), 1);
    v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: archive, button });
    update_timers_and_animations();
    assert!(drops.borrow().is_empty());

    // PointerExited on row drag also invokes cancel_row_drag.
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: row_pos });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: row_pos, button });
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: archive });
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "row");
    v.ui.window().dispatch_event(WindowEvent::PointerExited);
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "");
    assert_eq!(cancelled.get(), 2);
    assert!(drops.borrow().is_empty());

    // Backend cancel_row_drag clears Workspace::row_drag so a subsequent drop_rows does nothing.
    v.w.begin_row_drag(0, &v.ui);
    v.w.cancel_row_drag();
    assert!(v.w.drop_rows(0, &at(&v, "Archive"), false, &v.ui).unwrap().is_none());
    v.ui.hide().unwrap();
}

#[test]
fn ctrl_drop_onto_view_and_menu_and_account_cleanup() {
    let _l = english();
    let mut v = pane();
    // P3 #9: Ctrl-drop onto a view in Outlook/IMAP says "Choose an available folder.",
    // while non-Outlook/IMAP providers say "Copying needs a Microsoft or IMAP account.".
    for provider in ["outlook", "imap"] {
        v.w.accounts[0].provider = provider.into();
        v.w.begin_row_drag(0, &v.ui);
        let err = v.w.drop_rows(0, &at(&v, "@star"), true, &v.ui).unwrap_err().to_string();
        assert_eq!(err, "Choose an available folder.", "{provider}");
    }
    v.w.accounts[0].provider = "proton-native".into();
    v.w.begin_row_drag(0, &v.ui);
    let err = v.w.drop_rows(0, &at(&v, "@star"), true, &v.ui).unwrap_err().to_string();
    assert_eq!(err, "Copying needs a Microsoft or IMAP account.");

    // P3 #8: folder-menu-open is included in maximize-covered and cleared on mode/form/account-name change.
    shown(&v);
    assert!(!v.ui.get_maximize_covered());
    let sample_menu = || {
        ModelRc::new(VecModel::from(vec![FolderAction {
            id: "Rename".into(),
            text: "Rename".into(),
            enabled: true,
            ..Default::default()
        }]))
    };
    v.ui.set_folder_menu(sample_menu());
    update_timers_and_animations();
    assert!(v.ui.get_maximize_covered());
    v.ui.set_mode("Calendar".into());
    update_timers_and_animations();
    assert_eq!(v.ui.get_folder_menu().row_count(), 0);
    assert!(!v.ui.get_maximize_covered());
    v.ui.set_mode("Mail".into());
    update_timers_and_animations();
    v.ui.set_folder_menu(sample_menu());
    update_timers_and_animations();
    v.ui.set_form("Rename folder".into());
    update_timers_and_animations();
    assert_eq!(v.ui.get_folder_menu().row_count(), 0);
    v.ui.set_form("".into());
    update_timers_and_animations();
    v.ui.set_folder_menu(sample_menu());
    update_timers_and_animations();
    v.ui.set_account_name("other@example.test".into());
    update_timers_and_animations();
    assert_eq!(v.ui.get_folder_menu().row_count(), 0);
    v.ui.hide().unwrap();

    // P3 #7: set_accounts clears folder_tree and removes folder_sort for removed accounts.
    let account_id = v.w.accounts[0].id.clone();
    v.w.folder_sort.insert(account_id.clone(), vec![String::new()]);
    v.w.folder_sort.insert("gone-account".into(), vec![String::new()]);
    let _ = v.w.folder_tree();
    assert!(v.w.folder_tree.borrow().is_some());
    let kept = v.w.accounts.clone();
    let mut with_gone = kept.clone();
    let mut gone = kept[0].clone();
    gone.id = "gone-account".into();
    with_gone.push(gone);
    v.w.accounts = with_gone;
    let _ = v.w.folder_tree();
    v.w.set_accounts(kept, vec![], &v.ui);
    assert!(!v.w.folder_sort.contains_key("gone-account"));
    assert!(v.w.folder_sort.contains_key(&account_id));
}

#[test]
fn row_refresh_cancels_active_ui_drag_and_drag_back_to_source_never_clicks() {
    let _l = english();
    let mut v = pane();
    let cancelled = Rc::new(std::cell::Cell::new(0));
    let log = cancelled.clone();
    v.ui.on_cancel_row_drag(move || log.set(log.get() + 1));
    let folder_clicks = Rc::new(std::cell::Cell::new(0));
    let log = folder_clicks.clone();
    v.ui.on_select_folder(move |_| log.set(log.get() + 1));
    let row_clicks = Rc::new(std::cell::Cell::new(0));
    let log = row_clicks.clone();
    v.ui.on_select_row(move |_| log.set(log.get() + 1));
    shown(&v);

    let clients = row(&v, "Clients");
    let projects = row(&v, "Projects");
    let button = PointerEventButton::Left;

    // P2: Dragging a folder away and back onto the source must NOT trigger clicked.
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: clients });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: clients, button });
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: projects });
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "folder");
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: clients });
    v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: clients, button });
    update_timers_and_animations();
    assert_eq!(folder_clicks.get(), 0, "dragging back onto source folder must not click");
    assert_eq!(v.ui.get_drag_kind(), "");

    // P1: Replacing rows mid-drag cancels the active UI drag and clears backend snapshot.
    let mailrow = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow")
        .next()
        .expect("mailrow");
    let mr = mailrow.absolute_position();
    let row_pos = slint::LogicalPosition::new(mr.x + 60., mr.y + 20.);
    let archive = row(&v, "Archive");
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: row_pos });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: row_pos, button });
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: archive });
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "row");
    // Simulate incoming mail replacing the rows model while grabbed.
    v.store.ingest("a", "new", message("Urgent", "Zed", "2026-12-10T09:00:00Z", "<new@x>", ""), &[]).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    update_timers_and_animations();
    assert_eq!(v.ui.get_drag_kind(), "", "rows refresh must cancel active UI row drag");
    assert_eq!(v.ui.get_drop_on(), "");
    assert_eq!(cancelled.get(), 1);
    // Subsequent click on the row selects normally without re-arming a stale drag.
    row_clicks.set(0);
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: row_pos });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: row_pos, button });
    v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: row_pos, button });
    update_timers_and_animations();
    assert_eq!(row_clicks.get(), 1);
    assert_eq!(v.ui.get_drag_kind(), "");
    v.ui.hide().unwrap();
}

#[test]
fn sort_sidebar_keeps_subtrees_contiguous_when_a_view_sits_between_folders() {
    let _l = english();
    let mut v = pane();
    v.w.accounts[0].folders = vec![
        ("Z".into(), "Z".into(), String::new(), false),
        ("All".into(), "All Mail".into(), "all".into(), false),
        ("A".into(), "A".into(), String::new(), false),
        ("A/child".into(), "A/child".into(), String::new(), false),
    ];
    v.w.folder_tree.borrow_mut().take();
    v.w.folder_sort.insert(v.w.accounts[0].id.clone(), vec![String::new()]);
    let mut list = vec![
        ("Z".into(), "Z".into(), String::new()),
        ("All".into(), "All Mail".into(), "all".into()),
        ("A".into(), "A".into(), String::new()),
        ("A/child".into(), "A/child".into(), String::new()),
    ];
    v.w.sort_sidebar(&mut list);
    let ids: Vec<&str> = list.iter().map(|f| f.0.as_str()).collect();
    assert_eq!(ids, vec!["A", "A/child", "Z", "All"], "intervening view must not split A from A/child");
}

#[test]
fn foreign_favorite_removal_uses_stable_account_and_folder_identity() {
    let _l = english();
    let mut v = pane();
    let mut second = v.w.accounts[0].clone();
    second.id = "b".into();
    second.email = "b@example.test".into();
    v.w.accounts.push(second);
    v.w.favorite_folders.insert("b".into(), vec!["Projects".into(), "Clients".into()]);
    v.w.refresh(&v.ui).unwrap();
    let own = v.w.favorites_sidebar(&v.w.sidebar()).len();
    // Open context menu on foreign favorite "Clients" (second foreign favorite).
    let target = format!("favorite:{}", own + 1);
    let m = v.w.folder_context(&target);
    assert_eq!(ids(&m), [REMOVE_FAVORITE]);
    // Mutate BOTH own favorites and foreign favorites order BEFORE executing the menu command!
    v.w.favorite_folders.insert("a".into(), vec!["Inbox".into(), "Projects".into(), "Clients".into()]);
    v.w.favorite_folders.insert("b".into(), vec!["Clients".into(), "Projects".into()]);
    // Executing Remove from Favorites must remove ONLY ("b", "Clients"), NOT "Projects" now at the old index!
    let out = v.w.folder_command(REMOVE_FAVORITE, &v.ui).unwrap();
    let saved = out.save.expect("should persist updated foreign favorites");
    let (acct, remaining): (String, Vec<String>) =
        serde_json::from_str(saved.strip_prefix("favorite-folders:").unwrap()).unwrap();
    assert_eq!(acct, "b");
    assert_eq!(remaining, vec!["Projects".to_owned()]);
    assert_eq!(v.w.favorite_folders["b"], vec!["Projects".to_owned()]);

    // If the captured foreign favorite was already removed before execution, it is a safe no-op.
    let own = v.w.favorites_sidebar(&v.w.sidebar()).len();
    assert_eq!(ids(&v.w.folder_context(&format!("favorite:{own}"))), [REMOVE_FAVORITE]);
    v.w.favorite_folders.insert("b".into(), vec!["Inbox".into()]);
    let out = v.w.folder_command(REMOVE_FAVORITE, &v.ui).unwrap();
    assert!(out.save.is_none(), "stale foreign favorite removal must do nothing");
    assert_eq!(v.w.favorite_folders["b"], vec!["Inbox".to_owned()]);
}

#[test]
fn cleanup_confirmation_button_is_localized_in_arabic() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let mut v = pane();
    crate::i18n::apply_ui_lang(&v.ui);
    v.w.cleanup_choices(
        &json!({"folder":"Inbox","items":[{"id":"m1","subject":"Lunch","from":"Ann","received":"2026-12-01T09:00:00Z"}]}),
        &v.ui,
    );
    shown(&v);
    let expected = crate::i18n::tr("Move to Deleted Items");
    assert_eq!(expected, "نقل إلى العناصر المحذوفة");
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&v.ui, expected).next().is_some(),
        "Arabic confirmation button must render translated label {expected:?}"
    );
    v.ui.hide().unwrap();
}

/// The keys of the folder pane stay with it when an empty place of it is
/// clicked, however often (#180).
#[test]
fn clicks_under_the_folders_leave_the_keys_to_the_folder_pane() {
    let _l = english();
    let v = pane();
    let keys = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let log = keys.clone();
    v.ui.on_folder_key(move |t, k| log.borrow_mut().push(format!("{t} {k}")));
    v.ui.on_folder_context(|_| {
        ModelRc::new(VecModel::from(vec![FolderAction { id: "Rename".into(), text: "Rename".into(), enabled: true, ..Default::default() }]))
    });
    v.ui.on_select_folder(|_| {});
    shown(&v);
    let click = |position, button| {
        v.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        update_timers_and_animations();
    };
    let fkeys = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::fkeys").next().unwrap();
    let (p, s) = (fkeys.absolute_position(), fkeys.size());
    let empty = slint::LogicalPosition::new(p.x + 60., p.y + s.height - 12.);
    let last = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::frow")
        .map(|e| e.absolute_position().y + e.size().height)
        .fold(0., f32::max);
    assert!(last < empty.y, "a folder is at the place that should be empty");
    let (projects, next) = (at(&v, "Projects"), at(&v, "Projects/2026"));
    for clicks in 0..4 {
        keys.borrow_mut().clear();
        // A right-click opens the menu; closed, it leaves the keys to the
        // pane, on this folder.
        click(row(&v, "Projects"), PointerEventButton::Right);
        assert_eq!(v.ui.get_folder_menu().row_count(), 1);
        press_keys(&v, &[Key::Escape.into()]);
        update_timers_and_animations();
        assert_eq!(v.ui.get_folder_menu().row_count(), 0);
        for _ in 0..clicks {
            click(empty, PointerEventButton::Left);
        }
        press_keys(&v, &[Key::F2.into()]);
        press_keys(&v, &[Key::Delete.into()]);
        press_keys(&v, &[Key::DownArrow.into()]);
        press_keys(&v, &[Key::F2.into()]);
        assert_eq!(
            *keys.borrow(),
            [format!("{projects} F2"), format!("{projects} Delete"), format!("{next} F2")],
            "{clicks} clicks"
        );
    }
    keys.borrow_mut().clear();
    let mut view = v.ui.get_compose_view();
    view.open = true;
    v.ui.set_compose_view(view);
    v.ui.set_compose_focus_ask("text".into());
    update_timers_and_animations();
    assert!(v.ui.get_keys_in_draft());
    click(empty, PointerEventButton::Left);
    press_keys(&v, &[Key::Delete.into()]);
    assert!(keys.borrow().is_empty());
    assert!(v.ui.get_keys_in_draft());
    v.ui.hide().unwrap();
}

#[test]
fn mailbox_menu_tracks_the_id_and_requires_separate_removal_confirmation() {
    let _lang = english();
    let mut v = pane();
    let mut other = v.w.accounts[0].clone();
    other.id = "b".into();
    other.email = "sales2@example.test".into();
    v.w.accounts.push(other);
    v.w.folder_context("mailbox:1");
    let sync = v.w.folder_command("Sync now", &v.ui).unwrap().job.unwrap();
    assert_eq!(sync, json!({"op":"sync","account":"b"}));
    assert_eq!(v.w.current().id, "a");
    v.w.folder_context("mailbox:1");
    v.w.accounts.swap(0, 1);
    v.w.account = 1;
    assert!(v
        .w
        .folder_command("Remove account", &v.ui)
        .unwrap()
        .job
        .is_none());
    assert_eq!(v.ui.get_form(), "Remove account");
    assert!(v.ui.get_status().contains("sales2@example.test"));
    assert!(v.w.submit("Cancel", &v.ui).unwrap().is_none());
    assert_eq!(v.w.accounts.len(), 2);
    v.w.folder_context("mailbox:0");
    assert!(v
        .w
        .folder_command("Remove account", &v.ui)
        .unwrap()
        .job
        .is_none());
    let job = v.w.submit("Remove without backup", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "remove-account");
    assert_eq!(job["account"], "b");
    crate::compose_pane::finish_account_removal("b", false);
}

#[test]
fn mailbox_preferences_survive_restart_and_keep_the_receiving_sender() {
    let _lang = english();
    let mut v = pane();
    let config =
        json!({"id":"b","provider":"imap","email":"team42@example.test","username":"login"});
    v.store.save_config("b", &config).unwrap();
    let before = v.store.accounts().unwrap();
    v.w.set_accounts(before.clone(), vec![], &v.ui);
    for (action, index, label) in [
        ("Rename mailbox", 0, "Home 10"),
        ("Rename mailbox", 1, "فريق Work 42"),
        ("Move up", 1, ""),
        ("Move down", 0, ""),
        ("Move up", 1, ""),
        ("Default sender", 0, ""),
    ] {
        let request = v.w.account_setting(action, index, &v.ui).unwrap();
        let job = if let Some(job) = request {
            job
        } else {
            assert_eq!(v.ui.get_form(), "Rename mailbox");
            v.w.fields[0].value = label.into();
            v.ui.set_fields(model(v.w.fields.clone()));
            let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
            v.w.close_form(&v.ui);
            job
        };
        let id = job["account"].as_str().unwrap().to_owned();
        let result = crate::jobs::execute(&v.store, &id, job).unwrap();
        v.w.account_setting_saved(&id, "mailbox-preferences", &result, &v.ui);
        assert_eq!(v.w.current().id, "a");
    }
    v.w.set_accounts(before, vec![], &v.ui);
    assert_eq!(v.ui.get_default_sender(), 0);
    let choices = v.w.compose_account_choices();
    assert_eq!(choices[0].id, "b");
    assert_eq!(choices[1].id, "a");
    assert_eq!(
        choices[0].label,
        "\u{2068}فريق Work 42\u{2069} (\u{2066}team42@example.test\u{2069})"
    );
    assert!(choices[1].label.contains("Home 10"));
    assert_eq!(
        v.ui.get_account_names().row_data(0).unwrap().as_str(),
        choices[0].label
    );
    assert_eq!(v.w.compose_sender("Compose").id, "b");
    for action in ["Reply", "Reply all", "Forward", "Edit"] {
        assert_eq!(v.w.compose_sender(action).id, "a");
    }
    let View { _tmp: tmp, .. } = v;
    // Release the original RocksDB handle before opening the same profile again.
    drop(v.store);
    let store = Store::open(tmp.path()).unwrap();
    let accounts = store.accounts().unwrap();
    assert_eq!(accounts[0].mailbox_name(), choices[0].label);
    assert_eq!(accounts[1].mailbox_name(), choices[1].label);
    assert_eq!(accounts[0].mailboxes.sender, "b");
    assert_eq!(store.config("b").unwrap()["username"], "login");
    assert_eq!(accounts[0].email, "team42@example.test");
    store.remove_account("b").unwrap();
    let remaining = store.accounts().unwrap();
    assert!(remaining[0].mailboxes.sender.is_empty());
    assert!(!remaining[0].mailboxes.labels.contains_key("b"));
}
