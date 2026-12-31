//! The folder pane's menus, as Outlook's: right-click a folder, or press
//! the Menu key or Shift+F10 on it, for Create new subfolder, Rename,
//! Delete folder, Empty folder, Mark all as read, Move, Copy folder, Add to
//! Favorites, Sort subfolders A to Z and Properties. The account at the top
//! of the pane has Create new folder, Sort folders A to Z, Mark all as read
//! and Account settings. Commands a folder can't take are dimmed with the
//! reason as their tip, never hidden: special folders are never renamed,
//! deleted or moved, as in Outlook.
//!
//! The pane also takes drops: a folder onto a folder moves it under that
//! folder, onto Favorites pins it, and messages onto a folder move there
//! (Ctrl copies; see `selecting`).
use super::*;

pub(crate) const NEW_SUBFOLDER: &str = "Create new subfolder";
pub(crate) const RENAME: &str = "Rename";
pub(crate) const DELETE: &str = "Delete folder";
pub(crate) const EMPTY: &str = "Empty folder";
pub(crate) const MARK_READ: &str = "Mark all as read";
pub(crate) const CLEANUP: &str = "Clean up folder";
pub(crate) const MOVE: &str = "Move";
pub(crate) const COPY: &str = "Copy folder";
pub(crate) const ADD_FAVORITE: &str = "Add to Favorites";
pub(crate) const REMOVE_FAVORITE: &str = "Remove from Favorites";
pub(crate) const FAVORITE_UP: &str = "Move up in Favorites";
pub(crate) const FAVORITE_DOWN: &str = "Move down in Favorites";
pub(crate) const SORT: &str = "Sort subfolders A to Z";
pub(crate) const RECOVER: &str = "Recover deleted items";
pub(crate) const PROPERTIES: &str = "Properties";
pub(crate) const NEW_FOLDER: &str = "Create new folder";
pub(crate) const SORT_ALL: &str = "Sort folders A to Z";
pub(crate) const ACCOUNT_SETTINGS: &str = "Account settings";

/// Why the folders of a shared mailbox stay as they are.
pub(crate) const SHARED_FOLDER: &str = "Change the folders of a shared mailbox in Outlook.";

/// How many recoverable items the Recover dialog lists, newest first.
pub(crate) const RECOVER_SHOWN: usize = 50;

/// Marks a menu opened on another account's favorite, by its place.
const FOREIGN: &str = "\u{1}";

/// The dialogs the folder commands open.
pub(crate) const NEW_SUBFOLDER_FORM: &str = "Create new subfolder";
pub(crate) const RENAME_FORM: &str = "Rename folder";
pub(crate) const DELETE_FORM: &str = "Delete folder";
pub(crate) const MOVE_FORM: &str = "Move folder";
pub(crate) const COPY_FORM: &str = "Copy folder";
pub(crate) const RECOVER_FORM: &str = "Recover deleted items";
pub(crate) const CLEANUP_FORM: &str = "Clean up folder";

/// What a folder command leaves for the app to do besides a job: a setting
/// to save off the UI thread, as `favorite-folders:` or `folder-sort:` with
/// its JSON.
#[derive(Default, Debug)]
pub struct FolderOutcome {
    pub job: Option<Value>,
    pub save: Option<String>,
}

/// Each folder's parent and subfolders, by ID.
#[derive(Default, Debug)]
pub(crate) struct FolderTree {
    pub parent: std::collections::HashMap<String, String>,
    pub children: std::collections::HashMap<String, Vec<String>>,
}

impl FolderTree {
    /// A folder's parent is the folder whose name is its own up to the last
    /// separator; views have no subfolders.
    fn build(provider: &str, folders: &[(String, String, String, bool)]) -> Self {
        let seps: &[&str] = match provider {
            "outlook" | "sample" | "graph" => &[" / "],
            "proton-native" => &["/"],
            _ => &["/", "."],
        };
        let mut by_name: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
        for f in folders.iter().filter(|f| !f.3) {
            by_name.entry(f.1.as_str()).or_insert(f.0.as_str());
        }
        let mut tree = Self::default();
        for f in folders {
            let parent = seps
                .iter()
                .filter_map(|sep| {
                    let (up, leaf) = f.1.rsplit_once(sep)?;
                    let id = by_name.get(up).filter(|id| **id != f.0 && !leaf.is_empty())?;
                    Some((up.len(), *id))
                })
                .max_by_key(|(len, _)| *len)
                .map(|(_, id)| id.to_owned());
            if let Some(parent) = parent {
                tree.children.entry(parent.clone()).or_default().push(f.0.clone());
                tree.parent.insert(f.0.clone(), parent);
            }
        }
        tree
    }
}

/// One folder of the pane, as the menus see it.
#[derive(Clone, Debug)]
pub(crate) struct PaneFolder {
    pub id: String,
    pub name: String,
    pub role: String,
    /// A view of Bareed's (Starred, Drafts, Scheduled, Snoozed) or of the
    /// server's (a search folder, Gmail's All Mail): no folder of its own.
    pub view: bool,
}

/// Whether Outlook keeps this folder in place: it is never renamed,
/// deleted or moved.
fn is_special(role: &str, name: &str, provider: &str) -> bool {
    matches!(role, "inbox" | "sent" | "drafts" | "trash" | "junk" | "spam" | "archive" | "outbox" | "all" | "starred")
        || (provider == "outlook" && role.is_empty() && microsoft_builtin(name))
}

fn special(f: &PaneFolder, provider: &str) -> bool {
    is_special(&f.role, &f.name, provider)
}

/// The folders Microsoft makes and keeps itself, which Outlook never
/// lets the user rename, move or delete.
fn microsoft_builtin(name: &str) -> bool {
    const KEPT: [&str; 7] =
        ["Outbox", "Conversation History", "Sync Issues", "Scheduled", "RSS Feeds", "RSS Subscriptions", "Clutter"];
    KEPT.iter().any(|k| {
        name.eq_ignore_ascii_case(k)
            || name.get(..k.len()).is_some_and(|head| head.eq_ignore_ascii_case(k)) && name[k.len()..].starts_with(" / ")
    })
}

fn tr(s: &str) -> SharedString {
    crate::i18n::tr_str(s).into()
}

fn item(id: &str, reason: Option<String>) -> FolderAction {
    FolderAction {
        id: id.into(),
        text: tr(id),
        enabled: reason.is_none(),
        tip: reason.unwrap_or_default().into(),
        ..Default::default()
    }
}

impl Workspace {
    /// The pane's folders, mail folders and Bareed's views, in the pane's order.
    pub(crate) fn pane_folders(&self) -> Vec<PaneFolder> {
        let acc = self.current();
        self.sidebar()
            .into_iter()
            .map(|f| {
                let virt = acc.folders.iter().find(|a| a.0 == f.0).map(|a| a.3).unwrap_or(true);
                // Proton Bridge labels carry `virtual: true` so mail isn't moved
                // into them as folders, yet they are real labels the user can
                // rename, delete and inspect. Conversely, native Proton's
                // Starred and All Mail are views even without `virtual: true`.
                let view = f.0.starts_with('@')
                    || matches!(f.2.as_str(), "all" | "starred" | "search")
                    || (virt && f.2 != "label");
                PaneFolder { view, id: f.0, name: f.1, role: f.2 }
            })
            .collect()
    }

    /// The account's folders as a tree, built once for each folder list
    /// and kept until the list changes, so menus, dialogs, drops and
    /// sorting never walk the whole list for each folder.
    pub(crate) fn folder_tree(&self) -> std::rc::Rc<FolderTree> {
        use std::hash::{Hash, Hasher};
        let acc = self.current();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        // Cheap to check on every lookup: the list changes only by being
        // read again, grown, or renamed in `folders_changed`, which forgets
        // the tree.
        (&acc.id, &acc.provider, acc.folders.len(), acc.folders.as_ptr() as usize).hash(&mut h);
        let stamp = h.finish();
        if let Some((at, tree)) = &*self.folder_tree.borrow() {
            if *at == stamp {
                return tree.clone();
            }
        }
        let tree = std::rc::Rc::new(FolderTree::build(&acc.provider, &acc.folders));
        *self.folder_tree.borrow_mut() = Some((stamp, tree.clone()));
        tree
    }

    /// The folder a subfolder sits in: its name is the parent's and then
    /// the server's separator (Outlook " / ", IMAP's hierarchy delimiter,
    /// Proton's "/") and its own name.
    pub(crate) fn folder_parent(&self, id: &str) -> Option<String> {
        self.folder_tree().parent.get(id).cloned()
    }

    /// The folder's own name, without the folders it is in.
    pub(crate) fn folder_leaf(&self, id: &str) -> String {
        let acc = self.current();
        let Some(me) = acc.folders.iter().find(|f| f.0 == id) else { return String::new() };
        match self.folder_parent(id).and_then(|p| acc.folders.iter().find(|f| f.0 == p)) {
            Some(parent) => me.1[parent.1.len()..]
                .trim_start_matches(" / ")
                .trim_start_matches(['/', '.'])
                .to_owned(),
            None => me.1.clone(),
        }
    }

    /// Every folder under `id`, at any depth.
    pub(crate) fn folder_descendants(&self, id: &str) -> Vec<String> {
        let tree = self.folder_tree();
        let mut out = vec![];
        let mut queue = vec![id.to_owned()];
        while let Some(p) = queue.pop() {
            for child in tree.children.get(&p).into_iter().flatten() {
                out.push(child.clone());
                queue.push(child.clone());
            }
        }
        out
    }

    /// Whether `id` has any subfolder.
    pub(crate) fn has_subfolders(&self, id: &str) -> bool {
        self.folder_tree().children.get(id).is_some_and(|c| !c.is_empty())
    }

    /// Whether `id` sits in Deleted Items (Outlook deletes a folder there
    /// for good).
    fn in_trash(&self, id: &str) -> bool {
        let mut at = Some(id.to_owned());
        while let Some(f) = at {
            if self.current().folders.iter().any(|g| g.0 == f && g.2 == "trash") {
                return true;
            }
            at = self.folder_parent(&f);
        }
        false
    }

    /// Whether deleting moves the folder into Deleted Items, as Outlook
    /// does with Microsoft accounts; elsewhere it goes for good.
    pub(crate) fn delete_moves_to_trash(&self, id: &str) -> bool {
        let acc = self.current();
        // Outlook moves a deleted folder into Deleted Items; so does Bareed
        // on a plain IMAP server with a Trash folder.
        let imap_trash = acc.provider == "imap" && !acc.gmail && !acc.bridge && acc.folders.iter().any(|f| f.2 == "trash");
        (acc.provider == "outlook" || imap_trash) && !self.in_trash(id)
    }

    /// Whether deleting this account's folder leaves its mail in All Mail:
    /// Gmail labels and Proton folders and labels.
    fn delete_keeps_all_mail(&self) -> bool {
        let acc = self.current();
        acc.gmail || acc.bridge || matches!(acc.provider.as_str(), "proton" | "proton-native")
    }

    /// Applies the account's Sort A to Z choices to the pane's order: the
    /// subfolders of a sorted folder (or the account's own folders, for
    /// the account) take each other's places in alphabetical order, keeping
    /// each folder's entire descendant subtree attached to it.
    pub(crate) fn sort_sidebar(&self, folders: &mut [(String, String, String)]) {
        let Some(sorted) = self.folder_sort.get(&self.current().id) else { return };
        if sorted.is_empty() {
            return;
        }
        let tree = self.folder_tree();
        let acc = self.current();
        let own: std::collections::HashSet<&str> = acc.folders.iter().map(|a| a.0.as_str()).collect();
        let names: std::collections::HashMap<&str, &str> = acc.folders.iter().map(|a| (a.0.as_str(), a.1.as_str())).collect();
        let leaf_key = |id: &str| -> String {
            let Some(&full) = names.get(id) else { return String::new() };
            let leaf = match tree.parent.get(id).and_then(|p| names.get(p.as_str())) {
                Some(&parent) if full.len() >= parent.len() => full[parent.len()..]
                    .trim_start_matches(" / ")
                    .trim_start_matches(['/', '.']),
                _ => full,
            };
            leaf.to_lowercase()
        };
        fn collect_subtree(
            id: &str,
            tree: &FolderTree,
            pos: &std::collections::HashMap<String, usize>,
            seen: &mut std::collections::HashSet<usize>,
            out: &mut Vec<usize>,
        ) {
            let Some(&idx) = pos.get(id) else { return };
            if !seen.insert(idx) {
                return;
            }
            out.push(idx);
            if let Some(kids) = tree.children.get(id) {
                let mut kid_ids: Vec<(usize, &str)> = kids
                    .iter()
                    .filter_map(|k| pos.get(k).map(|&i| (i, k.as_str())))
                    .collect();
                kid_ids.sort_by_key(|&(i, _)| i);
                for (_, k) in kid_ids {
                    collect_subtree(k, tree, pos, seen, out);
                }
            }
        }
        for parent in sorted {
            let pos: std::collections::HashMap<String, usize> =
                folders.iter().enumerate().map(|(i, f)| (f.0.clone(), i)).collect();
            let mut groups: Vec<(String, Vec<usize>)> = vec![];
            let mut seen = std::collections::HashSet::new();
            for f in folders.iter() {
                let up = tree.parent.get(&f.0).map(String::as_str).unwrap_or("");
                if up == parent.as_str()
                    && !f.0.starts_with('@')
                    && (!parent.is_empty() || f.2.is_empty())
                    && own.contains(f.0.as_str())
                {
                    let mut group = vec![];
                    collect_subtree(&f.0, &tree, &pos, &mut seen, &mut group);
                    if !group.is_empty() {
                        groups.push((f.0.clone(), group));
                    }
                }
            }
            if groups.is_empty() {
                continue;
            }
            let first = groups.iter().flat_map(|(_, g)| g.iter().copied()).min().unwrap_or(0);
            let in_groups: std::collections::HashSet<usize> =
                groups.iter().flat_map(|(_, g)| g.iter().copied()).collect();
            groups.sort_by_cached_key(|(id, _)| leaf_key(id));
            let mut rebuilt = Vec::with_capacity(folders.len());
            for (i, f) in folders.iter().enumerate() {
                if i < first && !in_groups.contains(&i) {
                    rebuilt.push(f.clone());
                }
            }
            for (_, g) in groups {
                for i in g {
                    rebuilt.push(folders[i].clone());
                }
            }
            for (i, f) in folders.iter().enumerate() {
                if i >= first && !in_groups.contains(&i) {
                    rebuilt.push(f.clone());
                }
            }
            folders.clone_from_slice(&rebuilt);
        }
    }

    fn favorite_flag(&self, id: &str) -> bool {
        let folders = self.sidebar();
        self.favorite_ids(&folders).iter().any(|f| f == id)
    }

    /// The folder a menu target names: `folder:N` (the Folders list),
    /// `favorite:N` (Favorites) or `account`.
    pub(crate) fn folder_target(&self, target: &str) -> Option<String> {
        if target == "account" {
            return Some(String::new());
        }
        let (kind, index) = target.split_once(':')?;
        let index: usize = index.parse().ok()?;
        let folders = self.sidebar();
        match kind {
            "folder" => folders.get(index).map(|f| f.0.clone()),
            "favorite" => self.favorites_sidebar(&folders).get(index).map(|f| f.0.clone()),
            _ => None,
        }
    }

    /// The menu of a folder of the pane, or of the account (`account`).
    pub fn folder_context(&mut self, target: &str) -> Vec<FolderAction> {
        self.folder_menu = None;
        self.menu_mailbox = None;
        if !self.connected() || self.section == "Settings" {
            return vec![];
        }
        if target == "account" || target.starts_with("mailbox:") {
            let index = if target == "account" {
                self.account
            } else if let Ok(i) = target["mailbox:".len()..].parse::<usize>() {
                i
            } else {
                return vec![];
            };
            let Some(acc) = self.accounts.get(index) else {
                return vec![];
            };
            self.menu_mailbox = Some(acc.id.clone());
            self.folder_menu = Some(String::new());
            return self.account_menu(&acc.id);
        }
        if let Some(menu) = self.saved_search_menu(target) {
            return menu;
        }
        // Another account's favorite: capture stable `(account_id, folder_id)`
        // rather than a mutable display index so refreshing Favorites before
        // executing Remove from Favorites never deletes a different pin.
        if let Some(i) = target.strip_prefix("favorite:").and_then(|i| i.parse::<usize>().ok()) {
            let own = self.favorites_sidebar(&self.sidebar()).len();
            if let Some((j, f)) = i.checked_sub(own).and_then(|k| self.foreign_favorites().get(k).cloned()) {
                if let Some(acc) = self.accounts.get(j) {
                    self.folder_menu = Some(format!("{FOREIGN}{}\0{}", acc.id, f.0));
                    return vec![item(REMOVE_FAVORITE, None)];
                }
            }
        }
        let Some(id) = self.folder_target(target) else { return vec![] };
        let menu = if id.is_empty() {
            self.account_menu(&self.current().id)
        } else {
            self.folder_menu_items(&id, target.starts_with("favorite:"))
        };
        if !menu.is_empty() {
            self.folder_menu = Some(id);
        }
        menu
    }

    fn account_menu(&self, account: &str) -> Vec<FolderAction> {
        let sorted = self
            .folder_sort
            .get(account)
            .is_some_and(|s| s.iter().any(|p| p.is_empty()));
        let mut sort = item(SORT_ALL, None);
        sort.checkable = true;
        sort.checked = sorted;
        let mut settings = item(ACCOUNT_SETTINGS, None);
        settings.divider = true;
        vec![
            item("Sync now", None),
            item(NEW_FOLDER, None),
            sort,
            item(MARK_READ, None),
            settings,
            item("Remove account", None),
        ]
    }

    fn folder_menu_items(&self, id: &str, in_favorites: bool) -> Vec<FolderAction> {
        let acc = self.current();
        let provider = acc.provider.as_str();
        let Some(f) = self.pane_folders().into_iter().find(|f| f.id == id) else { return vec![] };
        let view = f.view;
        let special = special(&f, provider);
        let label = f.role == "label";
        let native = provider == "proton-native";
        let view_reason = || Some(crate::i18n::tr("This is a view, not a folder of its own.").to_owned());

        let shared = crate::store::mailboxes::owner(id).map(|_| crate::i18n::tr(SHARED_FOLDER).to_owned());

        let create = if view {
            view_reason()
        } else if label {
            Some(crate::i18n::tr("Proton labels can't have subfolders.").to_owned())
        } else if special && acc.gmail {
            Some(crate::i18n::tr("Gmail can't nest labels under its system labels.").to_owned())
        } else if special && (acc.bridge || matches!(provider, "proton" | "proton-native")) {
            Some(crate::i18n::tr("Proton Mail keeps subfolders under your own folders only.").to_owned())
        } else {
            None
        };
        let fixed = if view { view_reason() } else if special { Some(crate::i18n::tr("Outlook keeps this special folder in place.").to_owned()) } else { None };
        let rename = fixed.clone();
        let delete = fixed.clone();
        let movable = fixed.clone().or_else(|| label.then(|| crate::i18n::tr("Proton labels can't move into folders.").to_owned()));
        let copy = if view {
            view_reason()
        } else if native {
            Some(crate::i18n::tr("Proton Mail can't copy folders.").to_owned())
        } else {
            None
        };
        let label_reason = || Some(crate::i18n::tr("This is a label, not a folder of its own.").to_owned());
        let empty = if view {
            view_reason()
        } else if label {
            label_reason()
        } else if native && !matches!(id, "3" | "4") {
            Some(crate::i18n::tr("Proton Mail empties only Trash and Spam.").to_owned())
        } else {
            None
        };
        let mark = if view {
            view_reason()
        } else if label {
            label_reason()
        } else {
            None
        };
        let cleanup = if view {
            view_reason()
        } else if label {
            label_reason()
        } else if f.role == "trash" {
            Some(crate::i18n::tr("Deleted Items is not cleaned up.").to_owned())
        } else {
            None
        };
        let has_children = self.has_subfolders(id);
        let sort_reason = if has_children { None } else { Some(crate::i18n::tr("This folder has no subfolders.").to_owned()) };

        let mut items = vec![
            item(NEW_SUBFOLDER, shared.clone().or(create)),
            item(RENAME, shared.clone().or(rename)),
            item(DELETE, shared.clone().or(delete)),
            item(EMPTY, shared.clone().or(empty)),
            item(MARK_READ, mark),
            item(CLEANUP, shared.clone().or(cleanup)),
            item(MOVE, shared.clone().or(movable)),
            item(COPY, shared.clone().or(copy)),
        ];
        items[3].divider = true;
        items[6].divider = true;
        let fav = self.favorite_flag(id);
        let mut favorite = item(if fav { REMOVE_FAVORITE } else { ADD_FAVORITE }, None);
        favorite.divider = true;
        items.push(favorite);
        if in_favorites {
            let folders = self.sidebar();
            let favs = self.favorites_sidebar(&folders);
            let at = favs.iter().position(|g| g.0 == id).unwrap_or(0);
            items.push(item(FAVORITE_UP, (at == 0).then(|| crate::i18n::tr("This folder is first in Favorites.").to_owned())));
            items.push(item(
                FAVORITE_DOWN,
                (at + 1 >= favs.len()).then(|| crate::i18n::tr("This folder is last in Favorites.").to_owned()),
            ));
        }
        let mut sort = item(SORT, sort_reason);
        sort.checkable = true;
        sort.checked = self.folder_sort.get(&acc.id).is_some_and(|s| s.iter().any(|p| p == id));
        items.push(sort);
        if f.role == "trash" {
            let mut recover = item(
                RECOVER,
                shared.or_else(|| (provider != "outlook").then(|| crate::i18n::tr("Recovering deleted items needs a Microsoft account.").to_owned())),
            );
            recover.divider = true;
            items.push(recover);
        }
        let mut properties = item(PROPERTIES, if view { view_reason() } else { None });
        properties.divider = true;
        items.push(properties);
        items
    }

    /// Takes a command of the menu last built by [`Self::folder_context`].
    pub fn folder_command(&mut self, action: &str, ui: &Desktop) -> Result<FolderOutcome> {
        let Some(id) = self.folder_menu.take() else { return Ok(FolderOutcome::default()) };
        if let Some(account) = self.menu_mailbox.take() {
            let Some(i) = self.accounts.iter().position(|a| a.id == account) else {
                return Err(crate::i18n::tr("Account not found").into());
            };
            if action == "Remove account" {
                let job = self.account_setting(action, i, ui)?;
                return Ok(FolderOutcome {
                    job,
                    ..Default::default()
                });
            }
            if action == "Sync now" {
                return Ok(FolderOutcome {
                    job: Some(json!({"op":"sync","account":account})),
                    ..Default::default()
                });
            }
            if i != self.account {
                self.switch_account_from(i, "menu", ui)?;
            }
        }
        if let Some(done) = self.saved_search_command(&id, action, ui) {
            return done;
        }
        if let Some(rest) = id.strip_prefix(FOREIGN) {
            let mut out = FolderOutcome::default();
            if action == REMOVE_FAVORITE {
                if let Some((account_id, folder_id)) = rest.split_once('\0') {
                    out.save = self
                        .remove_foreign_favorite(account_id, folder_id, ui)?
                        .and_then(|pair| serde_json::to_string(&pair).ok())
                        .map(|p| format!("favorite-folders:{p}"));
                }
            }
            return Ok(out);
        }
        let menu = if id.is_empty() {
            self.account_menu(&self.current().id)
        } else {
            self.folder_menu_items(&id, true)
        };
        let Some(entry) = menu.iter().find(|m| m.id == action) else {
            tracing::debug!("Ignoring stale folder menu");
            return Ok(FolderOutcome::default());
        };
        if !entry.enabled {
            return Err(entry.tip.to_string().into());
        }
        let mut out = FolderOutcome::default();
        let acc = self.current().clone();
        match action {
            NEW_FOLDER => {
                out.job = self.command("New folder", ui)?;
            }
            SORT_ALL | SORT => {
                let key = if action == SORT_ALL { String::new() } else { id.clone() };
                let list = self.folder_sort.entry(acc.id.clone()).or_default();
                if let Some(at) = list.iter().position(|p| *p == key) {
                    list.remove(at);
                } else {
                    list.push(key);
                }
                let list = list.clone();
                self.refresh(ui)?;
                out.save = serde_json::to_string(&(acc.id, list)).ok().map(|p| format!("folder-sort:{p}"));
            }
            MARK_READ if id.is_empty() => {
                self.dialog(ui, MARK_READ, vec![], None, &["Cancel", MARK_READ]);
                self.settings_account = acc.id.clone();
                ui.set_form_message(
                    crate::i18n::tr1(
                        "Mark all messages in {} as read, except junk and trash?",
                        &acc.mailbox_name(),
                    )
                    .into(),
                );
            }
            MARK_READ => {
                out.job = Some(json!({"op":"mark-folder-read","body":{"folders":[id]}}));
            }
            ACCOUNT_SETTINGS => {
                self.navigate("Settings", ui)?;
                ui.set_manage_mailboxes(true);
            }
            NEW_SUBFOLDER => {
                self.dialog(ui, NEW_SUBFOLDER_FORM, vec![field("Name", String::new())], None, &["Cancel", "Create"]);
                self.folder_action = id;
            }
            RENAME => {
                let leaf = self.folder_leaf(&id);
                self.dialog(ui, RENAME_FORM, vec![field("Name", leaf)], None, &["Cancel", "Save"]);
                self.folder_action = id;
            }
            DELETE => {
                let name = crate::bidi::safe_identity(&self.folder_leaf(&id));
                let trash = self.delete_moves_to_trash(&id);
                self.dialog(ui, DELETE_FORM, vec![], None, &["Cancel", "Delete"]);
                ui.set_status(
                    if trash {
                        crate::i18n::tr1("Are you sure you want to delete \"{}\" and move all its contents into the Deleted Items folder?", &name)
                    } else if self.delete_keeps_all_mail() {
                        crate::i18n::tr1("Delete \"{}\"? Its messages are not deleted: they stay in All Mail.", &name)
                    } else {
                        crate::i18n::tr1("Are you sure you want to permanently delete \"{}\" and all its contents? This cannot be undone.", &name)
                    }
                    .into(),
                );
                self.folder_action = id;
            }
            EMPTY => {
                let native = acc.provider == "proton-native";
                let purge = if native {
                    matches!(id.as_str(), "3" | "4")
                } else {
                    acc.folders.iter().any(|f| f.0 == id && matches!(f.2.as_str(), "trash" | "junk" | "spam"))
                };
                self.dialog(ui, "Empty folder", vec![], None, &["Cancel", if purge { "Permanently delete" } else { "Move to Trash" }]);
                self.draft_base = json!({"op":if native {"proton-purge"} else {"ribbon-delete"},"id":"",
                    "body":{"folder":id,"empty":true,"purge":purge}});
                ui.set_status(match (purge, native) {
                    (true, true) => crate::i18n::tr("Permanently delete every message in this Proton Mail folder?"),
                    (true, false) => crate::i18n::tr("Permanently delete all messages cached in this folder? This cannot be undone."),
                    _ => crate::i18n::tr("Move every message cached in this folder to Trash?"),
                }.into());
            }
            MOVE | COPY => {
                let pairs = self.folder_destinations(&id, action == MOVE);
                let form = if action == MOVE { MOVE_FORM } else { COPY_FORM };
                self.dialog(ui, form, vec![choose_mapped("Folder", &pairs)], None, &["Cancel", if action == MOVE { "Move" } else { "Copy" }]);
                self.folder_action = id;
            }
            ADD_FAVORITE | REMOVE_FAVORITE => {
                let folders = self.sidebar();
                let mut ids = self.favorite_ids(&folders);
                if action == ADD_FAVORITE {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                } else {
                    ids.retain(|f| *f != id);
                }
                out.save = self.save_favorites(ids, ui)?;
            }
            FAVORITE_UP | FAVORITE_DOWN => {
                let folders = self.sidebar();
                let shown: Vec<String> = self.favorites_sidebar(&folders).into_iter().map(|f| f.0).collect();
                let at = shown.iter().position(|f| *f == id).unwrap_or(0);
                let to = if action == FAVORITE_UP { at.saturating_sub(1) } else { (at + 1).min(shown.len() - 1) };
                out.save = self.reorder_favorite(&id, to, ui)?;
            }
            // The items to pick from come first; see `recover_choices`.
            RECOVER => {
                out.job = Some(json!({"op":"recover-list"}));
            }
            PROPERTIES => {
                out.job = Some(json!({"op":"folder-properties","body":{"folder":id}}));
            }
            // What would go is shown first; see `cleanup_choices`.
            CLEANUP => {
                out.job = Some(json!({"op":"cleanup-preview","body":{"folder":id}}));
            }
            _ => {}
        }
        Ok(out)
    }

    /// The folders a folder can go into: the top of the mailbox first,
    /// then every mail folder that can hold subfolders, excluding itself,
    /// the folders under it, labels, views, and system folders on providers
    /// that disallow nesting under them (Gmail and Proton).
    fn folder_destinations(&self, id: &str, moving: bool) -> Vec<(String, String)> {
        let acc = self.current();
        let below: std::collections::HashSet<String> = self.folder_descendants(id).into_iter().collect();
        let parent = self.folder_parent(id).unwrap_or_default();
        let no_system_children = acc.gmail || acc.bridge || matches!(acc.provider.as_str(), "proton" | "proton-native");
        let mut pairs = vec![];
        if !moving || !parent.is_empty() {
            pairs.push((String::new(), crate::i18n::tr1("Top of {}", &crate::bidi::safe_address(&acc.email)).to_owned()));
        }
        for f in &acc.folders {
            if f.0 == id
                || below.contains(&f.0)
                || f.3
                || matches!(f.2.as_str(), "label" | "all" | "starred" | "search")
                || (no_system_children && is_special(&f.2, &f.1, &acc.provider))
                || (moving && f.0 == parent)
            {
                continue;
            }
            pairs.push((f.0.clone(), crate::i18n::format_folder_name(&f.0, &f.1, &f.2)));
        }
        pairs
    }

    fn save_favorites(&mut self, ids: Vec<String>, ui: &Desktop) -> Result<Option<String>> {
        let account = self.current().id.clone();
        self.favorite_folders.insert(account.clone(), ids.clone());
        self.refresh(ui)?;
        Ok(serde_json::to_string(&(account, ids)).ok().map(|p| format!("favorite-folders:{p}")))
    }

    /// Puts the favorite `id` at place `to` of Favorites; a folder not yet
    /// there is pinned at that place.
    pub(crate) fn reorder_favorite(&mut self, id: &str, to: usize, ui: &Desktop) -> Result<Option<String>> {
        let folders = self.sidebar();
        let mut shown: Vec<String> = self.favorites_sidebar(&folders).into_iter().map(|f| f.0).collect();
        shown.retain(|f| f != id);
        shown.insert(to.min(shown.len()), id.to_owned());
        // Pins whose folder isn't listed now stay, after the shown ones.
        let mut ids = shown.clone();
        for f in self.favorite_ids(&folders) {
            if !ids.contains(&f) {
                ids.push(f);
            }
        }
        self.save_favorites(ids, ui)
    }

    /// Takes a dialog a folder command opened. `None`: not one of them.
    pub(crate) fn submit_folder_form(&mut self, action: &str, ui: &Desktop) -> Result<Option<Option<Value>>> {
        let form = ui.get_form().to_string();
        let id = self.folder_action.clone();
        let job = match form.as_str() {
            NEW_SUBFOLDER_FORM if action == "Create" => {
                let name = self.form_value(0).trim().to_owned();
                if name.is_empty() {
                    return Err(crate::i18n::tr("Name the folder.").into());
                }
                json!({"op":"folder","body":{"name":name,"parent":id,"undo":{}}})
            }
            RENAME_FORM if action == "Save" => {
                let name = self.form_value(0).trim().to_owned();
                if name.is_empty() {
                    return Err(crate::i18n::tr("Name the folder.").into());
                }
                if name == self.folder_leaf(&id) {
                    self.close_form(ui);
                    return Ok(Some(None));
                }
                json!({"op":"folder-rename","body":{"id":id,"name":name,"undo":{"name":self.folder_leaf(&id)}}})
            }
            DELETE_FORM if action == "Delete" => {
                let permanent = !self.delete_moves_to_trash(&id);
                let parent = self.folder_parent(&id).unwrap_or_default();
                json!({"op":"folder-delete","body":{"id":id,"permanent":permanent,"undo":{"parent":parent}}})
            }
            MOVE_FORM | COPY_FORM if matches!(action, "Move" | "Copy") => {
                let picked = self.form_value(0);
                let allowed = self.folder_destinations(&id, form == MOVE_FORM);
                if !allowed.iter().any(|(k, _)| *k == picked) {
                    return Err(crate::i18n::tr("Choose an available folder.").into());
                }
                let op = if form == MOVE_FORM { "folder-move" } else { "folder-copy" };
                let mut job = json!({"op":op,"body":{"id":id,"parent":picked}});
                if form == MOVE_FORM {
                    job["body"]["undo"] = json!({"parent":self.folder_parent(&id).unwrap_or_default()});
                }
                job
            }
            RECOVER_FORM if action == "Restore" => {
                let ids: Vec<&String> =
                    self.recover_ids.iter().enumerate().filter(|(i, _)| self.form_value(*i) == "restore").map(|(_, id)| id).collect();
                if ids.is_empty() {
                    return Err(crate::i18n::tr("Pick at least one item to restore.").into());
                }
                json!({"op":"recover-deleted","body":{"ids":ids}})
            }
            CLEANUP_FORM if action == "Move to Deleted Items" => {
                let ids: Vec<&String> =
                    self.recover_ids.iter().enumerate().filter(|(i, _)| self.form_value(*i) == "move").map(|(_, id)| id).collect();
                if ids.is_empty() {
                    return Err(crate::i18n::tr("Pick at least one message to move.").into());
                }
                json!({"op":"cleanup-folder","body":{"folder":id,"ids":ids}})
            }
            NEW_SUBFOLDER_FORM | RENAME_FORM | DELETE_FORM | MOVE_FORM | COPY_FORM | RECOVER_FORM | CLEANUP_FORM => {
                return Err(crate::i18n::tr("Confirm the action first.").into());
            }
            _ => return Ok(None),
        };
        Ok(Some(Some(job)))
    }

    /// Lists what Recover deleted items found, newest first, each to restore
    /// or not, as Outlook's Recover Deleted Items window does.
    pub fn recover_choices(&mut self, v: &Value, ui: &Desktop) {
        let pairs = [
            ("restore".to_owned(), crate::i18n::tr("Restore").to_owned()),
            ("keep".to_owned(), crate::i18n::tr("Don't restore").to_owned()),
        ];
        self.pick_items(v, ui, RECOVER_FORM, &pairs, &["Cancel", "Restore"]);
    }

    /// Shows what Clean up folder would move to Deleted Items, each to move
    /// or keep. Nothing moves until the user confirms.
    pub fn cleanup_choices(&mut self, v: &Value, ui: &Desktop) {
        let pairs = [
            ("move".to_owned(), crate::i18n::tr("Move to Deleted Items").to_owned()),
            ("keep".to_owned(), crate::i18n::tr("Keep").to_owned()),
        ];
        self.folder_action = val(v, "/folder");
        self.pick_items(v, ui, CLEANUP_FORM, &pairs, &["Cancel", "Move to Deleted Items"]);
    }

    /// A dialog of messages, one choice each, for Recover and Clean up.
    fn pick_items(&mut self, v: &Value, ui: &Desktop, form: &str, pairs: &[(String, String)], buttons: &[&str]) {
        let items: Vec<&Value> = v["items"].as_array().into_iter().flatten().take(RECOVER_SHOWN).collect();
        if items.is_empty() {
            return;
        }
        let fields = items
            .iter()
            .map(|m| {
                let subject = val(m, "/subject");
                let subject = if subject.trim().is_empty() { crate::i18n::tr("(No subject)").to_owned() } else { subject };
                let from = Some(val(m, "/from")).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| val(m, "/address"));
                let day = val(m, "/received").chars().take(10).collect::<String>();
                let label = crate::i18n::tr_fmt(
                    "{} · {}",
                    &[&crate::i18n::tr_fmt("{} · {}", &[&crate::bidi::safe_identity(&subject), &crate::bidi::safe_identity(&from)]), &day],
                );
                let mut f = choose_mapped(form, pairs);
                f.label = label.into();
                f
            })
            .collect();
        self.recover_ids = items.iter().map(|m| val(m, "/id")).collect();
        self.dialog(ui, form, fields, None, buttons);
    }

    /// Follows the folders through a finished folder command: Favorites, the
    /// sorted folders and the folder shown keep a renamed or moved folder,
    /// and a deleted folder that was shown gives way to the Inbox.
    pub fn folders_changed(&mut self, account: &str, v: &Value) {
        let renamed = |id: &mut String| {
            if let Some(new) = v["renamed"][id.as_str()].as_str() {
                *id = new.to_owned();
            }
        };
        for list in [self.favorite_folders.get_mut(account), self.folder_sort.get_mut(account)].into_iter().flatten() {
            list.iter_mut().for_each(renamed);
        }
        self.move_folder_sorts(account, &v["renamed"]);
        let Some(acc) = self.accounts.iter_mut().find(|a| a.id == account) else { return };
        *self.folder_tree.borrow_mut() = None;
        // Until the accounts are read again, so no refresh drops the new names.
        for f in &mut acc.folders {
            if v["renamed"][f.0.as_str()].is_string() {
                renamed(&mut f.0);
                f.1 = f.0.clone();
            }
        }
        if self.current().id != account || self.folder.starts_with('@') || self.folder.is_empty() {
            return;
        }
        renamed(&mut self.folder);
        if !v["folders"].as_array().into_iter().flatten().any(|f| f["id"] == self.folder.as_str()) {
            self.folder = self.home_inbox().unwrap_or_default();
        }
    }

    /// The keys of the pane: F2 renames, Delete deletes the folder.
    pub fn folder_key(&mut self, target: &str, key: &str, ui: &Desktop) -> Result<FolderOutcome> {
        let action = match key {
            "F2" => RENAME,
            "Delete" => DELETE,
            _ => return Ok(FolderOutcome::default()),
        };
        if self.folder_context(target).is_empty() {
            return Ok(FolderOutcome::default());
        }
        self.folder_command(action, ui)
    }

    /// A folder dragged in the pane and dropped: onto a folder it moves
    /// under that folder, onto the account to the top, onto Favorites (or
    /// a favorite) it is pinned there.
    pub fn drop_folder(&mut self, from: &str, onto: &str, ui: &Desktop) -> Result<FolderOutcome> {
        let mut out = FolderOutcome::default();
        let Some(id) = self.folder_target(from).filter(|f| !f.is_empty()) else { return Ok(out) };
        if onto == "favorites" || onto.starts_with("favorite:") {
            let folders = self.sidebar();
            let shown = self.favorites_sidebar(&folders);
            let to = onto
                .strip_prefix("favorite:")
                .and_then(|i| i.parse::<usize>().ok())
                .unwrap_or(shown.len());
            out.save = self.reorder_favorite(&id, to, ui)?;
            return Ok(out);
        }
        if from.starts_with("favorite:") {
            return Ok(out);
        }
        let Some(dest) = self.folder_target(onto) else { return Ok(out) };
        if dest == id || self.folder_parent(&id).unwrap_or_default() == dest {
            return Ok(out);
        }
        if self.folder_descendants(&id).contains(&dest) {
            return Err(crate::i18n::tr("A folder can't go inside itself.").into());
        }
        let menu = self.folder_menu_items(&id, false);
        if let Some(m) = menu.iter().find(|m| m.id == MOVE && !m.enabled) {
            return Err(m.tip.to_string().into());
        }
        if !dest.is_empty() && !self.folder_destinations(&id, true).iter().any(|(k, _)| *k == dest) {
            return Err(crate::i18n::tr("Choose an available folder.").into());
        }
        let parent = self.folder_parent(&id).unwrap_or_default();
        out.job = Some(json!({"op":"folder-move","body":{"id":id,"parent":dest,"undo":{"parent":parent}}}));
        Ok(out)
    }
}
