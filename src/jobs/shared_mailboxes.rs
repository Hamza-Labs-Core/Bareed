//! Opening, syncing and closing shared mailboxes.
use super::*;

/// What a sync says of one mounted mailbox.
pub(super) fn synced(s: &Store, account: &str, event: &Value) -> Result<()> {
    let mount = required(event, "/mailbox")?;
    if event["sharedFolders"].is_array() {
        return s.set_shared_folders(account, &mount, &event["sharedFolders"]);
    }
    let status = match event["mailboxStatus"].as_str() {
        Some(known @ ("connected" | "needsConsent" | "revoked")) => known,
        _ => "unavailable",
    };
    s.set_mailbox_status(account, &mount, status)
}
fn answer(s: &Store, account: &str, action: &str) -> Result<Value> {
    Ok(
        json!({"action":action,"folders":s.config(account)?["folders"],"mailboxes":s.shared_mailboxes(account)?}),
    )
}
/// Checks that Microsoft lets this account open the mailbox, then shows its
/// folders. Its mail comes with the next sync.
pub(super) fn open(s: &Store, account: &str, config: &Value, b: &Value) -> Result<Value> {
    let checked = call(
        s,
        config,
        json!({"op":"exchange","body":{"action":"mount","owner":b["owner"]}}),
    )?;
    let mailbox = s.mount_mailbox(account, &required(&checked, "/owner")?, &val(b, "/name"))?;
    let listed = call(
        s,
        &s.config(account)?,
        json!({"op":"shared-folders","mailbox":mailbox.id}),
    );
    match listed {
        Ok(found) => {
            s.set_shared_folders(account, &mailbox.id, &found["sharedFolders"])?;
            s.set_mailbox_status(account, &mailbox.id, "connected")?;
        }
        // Mounted all the same: the next sync lists them.
        Err(_) => s.set_mailbox_status(account, &mailbox.id, "unavailable")?,
    }
    answer(s, account, "mount")
}
pub(super) fn close(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let _sync = claim_folder_sync(s, account)?;
    s.unmount_mailbox(account, &required(b, "/mailbox")?)?;
    answer(s, account, "unmount")
}
