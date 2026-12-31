//! "Search on server": looks for mail that is not on this computer yet, then
//! lists the same search again.
use super::*;
use crate::i18n::tr;
use crate::message_view::Cancellation;
use crate::provider::online::{self, Found, Unable};
use crate::search::Reach;
use std::cell::RefCell;

pub(super) const COMMAND: &str = "Search on server";

/// The search that runs now, and the view it was asked for.
struct Running {
    view: String,
    cancel: Cancellation,
}
thread_local! {
    static RUNNING: RefCell<Option<Running>> = const { RefCell::new(None) };
}

/// Ends the running search: its mail process stops, and it keeps no more mail.
fn stop() -> bool {
    let running = RUNNING.take();
    if let Some(running) = &running {
        running.cancel.cancel();
    }
    running.is_some()
}

impl Workspace {
    /// Runs in the background; the list stays usable meanwhile.
    pub(super) fn search_on_server(&mut self, ui: &Desktop) -> Result<()> {
        let query = ui.get_search().to_string();
        if self.section != "Mail" || query.trim().is_empty() {
            return Ok(());
        }
        let filter = crate::search::parse(&query)?;
        let ask = online::ask(&filter).ok_or(tr(
            "Type words, a sender or a date to search on the server.",
        ))?;
        let reach = crate::search::reach(&ui.get_search_scope(), &query);
        let store = crate::DB
            .with(|c| c.borrow().clone())
            .ok_or(tr("Account not found"))?;
        let mailboxes: Vec<(String, bool)> = self
            .accounts
            .iter()
            .filter(|a| reach == Reach::Everywhere || a.id == self.current().id)
            .map(|a| (a.id.clone(), a.provider == "proton-native"))
            .collect();
        let (shown, named) = (self.folder.clone(), filter.folder.clone());
        let cancel = self.begin_server_search(ui);
        ui.set_server_search_query(query.as_str().into());
        ui.set_server_search_note(tr("Searching on the server…").into());
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let mut found = Found {
                asked: mailboxes.len(),
                ..Default::default()
            };
            for (account, proton) in mailboxes {
                if cancel.is_cancelled() {
                    break;
                }
                let places = match store.config(&account) {
                    Ok(config) => online::places(&config, &shown, named.as_deref(), reach),
                    Err(_) => {
                        found.failed += 1;
                        continue;
                    }
                };
                let places = match places {
                    Ok(places) => places,
                    Err(why) => {
                        found.unable.push(why);
                        continue;
                    }
                };
                let body = json!({"ask":ask,"folders":places});
                match crate::jobs::search_online(&store, &account, &body, &cancel) {
                    Ok(v) => {
                        found.hits += v["hits"].as_u64().unwrap_or(0);
                        found.added += v["added"].as_u64().unwrap_or(0);
                        found.more |= v["more"] == true;
                        match v["unable"].as_str().and_then(Unable::named) {
                            Some(why) => found.unable.push(why),
                            None => found.proton |= proton,
                        }
                    }
                    Err(_) => found.failed += 1,
                }
            }
            let note = found.note();
            let added = found.added > 0;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                // Cancelled: another search, or none, is shown now.
                if cancel.is_cancelled() {
                    return;
                }
                RUNNING.set(None);
                ui.set_server_search_busy(false);
                ui.set_server_search_note(note.into());
                if added {
                    crate::with_state(|w| w.search_index_ready(&ui));
                }
            });
        });
        Ok(())
    }

    /// Makes the view shown now the one that is searched on the server, in
    /// place of any before. What it gives says when that is over.
    pub(super) fn begin_server_search(&self, ui: &Desktop) -> Cancellation {
        stop();
        let cancel = Cancellation::default();
        RUNNING.set(Some(Running {
            view: self.server_search_view(ui),
            cancel: cancel.clone(),
        }));
        ui.set_server_search_busy(true);
        cancel
    }

    /// What a search on the server is of, in which part of Bareed. Opening a result of all mailboxes
    /// changes the mailbox shown, not the search.
    fn server_search_view(&self, ui: &Desktop) -> String {
        let query = ui.get_search();
        let scope = ui.get_search_scope();
        let section = &self.section;
        if crate::search::reach(&scope, &query) == Reach::Everywhere {
            return format!("{section}\u{1}{scope}\u{1}{query}");
        }
        format!(
            "{section}\u{1}{scope}\u{1}{query}\u{1}{}\u{1}{}",
            self.current().id,
            self.folder
        )
    }

    /// Ends a search on the server that the view was changed from.
    pub(super) fn leave_server_search(&self, ui: &Desktop) {
        let left = RUNNING.with_borrow(|r| {
            r.as_ref()
                .is_some_and(|running| running.view != self.server_search_view(ui))
        });
        if left && stop() {
            ui.set_server_search_busy(false);
            ui.set_server_search_note(Default::default());
            tracing::debug!(event = "search.server_left", "Ended a search on the server");
        }
    }
}
