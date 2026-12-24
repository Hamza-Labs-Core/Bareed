//! Searches on the server, and one message of their results.
use super::*;
use crate::provider::FOUND;
use crate::search::server::{self, Key};

/// UIDs told to the desktop at a time.
const TOLD: usize = 500;

/// Looks in each folder. The desktop says which of the messages found it does
/// not have; of those, only the headers are read.
pub(in crate::provider) fn find(io: &mut Io, c: &mut Imap, data: &Value) -> Result<()> {
    let filter = crate::provider::asked(data)?;
    let keys = server::imap(&filter)?;
    let mut command = vec![Arg::Raw("UID SEARCH")];
    if keys.iter().any(|k| matches!(k, Key::Text(t) if !t.is_ascii())) {
        command.push(Arg::Raw("CHARSET UTF-8"));
    }
    command.extend(keys.iter().map(|k| match k {
        Key::Raw(raw) => Arg::Raw(raw),
        Key::Text(text) => Arg::Str(text.as_bytes()),
    }));
    let folders: Vec<&str> = data["folders"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let (mut hits, mut more, mut refused, mut searched) = (vec![], false, None, 0);
    for &folder in &folders {
        // A folder the server won't open or search must not hide the others.
        let answer = c.select(folder, true).and_then(|meta| Ok((meta.validity, c.search(&command)?)));
        let (validity, mut uids) = match answer {
            Ok(answer) => answer,
            Err(e) if no_of(e.as_ref()).is_some() => {
                refused.get_or_insert(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        searched += 1;
        uids.reverse();
        let mut unknown: Vec<u32> = vec![];
        for uids in uids.chunks(TOLD) {
            let found: Vec<String> = uids.iter().map(|&uid| remote_key(folder, validity, uid.into())).collect();
            io.emit(&json!({"found":found}))?;
            let new = io.receive()?;
            let new: std::collections::HashSet<&str> = new.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            unknown.extend(uids.iter().zip(&found).filter(|(_, remote)| new.contains(remote.as_str())).map(|(uid, _)| *uid));
            if unknown.len() > FOUND {
                break;
            }
        }
        more |= unknown.len() > FOUND;
        unknown.truncate(FOUND);
        for (uid, row) in c.fetch(&unknown, "(UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])")? {
            // Gone since the search, or an answer to something else.
            let Some(raw) = row.body.as_deref().filter(|_| unknown.contains(&uid)) else { continue };
            let head = mime::read(raw, received(&row));
            let date = val(&head, "/receivedDateTime");
            if !server::within_days(&filter, &date) {
                continue;
            }
            hits.push(json!({
                "remote": remote_key(folder, validity, uid.into()),
                "folder": folder,
                "subject": head["subject"],
                "from": head["from"],
                "receivedDateTime": date,
                "isRead": mime::flags(row.flags.as_deref().unwrap_or_default())["isRead"],
            }));
        }
    }
    match refused {
        Some(e) if searched == 0 => Err(e),
        refused => io.emit(&json!({"hits":hits,"more":more,"partly":refused.is_some()})),
    }
}

/// One message in full, as a sync would bring it.
pub(in crate::provider) fn get(io: &mut Io, config: &Value, c: &mut Imap, data: &Value) -> Result<()> {
    let proton = config["provider"] == "proton";
    let (folder, validity, uid): (String, u64, u32) = serde_json::from_str(&val(data, "/remote"))?;
    let meta = if proton { c.select(&folder, true)? } else { c.select_for_keywords(&folder)? };
    let gone = || crate::i18n::tr("The message has moved. Sync and open it again.");
    if uid == 0 || meta.validity != validity {
        return Err(gone().into());
    }
    let refused = data["cursor"]["validity"].as_u64() == Some(validity) && data["cursor"]["storeRefused"] == true;
    let keywords = !proton && keyword_cursor(c, &folder, &meta, refused)["value"]["keywords"] == true;
    let sizes = c.fetch(&[uid], "(RFC822.SIZE FLAGS)")?;
    if !sizes.contains_key(&uid) {
        return Err(gone().into());
    }
    let large = too_large(uid, &sizes);
    let gmail = c.has("X-GM-EXT-1");
    let (body, labels) = (if large { LARGE_BODY } else { "BODY.PEEK[]" }, if gmail { " X-GM-LABELS" } else { "" });
    let row = c.fetch(&[uid], &format!("({body} FLAGS INTERNALDATE{labels})"))?.remove(&uid).ok_or_else(gone)?;
    let place = Place { folder: &folder, validity, proton, keywords, gmail };
    let size = sizes.get(&uid).and_then(|row| row.size).filter(|_| large);
    let msg = place.message(uid, &row, size, None)?;
    io.emit(&json!({"message":msg}))
}
