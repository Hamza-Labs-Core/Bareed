//! Shared mailboxes in the folder pane: each under its own heading after the
//! account's own folders. They are no accounts of their own, so the account
//! list and its counts stay as they are.
use super::*;
use crate::store::mailboxes;
use crate::FolderGroup;

type Folder = (String, String, String);

/// The mounts in the order their folders are listed.
fn mounts(folders: &[Folder]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for mount in folders.iter().filter_map(|f| mailboxes::owner(&f.0)) {
        if !out.iter().any(|m| m == mount) {
            out.push(mount.to_owned());
        }
    }
    out
}
/// Puts the account's own folders first, then each mailbox's, keeping the
/// order within each.
pub(super) fn group(folders: &mut [Folder]) {
    let mounts = mounts(folders);
    folders.sort_by_key(|f| {
        mailboxes::owner(&f.0).map_or(0, |m| 1 + mounts.iter().position(|n| n == m).unwrap_or(0))
    });
}
/// What keeps a shared mailbox from syncing, in the user's words.
fn mailbox_note(status: &str) -> Option<&'static str> {
    match status {
        "needsConsent" => Some(crate::i18n::tr("Bareed needs your permission to sync this shared mailbox. Open Microsoft resources to allow it.")),
        "revoked" => Some(crate::i18n::tr("You no longer have access to this shared mailbox. Its saved mail stays here until you close it.")),
        "unavailable" => Some(crate::i18n::tr("This shared mailbox could not sync. Bareed will try again.")),
        _ => None,
    }
}
/// The heading above each folder: only the first of a mailbox has one.
fn headings(folders: &[Folder], shared: &[mailboxes::SharedMailbox]) -> Vec<FolderGroup> {
    let mut last = None;
    folders
        .iter()
        .map(|f| {
            let owner = mailboxes::owner(&f.0);
            let first = owner.is_some() && owner != last;
            last = owner;
            if !first {
                return FolderGroup::default();
            }
            let status = shared
                .iter()
                .find(|m| Some(m.id.as_str()) == owner)
                .map_or("", |m| m.status.as_str());
            FolderGroup {
                title: crate::bidi::safe_identity(mailboxes::title_of(&f.1)).into(),
                note: mailbox_note(status).unwrap_or_default().into(),
            }
        })
        .collect()
}

impl Workspace {
    /// The mounted mailbox the open message, or else the open folder, is in.
    fn mount_in_view(&self) -> Option<&str> {
        let id = match self.selected["folder"]
            .as_str()
            .filter(|f| !f.is_empty() && !f.starts_with('@'))
        {
            Some(folder) => folder,
            None => self.folder.as_str(),
        };
        // A folder left over from another account says nothing about this one.
        self.current()
            .folders
            .iter()
            .find(|f| f.0 == id)
            .and_then(|f| mailboxes::owner(&f.0))
    }
    /// The folder with this role in the mailbox in view: deleting a shared
    /// mailbox's message uses its own Deleted Items, never the user's.
    pub(super) fn role(&self, role: &str) -> Option<String> {
        self.role_in(self.mount_in_view(), role)
    }
    pub(super) fn role_in(&self, mount: Option<&str>, role: &str) -> Option<String> {
        self.current()
            .folders
            .iter()
            .find(|f| f.2 == role && mailboxes::owner(&f.0) == mount)
            .map(|f| f.0.clone())
    }
    /// The folder with `role` in the mailbox owning `scope` (for Outlook
    /// personal or mounted shared mailboxes; non-Outlook providers have no
    /// mounted shared mailboxes so literal `v1:shared:...` names stay in the
    /// account itself).
    pub(super) fn role_for_scope(&self, scope: &str, role: &str) -> Option<String> {
        if self.current().provider != "outlook" {
            return self
                .current()
                .folders
                .iter()
                .find(|f| f.2 == role)
                .map(|f| f.0.clone());
        }
        if !scope.is_empty() && scope != "*" {
            if let Some(mount) = mailboxes::owner(scope) {
                return self.role_in(Some(mount), role);
            }
            if self.current().folders.iter().any(|f| f.0 == scope) {
                return self.role_in(None, role);
            }
        }
        self.role(role)
    }
    /// Whether `folder_id` is a Trash / Deleted Items folder in the active
    /// account (personal or any mounted shared mailbox).
    pub(super) fn is_trash_folder(&self, folder_id: &str) -> bool {
        !folder_id.is_empty()
            && self
                .current()
                .folders
                .iter()
                .any(|f| f.0 == folder_id && f.2 == "trash")
    }
    /// The account's own Inbox, whatever is open.
    pub(super) fn home_inbox(&self) -> Option<String> {
        self.role_in(None, "inbox")
    }
    /// Who an answer to this message is from: the shared mailbox it is in, or
    /// nothing for the account's own mail.
    pub(super) fn shared_sender(&self, message: &Value) -> Value {
        let mount = ["/remote", "/folder"]
            .iter()
            .find_map(|field| message.pointer(field)?.as_str().and_then(mailboxes::owner));
        mount
            .and_then(|mount| self.current().shared.iter().find(|m| m.id == mount))
            .map_or(Value::Null, crate::compose_pane::delegated::from_mailbox)
    }
    pub(super) fn show_folder_groups(&self, folders: &[Folder], ui: &Desktop) {
        let groups = headings(folders, &self.current().shared);
        if !ui.get_folder_groups().iter().eq(groups.iter().cloned()) {
            ui.set_folder_groups(model(groups));
        }
    }
}
