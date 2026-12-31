//! "Search on server": looks for mail that is not on this computer yet, then
//! lists the same search again.
use super::*;
use crate::i18n::{tr, tr1};
use crate::search::Reach;
use std::cell::Cell;

pub(super) const COMMAND: &str = "Search on server";

thread_local! {
    /// The newest search asked for; an older one's answer changes nothing.
    static ASKED: Cell<u64> = const { Cell::new(0) };
}

#[derive(Default)]
struct Found {
    added: u64,
    more: bool,
    asked: usize,
    failed: usize,
}

fn note(found: &Found, proton: bool) -> String {
    let mut parts = vec![if found.failed == found.asked {
        tr("Could not search on the server. Check your connection, then try again.").to_owned()
    } else if found.added == 0 {
        tr("The server has no more mail that matches.").to_owned()
    } else {
        tr1("Messages added from the server: {}.", &found.added)
    }];
    if found.failed > 0 && found.failed < found.asked {
        parts.push(tr("Some mailboxes could not be searched.").into());
    }
    if found.more {
        parts.push(tr("There may be more. Add words or dates to narrow the search.").into());
    }
    if proton {
        parts.push(tr("Proton can't search inside messages on its server.").into());
    }
    parts.join(" ")
}

impl Workspace {
    /// Runs in the background; the list stays usable meanwhile.
    pub(super) fn search_on_server(&mut self, ui: &Desktop) -> Result<()> {
        let query = ui.get_search().to_string();
        if self.section != "Mail" || query.trim().is_empty() {
            return Ok(());
        }
        let filter = crate::search::parse(&query)?;
        let ask = crate::provider::online::ask(&filter).ok_or(tr(
            "Type words, a sender or a date to search on the server.",
        ))?;
        let reach = crate::search::reach(&ui.get_search_scope(), &query);
        let store = crate::DB
            .with(|c| c.borrow().clone())
            .ok_or(tr("Account not found"))?;
        let mailboxes: Vec<(String, Vec<String>, bool)> = self
            .accounts
            .iter()
            .filter(|a| reach == Reach::Everywhere || a.id == self.current().id)
            .map(|a| {
                let named = filter
                    .folder
                    .as_deref()
                    .and_then(|name| crate::search::folder_named(&a.folders, name));
                let only = match (named, reach) {
                    (Some(id), _) => vec![id.to_owned()],
                    (None, Reach::Folder)
                        if a.folders
                            .iter()
                            .any(|f| f.0 == self.folder && !f.3 && f.2 != "label") =>
                    {
                        vec![self.folder.clone()]
                    }
                    _ => vec![],
                };
                (a.id.clone(), only, a.provider == "proton-native")
            })
            .collect();
        let turn = ASKED.with(|c| {
            c.set(c.get() + 1);
            c.get()
        });
        ui.set_server_search_busy(true);
        ui.set_server_search_query(query.as_str().into());
        ui.set_server_search_note(tr("Searching on the server…").into());
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let mut found = Found {
                asked: mailboxes.len(),
                ..Default::default()
            };
            let proton = mailboxes.iter().any(|m| m.2);
            for (account, folders, _) in mailboxes {
                let body = json!({"ask":ask,"folders":folders});
                match crate::jobs::search_online(&store, &account, &body) {
                    Ok(v) => {
                        found.added += v["added"].as_u64().unwrap_or(0);
                        found.more |= v["more"] == true;
                    }
                    Err(_) => found.failed += 1,
                }
            }
            let note = note(&found, proton);
            let added = found.added > 0;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if ASKED.with(Cell::get) != turn {
                    return;
                }
                ui.set_server_search_busy(false);
                ui.set_server_search_note(note.into());
                if added {
                    crate::with_state(|w| w.search_index_ready(&ui));
                }
            });
        });
        Ok(())
    }
}
