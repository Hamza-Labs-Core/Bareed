//! Shared mailboxes mounted beside an account's own. Their folders are kept
//! with the account's, but every ID of theirs names the mount it belongs to:
//! two mailboxes may use the same ID for different mail, and a change meant
//! for one must never reach another.
use super::*;

#[cfg(test)]
mod tests;

/// What a mounted mailbox's folder, message and conversation IDs start with.
const PREFIX: &str = "v1:shared:";

/// `raw`, as an ID of this mount.
pub fn qualify(mount: &str, raw: &str) -> String {
    if split(raw).is_some() {
        return raw.to_owned();
    }
    format!("{PREFIX}{mount}:{raw}")
}
/// The mount an ID belongs to and the ID its server knows, or none for the
/// account's own.
pub fn split(id: &str) -> Option<(&str, &str)> {
    let (mount, raw) = id.strip_prefix(PREFIX)?.split_once(':')?;
    (!mount.is_empty() && !raw.is_empty()).then_some((mount, raw))
}
pub fn owner(id: &str) -> Option<&str> {
    split(id).map(|(mount, _)| mount)
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SharedMailbox {
    pub id: String,
    pub address: String,
    pub name: String,
    /// `connected`, `needsConsent`, `revoked` or `unavailable`; empty before
    /// its first sync.
    pub status: String,
    pub include_in_all_inboxes: bool,
}
impl SharedMailbox {
    /// What the folder pane calls it.
    pub fn title(&self) -> String {
        if self.name.trim().is_empty() {
            self.address.clone()
        } else {
            self.name.trim().replace(SEPARATOR, " - ")
        }
    }
}

/// What there is to remove of a mailbox being closed, kept until it is done.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Unmount {
    folders: BTreeSet<String>,
    /// By the IDs on this computer, which name no mailbox.
    messages: BTreeSet<String>,
}

/// What parts a mailbox's name from its folder's in a folder name, as
/// Microsoft's folders are parted from those they are in.
const SEPARATOR: &str = " / ";
/// The mailbox a shared folder's name starts with.
pub fn title_of(name: &str) -> &str {
    name.split_once(SEPARATOR).map_or(name, |(title, _)| title)
}
/// A shared folder's name without its mailbox's.
pub fn name_in_mailbox(name: &str) -> &str {
    name.split_once(SEPARATOR).map_or(name, |(_, rest)| rest)
}

/// `next` with the folders of the mounted mailboxes `before` had, which an
/// account's own folder list never names.
pub(super) fn keep_mounted(before: &Value, next: &mut Value) {
    let Some(rows) = next.as_array_mut() else {
        return;
    };
    rows.retain(|f| !f["mailbox"].is_string());
    rows.extend(
        before
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["mailbox"].is_string())
            .cloned(),
    );
}

impl Store {
    pub fn shared_mailboxes(&self, account: &str) -> Result<Vec<SharedMailbox>> {
        let mut out: Vec<SharedMailbox> = self
            .rows(key(&["shared-mailboxes", account]))
            .map(|row| Ok(serde_json::from_value(self.unpack(&row?.1)?)?))
            .collect::<Result<_>>()?;
        out.sort_by_key(|m| (m.title().to_lowercase(), m.id.clone()));
        Ok(out)
    }
    /// Addresses by mount, as the provider process takes them.
    pub fn mailbox_addresses(&self, account: &str) -> Result<Value> {
        let mut out = json!({});
        for m in self.shared_mailboxes(account)? {
            out[m.id.as_str()] = json!(m.address);
        }
        Ok(out)
    }
    /// Mounts a mailbox, or returns the mount it already has.
    pub fn mount_mailbox(&self, account: &str, address: &str, name: &str) -> Result<SharedMailbox> {
        let config = self.config(account)?;
        let own = std::iter::once(val(&config, "/email"))
            .chain(["providerAliases", "aliases"].iter().flat_map(|list| {
                config[*list]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            }))
            .any(|own| own.eq_ignore_ascii_case(address));
        if own || config["provider"] != "outlook" {
            return Err(crate::i18n::tr("Enter a different shared mailbox address.").into());
        }
        let mailbox = self.retrying(|| {
            let tx = self.synced_tx();
            // Two mounts of one mailbox would show its mail twice.
            tx.get_for_update(key(&["account", account]), true)?
                .ok_or("Account missing")?;
            if let Some(found) = self
                .shared_mailboxes(account)?
                .into_iter()
                .find(|m| m.address.eq_ignore_ascii_case(address))
            {
                return Ok(found);
            }
            let mailbox = SharedMailbox {
                id: Uuid::new_v4().to_string(),
                address: address.to_owned(),
                name: name.to_owned(),
                ..Default::default()
            };
            tx.put(
                key(&["shared-mailboxes", account, &mailbox.id]),
                self.pack(&serde_json::to_value(&mailbox)?),
            )?;
            self.commit(tx)?;
            Ok(mailbox)
        })?;
        tracing::info!(event = "mailbox.mounted", "Opened a shared mailbox");
        Ok(mailbox)
    }
    /// Notes how a mailbox's last sync went. Its mail stays either way.
    pub fn set_mailbox_status(&self, account: &str, mount: &str, status: &str) -> Result<()> {
        let changed = self.retrying(|| {
            let tx = self.tx();
            let k = key(&["shared-mailboxes", account, mount]);
            // Unmounted while it synced.
            let Some(raw) = tx.get_for_update(&k, true)? else {
                return Ok(false);
            };
            let mut mailbox: SharedMailbox = serde_json::from_value(self.unpack(&raw)?)?;
            if mailbox.status == status {
                return Ok(false);
            }
            mailbox.status = status.to_owned();
            tx.put(k, self.pack(&serde_json::to_value(&mailbox)?))?;
            self.commit(tx)?;
            Ok(true)
        })?;
        if changed {
            tracing::info!(
                event = "mailbox.status",
                status,
                "A shared mailbox changed state"
            );
        }
        Ok(())
    }
    /// Replaces one mounted mailbox's folders, leaving every other alone.
    pub fn set_shared_folders(&self, account: &str, mount: &str, folders: &Value) -> Result<()> {
        let Some(mailbox) = self
            .shared_mailboxes(account)?
            .into_iter()
            .find(|m| m.id == mount)
        else {
            return Ok(());
        };
        let title = mailbox.title();
        let listed: Vec<Value> = folders
            .as_array()
            .ok_or("Invalid folders")?
            .iter()
            .filter(|f| owner(&val(f, "/id")) == Some(mount))
            .map(|f| {
                let mut f = f.clone();
                f["mailbox"] = json!(mount);
                // Named by mailbox, so lists of folders to choose from tell
                // two Inboxes apart, and folders nest within their mailbox.
                f["name"] = json!(format!("{title}{SEPARATOR}{}", val(&f, "/name")));
                f
            })
            .collect();
        self.change_shared(account, mount, listed, true)
    }
    fn change_shared(
        &self,
        account: &str,
        mount: &str,
        listed: Vec<Value>,
        mounted: bool,
    ) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let k = key(&["account", account]);
            let mut config =
                self.unpack(&tx.get_for_update(&k, true)?.ok_or("Account missing")?)?;
            if mounted
                && tx
                    .get_for_update(key(&["shared-mailboxes", account, mount]), true)?
                    .is_none()
            {
                return Ok(());
            }
            let before = config["folders"].clone();
            let mut next: Vec<Value> = before
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| f["mailbox"] != mount)
                .cloned()
                .collect();
            next.extend(listed.iter().cloned());
            let next = Value::Array(next);
            if next == before {
                return Ok(());
            }
            let ids: BTreeSet<_> = next
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| val(f, "/id"))
                .collect();
            for gone in before
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| val(f, "/id"))
                .filter(|id| !ids.contains(id))
            {
                tx.delete(key(&["folder-coverage", account, &gone]))?;
            }
            let layout_key = key(&["folder-layout", account]);
            if let Some(raw) = tx.get_for_update(&layout_key, true)? {
                let mut layout: FolderLayout = self.folder_decode(&raw)?;
                layout.revision += 1;
                tx.put(layout_key, self.pack(&json!(layout)))?;
            }
            self.sync_folder_tokens_in_tx(&tx, account, Some(&before), &next, &[])?;
            config["folders"] = next;
            tx.put(k, self.pack(&config))?;
            self.commit(tx)
        })
    }
    /// Closes a mounted mailbox: its mail leaves this computer, and nothing
    /// changes on the server. Changes still waiting for it are dropped.
    /// Callers hold the account's sync claim.
    pub fn unmount_mailbox(&self, account: &str, mount: &str) -> Result<()> {
        // In one write, so nothing new is stored or sent for it, and what is
        // left to remove is known even if Bareed stops half way.
        self.retrying(|| {
            let tx = self.synced_tx();
            let config = self.unpack(
                &tx.get_for_update(key(&["account", account]), true)?
                    .ok_or("Account missing")?,
            )?;
            let journal = key(&["mailbox-unmount", account, mount]);
            let mut left: Unmount = match tx.get_for_update(&journal, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => Unmount::default(),
            };
            left.folders.extend(
                config["folders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|f| f["mailbox"] == mount)
                    .map(|f| val(f, "/id")),
            );
            left.messages
                .extend(self.mounted_messages(account, mount, &left.folders)?);
            tx.put(&journal, self.pack(&serde_json::to_value(&left)?))?;
            tx.delete(key(&["shared-mailboxes", account, mount]))?;
            self.commit(tx)
        })?;
        self.finish_unmount(account, mount)
    }
    /// Finishes closing the mailboxes Bareed was closing when it stopped.
    pub(super) fn resume_mailbox_unmounts(&self, account: &str) -> Result<()> {
        let mut mounts = vec![];
        for row in self.rows(key(&["mailbox-unmount", account])) {
            if let Some(mount) = key_part(&row?.0, 2) {
                mounts.push(mount.to_owned());
            }
        }
        for mount in mounts {
            self.finish_unmount(account, &mount)?;
        }
        Ok(())
    }
    /// Removes what is left of a mailbox being closed, and only then the
    /// record of what there was to remove.
    fn finish_unmount(&self, account: &str, mount: &str) -> Result<()> {
        let journal = key(&["mailbox-unmount", account, mount]);
        let Some(raw) = self.db.get(&journal)? else {
            return Ok(());
        };
        let mut left: Unmount = serde_json::from_value(self.unpack(&raw)?)?;
        self.change_shared(account, mount, vec![], false)?;
        // What else is found goes on record before any message goes: other
        // changes name a message by an ID only the message ties to a mailbox.
        let known = left.messages.len();
        left.messages
            .extend(self.mounted_messages(account, mount, &left.folders)?);
        if left.messages.len() != known {
            self.retrying(|| {
                let tx = self.synced_tx();
                tx.put(&journal, self.pack(&serde_json::to_value(&left)?))?;
                self.commit(tx)
            })?;
        }
        let removed = self.purge_mounted_mailbox_data(account, mount, &left)?;
        self.retrying(|| {
            let tx = self.synced_tx();
            tx.delete(&journal)?;
            self.commit(tx)
        })?;
        tracing::info!(
            event = "mailbox.unmounted",
            folders = left.folders.len(),
            messages = removed,
            "Closed a shared mailbox"
        );
        Ok(())
    }
    /// The messages that may be a mailbox's: those with an ID of its, and
    /// those listed in its folders. Snoozed mail is in no folder of the
    /// mailbox, and mail moved on this computer may not have its server ID yet.
    fn mounted_messages(
        &self,
        account: &str,
        mount: &str,
        folders: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        let mut ids = BTreeSet::new();
        for row in self.rows(key(&["remote", account])) {
            let (k, id) = row?;
            if key_part(&k, 2).is_some_and(|r| owner(r) == Some(mount) || folders.contains(r)) {
                ids.insert(String::from_utf8(id.to_vec())?);
            }
        }
        for folder in folders {
            for row in self.rows(key(&["list", account, folder])) {
                if let Some(id) = key_part(&row?.1, 2) {
                    ids.insert(id.to_owned());
                }
            }
        }
        Ok(ids)
    }
    /// Removes everything stored for a closed mailbox: its mail, changed or
    /// snoozed mail included, the changes waiting for it and what syncing its
    /// folders left. Returns how many messages went.
    ///
    /// Safe to run again after it stopped half way.
    fn purge_mounted_mailbox_data(
        &self,
        account: &str,
        mount: &str,
        left: &Unmount,
    ) -> Result<usize> {
        let ours = |id: &str| owner(id) == Some(mount) || left.folders.contains(id);
        let mut removed = 0;
        let mut gone = BTreeSet::new();
        for id in &left.messages {
            if self.retrying(|| self.purge_message(account, id, &ours))? {
                removed += 1;
            } else if self.record_if_present(account, "Mail", id)?.is_some() {
                // Another mailbox's, so it keeps the changes waiting for it.
                continue;
            }
            // Removed now, or by an earlier try that stopped half way.
            gone.insert(id.as_str());
        }
        let gone = |s: &str| ours(s) || gone.contains(s);
        for family in ["pending", "pending-action"] {
            for row in self.rows(key(&[family, account])) {
                let (k, raw) = row?;
                let entry = self.unpack(&raw)?;
                if !names(&entry, &gone) {
                    continue;
                }
                self.retrying(|| {
                    let tx = self.synced_tx();
                    if family == "pending" {
                        self.drop_queued(&tx, account, &val(&entry, "/message"), &k)?;
                    } else {
                        tx.delete(&k)?;
                    }
                    self.commit(tx)
                })?;
            }
        }
        for row in self.rows(key(&["folder-job", account])) {
            let Ok(job) = self.folder_decode::<FolderJob>(&row?.1) else {
                continue;
            };
            if [&job.folder, &job.source, &job.destination]
                .into_iter()
                .any(|id| ours(id))
            {
                self.clean_folder(&job)?;
            }
        }
        for family in [
            "cursor",
            "sync-scan",
            "sync-seen",
            "folder-coverage",
            "tabstat",
        ] {
            self.purge_keys(key(&[family, account]), 2, &ours)?;
        }
        self.purge_keys(key(&["picture-sync", account, "missing"]), 3, &ours)?;
        self.retrying(|| {
            let tx = self.tx();
            for family in ["favorite-folders", "folder-sort"] {
                let k = key(&[family, account]);
                let Some(raw) = tx.get_for_update(&k, true)? else {
                    continue;
                };
                let mut list = self.unpack(&raw)?;
                if keep_other(&mut list, &ours) {
                    tx.put(k, self.pack(&list))?;
                }
            }
            let k = key(&["folder-layout", account]);
            if let Some(raw) = tx.get_for_update(&k, true)? {
                let mut layout: FolderLayout = self.folder_decode(&raw)?;
                layout.favorites.retain(|id| !ours(id));
                for order in [&mut layout.folder_order, &mut layout.favorite_order]
                    .into_iter()
                    .flatten()
                {
                    order.retain(|id| !ours(id));
                }
                tx.put(k, self.pack(&json!(layout)))?;
            }
            let k = key(&["backfill", account]);
            if let Some(raw) = tx.get_for_update(&k, true)? {
                let mut plan = self.unpack(&raw)?;
                if keep_other(&mut plan["done"], &ours) {
                    tx.put(k, self.pack(&plan))?;
                }
            }
            self.commit(tx)
        })?;
        Ok(removed)
    }
    /// Forgets message `id` if it is the closed mailbox's, whatever waits for
    /// it.
    fn purge_message(&self, account: &str, id: &str, ours: &impl Fn(&str) -> bool) -> Result<bool> {
        let tx = self.synced_tx();
        let Some(raw) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
            return Ok(false);
        };
        let msg = self.unpack(&raw)?;
        let remote = val(&msg, "/remote");
        // Mail with a server ID is the mailbox that ID names, wherever it is
        // listed.
        if !ours(&remote) && !(remote.is_empty() && ours(&val(&msg, "/folder"))) {
            return Ok(false);
        }
        self.forget(&tx, account, id, &msg)?;
        self.commit(tx)?;
        Ok(true)
    }
    /// Deletes the keys under `prefix` whose part `at` is the closed mailbox's.
    fn purge_keys(&self, prefix: Vec<u8>, at: usize, ours: &impl Fn(&str) -> bool) -> Result<()> {
        for row in self.rows(prefix) {
            let (k, _) = row?;
            if key_part(&k, at).is_some_and(ours) {
                self.db.delete(k)?;
            }
        }
        Ok(())
    }
}

/// Part `at` of a stored key, as text.
fn key_part(k: &[u8], at: usize) -> Option<&str> {
    std::str::from_utf8(split_key(k).get(at).copied()?).ok()
}
/// Whether any text in `v` is one of `gone`.
fn names(v: &Value, gone: &impl Fn(&str) -> bool) -> bool {
    match v {
        Value::String(s) => gone(s),
        Value::Array(rows) => rows.iter().any(|v| names(v, gone)),
        Value::Object(fields) => fields.values().any(|v| names(v, gone)),
        _ => false,
    }
}
/// Takes the closed mailbox's folders out of `list`, whose entries are IDs or
/// objects with one as `folder`. Returns whether there were any.
fn keep_other(list: &mut Value, ours: &impl Fn(&str) -> bool) -> bool {
    let Some(rows) = list.as_array_mut() else {
        return false;
    };
    let before = rows.len();
    rows.retain(|v| {
        !v.as_str()
            .or_else(|| v["folder"].as_str())
            .is_some_and(ours)
    });
    rows.len() != before
}
