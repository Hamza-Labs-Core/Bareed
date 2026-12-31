//! Requests about mailboxes mounted beside the signed-in one. Their folder
//! and message IDs carry the mount they belong to (`store::mailboxes`), so
//! every request made with one goes to its owner's mailbox and never to `/me`.
use super::*;
use crate::store::mailboxes::{qualify, split};
use std::borrow::Cow;

/// A mailbox a connection is limited to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Scope {
    pub mount: String,
    pub address: String,
}
/// Folders Graph knows by name in every mailbox.
const WELL_KNOWN: [&str; 7] = [
    "inbox",
    "deleteditems",
    "junkemail",
    "archive",
    "drafts",
    "sentitems",
    "msgfolderroot",
];

/// The mount named by a path's own IDs: they are percent-encoded in it.
fn mount_in(path: &str) -> Option<String> {
    path.split(['/', '?', '&', '=']).find_map(|segment| {
        if !segment.starts_with("v1") {
            return None;
        }
        let id = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .ok()?;
        split(&id).map(|(mount, _)| mount.to_owned())
    })
}
fn elsewhere() -> Box<dyn std::error::Error> {
    let told =
        crate::i18n::tr("Mail can't move between mailboxes. Choose a folder in the same mailbox.");
    Box::new(crate::provider::Refused(told.into()))
}
/// The path without the mounts its IDs name.
fn plain_path(path: &str) -> String {
    let (path, query) = path
        .split_once('?')
        .map_or((path, None), |(p, q)| (p, Some(q)));
    let mut out = path
        .split('/')
        .map(|segment| {
            if !segment.starts_with("v1") {
                return segment.to_owned();
            }
            match percent_encoding::percent_decode_str(segment).decode_utf8() {
                Ok(id) => split(&id).map_or_else(|| segment.to_owned(), |(_, raw)| quote(raw)),
                Err(_) => segment.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    out
}
/// Whether an answer to this path names messages or mail folders.
fn names_mail(path: &str) -> bool {
    (path.contains("/messages") || path.contains("/mailFolders") || path.contains("/createReply"))
        && !path.contains("/attachments")
}
fn qualify_ids(value: &mut Value, mount: &str) {
    if let Some(items) = value.get_mut("value").and_then(Value::as_array_mut) {
        items.iter_mut().for_each(|v| qualify_ids(v, mount));
    }
    for field in ["id", "parentFolderId", "conversationId"] {
        let Some(id) = value
            .get(field)
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let named = qualify(mount, id);
        value[field] = json!(named);
    }
    if value["event"]["id"].is_string() {
        let named = qualify(mount, &val(value, "/event/id"));
        value["event"]["id"] = json!(named);
    }
}

impl Graph {
    /// The same connection, limited to one mounted mailbox.
    pub(in crate::provider) fn scoped(&self, mount: &str) -> Result<Self> {
        let address = self
            .mailboxes
            .get(mount)
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                crate::provider::Refused(
                    crate::i18n::tr("This shared mailbox is no longer open in Bareed.").into(),
                )
            })?;
        Ok(Self {
            scope: Some(Scope {
                mount: mount.into(),
                address: address.clone(),
            }),
            ..self.clone()
        })
    }
    /// This connection, or one limited to the mailbox `id` belongs to.
    pub(in crate::provider) fn for_id(&self, id: &str) -> Result<Self> {
        match split(id) {
            Some((mount, _)) if self.scope.as_ref().is_none_or(|s| s.mount != mount) => {
                if self.scope.is_some() {
                    return Err(elsewhere());
                }
                self.scoped(mount)
            }
            _ => Ok(self.clone()),
        }
    }
    /// The mailbox a request is about: the connection's own, or the one its
    /// path names.
    fn scope_of(&self, path: &str) -> Result<Option<Scope>> {
        let named = mount_in(path);
        match (&self.scope, named) {
            (Some(scope), Some(mount)) if scope.mount != mount => Err(elsewhere()),
            (Some(scope), _) => Ok(Some(scope.clone())),
            (None, Some(mount)) => Ok(self.scoped(&mount)?.scope),
            (None, None) => Ok(None),
        }
    }
    /// The path and body as Microsoft takes them.
    pub(super) fn route<'a>(
        &self,
        path: &'a str,
        body: Option<&'a Value>,
    ) -> Result<(Cow<'a, str>, Option<Cow<'a, Value>>)> {
        if path == "/$batch" {
            let Some(mut batch) = body.cloned() else {
                return Ok((path.into(), None));
            };
            for request in batch["requests"].as_array_mut().into_iter().flatten() {
                let part = request.get("body").cloned();
                let url = val(request, "/url");
                let (url, part) = self.route(&url, part.as_ref())?;
                request["url"] = json!(url);
                if let Some(part) = part {
                    request["body"] = part.into_owned();
                }
            }
            return Ok((path.into(), Some(Cow::Owned(batch))));
        }
        let destination = body.map(|b| val(b, "/destinationId")).unwrap_or_default();
        let Some(scope) = self.scope_of(path)? else {
            if split(&destination).is_some() {
                return Err(elsewhere());
            }
            return Ok((path.into(), body.map(Cow::Borrowed)));
        };
        let root = format!("/users/{}", quote(&scope.address));
        let routed = if let Some(rest) = path
            .strip_prefix("/me")
            .filter(|r| r.is_empty() || r.starts_with(['/', '?']))
        {
            format!("{root}{}", plain_path(rest))
        } else if path.starts_with("/users/") {
            plain_path(path)
        } else if let Some(rest) = path.strip_prefix(self.base.as_str()) {
            // A continuation Microsoft gave for this mailbox stays as it is,
            // but one that leads into the signed-in mailbox is refused.
            if !rest.starts_with("/users") {
                return Err("Invalid Graph continuation URL.".into());
            }
            path.to_owned()
        } else {
            return Err("This request does not name a mailbox.".into());
        };
        let mut body = body.map(Cow::Borrowed);
        if !destination.is_empty() {
            let raw = match split(&destination) {
                Some((mount, raw)) if mount == scope.mount => raw.to_owned(),
                None if WELL_KNOWN.contains(&destination.to_ascii_lowercase().as_str()) => {
                    destination
                }
                _ => return Err(elsewhere()),
            };
            if let Some(body) = &mut body {
                body.to_mut()["destinationId"] = json!(raw);
            }
        }
        Ok((routed.into(), body))
    }
    /// Gives the IDs in an answer the mount they belong to.
    pub(super) fn owned(&self, path: &str, answer: &mut Value) -> Result<()> {
        if let Some(scope) = self.scope_of(path)?.filter(|_| names_mail(path)) {
            qualify_ids(answer, &scope.mount);
        }
        Ok(())
    }
    /// The same for the answers of a batch, by the request each belongs to.
    pub(super) fn owned_batch(&self, requests: &[Value], answer: &mut Value) -> Result<()> {
        for response in answer["responses"].as_array_mut().into_iter().flatten() {
            let Some(request) = requests.iter().find(|r| r["id"] == response["id"]) else {
                continue;
            };
            let url = val(request, "/url");
            if let Some(body) = response.get_mut("body") {
                self.owned(&url, body)?;
            }
        }
        Ok(())
    }
    /// The signed-in user, or the owner of the mailbox this is limited to.
    pub(super) fn user_segment(&self) -> Result<String> {
        if let Some(scope) = &self.scope {
            return Ok(quote(&scope.address));
        }
        let me = self.req("GET", "/me", &[("$select", "id")], None)?;
        Ok(quote(
            me["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Missing signed-in user")?,
        ))
    }
    /// Whether the signed-in user can open a mailbox, before it is mounted.
    pub(in crate::provider) fn probe_mailbox(&self, address: &str) -> Result<()> {
        let inbox = self.req(
            "GET",
            &format!("/users/{}/mailFolders/inbox", quote(address)),
            &[("$select", "id")],
            None,
        )?;
        if val(&inbox, "/id").is_empty() {
            return Err("Microsoft returned a mailbox without an Inbox.".into());
        }
        Ok(())
    }

    /// Syncs every mounted mailbox after the user's own. Each stands alone:
    /// one that fails says so and keeps its mail, and the rest go on.
    /// `consented` tells a missing permission from a right that was taken away.
    pub(in crate::provider) fn sync_mailboxes(
        &mut self,
        io: &mut Io,
        consented: bool,
        cursors: &Value,
        skip: &Value,
        refresh: &mut dyn FnMut(&mut Io) -> Result<Graph>,
    ) -> Result<()> {
        for mount in self.mailboxes.clone().keys() {
            let status = match self.sync_mailbox(io, mount, cursors, skip, refresh) {
                Ok(()) => "connected",
                Err(e) => match status_of(e.as_ref()) {
                    Some(403) if !consented => "needsConsent",
                    Some(403 | 404) => "revoked",
                    _ => "unavailable",
                },
            };
            io.emit(&json!({"mailboxStatus":status,"mailbox":mount}))?;
        }
        Ok(())
    }
    fn sync_mailbox(
        &mut self,
        io: &mut Io,
        mount: &str,
        cursors: &Value,
        skip: &Value,
        refresh: &mut dyn FnMut(&mut Io) -> Result<Graph>,
    ) -> Result<()> {
        let mut scoped = self.scoped(mount)?;
        let folders = match scoped.folders() {
            Err(e) if status_of(e.as_ref()) == Some(401) => {
                *self = refresh(io)?;
                scoped = self.scoped(mount)?;
                scoped.folders()?
            }
            other => other?,
        };
        io.emit(&json!({"sharedFolders":folders,"mailbox":mount}))?;
        for folder in folders.iter().filter(|f| f["virtual"] != true) {
            let mut renewed = None;
            let result = sync_pages(
                io,
                &mut scoped,
                std::slice::from_ref(folder),
                cursors,
                skip,
                |io| {
                    let fresh = refresh(io)?;
                    let limited = fresh.scoped(mount)?;
                    renewed = Some(fresh);
                    Ok(limited)
                },
            );
            if let Some(fresh) = renewed {
                *self = fresh;
            }
            match result {
                // Some mailboxes answer lists but not changes.
                Err(e) if matches!(status_of(e.as_ref()), Some(400 | 403 | 501)) => {
                    scoped.list_folder(io, folder)?;
                }
                other => other?,
            }
        }
        Ok(())
    }
    /// Reads a folder's newest mail as a plain list. Without a change feed
    /// nothing here proves a message is gone, so nothing is removed.
    fn list_folder(&self, io: &mut Io, folder: &Value) -> Result<()> {
        const PAGES: usize = 10;
        let fid = val(folder, "/id");
        let mail = self.html();
        let mut path = format!("/me/mailFolders/{}/messages", quote(&fid));
        for page_number in 0..PAGES {
            let query: &[(&str, &str)] = if page_number == 0 {
                &[
                    ("$select", SYNC_FIELDS),
                    ("$orderby", "receivedDateTime desc"),
                    ("$top", "50"),
                ]
            } else {
                &[]
            };
            let page = mail.req("GET", &path, query, None)?;
            for item in Self::items(&page)? {
                let mut m = item.clone();
                m["remote"] = m["id"].clone();
                m["folder"] = json!(fid);
                html_body(&mut m);
                if let Some(flagged) = m.get("flag").and_then(parse_flag) {
                    m["flagged"] = json!(flagged);
                }
                if let Some(fields) = m.as_object_mut() {
                    for local in [
                        "notJunkOverride",
                        "localCategories",
                        "localEdit",
                        "pendingPurge",
                        "internetMessageHeaders",
                        "singleValueExtendedProperties",
                    ] {
                        fields.remove(local);
                    }
                }
                io.emit(&json!({"message":m,"incoming":false}))?;
            }
            match page["@odata.nextLink"].as_str() {
                Some(next) if next != path => path = next.to_owned(),
                _ => break,
            }
        }
        Ok(())
    }
}
