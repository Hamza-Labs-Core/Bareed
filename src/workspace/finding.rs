//! Filters of the message list as fields and chips, related mail, and the
//! suggestions under the search box. All of them edit the one query text.
use super::*;
use crate::search;
use crate::{FilterChip, SearchHint};

/// The searches kept for each mailbox.
const RECENTS: usize = 12;
/// The rows of each kind under the search box.
const SHOWN: usize = 5;
pub const FROM_SENDER: &str = "Find from sender";
pub const RELATED: &str = "Find related";

/// A row under the search box.
#[derive(Clone, Debug, PartialEq)]
pub enum Hint {
    Recent(String),
    Person { name: String, address: String },
    /// A filter being typed, such as `from:`.
    Filter(String),
    Keyword(String),
    Forget,
}

/// A chip stands on its own among the others. `search::chips` has already taken
/// the marks out of what was typed; the ones around a day are its own and stay.
fn chip_text(text: &str) -> String {
    format!("{}{text}{}", crate::bidi::FSI, crate::bidi::PDI)
}

impl Workspace {
    /// The mailbox's folders by the name a search calls them: the name shown,
    /// or the full path when two folders have the same one.
    fn search_folders(&self) -> Vec<(String, String)> {
        let named: Vec<(String, String)> = self
            .current()
            .folders
            .iter()
            .filter(|f| !f.0.starts_with('@') && f.2 != "label")
            .map(|f| (f.0.clone(), crate::i18n::format_folder_name(&f.0, &f.1, &f.2)))
            .collect();
        named
            .iter()
            .map(|(id, name)| {
                let twice = named.iter().filter(|(_, other)| other == name).count() > 1;
                (id.clone(), if twice { id.clone() } else { name.clone() })
            })
            .collect()
    }

    /// Shows what the query asks for as fields and chips.
    pub(super) fn show_filters(&self, query: &str, ui: &Desktop) {
        self.show_saved_searches(ui);
        crate::pictures::mail::seek(ui, &self.sought(ui).text);
        let chips: Vec<FilterChip> = if self.section == "Mail" {
            search::chips(query)
                .into_iter()
                .map(|(at, text)| FilterChip { at: at as i32, text: chip_text(&text).into() })
                .collect()
        } else {
            vec![]
        };
        if !ui.get_filter_chips().iter().eq(chips.iter().cloned()) {
            ui.set_filter_chips(model(chips));
        }
        ui.set_filter_from(search::field(query, "from").into());
        ui.set_filter_to(search::field(query, "to").into());
        ui.set_filter_subject(search::field(query, "subject").into());
        ui.set_filter_first_day(search::field(query, "after").into());
        ui.set_filter_last_day(search::last_day(query).into());
        ui.set_filter_mentioned(search::asks(query, "is", "mentioned"));
        ui.set_filter_important(search::asks(query, "is", "important"));
        ui.set_filter_to_me(search::asks(query, "to", search::ME));

        let folders = self.search_folders();
        let wanted = search::field(query, "folder");
        let at = search::folder_named(&self.current().folders, &wanted)
            .and_then(|id| folders.iter().position(|f| f.0 == id))
            .map_or(0, |i| i + 1);
        let names: Vec<SharedString> = std::iter::once(crate::i18n::tr("Any folder").into())
            .chain(folders.iter().map(|f| SharedString::from(&f.1)))
            .collect();
        if !ui.get_filter_folders().iter().eq(names.iter().cloned()) {
            ui.set_filter_folders(model(names));
        }
        ui.set_filter_folder(at as i32);

        let wanted = search::normalize_category(&search::field(query, "category"));
        let categories = &self.current().categories;
        let at = categories
            .iter()
            .position(|c| !wanted.is_empty() && search::normalize_category(&c.name) == wanted)
            .map_or(0, |i| i + 1);
        let names: Vec<SharedString> = std::iter::once(crate::i18n::tr("Any category").into())
            .chain(categories.iter().map(|c| SharedString::from(&c.name)))
            .collect();
        if !ui.get_filter_categories().iter().eq(names.iter().cloned()) {
            ui.set_filter_categories(model(names));
        }
        ui.set_filter_category(at as i32);
    }

    /// What to mark in the results and the open message.
    pub(super) fn sought(&self, ui: &Desktop) -> search::marks::Words {
        if self.section == "Mail" { search::marks::words(&ui.get_search()) } else { Default::default() }
    }

    /// A choice in the filter panel or a chip taken away.
    pub fn filter_choice(&mut self, choice: &str, ui: &Desktop) -> Result<()> {
        let query = ui.get_search();
        let nth = |rest: &str| rest.parse::<usize>().unwrap_or(0).checked_sub(1);
        let next = if let Some(address) = choice.strip_prefix("Person:") {
            search::set_field("", "participants", address)
        } else if search::SCOPES.contains(&choice) {
            ui.set_search_scope(choice.into());
            // One of them is chosen instead of a folder by name.
            search::set_field(&query, "folder", "")
        } else if choice == "To me" {
            let me = if ui.get_filter_to_me() { "" } else { search::ME };
            search::set_field(&query, "to", me)
        } else if let Some(rest) = choice.strip_prefix("Folder:") {
            let folders = self.search_folders();
            search::set_field(&query, "folder", nth(rest).and_then(|i| folders.get(i)).map_or("", |f| &f.1))
        } else if let Some(rest) = choice.strip_prefix("Category:") {
            let name = nth(rest).and_then(|i| self.current().categories.get(i)).map_or("", |c| &c.name);
            search::set_field(&query, "category", name)
        } else {
            search::apply(&query, choice, Local::now().date_naive())
        };
        // Choices can contain addresses and private search text.
        tracing::debug!(cleared = next.is_empty(), "Mail filters changed");
        ui.set_search(next.into());
        self.hide_hints(ui);
        self.search(ui)
    }

    /// Finds the other mail of a row's sender, or of its conversation, in every folder.
    pub(super) fn find_related(&mut self, i: usize, action: &str, ui: &Desktop) -> Result<()> {
        let Some(row) = self.entries.get(i) else { return Ok(()) };
        self.find_related_message(&row.id.clone(), &row.address.clone(), action, ui)
    }

    pub(super) fn find_related_message(&mut self, id: &str, address: &str, action: &str, ui: &Desktop) -> Result<()> {
        let (key, value) = if action == FROM_SENDER {
            ("from", address.trim().to_owned())
        } else {
            use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
            let anchor = serde_json::to_vec(&(&self.current().id, id))?;
            ("conversation", URL_SAFE_NO_PAD.encode(anchor))
        };
        if value.is_empty() {
            return Ok(());
        }
        ui.set_search_scope("All folders".into());
        ui.set_search(search::set_field("", key, &value).into());
        self.remember_search(ui);
        self.search(ui)
    }

    /// Keeps the search for later, once it was used.
    pub fn remember_search(&mut self, ui: &Desktop) {
        let query = ui.get_search().trim().to_owned();
        if self.section != "Mail" || !self.connected() || query.is_empty() || search::parse(&query).is_err() {
            return;
        }
        let account = self.current().id.clone();
        let list = self.recent_searches.entry(account.clone()).or_default();
        if list.first() == Some(&query) {
            return;
        }
        list.retain(|q| *q != query);
        list.insert(0, query);
        list.truncate(RECENTS);
        self.save_recents(&account);
    }

    fn save_recents(&mut self, account: &str) {
        let list = self.recent_searches.get(account).cloned().unwrap_or_default();
        // In order, so nothing cleared in one mailbox is lost to a search in another.
        self.recents_save.extend(serde_json::to_string(&(account, list)).ok().map(|s| format!("recent-searches:{s}")));
    }

    /// Shows earlier searches and filters that fit the text typed. Returns
    /// the text to look people up by, if any.
    pub fn show_hints(&mut self, ui: &Desktop) -> Option<String> {
        self.hints.clear();
        let query = ui.get_search();
        if self.section != "Mail" || !self.connected() {
            self.draw_hints(ui);
            return None;
        }
        let typed = search::normalize(query.trim());
        if let Some(list) = self.recent_searches.get(&self.current().id) {
            self.hints.extend(
                list.iter()
                    .filter(|q| search::normalize(q).contains(&typed) && search::normalize(q) != typed)
                    .take(SHOWN)
                    .map(|q| Hint::Recent(q.clone())),
            );
            if typed.is_empty() && !self.hints.is_empty() {
                self.hints.push(Hint::Forget);
            }
        }
        let (key, word) = search::typing(&query);
        if key.is_empty() && word.chars().count() >= 2 {
            if let Some(list) = self.recent_searches.get(&self.current().id) {
                let mut seen = std::collections::HashSet::new();
                let words = list
                    .iter()
                    .filter(|q| !self.hints.contains(&Hint::Recent((*q).clone())))
                    .flat_map(|q| search::keyword_hints(q, &word))
                    .filter(|w| seen.insert(search::normalize(w)))
                    .take(3)
                    .map(Hint::Keyword)
                    .collect::<Vec<_>>();
                self.hints.extend(words);
            }
            self.hints.extend(search::KEYS.iter().filter(|k| k.starts_with(&word)).map(|k| Hint::Filter(format!("{k}:"))));
        }
        self.draw_hints(ui);
        (matches!(key.as_str(), "" | "from" | "to" | "cc" | "bcc" | "participants") && word.chars().count() >= 2)
            .then_some(word)
    }

    /// The people found for `word`, unless something else was typed since.
    pub fn hint_people(&mut self, account: &str, word: &str, people: Vec<(String, String)>, ui: &Desktop) {
        if self.section != "Mail"
            || self.current().id != account
            || !ui.get_search_focused()
            || search::typing(&ui.get_search()).1 != word
        {
            return;
        }
        self.hints.retain(|h| !matches!(h, Hint::Person { .. }));
        self.hints.extend(people.into_iter().take(SHOWN).map(|(name, address)| Hint::Person { name, address }));
        self.draw_hints(ui);
    }

    pub fn hide_hints(&mut self, ui: &Desktop) {
        self.hints.clear();
        self.draw_hints(ui);
    }

    fn draw_hints(&self, ui: &Desktop) {
        if self.hints.is_empty() && ui.get_search_hints().row_count() == 0 {
            return;
        }
        let rows = self
            .hints
            .iter()
            .map(|h| {
                let (kind, text, detail) = match h {
                    Hint::Recent(q) => ("recent", crate::bidi::safe_identity(q), String::new()),
                    Hint::Person { name, address } => {
                        let address = crate::bidi::safe_address(address);
                        let name = crate::bidi::safe_identity(name);
                        if name.is_empty() || name == address { ("person", address, String::new()) } else { ("person", name, address) }
                    }
                    Hint::Keyword(word) => ("keyword", crate::bidi::safe_identity(word), crate::i18n::tr("Keyword").to_owned()),
                    Hint::Filter(key) => ("filter", key.clone(), String::new()),
                    Hint::Forget => ("forget", crate::i18n::tr("Clear recent searches").to_owned(), String::new()),
                };
                SearchHint { kind: kind.into(), text: text.into(), detail: detail.into() }
            })
            .collect();
        ui.set_search_hints(model(rows));
    }

    /// Takes a row under the search box.
    pub fn pick_hint(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        let query = ui.get_search();
        match self.hints.get(i).cloned() {
            Some(Hint::Keyword(word)) => ui.set_search(search::finish(&query, "", &word).into()),
            Some(Hint::Recent(q)) => {
                if !search::field(&q, "conversation").is_empty() {
                    ui.set_search_scope("All folders".into());
                }
                ui.set_search(q.into());
            }
            Some(Hint::Person { address, .. }) => {
                let key = search::typing(&query).0;
                let key = if key.is_empty() { "participants" } else { &key };
                ui.set_search(search::finish(&query, key, &address).into());
            }
            Some(Hint::Filter(key)) => {
                // Its value is typed next.
                ui.set_search(search::finish(&query, key.trim_end_matches(':'), "").into());
                self.show_hints(ui);
                return Ok(());
            }
            Some(Hint::Forget) => {
                let account = self.current().id.clone();
                self.recent_searches.remove(&account);
                self.save_recents(&account);
                self.hide_hints(ui);
                return Ok(());
            }
            None => return Ok(()),
        }
        self.remember_search(ui);
        self.hide_hints(ui);
        self.search(ui)
    }

    /// Forgets one earlier search.
    pub fn forget_hint(&mut self, i: usize, ui: &Desktop) {
        let Some(Hint::Recent(q)) = self.hints.get(i).cloned() else { return };
        let account = self.current().id.clone();
        if let Some(list) = self.recent_searches.get_mut(&account) {
            list.retain(|r| *r != q);
        }
        self.save_recents(&account);
        self.show_hints(ui);
    }
}
