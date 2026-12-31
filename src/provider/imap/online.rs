//! UID SEARCH, folder by folder, or Gmail's own search where it has one.
use super::*;
use crate::provider::{online, Io};

/// What the server had to say about the folders asked for.
pub(in crate::provider) struct Ran {
    /// There may be more than it answered with.
    pub more: bool,
    /// Some folders could not be searched, or some matches not read.
    pub partial: bool,
    /// Matches asked for that the server did not send.
    pub unread: usize,
}

/// The newest matching messages of the folders asked for, all of them without
/// `only`.
pub(in crate::provider) fn run(
    io: &mut Io,
    config: &Value,
    c: &mut Imap,
    ask: &Value,
    only: Option<&[String]>,
) -> Result<std::result::Result<Ran, online::Unable>> {
    let gmail = c.has("X-GM-EXT-1");
    let keys = online::criteria(ask);
    let raw = online::gmail(ask);
    // `UID SEARCH` without a key is no command.
    let nothing = if gmail {
        raw.is_empty()
    } else {
        keys.is_empty()
    };
    if nothing {
        return Ok(Err(online::Unable::Attachment));
    }
    let mut folders: Vec<&Value> = config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| online::searched(f))
        .filter(|f| only.is_none_or(|ids| ids.iter().any(|id| f["id"] == id.as_str())))
        .collect();
    if folders.is_empty() {
        return Ok(Err(online::Unable::Folder));
    }
    folders.sort_by_key(|f| f["role"] != "inbox");
    let mut more = folders.len() > online::FOLDERS;
    folders.truncate(online::FOLDERS);
    let ascii = if gmail {
        raw.is_ascii()
    } else {
        keys.iter()
            .all(|(_, text)| text.as_deref().is_none_or(str::is_ascii))
    };
    let mut args = vec![Arg::Raw(if ascii {
        "UID SEARCH"
    } else {
        "UID SEARCH CHARSET UTF-8"
    })];
    if gmail {
        args.extend([Arg::Raw("X-GM-RAW"), Arg::Str(raw.as_bytes())]);
    } else {
        for (key, text) in &keys {
            args.push(Arg::Raw(key));
            if let Some(text) = text {
                args.push(Arg::Str(text.as_bytes()));
            }
        }
    }
    // Every folder gets its share, so a full Inbox does not hide the others.
    let share = (online::HITS / folders.len().max(1)).max(5);
    let mut left = online::HITS * 2;
    let (mut searched, mut refused, mut unread) = (0usize, vec![], 0usize);
    for folder in folders {
        if left == 0 {
            more = true;
            break;
        }
        let fid = val(folder, "/id");
        let validity = match c.select(&fid, true) {
            Ok(found) => found.validity,
            // A folder that is gone or closed to this account is passed over,
            // and the answer says so.
            Err(e) if e.is::<No>() => {
                refused.push(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut uids = match c.search(&args) {
            Ok(uids) => uids,
            Err(e) if e.is::<No>() => {
                refused.push(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        searched += 1;
        uids.sort_unstable_by(|a, b| b.cmp(a));
        uids.dedup();
        let take = share.min(left);
        more |= uids.len() > take;
        uids.truncate(take);
        if uids.is_empty() {
            continue;
        }
        left -= uids.len();
        let hits: Vec<String> = uids
            .iter()
            .map(|&uid| remote_key(&fid, validity, u64::from(uid)))
            .collect();
        let wanted = online::missing(io, &hits)?;
        let mut need: Vec<u32> = uids
            .into_iter()
            .zip(&hits)
            .filter(|(_, hit)| wanted.contains(hit))
            .map(|(uid, _)| uid)
            .collect();
        if need.is_empty() {
            continue;
        }
        need.sort_unstable();
        // Until each of them is read.
        unread += need.len();
        let sizes = c.fetch(&need, "(RFC822.SIZE)")?;
        let (large, whole): (Vec<u32>, Vec<u32>) =
            need.into_iter().partition(|&uid| too_large(uid, &sizes));
        let parts = body_batches(&whole, &sizes).map(|batch| (batch, "BODY.PEEK[]"));
        for (batch, body) in parts.chain(large.chunks(1).map(|batch| (batch, LARGE_BODY))) {
            let labels = if gmail { " X-GM-LABELS" } else { "" };
            let rows = c.fetch(batch, &format!("({body} FLAGS INTERNALDATE{labels})"))?;
            for (uid, row) in rows.into_iter().filter(|(uid, _)| batch.contains(uid)) {
                let Some(raw) = row.body.as_deref().filter(|raw| !raw.is_empty()) else {
                    continue;
                };
                let size = sizes.get(&uid).and_then(|s| s.size);
                let mut msg = match size.filter(|_| body == LARGE_BODY) {
                    Some(size) => mime::read_large(raw, size, received(&row)),
                    None => mime::read(raw, received(&row)),
                };
                msg["size"] = json!(size.unwrap_or(raw.len() as u64));
                let state = mime::flags(row.flags.as_deref().unwrap_or_default());
                for k in ["isRead", "flagged", "isJunk", "ruleFlags"] {
                    msg[k] = state[k].clone();
                }
                if gmail {
                    msg["gmailLabels"] = json!(row.gmail_labels.as_deref().unwrap_or(&[]));
                }
                if config["provider"] == "proton" {
                    msg["bridgeKey"] = json!(mime::bridge_key(raw));
                } else {
                    msg["categories"] = state["categories"].clone();
                }
                msg["folder"] = json!(fid);
                msg["remote"] = json!(remote_key(&fid, validity, u64::from(uid)));
                io.emit(&json!({"message": msg}))?;
                unread -= 1;
            }
        }
    }
    if !refused.is_empty() {
        tracing::warn!(
            event = "search.folders_refused",
            searched,
            refused = refused.len(),
            "Some folders could not be searched on the server"
        );
    }
    if unread > 0 {
        tracing::warn!(
            event = "search.matches_unread",
            unread,
            "The server did not send some of the messages it found"
        );
    }
    let partial = !refused.is_empty() || unread > 0;
    match refused.pop() {
        // Nothing was searched at all.
        Some(why) if searched == 0 => Err(why),
        _ => Ok(Ok(Ran {
            more,
            partial,
            unread,
        })),
    }
}
