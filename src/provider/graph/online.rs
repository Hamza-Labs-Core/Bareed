//! `$search` over a whole Microsoft mailbox.
use super::{quote, val, Graph, SYNC_FIELDS};
use crate::{
    provider::{online, Io},
    Result,
};
use serde_json::{json, Value};

/// Looks for the newest hits in the folders of `only`, or in the whole
/// mailbox: each one's ID and folder. Microsoft sorts them by date itself;
/// `$search` allows no order of its own.
pub(in crate::provider) fn find(
    g: &Graph,
    ask: &Value,
    folders: &Value,
    only: Option<&[String]>,
) -> Result<(Vec<(String, String)>, bool)> {
    let query = format!("\"{}\"", online::keywords(ask).replace('"', "\\\""));
    let places: Vec<String> = match only {
        None => vec!["/me/messages".into()],
        Some(ids) => ids
            .iter()
            .take(online::FOLDERS)
            .map(|id| format!("/me/mailFolders/{}/messages", quote(id)))
            .collect(),
    };
    let mut more = only.is_some_and(|ids| ids.len() > online::FOLDERS);
    // Every folder gets its share, so a full one does not hide the others.
    let share = (online::HITS / places.len().max(1)).max(5);
    let top = share.to_string();
    let known: Vec<&str> = folders
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| online::searched(f))
        .filter_map(|f| f["id"].as_str())
        .collect();
    let mut hits = vec![];
    for place in &places {
        let page = g.req(
            "GET",
            place,
            &[
                ("$search", query.as_str()),
                ("$select", "id,parentFolderId"),
                ("$top", top.as_str()),
            ],
            None,
        )?;
        more |= page["@odata.nextLink"].is_string();
        hits.extend(
            Graph::items(&page)?
                .iter()
                .map(|m| (val(m, "/id"), val(m, "/parentFolderId")))
                // Mail in folders that are not listed here has no place to be shown.
                .filter(|(id, folder)| !id.is_empty() && known.contains(&folder.as_str()))
                .take(share),
        );
    }
    Ok((hits, more))
}

/// Reads the messages the desktop asked for, like synced mail.
pub(in crate::provider) fn read(
    io: &mut Io,
    g: &Graph,
    hits: &[(String, String)],
    wanted: &[String],
) -> Result<()> {
    let mail = g.html();
    for (id, folder) in hits.iter().filter(|(id, _)| wanted.contains(id)) {
        let found = mail.req(
            "GET",
            &format!("/me/messages/{}", quote(id)),
            &[("$select", SYNC_FIELDS)],
            None,
        );
        let mut m = match found {
            Ok(m) => m,
            // Deleted since the search.
            Err(e) if super::status_of(e.as_ref()) == Some(404) => continue,
            Err(e) => return Err(e),
        };
        super::tidy_synced(&mut m, folder);
        let headers = super::take_policy_headers(&mut m);
        super::finish_synced(&mut m, &headers);
        io.emit(&json!({"message": m}))?;
    }
    Ok(())
}
