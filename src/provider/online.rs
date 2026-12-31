//! A search of mail that is on the server but not on this computer. The
//! desktop asks with the plain parts of its own query; every hit it does not
//! have yet is read like synced mail and stored, and its own search then
//! decides what to list.
use super::Io;
use crate::{
    i18n::{tr, tr1},
    search::{Filter, Reach},
    store::val,
    Result,
};
use serde_json::{json, Value};

/// The newest hits looked at in one search.
pub(crate) const HITS: usize = 60;
/// IMAP has no search of the whole mailbox: at most this many folders.
pub(super) const FOLDERS: usize = 40;

const TEXTS: [&str; 5] = ["words", "body", "from", "to", "subject"];

/// The parts of a query that every server understands, or `None` when it has
/// none. The rest only narrows, so it is left to the search on this computer.
pub(crate) fn ask(filter: &Filter) -> Option<Value> {
    // The words as typed: Bareed's own spelling of Arabic letters is not in
    // the mail on the server.
    let typed = |terms: &[String]| -> Vec<String> {
        terms
            .iter()
            .map(|t| {
                filter
                    .raw_indexed
                    .iter()
                    .find(|raw| crate::search::normalize(raw) == *t)
                    .unwrap_or(t)
                    .chars()
                    .map(|c| {
                        if c == '"' || c == '\\' || c.is_control() {
                            ' '
                        } else {
                            c
                        }
                    })
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .filter(|t| !t.is_empty())
            .collect()
    };
    let mut out = json!({
        "words": typed(&filter.words),
        "body": typed(&filter.body),
        "from": typed(&filter.from),
        "to": typed(&filter.to),
        "subject": typed(&filter.subject),
    });
    let some = TEXTS
        .iter()
        .any(|k| out[*k].as_array().is_some_and(|a| !a.is_empty()));
    for (key, day) in [("after", filter.after), ("before", filter.before)] {
        if let Some(day) = day {
            out[key] = json!(day.format("%Y-%m-%d").to_string());
        }
    }
    if filter.attachment {
        out["attachment"] = json!(true);
    }
    if let Some(read) = filter.read {
        out["read"] = json!(read);
    }
    let some = some || !out["after"].is_null() || !out["before"].is_null() || filter.attachment;
    some.then_some(out)
}

pub(super) fn terms<'a>(ask: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    ask[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn quoted(term: &str) -> String {
    format!("\"{term}\"")
}

/// Microsoft's keyword query, before it is quoted for `$search`.
pub(super) fn keywords(ask: &Value) -> String {
    let mut out = vec![];
    for (key, name) in [
        ("words", ""),
        ("body", "body:"),
        ("from", "from:"),
        ("to", "to:"),
        ("subject", "subject:"),
    ] {
        out.extend(terms(ask, key).map(|t| format!("{name}{}", quoted(t))));
    }
    for (key, name) in [("after", "received>="), ("before", "received<")] {
        if let Some(day) = ask[key].as_str() {
            out.push(format!("{name}{day}"));
        }
    }
    if ask["attachment"] == true {
        out.push("hasAttachments:true".into());
    }
    out.join(" ")
}

/// Gmail's own query language.
pub(super) fn gmail(ask: &Value) -> String {
    let mut out = vec![];
    for (key, name) in [
        ("words", ""),
        ("body", ""),
        ("from", "from:"),
        ("to", "to:"),
        ("subject", "subject:"),
    ] {
        out.extend(terms(ask, key).map(|t| format!("{name}{}", quoted(t))));
    }
    for (key, name) in [("after", "after:"), ("before", "before:")] {
        if let Some(day) = ask[key].as_str() {
            out.push(format!("{name}{}", day.replace('-', "/")));
        }
    }
    if ask["attachment"] == true {
        out.push("has:attachment".into());
    }
    if let Some(read) = ask["read"].as_bool() {
        out.push(if read { "is:read" } else { "is:unread" }.into());
    }
    out.join(" ")
}

/// The keys of an IMAP SEARCH, each with the text it looks for.
pub(super) fn criteria(ask: &Value) -> Vec<(String, Option<String>)> {
    let mut out = vec![];
    for (key, name) in [
        ("words", "TEXT"),
        ("body", "BODY"),
        ("from", "FROM"),
        ("to", "TO"),
        ("subject", "SUBJECT"),
    ] {
        out.extend(terms(ask, key).map(|t| (name.to_owned(), Some(t.to_owned()))));
    }
    for (key, name) in [("after", "SINCE"), ("before", "BEFORE")] {
        if let Some(day) = ask[key]
            .as_str()
            .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
        {
            out.push((format!("{name} {}", day.format("%-d-%b-%Y")), None));
        }
    }
    if let Some(read) = ask["read"].as_bool() {
        out.push((if read { "SEEN" } else { "UNSEEN" }.into(), None));
    }
    out
}

/// Proton's fields: it cannot look inside bodies, which it only has encrypted,
/// so what is asked of them is left out. `None` when nothing else limits it.
pub(super) fn proton(ask: &Value) -> Option<Value> {
    let join = |keys: &[&str]| {
        keys.iter()
            .flat_map(|k| terms(ask, k))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut out = json!({});
    for (name, text) in [
        ("Keyword", join(&["words"])),
        ("From", join(&["from"])),
        ("To", join(&["to"])),
        ("Subject", join(&["subject"])),
    ] {
        if !text.is_empty() {
            out[name] = json!(text);
        }
    }
    for (key, name) in [("after", "Begin"), ("before", "End")] {
        if let Some(at) = ask[key]
            .as_str()
            .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            .and_then(|d| d.and_hms_opt(0, 0, 0))
        {
            out[name] = json!(at.and_utc().timestamp());
        }
    }
    if ask["attachment"] == true {
        out["Attachments"] = json!(1);
    }
    if out.as_object().is_none_or(serde_json::Map::is_empty) {
        return None;
    }
    if let Some(read) = ask["read"].as_bool() {
        out["Unread"] = json!(i32::from(!read));
    }
    Some(out)
}

/// Why a server was not asked at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unable {
    /// IMAP has no search for attachments alone.
    Attachment,
    /// Proton can't read message text.
    Body,
    /// The folder is not one the server has.
    Folder,
}
impl Unable {
    const ALL: [Self; 3] = [Self::Attachment, Self::Body, Self::Folder];
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Attachment => "attachment",
            Self::Body => "body",
            Self::Folder => "folder",
        }
    }
    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|u| u.name() == name)
    }
    fn text(self) -> &'static str {
        tr(match self {
            Self::Attachment => "This mail server can't search for attachments alone. Add words, a sender or a date.",
            Self::Body => "Proton can't search inside encrypted messages on its server. Add a sender, a subject or a date.",
            Self::Folder => "This folder can't be searched on the server. Choose another folder or All folders.",
        })
    }
    /// What the mail process answers instead of results.
    pub(super) fn answer(self) -> Value {
        json!({"ok":true,"more":false,"unable":self.name()})
    }
}

/// The folders to search: those of `only`, or `None` for the whole mailbox.
/// One that the account does not list is never replaced by a wider search.
pub(super) fn scope(
    folders: &Value,
    only: &Value,
) -> std::result::Result<Option<Vec<String>>, Unable> {
    let Some(only) = only.as_array() else {
        return Ok(None);
    };
    let known: Vec<String> = folders
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| searched(f) && only.contains(&f["id"]))
        .map(|f| val(f, "/id"))
        .collect();
    if known.is_empty() || known.len() != only.len() {
        return Err(Unable::Folder);
    }
    Ok(Some(known))
}

/// The folders of the desktop's search, for [`scope`]: null for the whole
/// mailbox. `named` is a folder that the query itself asks for.
pub(crate) fn places(
    config: &Value,
    shown: &str,
    named: Option<&str>,
    reach: Reach,
) -> std::result::Result<Value, Unable> {
    let folders: Vec<&Value> = config["folders"].as_array().into_iter().flatten().collect();
    let ids: Vec<String> = match (named, reach) {
        (Some(name), _) => {
            let all: Vec<(String, String, String, bool)> = folders
                .iter()
                .map(|f| {
                    let text = |key: &str| val(f, &format!("/{key}"));
                    (text("id"), text("name"), text("role"), f["virtual"] == true)
                })
                .collect();
            crate::search::folder_named(&all, name)
                .map(str::to_owned)
                .into_iter()
                .collect()
        }
        (None, Reach::Mailbox | Reach::Everywhere) => return Ok(Value::Null),
        (None, Reach::Inboxes) => folders
            .iter()
            .filter(|f| f["role"] == "inbox")
            .map(|f| val(f, "/id"))
            .collect(),
        (None, Reach::Folder) => vec![shown.to_owned()],
        (None, Reach::Below) => crate::rules::folder_and_below(config, shown),
    };
    let real = |id: &String| {
        folders
            .iter()
            .any(|f| f["id"] == id.as_str() && searched(f))
    };
    // The folder itself has to be there; views below it hold no mail.
    if !ids.first().is_some_and(real) {
        return Err(Unable::Folder);
    }
    Ok(json!(ids.into_iter().filter(real).collect::<Vec<_>>()))
}

/// What the searches of one or more mailboxes came to.
#[derive(Default)]
pub(crate) struct Found {
    /// What the servers found, and what of it was not here yet.
    pub hits: u64,
    pub added: u64,
    /// A server may have more than it answered with.
    pub more: bool,
    /// A server passed over some of the folders.
    pub partial: bool,
    /// Matches that a server did not send when asked for them.
    pub unread: u64,
    pub asked: usize,
    pub failed: usize,
    pub unable: Vec<Unable>,
    /// A Proton mailbox was searched.
    pub proton: bool,
}
impl Found {
    /// Adds what the search of one mailbox came to (`jobs::search_online`).
    pub(crate) fn count(&mut self, answer: &Value, proton: bool) {
        self.hits += answer["hits"].as_u64().unwrap_or(0);
        self.added += answer["added"].as_u64().unwrap_or(0);
        self.more |= answer["more"] == true;
        // An answer is partial for matches left unread too: those have their
        // own words.
        let unread = answer["unread"].as_u64().unwrap_or(0);
        self.partial |= answer["partial"] == true && unread == 0;
        self.unread += unread;
        match answer["unable"].as_str().and_then(Unable::named) {
            Some(why) => self.unable.push(why),
            None => self.proton |= proton,
        }
    }
    /// Whether every mailbox and folder asked for gave all it has.
    fn whole(&self) -> bool {
        !self.more
            && !self.partial
            && self.unread == 0
            && self.failed == 0
            && self.unable.is_empty()
    }
    pub(crate) fn note(&self) -> String {
        let answered = self.asked.saturating_sub(self.failed + self.unable.len());
        let mut parts: Vec<String> = vec![];
        if answered > 0 && self.added == 0 && self.unread == 0 {
            // Only a whole answer without news says that there is no more.
            parts.push(
                tr(match (self.whole(), self.hits) {
                    (true, _) => "The server has no more mail that matches.",
                    (false, 0) => "The server found nothing so far.",
                    (false, _) => "The matches found so far are already on this computer.",
                })
                .into(),
            );
        } else if answered > 0 && self.added > 0 {
            parts.push(tr1("Messages added from the server: {}.", &self.added));
        } else if answered == 0 && self.failed > 0 {
            parts.push(
                tr("Could not search on the server. Check your connection, then try again.").into(),
            );
        }
        if answered > 0 && self.failed > 0 {
            parts.push(tr("Some mailboxes could not be searched.").into());
        }
        if self.partial {
            parts.push(tr("Some folders could not be searched.").into());
        }
        if self.unread > 0 {
            parts.push(tr("Some matching messages could not be read from the server.").into());
        }
        for why in Unable::ALL {
            if self.unable.contains(&why) {
                parts.push(why.text().into());
            }
        }
        if self.more {
            parts.push(tr("There may be more. Add words or dates to narrow the search.").into());
        }
        if answered > 0 && self.proton {
            parts.push(
                tr("Proton searches only senders, recipients, subjects and dates on its server, not the encrypted message text.").into(),
            );
        }
        parts.join(" ")
    }
}

/// Names the hits and hears which of them the desktop does not have.
pub(super) fn missing(io: &mut Io, hits: &[String]) -> Result<Vec<String>> {
    io.emit(&json!({"hits": hits}))?;
    let wanted = io.receive()?;
    Ok(wanted
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|r| hits.iter().any(|h| h == r))
        .map(str::to_owned)
        .collect())
}

/// Whether a folder may be searched and its mail kept here.
pub(super) fn searched(folder: &Value) -> bool {
    folder["virtual"] != true
        && folder["role"] != "label"
        && !val(folder, "/id").is_empty()
        && !val(folder, "/id").starts_with('@')
}
