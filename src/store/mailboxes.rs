//! Shared mailboxes mounted beside an account's own. Their shape only: none
//! can be mounted yet.
use super::*;

#[cfg(test)]
mod tests;

/// `raw`, as an ID of this mount.
pub fn qualify(_mount: &str, raw: &str) -> String {
    raw.to_owned()
}
/// The mount an ID belongs to and the ID its server knows.
pub fn split(_id: &str) -> Option<(&str, &str)> {
    None
}
pub fn owner(id: &str) -> Option<&str> {
    split(id).map(|(mount, _)| mount)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SharedMailbox {
    pub id: String,
    pub address: String,
    pub name: String,
    pub status: String,
}

const MISSING: &str = "Shared mailboxes can't be mounted yet";

impl Store {
    pub fn shared_mailboxes(&self, _account: &str) -> Result<Vec<SharedMailbox>> {
        Ok(vec![])
    }
    pub fn mount_mailbox(
        &self,
        _account: &str,
        _address: &str,
        _name: &str,
    ) -> Result<SharedMailbox> {
        Err(MISSING.into())
    }
    pub fn set_mailbox_status(&self, _account: &str, _mount: &str, _status: &str) -> Result<()> {
        Err(MISSING.into())
    }
    pub fn set_shared_folders(&self, _account: &str, _mount: &str, _folders: &Value) -> Result<()> {
        Err(MISSING.into())
    }
    pub fn unmount_mailbox(&self, _account: &str, _mount: &str) -> Result<()> {
        Err(MISSING.into())
    }
}
