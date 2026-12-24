//! Searches on Microsoft's server, and one message of their results.
use super::*;
use crate::provider::FOUND;
use crate::search::server;

/// Messages asked for at a time, and how many times.
const PAGE: &str = "100";
const PAGES: usize = 4;
const FIELDS: &str = "id,parentFolderId,subject,from,receivedDateTime,isRead,flag,categories";

impl Graph {
    /// Looks in the folders of the request. Mail the desktop has is left out there.
    pub(in crate::provider) fn find(&self, io: &mut Io, data: &Value) -> Result<()> {
        let filter = crate::provider::asked(data)?;
        let text = server::kql(&filter)?;
        let folders: Vec<&str> = data["folders"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        // One folder is asked for by itself, several with the whole mailbox.
        let mut path = match folders.as_slice() {
            [one] => format!("/me/mailFolders/{}/messages", quote(one)),
            _ => "/me/messages".to_owned(),
        };
        let search = format!("\"{}\"", text.replace('"', "\\\""));
        // A search has an order of its own, the newest first.
        let order = if text.is_empty() { ("$orderby", "receivedDateTime desc") } else { ("$search", search.as_str()) };
        let first = [order, ("$select", FIELDS), ("$top", PAGE)];
        let (mut hits, mut new) = (vec![], 0);
        let mut more = false;
        for page in 0..PAGES {
            let answer = self.req("GET", &path, if page == 0 { &first } else { &[] }, None)?;
            let found: Vec<Value> = Self::items(&answer)?
                .iter()
                .filter(|m| m["parentFolderId"].as_str().is_some_and(|f| folders.contains(&f)))
                .filter(|m| {
                    let categories = crate::categories::names_of(m);
                    let flagged = m.get("flag").and_then(parse_flag).unwrap_or(false);
                    server::passes(&filter, m["isRead"] == true, flagged, &categories)
                        && server::within_days(&filter, &val(m, "/receivedDateTime"))
                })
                .map(|m| {
                    json!({"remote":m["id"],"folder":m["parentFolderId"],"subject":m["subject"],"from":m["from"],
                        "receivedDateTime":m["receivedDateTime"],"isRead":m["isRead"]})
                })
                .collect();
            let remotes: Vec<&Value> = found.iter().map(|m| &m["remote"]).collect();
            io.emit(&json!({"found":remotes}))?;
            new += io.receive()?.as_array().map_or(0, Vec::len);
            hits.extend(found);
            let next = answer["@odata.nextLink"].as_str();
            more = next.is_some();
            match next {
                Some(next) if new <= FOUND => {
                    if next == path || !next.starts_with(&format!("{}/", self.base)) {
                        return Err("Invalid Graph continuation URL.".into());
                    }
                    path = next.to_owned();
                }
                _ => break,
            }
        }
        io.emit(&json!({"hits":hits,"more":more}))
    }

    /// One message in full, as a sync would bring it.
    pub(in crate::provider) fn get(&self, io: &mut Io, remote: &str) -> Result<()> {
        let fields = format!("{SYNC_FIELDS},parentFolderId");
        let mut item = self.html().req("GET", &format!("/me/messages/{}", quote(remote)), &[("$select", &fields)], None)?;
        let folder = val(&item, "/parentFolderId");
        if folder.is_empty() {
            return Err("Microsoft did not return the current folder.".into());
        }
        item.as_object_mut().and_then(|m| m.remove("parentFolderId"));
        io.emit(&json!({"message":arrived(&item, &folder, 0)}))
    }
}
