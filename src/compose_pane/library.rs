//! Account-local compose inserts. Store reads and MIME generation run off the UI thread.
use super::*;
use crate::store::{Scope, Store, PAGE};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Library {
    pub(super) busy: bool,
    pub(super) parts: ModelRc<crate::ComposePart>,
    pub(super) categories: ModelRc<SharedString>,
    /// 0 shows the parts of all categories.
    pub(super) category: usize,
    summaries: Vec<quick_parts::Summary>,
    part_query: String,
    pub(super) messages: ModelRc<SharedString>,
    pub(super) page: usize,
    pub(super) more: bool,
    blocks: BTreeMap<String, String>,
    ids: Vec<String>,
    query: String,
}

impl Library {
    /// The Quick Parts that the chosen category and the search leave.
    fn show_parts(&mut self) {
        let names = quick_parts::categories(&self.summaries);
        if self.category > names.len() {
            self.category = 0;
        }
        let chosen = self.category.checked_sub(1).map(|i| names[i].as_str());
        let rows: Vec<_> = quick_parts::matching(&self.summaries, chosen, &self.part_query)
            .into_iter()
            .map(quick_parts::row)
            .collect();
        self.parts = Rc::new(VecModel::from(rows)).into();
        let mut tabs: Vec<SharedString> = vec![i18n::tr("All categories").into()];
        tabs.extend(names.iter().map(|n| SharedString::from(n.as_str())));
        self.categories = Rc::new(VecModel::from(tabs)).into();
    }
}

impl DraftSession {
    pub(super) fn edit_quote(&mut self, text: &str) -> Result<(), &'static str> {
        if text.trim().is_empty() {
            return Err(i18n::tr("Quoted text is unavailable."));
        }
        let mut quoted = String::from("\n");
        for line in text.lines() {
            quoted.push_str("\n> ");
            quoted.push_str(line);
        }
        let selection = self.doc.selection;
        self.doc.move_doc_end(false);
        if let Err(e) = self.doc.try_paste_plain(&quoted) {
            self.doc.set_selection(selection);
            return Err(e);
        }
        self.has_quote = false;
        self.sync_inline_pictures();
        self.mark_dirty();
        Ok(())
    }
}

enum Request {
    Templates(Option<(String, Option<String>)>),
    Search(String, usize),
    Quote(Option<String>, Option<String>),
    Attach(String),
}
enum Response {
    Templates(
        BTreeMap<String, String>,
        Vec<quick_parts::Summary>,
        &'static str,
    ),
    Messages(String, usize, Vec<(String, String)>),
    Quote(String),
    File(Arc<Picked>),
}

impl Request {
    fn run(self, db: &Store, account: &str) -> crate::Result<Response> {
        Ok(match self {
            Self::Templates(change) => {
                let note = match &change {
                    None => i18n::tr("Templates loaded."),
                    Some((_, None)) => i18n::tr("Template deleted."),
                    Some(_) => i18n::tr("Template saved."),
                };
                let blocks = db.compose_templates(
                    account,
                    change.as_ref().map(|(n, t)| (n.as_str(), t.as_deref())),
                )?;
                let summaries = blocks
                    .iter()
                    .map(|(name, raw)| quick_parts::summary(name, raw))
                    .collect();
                Response::Templates(blocks, summaries, note)
            }
            Self::Search(query, page) => {
                let filter = crate::search::parse(&query)?;
                let entries = db.search_mail(account, &Scope::All, &filter, page, &|| false)?;
                let rows = entries
                    .into_iter()
                    .map(|e| {
                        let label = crate::bidi::strip_bidi_controls(&format!(
                            "{}  {}  {}",
                            e.title, e.subtitle, e.received
                        ));
                        (e.id, label)
                    })
                    .collect();
                Response::Messages(query, page, rows)
            }
            Self::Quote(source, draft) => {
                let text = if let Some(source) = source {
                    let mut mail = db.record(account, "Mail", &source)?;
                    crate::jobs::proton_body(db, account, &mut mail, None)?;
                    if mail["protonRefused"] == true || mail["protonRefused"].is_string() {
                        return Err(i18n::tr("Quoted text is unavailable.").into());
                    }
                    crate::store::val(&mail, "/body/content")
                } else {
                    let saved =
                        db.record(account, "drafts", draft.as_deref().unwrap_or_default())?;
                    crate::store::val(&saved, "/quoteText")
                };
                Response::Quote(text)
            }
            Self::Attach(source) => {
                Response::File(crate::jobs::pick_message(db, account, &source)?)
            }
        })
    }
}

pub(super) fn action(id: u64, name: &str, arg: &str) {
    let Some(db) = crate::DB.with(|cell| cell.borrow().clone()) else {
        return;
    };
    if name == "insert-template" {
        let part = with_session(id, |s| {
            let free = !s.is_locked() && !s.is_signature() && !s.library.busy;
            free.then(|| s.library.blocks.get(arg).cloned()).flatten()
        })
        .flatten();
        if part.is_some_and(|raw| quick_parts::insert(id, &raw)) {
            queue_spell_debounced(id);
        }
        refresh_session(id);
        return;
    }
    let work = with_session(id, |s| {
        if s.is_locked() || s.is_signature() || s.library.busy {
            return None;
        }
        let request = match name {
            "templates" => Request::Templates(None),
            "save-template" => {
                let (name, category) = arg.split_once('\n').unwrap_or((arg, ""));
                if name.trim().is_empty() || s.doc.selection.is_collapsed() {
                    s.status =
                        i18n::tr("Select text in the message and enter a template name.").into();
                    return None;
                }
                match s.part_of_selection(category) {
                    Ok(part) => Request::Templates(Some((name.trim().into(), Some(part)))),
                    Err(e) => {
                        s.status = i18n::tr(e).into();
                        return None;
                    }
                }
            }
            "delete-template" if s.library.blocks.contains_key(arg) => {
                Request::Templates(Some((arg.into(), None)))
            }
            "filter-templates" => {
                let (category, query) = arg.split_once('\n').unwrap_or((arg, ""));
                s.library.category = category.parse().unwrap_or(0);
                s.library.part_query = query.to_owned();
                s.library.show_parts();
                return None;
            }
            "find-message" => Request::Search(arg.into(), 0),
            "next-message" if s.library.more => {
                Request::Search(s.library.query.clone(), s.library.page + 1)
            }
            "previous-message" if s.library.page > 0 => {
                Request::Search(s.library.query.clone(), s.library.page - 1)
            }
            "attach-message" => {
                let source = s.library.ids.get(arg.parse::<usize>().ok()?)?.clone();
                s.attaching += 1;
                s.own_work += 1;
                Request::Attach(source)
            }
            "edit-quote" if s.has_quote => Request::Quote(
                s.draft_base["quoteSource"].as_str().map(str::to_owned),
                s.draft_id.clone(),
            ),
            _ => return None,
        };
        s.library.busy = true;
        Some((request, s.account.clone(), s.account_gen))
    })
    .flatten();
    refresh_session(id);
    let Some((request, account, generation)) = work else {
        return;
    };
    std::thread::spawn(move || {
        let attaching = matches!(request, Request::Attach(_));
        let result = request
            .run(&db, &account)
            .map_err(|_| i18n::tr("Could not load or save this content.").to_owned());
        tracing::debug!(
            attaching,
            success = result.is_ok(),
            "compose library operation finished"
        );
        let _ = slint::invoke_from_event_loop(move || {
            let current = with_session(id, |s| {
                if generation != s.account_gen {
                    return false;
                }
                s.library.busy = false;
                true
            })
            .unwrap_or(false);
            if attaching {
                let (files, errors) = match result {
                    Ok(Response::File(file)) if current => {
                        with_session(id, |s| s.status = i18n::tr("Message attached.").into());
                        (vec![file], vec![])
                    }
                    Err(e) => (vec![], vec![e]),
                    _ => (vec![], vec![]),
                };
                finish_files_attach(id, files, errors);
                return;
            }
            if !current {
                return;
            }
            with_session(id, |s| match result {
                Ok(Response::Templates(blocks, summaries, note)) => {
                    s.library.summaries = summaries;
                    s.library.show_parts();
                    s.library.blocks = blocks;
                    s.status = note.into();
                }
                Ok(Response::Messages(query, page, rows)) => {
                    s.library.query = query;
                    s.library.page = page;
                    s.library.more = rows.len() > PAGE;
                    s.status = if rows.is_empty() {
                        i18n::tr("No messages found.")
                    } else {
                        i18n::tr("Choose a message to attach.")
                    }
                    .into();
                    let (ids, labels): (Vec<_>, Vec<_>) = rows
                        .into_iter()
                        .take(PAGE)
                        .map(|(id, label)| (id, SharedString::from(label)))
                        .unzip();
                    s.library.ids = ids;
                    s.library.messages = Rc::new(VecModel::from(labels)).into();
                }
                Ok(Response::Quote(text)) if s.has_quote && !s.is_locked() => {
                    s.status = match s.edit_quote(&text) {
                        Ok(()) => i18n::tr("Quoted text added to the end of the message."),
                        Err(e) => i18n::tr(e),
                    }
                    .into();
                }
                Err(e) => s.status = e,
                _ => {}
            });
            refresh_session(id);
            queue_spell_debounced(id);
        });
    });
}
