//! A search of mail that is on the server but not on this computer. The
//! desktop asks with the plain parts of its own query; every hit it does not
//! have yet is read like synced mail and stored, and its own search then
//! decides what to list.
use super::Io;
use crate::{search::Filter, store::val, Result};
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

/// Proton's fields: it cannot look inside bodies, which it only has encrypted.
pub(super) fn proton(ask: &Value) -> Value {
    let join = |keys: &[&str]| {
        keys.iter()
            .flat_map(|k| terms(ask, k))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut out = json!({});
    for (name, text) in [
        ("Keyword", join(&["words", "body"])),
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
    if let Some(read) = ask["read"].as_bool() {
        out["Unread"] = json!(i32::from(!read));
    }
    out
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
