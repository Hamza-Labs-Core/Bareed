//! People and groups of the organization, found by name or address.
use super::*;

/// The people a compose field asks for, and those a search asks for.
const FEW: usize = 10;
const MANY: usize = 200;
/// Pages of one search. A directory that keeps on sending pages without
/// anyone to show is not followed for ever.
const MAX_PAGES: usize = 20;
/// The members of a group shown before it is picked.
const PREVIEW: usize = 25;

/// Requests that Microsoft answers only with `ConsistencyLevel: eventual`,
/// on every page of the answer.
pub(super) fn needs_eventual(path: &str, base: &str) -> bool {
    let path = path.strip_prefix(base).unwrap_or(path);
    let collection = path.split('?').next().unwrap_or_default();
    path.contains("/memberOf/microsoft.graph.group") || matches!(collection, "/users" | "/groups")
}

/// The kind of a group a message can be sent to; none for one it can't.
fn group_kind(group: &Value) -> Option<&'static str> {
    if val(group, "/mail").is_empty() {
        return None;
    }
    let unified = group["groupTypes"]
        .as_array()
        .is_some_and(|types| types.iter().any(|t| t == "Unified"));
    Some(if unified {
        "microsoft365"
    } else if group["mailEnabled"] != true {
        return None;
    } else if group["securityEnabled"] == true {
        "security"
    } else {
        "distribution"
    })
}

impl Graph {
    /// Reads a collection page by page while `each` wants more, but no more
    /// than `most` pages and none twice. Says how many pages were read, and
    /// whether there are others that were not.
    pub(super) fn some_pages(
        &self,
        path: &str,
        query: &[(&str, &str)],
        most: usize,
        mut each: impl FnMut(&Value) -> bool,
    ) -> Result<(usize, bool)> {
        let mut told = std::collections::HashSet::new();
        let mut next = path.to_owned();
        for pages in 1..=most {
            let query: &[(&str, &str)] = if pages == 1 { query } else { &[] };
            let page = self.req("GET", &next, query, None)?;
            let mut wanted = true;
            for item in Self::items(&page)? {
                wanted &= each(item);
            }
            let Some(link) = page["@odata.nextLink"].as_str() else {
                return Ok((pages, !wanted));
            };
            if !wanted || !told.insert(link.to_owned()) {
                return Ok((pages, true));
            }
            next = link.to_owned();
        }
        Ok((most, true))
    }

    /// Entries of `collection` whose name or address has `query`, up to
    /// `limit`. Microsoft searches words; where it refuses to, the start of
    /// the name or address is compared.
    fn found(
        &self,
        collection: &str,
        fields: &str,
        query: &str,
        limit: usize,
        keep: &dyn Fn(&Value) -> Option<Value>,
    ) -> Result<(Vec<Value>, usize)> {
        let word: String = query
            .chars()
            .map(|c| if matches!(c, '"' | '\\') { ' ' } else { c })
            .collect();
        let search = format!("\"displayName:{word}\" OR \"mail:{word}\"");
        let start = query.replace('\'', "''");
        let filter = format!("startswith(displayName,'{start}') or startswith(mail,'{start}')");
        let top = limit.min(100).to_string();
        let read = |how: (&str, &str)| -> Result<(Vec<Value>, usize)> {
            let query = [
                ("$select", fields),
                how,
                ("$count", "true"),
                ("$top", top.as_str()),
            ];
            let mut out = vec![];
            let (pages, _) = self.some_pages(collection, &query, MAX_PAGES, |entry| {
                out.extend(keep(entry));
                out.len() < limit
            })?;
            out.truncate(limit);
            Ok((out, pages))
        };
        match read(("$search", &search)) {
            Err(e) if status_of(e.as_ref()) == Some(400) => read(("$filter", &filter)),
            other => other,
        }
    }

    /// People, and with `groups` the groups that take mail. `all` reads on
    /// past the few a compose field has room for.
    pub(crate) fn search_directory(&self, query: &str, all: bool, groups: bool) -> Result<Value> {
        let started = std::time::Instant::now();
        let limit = if all { MANY } else { FEW };
        let person = |p: &Value| {
            (!val(p, "/mail").is_empty())
                .then(|| json!({"displayName":p["displayName"],"mail":p["mail"],"kind":"person"}))
        };
        let (mut matches, pages) =
            self.found("/users", "displayName,mail", query, limit, &person)?;
        let people = matches.len();
        let mut refused = false;
        if groups {
            let group = |g: &Value| {
                group_kind(g).map(|kind| {
                    json!({"displayName":g["displayName"],"mail":g["mail"],"kind":kind,"id":g["id"]})
                })
            };
            let fields = "id,displayName,mail,groupTypes,mailEnabled,securityEnabled";
            match self.found("/groups", fields, query, limit, &group) {
                Ok((list, _)) => matches.extend(list),
                // The people found are still worth showing.
                Err(e) if matches!(status_of(e.as_ref()), Some(401 | 403)) => refused = true,
                Err(e) => return Err(e),
            }
        }
        tracing::info!(
            event = "directory.search",
            provider = "graph",
            people,
            groups = matches.len() - people,
            pages,
            refused,
            elapsed_ms = started.elapsed().as_millis() as u64
        );
        Ok(json!({"matches":matches,"groupsRefused":refused}))
    }

    /// The first members of a group, and how many more it has at least.
    pub(crate) fn group_members(&self, group: &str) -> Result<Value> {
        if matches!(group, "" | "." | "..") {
            return Err(crate::i18n::tr("Select a Microsoft resource.").into());
        }
        let top = PREVIEW.to_string();
        let page = self.req(
            "GET",
            &format!("/groups/{}/members", quote(group)),
            &[("$select", "id,displayName,mail"), ("$top", &top)],
            None,
        )?;
        let members: Vec<Value> = Self::items(&page)?
            .iter()
            .take(PREVIEW)
            .map(|m| json!({"displayName":m["displayName"],"mail":m["mail"]}))
            .collect();
        tracing::info!(
            event = "directory.members",
            provider = "graph",
            members = members.len()
        );
        Ok(json!({"members":members,"more":page["@odata.nextLink"].is_string()}))
    }
}
