//! Copying messages to another folder of the same mailbox: one, or every
//! message of a selection. The server makes the copies and the originals
//! stay as they are.
use super::*;

/// Most messages one request to the server copies.
const BATCH: usize = 20;

/// What came of copying several messages.
#[derive(Debug, Default, PartialEq)]
struct Copied {
    copies: Vec<Value>,
    /// Why it stopped before the end, if it did.
    stopped: Option<String>,
    /// What the server said of messages it no longer has: they are passed over.
    gone: Option<String>,
}

/// Copies `remotes` a few at a time, so a slow server is never cut off part
/// way with nobody knowing what it copied. A failure before the first copy is
/// an error.
fn in_batches(remotes: &[String], mut copy: impl FnMut(&[String]) -> Result<Value>) -> Result<Copied> {
    let (mut out, mut at) = (Copied::default(), 0);
    while at < remotes.len() {
        let part = &remotes[at..remotes.len().min(at + BATCH)];
        let done = match copy(part) {
            Ok(done) => done,
            Err(e) if out.copies.is_empty() => return Err(e),
            Err(e) => {
                out.stopped = Some(e.to_string());
                break;
            }
        };
        if let Some(why) = done["gone"].as_str() {
            out.gone = Some(why.to_owned());
        }
        out.copies.extend(done["copied"].as_array().cloned().unwrap_or_default());
        if let Some(why) = done["stopped"].as_str() {
            out.stopped = Some(why.to_owned());
            break;
        }
        at += done["tried"].as_u64().map_or(part.len(), |n| (n as usize).clamp(1, part.len()));
    }
    Ok(out)
}

/// Copies `ids` to the folder `destination`, then reads the mailbox so the
/// copies show. Where the server says what each copy is called, Undo moves
/// the copies (never the originals) to Trash. Of messages `picked` together,
/// those no longer where they were are left out, and the answer says so.
pub(super) fn copy_messages(s: &Store, account: &str, ids: &[String], picked: Option<&crate::store::PickedIn>, destination: &str, now: DateTime<Utc>) -> Result<Value> {
    let config = s.config(account)?;
    if !matches!(config["provider"].as_str(), Some("outlook" | "imap"))
        || !crate::store::physical_id(&config, destination) {
        return Err(crate::i18n::tr("No supported destination for this copy.").into());
    }
    let mut remotes = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(picked) = picked {
            match s.record_if_present(account, "Mail", id)? {
                Some(m) if picked.still_holds(id, &m) => {}
                _ => continue,
            }
        }
        let message = s.record(account, "Mail", id)?;
        if message["pendingPurge"].is_string() { return Err(crate::i18n::tr("This message is being deleted.").into()); }
        remotes.push(required(&message, "/remote")?);
    }
    if remotes.is_empty() { return Err(crate::i18n::tr("Select an available message first.").into()); }
    let Copied { copies, stopped, gone } = in_batches(&remotes, |part| {
        call(s, &config, json!({"op":"copy-message","remotes":part,"destination":destination}))
    })?;
    if copies.is_empty() {
        return Err(stopped.or(gone).unwrap_or_else(||
            crate::i18n::tr("Copy not confirmed. Check the destination before retrying.").to_owned()).into());
    }
    let synced = interruptible(|| sync_mail(s, account, now, false)).is_ok();
    let named: Vec<String> = copies.iter().filter_map(|c| c["remote"].as_str().map(str::to_owned)).collect();
    // Undo takes back every copy or is not offered.
    let undoable = synced && named.len() == copies.len()
        && s.record_copy_undo(account, destination, &named, ids)?;
    if !undoable {
        s.record_final_copy(account);
    }
    let asked = ids.len();
    let note = if copies.len() < asked {
        let why = stopped
            .unwrap_or_else(|| crate::i18n::tr("The others were moved or deleted.").to_owned());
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

#[cfg(test)]
mod tests {
    use super::*;

    /// An Outlook mailbox with `ids` in its Inbox, on a server that has them
    /// all but "lost"; and what the server was asked to copy.
    fn mailbox(ids: &[&str]) -> (tempfile::TempDir, Store, String, impl Fn() -> Vec<String>) {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let log = asked.clone();
        let (base, _) = crate::provider::fixtures::http(move |r| {
            let path = r.path.split('?').next().unwrap_or_default();
            if let Some(id) = path.strip_prefix("/v1.0/me/messages/").and_then(|p| p.strip_suffix("/copy")) {
                log.lock().unwrap().push(id.to_owned());
                if id == "lost" {
                    return (404, json!({"error":{"code":"ErrorItemNotFound","message":"Not found."}}).to_string());
                }
                return (201, json!({"id":format!("copy-of-{id}")}).to_string());
            }
            // The copies are not listed yet when the folders are read.
            (500, json!({"error":{"code":"ErrorInternalServerError"}}).to_string())
        });
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let account = s.connect_account(json!({
            "provider":"outlook", "email":"me@example.test", "homeId":"u.9188040d-6c67-4c5b-b112-36a304b66dad",
            "oauth":{"accessToken":"live","expiresAt":Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"in","name":"Inbox","role":"inbox"},{"id":"p","name":"Projects","role":""},{"id":"del","name":"Deleted Items","role":"trash"}],
            "testEnv":{"graph":format!("{base}/v1.0"),"authority":base},
        })).unwrap();
        for id in ids {
            s.ingest(&account, id, json!({"folder":"in","remote":id,"subject":id,"receivedDateTime":"2026-12-01T10:00:00Z"}), &[]).unwrap();
        }
        (dir, s, account, move || asked.lock().unwrap().clone())
    }
    fn copy(s: &Store, account: &str, ids: &[&str]) -> Result<Value> {
        execute(s, account, json!({"op":"copy-message","body":{"folder":"in","messages":ids,"value":"p"}}))
    }

    #[test]
    fn undo_after_a_copy_the_mailbox_cannot_name_never_takes_back_an_older_change() {
        let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let (_dir, s, account, _) = mailbox(&["a", "b", "c"]);
        execute(&s, &account, json!({"op":"mail","id":"c","body":{"type":"move","value":"del"}})).unwrap();
        assert_eq!(copy(&s, &account, &["a", "b"]).unwrap()["undoable"], false);
        let why = execute(&s, &account, json!({"op":"undo-mail"})).unwrap_err().to_string();
        assert!(why.contains("can't be undone. Undo again"), "{why}");
        assert_eq!(s.record(&account, "Mail", "c").unwrap()["folder"], "del");
    }

    #[test]
    fn a_copy_leaves_out_what_moved_or_is_gone_and_says_so() {
        let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let (_dir, s, account, asked) = mailbox(&["a", "lost", "c"]);
        s.mail_action(&account, "c", json!({"type":"move","value":"del"})).unwrap();
        let done = copy(&s, &account, &["c", "lost", "a", "never-here"]).unwrap();
        assert_eq!(done["note"], "Copied 1 of 4 messages. The others were moved or deleted.");
        assert_eq!(asked(), ["lost", "a"], "the one in Deleted Items stays out of it");
        assert!(copy(&s, &account, &["c"]).is_err());
        assert!(copy(&s, &account, &["lost"]).is_err());
        assert_eq!(asked(), ["lost", "a", "lost"]);
    }

    #[test]
    fn a_long_copy_goes_in_batches_and_never_asks_for_one_message_twice() {
        let all: Vec<String> = (0..45).map(|i| i.to_string()).collect();
        let made = |part: &[String]| part.iter().map(|r| json!({"remote":r})).collect::<Vec<_>>();
        // The first call runs out of time after three.
        let mut asked: Vec<Vec<String>> = vec![];
        let done = in_batches(&all, |part| {
            let n = if asked.is_empty() { 3 } else { part.len() };
            asked.push(part[..n].to_vec());
            Ok(json!({"copied":made(&part[..n]),"stopped":null,"tried":n}))
        }).unwrap();
        assert_eq!((done.copies.len(), done.stopped, done.gone), (45, None, None));
        assert_eq!(asked.iter().map(Vec::len).collect::<Vec<_>>(), [3, 20, 20, 2]);
        assert_eq!(asked.concat(), all);
        // A failure later on keeps what was copied, and says why it stopped.
        let mut calls = 0;
        let done = in_batches(&all, |part| {
            calls += 1;
            if calls == 2 { Err("Offline.".into()) } else { Ok(json!({"copied":made(part),"tried":part.len()})) }
        }).unwrap();
        assert_eq!((done.copies.len(), done.stopped.as_deref(), calls), (20, Some("Offline."), 2));
        assert!(in_batches(&all, |_| Err("Offline.".into())).is_err());
        // A whole batch gone from the server does not end it.
        for lost in [1, 2, 3] {
            let mut calls = 0;
            let done = in_batches(&all, |part| {
                calls += 1;
                Ok(if calls == lost { json!({"copied":[],"tried":part.len(),"gone":"Gone."}) }
                    else { json!({"copied":made(part),"tried":part.len()}) })
            }).unwrap();
            assert_eq!(done.copies.len(), if lost == 3 { 40 } else { 25 }, "batch {lost}");
            assert_eq!((calls, done.stopped, done.gone.as_deref()), (3, None, Some("Gone.")));
        }
    }
}
