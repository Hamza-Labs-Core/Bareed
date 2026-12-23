//! Copying messages to another folder of the same mailbox: one, or every
//! message of a selection. The server makes the copies and the originals
//! stay as they are.
use super::*;

/// Copies `ids` to the folder `destination`, then reads the mailbox so the
/// copies show. Where the server says what each copy is called, Undo moves
/// the copies (never the originals) to Trash.
pub(super) fn copy_messages(s: &Store, account: &str, ids: &[String], destination: &str, now: DateTime<Utc>) -> Result<Value> {
    let config = s.config(account)?;
    if !matches!(config["provider"].as_str(), Some("outlook" | "imap"))
        || !crate::store::physical_id(&config, destination) {
        return Err(crate::i18n::tr("No supported destination for this copy.").into());
    }
    let mut remotes = Vec::with_capacity(ids.len());
    for id in ids {
        let message = s.record(account, "Mail", id)?;
        if message["pendingPurge"].is_string() { return Err(crate::i18n::tr("This message is being deleted.").into()); }
        remotes.push(required(&message, "/remote")?);
    }
    if remotes.is_empty() { return Err(crate::i18n::tr("Select an available message first.").into()); }
    let result = call(s, &config, json!({"op":"copy-message","remotes":remotes,"destination":destination}))?;
    let copies = result["copied"].as_array().cloned().unwrap_or_default();
    if copies.is_empty() {
        return Err(result["stopped"].as_str().map_or_else(
            || crate::i18n::tr("Copy not confirmed. Check the destination before retrying.").to_owned(), str::to_owned).into());
    }
    let synced = sync_mail(s, account, now, false).is_ok();
    let named: Vec<String> = copies.iter().filter_map(|c| c["remote"].as_str().map(str::to_owned)).collect();
    // Undo takes back every copy or is not offered.
    let undoable = synced && named.len() == copies.len()
        && s.record_copy_undo(account, destination, &named, ids)?;
    let asked = remotes.len();
    let note = if copies.len() < asked {
        let why = result["stopped"].as_str().map(str::to_owned)
            .unwrap_or_else(|| crate::i18n::tr("The others are no longer on the server.").to_owned());
        format!("{} {why}", crate::i18n::tr2("Copied {} of {} messages.", &copies.len(), &asked))
    } else if !synced {
        if asked == 1 { crate::i18n::tr("Message copied. Sync to update this folder.").to_owned() }
        else { crate::i18n::tr("Messages copied. Sync to update this folder.").to_owned() }
    } else if asked == 1 {
        crate::i18n::tr("Message copied.").to_owned()
    } else {
        crate::i18n::tr_n("Copied {} message.", "Copied {} messages.", asked as i64)
    };
    Ok(json!({"ok":true,"note":note,"undoable":undoable}))
}
