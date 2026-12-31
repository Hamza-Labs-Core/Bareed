//! `$search` over a whole Microsoft mailbox.
use super::{quote, val, Graph, SYNC_FIELDS};
use crate::{
    provider::{online, Io},
    Result,
};
use serde_json::{json, Value};

/// Looks for the newest hits: each one's ID and folder. Microsoft sorts them
/// by date itself; `$search` allows no order of its own.
pub(in crate::provider) fn find(
    g: &Graph,
    ask: &Value,
    folders: &Value,
) -> Result<(Vec<(String, String)>, bool)> {
    let query = format!("\"{}\"", online::keywords(ask).replace('"', "\\\""));
    let top = online::HITS.to_string();
    let page = g.req(
        "GET",
        "/me/messages",
        &[
            ("$search", query.as_str()),
            ("$select", "id,parentFolderId"),
            ("$top", top.as_str()),
        ],
        None,
    )?;
    let known: Vec<&str> = folders
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| online::searched(f))
        .filter_map(|f| f["id"].as_str())
        .collect();
    let hits = Graph::items(&page)?
        .iter()
        .map(|m| (val(m, "/id"), val(m, "/parentFolderId")))
        // Mail in folders that are not listed here has no place to be shown.
        .filter(|(id, folder)| !id.is_empty() && known.contains(&folder.as_str()))
        .take(online::HITS)
        .collect();
    Ok((hits, page["@odata.nextLink"].is_string()))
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
