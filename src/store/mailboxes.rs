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
        // First, so nothing new is stored or sent for it.
        let k = key(&["shared-mailboxes", account, mount]);
        self.retrying(|| {
            let tx = self.synced_tx();
            tx.delete(&k)?;
            self.commit(tx)
        })?;
        let config = self.config(account)?;
        let folders: Vec<String> = config["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["mailbox"] == mount)
            .map(|f| val(f, "/id"))
            .collect();
        self.change_shared(account, mount, vec![], false)?;
        for folder in &folders {
            self.clear_seen(account, folder)?;
            self.prune_snapshot(account, folder, folder)?;
            self.db.delete(key(&["cursor", account, folder]))?;
        }
        tracing::info!(
            event = "mailbox.unmounted",
            folders = folders.len(),
            "Closed a shared mailbox"
        );
        Ok(())
    }
}
