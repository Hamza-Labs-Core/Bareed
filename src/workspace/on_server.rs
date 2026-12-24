//! Mail that is only on the server. While a folder is still being downloaded,
//! a search says so and offers to look on the server; what is found there
//! stands above the results, and opening it downloads it.
use super::*;
use crate::jobs::server_search as searches;
use crate::store::Missing;
use crate::ServerMail;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum State {
    /// Not asked for.
    #[default]
    Local,
    Searching,
    Done,
    /// It failed, wholly or for some of the mail.
    Failed,
}

/// A message found on the server.
#[derive(Clone, Debug, PartialEq)]
struct Hit {
    account: String,
    remote: String,
    folder: String,
    sender: String,
    subject: String,
    date: String,
    unread: bool,
}

#[derive(Default)]
pub(super) struct OnServer {
    /// The search it is about.
    about: String,
    missing: Missing,
    state: State,
    /// The number of the search on the server; 0 for none.
    token: u64,
    hits: Vec<Hit>,
    /// Whether the server has more than is shown.
    more: bool,
    /// What went wrong, for the reader.
    trouble: Vec<String>,
    /// The mailbox and message being downloaded.
    pub(super) opening: Option<(String, String)>,
    /// The message downloaded last. It stays open even when the list, which
    /// compares words in another way than the server, doesn't have it.
    pub(super) opened: String,
}
impl OnServer {
    fn forget(&mut self) {
        searches::stop(self.token);
        let (opening, opened) = (self.opening.take(), std::mem::take(&mut self.opened));
        *self = Self::default();
        (self.opening, self.opened) = (opening, opened);
    }
}
impl Drop for OnServer {
    fn drop(&mut self) {
        searches::stop(self.token);
    }
}

impl Workspace {
    /// The search shown. Opening a result of every mailbox moves to its own,
    /// and is still the same search.
    fn searched(&self, ui: &Desktop) -> String {
        let place = if self.searches_everywhere(ui) { String::new() } else { format!("{}\u{1}{}", self.current().id, self.folder) };
        format!("{}\u{1}{}\u{1}{place}", ui.get_search().trim(), ui.get_search_scope())
    }

    /// Says beside the results whether mail is missing that is still on the
    /// server. Called for each list that arrives.
    pub(super) fn show_on_server(&mut self, missing: Missing, ui: &Desktop) {
        let searches = self.section == "Mail" && self.connected() && !ui.get_search().trim().is_empty();
        let about = if searches { self.searched(ui) } else { String::new() };
        if about != self.on_server.about {
            self.moved_on(ui);
            self.on_server.forget();
            self.on_server.about = about;
        }
        let known = searches::downloaded(self.on_server.token);
        let found = &mut self.on_server;
        found.hits.retain(|hit| !known.iter().any(|(account, remote)| *account == hit.account && *remote == hit.remote));
        // A mailbox removed since takes its results with it.
        found.hits.retain(|hit| self.accounts.iter().any(|a| a.id == hit.account));
        found.missing = missing;
        // Everything is here now, and in the list.
        if !missing.partial && found.state != State::Searching {
            let about = std::mem::take(&mut found.about);
            found.forget();
            found.about = about;
        }
        self.draw_on_server(ui);
    }

    /// The reader asks for a search on the server: the job, unless it runs already.
    pub fn search_on_server(&mut self, ui: &Desktop) -> Option<(String, Value)> {
        if self.section != "Mail" || !self.connected() || ui.get_search().trim().is_empty() || self.on_server.state == State::Searching {
            return None;
        }
        self.remember_search(ui);
        let missing = self.on_server.missing;
        self.moved_on(ui);
        self.on_server.forget();
        self.on_server.about = self.searched(ui);
        self.on_server.missing = missing;
        self.on_server.state = State::Searching;
        self.on_server.token = searches::begin();
        self.draw_on_server(ui);
        let account = self.current().id.clone();
        let accounts: Vec<&str> = if self.searches_everywhere(ui) {
            self.accounts.iter().filter(|a| searches::searchable(&a.provider)).map(|a| a.id.as_str()).collect()
        } else {
            vec![&account]
        };
        let label = self.current().folders.iter().any(|f| f.0 == self.folder && f.2 == "label");
        let job = json!({
            "op":"server-search","token":self.on_server.token,"accounts":accounts,"folder":self.folder,"label":label,
            "query":ui.get_search().as_str(),"scope":ui.get_search_scope().as_str()
        });
        Some((account, job))
    }

    /// The reader opens a message found on the server: the job that downloads it.
    pub fn open_from_server(&mut self, i: usize, ui: &Desktop) -> Option<(String, Value)> {
        let hit = self.on_server.hits.get(i)?;
        let asked = (hit.account.clone(), hit.remote.clone());
        if self.on_server.opening.as_ref() == Some(&asked) {
            return None;
        }
        let job = json!({"op":"server-open","remote":hit.remote,"folder":hit.folder});
        self.on_server.opening = Some(asked.clone());
        ui.set_status(crate::i18n::tr("Getting the message from the server…").into());
        Some((asked.0, job))
    }

    /// The reader opened something else: a message still on its way from the
    /// server no longer takes the reading pane.
    pub(super) fn moved_on(&mut self, ui: &Desktop) {
        if self.on_server.opening.take().is_some() {
            ui.set_status("".into());
        }
    }

    /// One of those jobs ended, or could not start.
    pub fn server_answered(&mut self, account: &str, asked: &Value, result: std::result::Result<Value, String>, ui: &Desktop) -> Result<()> {
        if asked["op"] == "server-open" {
            return self.server_message_arrived(account, &val(asked, "/remote"), result, ui);
        }
        // Another search is shown by now.
        if asked["token"].as_u64() != Some(self.on_server.token) || self.on_server.state != State::Searching {
            return Ok(());
        }
        let found = match result {
            Ok(v) => v["found"].as_array().cloned().unwrap_or_default(),
            Err(e) => vec![json!({"error":e})],
        };
        let several = self.accounts.len() > 1 && found.len() > 1;
        let (mut hits, mut trouble, mut more) = (vec![], vec![], false);
        for one in &found {
            let account = val(one, "/account");
            if let Some(error) = one["error"].as_str() {
                let text = if one["offline"] == true {
                    crate::i18n::tr("Bareed can't reach the mail server. Check your connection and try again.").to_owned()
                } else {
                    crate::i18n::tr1("The search on the server did not work: {}", &crate::bidi::safe_identity(error))
                };
                let mailbox = self.accounts.iter().find(|a| a.id == account).filter(|_| several);
                trouble.push(match mailbox {
                    Some(a) => crate::i18n::tr_fmt("{}: {}", &[&crate::bidi::safe_address(&a.email), &text]),
                    None => text,
                });
                continue;
            }
            more |= one["more"] == true;
            if one["partly"] == true {
                trouble.push(crate::i18n::tr("The mail server refused to search some folders.").to_owned());
            }
            hits.extend(one["hits"].as_array().into_iter().flatten().map(|hit| {
                let name = val(hit, "/from/emailAddress/name");
                Hit {
                    account: account.clone(),
                    remote: val(hit, "/remote"),
                    folder: val(hit, "/folder"),
                    sender: if name.trim().is_empty() { val(hit, "/from/emailAddress/address") } else { name },
                    subject: val(hit, "/subject"),
                    date: val(hit, "/receivedDateTime"),
                    unread: hit["isRead"] != true,
                }
            }));
        }
        let at = |hit: &Hit| chrono::DateTime::parse_from_rfc3339(&hit.date).map_or(i64::MIN, |d| d.timestamp());
        hits.sort_by_key(|hit| std::cmp::Reverse(at(hit)));
        more |= hits.len() > crate::provider::FOUND;
        hits.truncate(crate::provider::FOUND);
        self.on_server.state = if trouble.is_empty() { State::Done } else { State::Failed };
        (self.on_server.hits, self.on_server.trouble, self.on_server.more) = (hits, trouble, more);
        self.draw_on_server(ui);
        Ok(())
    }

    fn server_message_arrived(&mut self, account: &str, remote: &str, result: std::result::Result<Value, String>, ui: &Desktop) -> Result<()> {
        let mine = |asked: &(String, String)| asked.0 == account && asked.1 == remote;
        // The reader has moved on. The message is downloaded all the same.
        if !self.on_server.opening.as_ref().is_some_and(mine) {
            return Ok(());
        }
        self.on_server.opening = None;
        // Another view, folder or search is shown by now.
        if self.section != "Mail" || self.searched(ui) != self.on_server.about {
            ui.set_status("".into());
            return Ok(());
        }
        let id = match result {
            Ok(v) => val(&v, "/opened"),
            Err(e) => {
                ui.set_status(crate::i18n::tr1("The message could not be opened: {}", &e).into());
                return Ok(());
            }
        };
        ui.set_status("".into());
        let Some(at) = self.accounts.iter().position(|a| a.id == account) else { return Ok(()) };
        self.on_server.hits.retain(|hit| hit.account != account || hit.remote != remote);
        self.draw_on_server(ui);
        self.view_version += 1;
        if self.account != at {
            self.account = at;
            self.folder = self.role("inbox").unwrap_or_default();
            self.sync_category_ui(ui);
        }
        self.clear_extra_rows(ui);
        self.clear_detail(ui);
        self.focus.clear();
        self.focus_open = true;
        self.thread_open.clear();
        self.expanded.clear();
        self.row_id = id.clone();
        self.row_child = false;
        self.on_server.opened = id.clone();
        self.open_intent = Some(OpenIntent::open(id));
        // The list is read again, now with this message, and then opens it.
        self.loading.detail_after_list();
        self.refresh(ui)
    }

    /// Keeps the message opened from the server in the reading pane when the
    /// list that arrived doesn't have it.
    pub(super) fn keep_server_message(&mut self, ui: &Desktop) -> bool {
        let id = self.on_server.opened.clone();
        if id.is_empty() || self.section != "Mail" || ui.get_search().trim().is_empty() {
            return false;
        }
        let account = self.current().id.clone();
        let shown = self.selected_id == id
            && self.auto_read_keep.as_ref().is_some_and(|(a, kept, page, _)| *a == account && *kept == id && *page == self.page);
        if self.row_id != id && !shown {
            return false;
        }
        self.clear_extra_rows(ui);
        self.auto_read_keep = Some((account, id.clone(), self.page, false));
        self.selected_id = id;
        self.row_id.clear();
        self.row_child = false;
        self.request_retained_detail(ui);
        self.sync_ribbon(ui);
        true
    }

    /// Whether `v` is the message opened from the server that the reading pane
    /// waits for, without a row in the list.
    pub(super) fn awaited_from_server(&self, v: &Value) -> bool {
        let id = &self.on_server.opened;
        !id.is_empty()
            && self.section == "Mail"
            && v["id"] == *id
            && self.selected_id == *id
            && self.auto_read_keep.as_ref().is_some_and(|(account, kept, page, _)| {
                *account == self.current().id && kept == id && *page == self.page
            })
    }

    fn draw_on_server(&self, ui: &Desktop) {
        let found = &self.on_server;
        let hits = found.hits.len() as i64;
        let (state, mut lines) = match found.state {
            State::Local if found.missing.partial => (
                if found.missing.server { "offer" } else { "partial" },
                vec![crate::i18n::tr("Some mail in the folders you search is not on this computer yet.").to_owned()],
            ),
            State::Local => ("", vec![]),
            State::Searching => ("searching", vec![crate::i18n::tr("Searching the server…").to_owned()]),
            State::Done | State::Failed => (if found.state == State::Done { "done" } else { "failed" }, found.trouble.clone()),
        };
        if hits > 0 {
            lines.push(if found.more {
                crate::i18n::tr("On the server, not on this computer. Only the newest are shown.").to_owned()
            } else {
                crate::i18n::tr("On the server, not on this computer.").to_owned()
            });
        } else if found.state == State::Done && found.more {
            lines.push(
                crate::i18n::tr("The newest mail the server found is already on this computer. Add words to the search to find older mail.").to_owned(),
            );
        } else if found.state == State::Done {
            lines.push(crate::i18n::tr("Nothing more was found on the server.").to_owned());
        }
        let everywhere = self.searches_everywhere(ui);
        let rows: Vec<ServerMail> = found
            .hits
            .iter()
            .map(|hit| {
                let mailbox = self.accounts.iter().find(|a| a.id == hit.account);
                let folder = mailbox.and_then(|a| a.folders.iter().find(|f| f.0 == hit.folder));
                let folder = folder.map_or(hit.folder.clone(), |f| crate::i18n::format_folder_name(&f.0, &f.1, &f.2));
                let folder = crate::bidi::safe_identity(&folder);
                let place = match mailbox.filter(|_| everywhere) {
                    Some(a) => crate::i18n::tr_fmt("{} · {}", &[&crate::bidi::safe_address(&a.email), &folder]),
                    None => folder,
                };
                ServerMail {
                    sender: crate::bidi::safe_identity(&hit.sender).into(),
                    subject: crate::bidi::safe_identity(&hit.subject).into(),
                    when: crate::list_sort::format_list_date(&hit.date).into(),
                    place: place.into(),
                    unread: hit.unread,
                }
            })
            .collect();
        ui.set_server_search(state.into());
        ui.set_server_note(lines.join("\n").into());
        // The same ones stay as they are, with the focus on them.
        if !ui.get_server_mail().iter().eq(rows.iter().cloned()) {
            ui.set_server_mail(model(rows));
        }
    }
}
