//! Results found in other mailboxes, and the searches kept in the folder pane.
use super::folders::{FolderOutcome, RENAME};
use super::*;
use crate::store::SavedSearch;

const NAME_FORM: &str = "Save search";
const RENAME_FORM: &str = "Rename search";
const DELETE: &str = "Delete search";
/// What the folder menu is open for, when that is a saved search.
const MENU: &str = "\u{2}";
/// The searches every mailbox starts with. They cannot be renamed or deleted.
const PRESETS: &[(&str, &str)] = &[("Unread mail", "is:unread"), ("Large mail", "size:>5mb")];

/// Says beside the results why some may be missing.
pub(crate) fn show_missing(summary: crate::reader::search::Summary, ui: &Desktop) {
    let missing = summary.missing;
    ui.set_search_partial(summary.partial);
    let mut names = Vec::new();
    let mut addresses = Vec::new();
    for (name, address) in summary.people {
        let display = crate::bidi::safe_address(&address);
        let label = if name.is_empty() || name == address {
            display
        } else {
            crate::i18n::tr_fmt("{} · {}", &[&crate::bidi::safe_identity(&name), &display])
        };
        names.push(SharedString::from(label));
        addresses.push(SharedString::from(address));
    }
    ui.set_search_people(model(names));
    ui.set_search_addresses(model(addresses));
    ui.set_search_incomplete(missing.indexing);
    ui.set_search_sizes_unknown(missing.sizes);
    ui.set_search_files_unknown(missing.files);
    ui.set_search_files_unread(missing.reading);
    ui.set_search_files_unreadable(missing.unreadable);
    ui.set_search_files_unjudged(missing.unjudged);
}

impl Workspace {
    /// Notes where a search begins. Once it is cleared, goes back there if it
    /// led to another mailbox or folder; true when it did.
    pub(super) fn back_from_search(&mut self, ui: &Desktop) -> Result<bool> {
        if self.section != "Mail" {
            return Ok(false);
        }
        let here = (self.current().id.clone(), self.folder.clone());
        if !ui.get_search().trim().is_empty() {
            self.search_from.get_or_insert(here);
            return Ok(false);
        }
        let Some(from) = self.search_from.take().filter(|from| *from != here) else { return Ok(false) };
        let Some(at) = self.accounts.iter().position(|a| a.id == from.0) else { return Ok(false) };
        self.account = at;
        self.folder = from.1;
        self.navigate("Mail", ui)?;
        Ok(true)
    }

    /// Undo for a saved search deleted last, whichever mailbox is shown by
    /// now; false when there is none, and Undo is about the mail.
    pub(super) fn undo_deleted_search(&mut self, ui: &Desktop) -> bool {
        let Some((account, at, search)) = self.deleted_search.take() else { return false };
        let mut list = self.saved_searches.get(&account).cloned().unwrap_or_default();
        ui.set_show_undo(false);
        if list
            .iter()
            .any(|s| crate::search::normalize(&s.name) == crate::search::normalize(&search.name))
        {
            ui.set_status(crate::i18n::tr("There is already a saved search with this name.").into());
            return true;
        }
        let name = search.name.clone();
        list.insert(at.min(list.len()), search);
        self.keep_searches(&account, list);
        self.show_saved_searches(ui);
        ui.set_status(crate::i18n::tr1("The search \"{}\" is saved again.", &crate::bidi::safe_identity(&name)).into());
        true
    }

    /// The searches listed in the folder pane: the ready-made ones, then the
    /// mailbox's own.
    fn listed_searches(&self) -> Vec<SavedSearch> {
        let own = self.saved_searches.get(&self.current().id).cloned().unwrap_or_default();
        PRESETS
            .iter()
            .map(|(name, query)| SavedSearch {
                name: crate::i18n::tr_str(name),
                query: (*query).into(),
                scope: "All folders".into(),
                folder: String::new(),
            })
            .chain(own)
            .collect()
    }

    pub(super) fn show_saved_searches(&self, ui: &Desktop) {
        let listed = if self.connected() { self.listed_searches() } else { vec![] };
        let names: Vec<SharedString> = listed.iter().map(|s| crate::bidi::safe_identity(&s.name).into()).collect();
        if !ui.get_saved_searches().iter().eq(names.iter().cloned()) {
            ui.set_saved_searches(model(names));
        }
        let (query, scope) = (ui.get_search(), ui.get_search_scope());
        let shown = |s: &SavedSearch| {
            self.section == "Mail"
                && s.query == query.trim()
                && scope == s.scope
                && (s.folder.is_empty() || s.folder == self.folder)
        };
        ui.set_saved_search_at(listed.iter().position(shown).map_or(-1, |i| i as i32));
    }

    /// Runs a saved search.
    pub fn open_saved_search(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        let Some(saved) = self.listed_searches().into_iter().nth(i) else { return Ok(()) };
        let here = (self.section == "Mail").then(|| (self.current().id.clone(), self.folder.clone()));
        let from = self.search_from.clone().or(here);
        if !saved.folder.is_empty() {
            if !self.sidebar().iter().any(|f| f.0 == saved.folder) {
                return Err(crate::i18n::tr("The folder of this search is no longer there.").into());
            }
            self.folder = saved.folder;
        } else if matches!(self.folder.as_str(), "" | "@draft" | "@scheduled" | "@outbox") {
            self.folder = self.home_inbox().unwrap_or_default();
        }
        self.navigate("Mail", ui)?;
        self.search_from = from;
        ui.set_search_scope(saved.scope.into());
        ui.set_search(saved.query.into());
        self.hide_hints(ui);
        self.search(ui)
    }

    /// Asks for the name to save the search shown under.
    pub(super) fn ask_search_name(&mut self, ui: &Desktop) -> Result<()> {
        let query = ui.get_search();
        if self.section != "Mail" || !self.connected() || query.trim().is_empty() {
            return Ok(());
        }
        crate::search::parse(&query)?;
        let name: Vec<String> = crate::search::chips(&query).into_iter().map(|c| c.1).collect();
        let name: String = name.join(", ").chars().take(60).collect();
        self.dialog(ui, NAME_FORM, vec![field("Name", name)], None, &["Cancel", "Save"]);
        Ok(())
    }

    pub(super) fn submit_search_name(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let form = ui.get_form();
        let name: String = self.form_value(0).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
        if action != "Save" {
            return Ok(None);
        }
        if name.is_empty() {
            return Err(crate::i18n::tr("Name the search.").into());
        }
        let account = self.current().id.clone();
        let mut list = self.saved_searches.get(&account).cloned().unwrap_or_default();
        let taken = |s: &SavedSearch| crate::search::normalize(&s.name) == crate::search::normalize(&name);
        if form == RENAME_FORM {
            let Some(at) = list.iter().position(|s| s.name == self.saved_search_named) else {
                self.close_form(ui);
                return Ok(None);
            };
            if list.iter().enumerate().any(|(i, s)| i != at && taken(s)) {
                return Err(crate::i18n::tr("Another search has this name.").into());
            }
            list[at].name = name;
        } else {
            let scope = ui.get_search_scope().to_string();
            let folder = if matches!(crate::search::reach(&scope, &ui.get_search()), crate::search::Reach::Folder | crate::search::Reach::Below) {
                self.folder.clone()
            } else {
                String::new()
            };
            let search = SavedSearch { name: name.clone(), query: ui.get_search().trim().to_owned(), scope, folder };
            // Saved again under its name, a search is changed.
            match list.iter().position(taken) {
                Some(at) => list[at] = search,
                None => list.push(search),
            }
        }
        self.keep_searches(&account, list);
        self.close_form(ui);
        self.refresh(ui)?;
        Ok(None)
    }

    pub(super) fn names_a_search(form: &str) -> bool {
        matches!(form, NAME_FORM | RENAME_FORM)
    }

    fn keep_searches(&mut self, account: &str, list: Vec<SavedSearch>) {
        if let Ok(text) = serde_json::to_string(&(account, &list)) {
            self.searches_save.push(format!("saved-searches:{text}"));
        }
        self.saved_searches.insert(account.to_owned(), list);
    }

    /// The menu of a saved search in the folder pane; None for another target.
    pub(super) fn saved_search_menu(&mut self, target: &str) -> Option<Vec<FolderAction>> {
        let i = target.strip_prefix("saved:")?.parse::<usize>().ok()?;
        let Some(saved) = i.checked_sub(PRESETS.len()).and_then(|_| self.listed_searches().into_iter().nth(i)) else {
            return Some(vec![]);
        };
        self.folder_menu = Some(format!("{MENU}{}", saved.name));
        Some(
            [RENAME, DELETE]
                .iter()
                .map(|id| FolderAction {
                    id: (*id).into(),
                    text: crate::i18n::tr_str(id).into(),
                    enabled: true,
                    ..Default::default()
                })
                .collect(),
        )
    }

    /// Takes a command of [`Self::saved_search_menu`]; None when the menu
    /// taken was another one.
    pub(super) fn saved_search_command(&mut self, menu: &str, action: &str, ui: &Desktop) -> Option<Result<FolderOutcome>> {
        let name = menu.strip_prefix(MENU)?.to_owned();
        if action == RENAME {
            self.dialog(ui, RENAME_FORM, vec![field("Name", name.clone())], None, &["Cancel", "Save"]);
            self.saved_search_named = name;
        } else if action == DELETE || action == super::folders::DELETE {
            let account = self.current().id.clone();
            let mut list = self.saved_searches.get(&account).cloned().unwrap_or_default();
            if let Some(at) = list.iter().position(|s| s.name == name) {
                self.deleted_search = Some((account.clone(), at, list.remove(at)));
                ui.set_show_undo(true);
            }
            self.keep_searches(&account, list);
            self.show_saved_searches(ui);
            ui.set_status(crate::i18n::tr1("The search \"{}\" is no longer saved.", &crate::bidi::safe_identity(&name)).into());
        }
        Some(Ok(FolderOutcome::default()))
    }

    /// Whether the list is of every mailbox.
    pub(super) fn searches_everywhere(&self, ui: &Desktop) -> bool {
        self.section == "Mail"
            && !ui.get_search().trim().is_empty()
            && crate::search::reach(&ui.get_search_scope(), "") == crate::search::Reach::Everywhere
    }

    /// Whether row `i` is a result in another mailbox: it can be opened, and
    /// is in no selection and no other action until then.
    pub(super) fn elsewhere(&self, i: usize) -> bool {
        self.entries.get(i).is_some_and(|e| !e.mailbox.is_empty())
    }

    /// Lists or folds the messages of a conversation in another mailbox. It
    /// is not picked by that: nothing here can act on it yet.
    pub(super) fn open_elsewhere_group(&mut self, i: usize, ui: &Desktop) -> Result<bool> {
        let Some(tag) = self
            .entries
            .get(i)
            .filter(|e| !e.child && e.count > 1)
            .map(|e| e.group_key().to_owned())
        else {
            return Ok(false);
        };
        if self.expanded == tag {
            self.expanded.clear();
        } else {
            self.expanded = tag;
        }
        self.refresh(ui)?;
        Ok(true)
    }

    /// Opens a result in another mailbox: that mailbox is shown, with the same
    /// search, and then the message.
    pub(super) fn open_elsewhere(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        let Some(row) = self.entries.get(i).cloned() else { return Ok(()) };
        let Some(at) = self.accounts.iter().position(|a| a.id == row.mailbox) else {
            return Err(crate::i18n::tr("Account not found").into());
        };
        let id = crate::reader::search::message_id(&row.id).to_owned();
        self.view_version += 1;
        self.account = at;
        self.folder = self.home_inbox().unwrap_or_default();
        self.clear_extra_rows(ui);
        self.clear_detail(ui);
        self.focus.clear();
        self.focus_open = true;
        self.thread_open.clear();
        // Its conversation stays open, so that the row is there to be picked.
        // The results of a search stay grouped by mailbox and folder, and the
        // list of one inbox by conversation alone.
        self.expanded = if !row.child {
            String::new()
        } else if ui.get_search().trim().is_empty() {
            row.conversation.clone()
        } else {
            row.group_key().to_owned()
        };
        self.row_id = id.clone();
        self.row_child = row.child;
        self.open_intent = Some(OpenIntent::open(id));
        self.sync_category_ui(ui);
        // The list is read again as this mailbox's, and then opens the row.
        self.loading.detail_after_list();
        ui.set_picked(i as i32);
        self.refresh(ui)
    }

    /// The accent of the mailbox a row is in: its place among the mailboxes.
    pub(super) fn mailbox_at(&self, e: &Entry) -> i32 {
        if e.mailbox.is_empty() {
            return -1;
        }
        self.accounts.iter().position(|a| a.id == e.mailbox).map_or(-1, |i| i as i32)
    }
}
