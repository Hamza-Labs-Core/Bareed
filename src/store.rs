use crate::{vault, Result};
use chrono::{DateTime, Utc};
use fernet::Fernet;
use rocksdb::{
    BlockBasedOptions, Cache, Direction, IteratorMode, Options, ReadOptions, Transaction,
    TransactionDB, TransactionDBOptions,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    sync::{Condvar, Mutex},
    time::Duration,
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub const PAGE: usize = 50;
#[derive(Clone, Default, Debug)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    pub unread: bool,
    pub preview: String,
}
#[derive(Clone, Debug, Default)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub provider: String,
    pub folders: Vec<(String, String, String)>,
    /// The signature new messages, replies and forwards start with.
    pub signature: crate::signature::Signature,
    /// The automatic replies setting last read from or saved to Microsoft
    /// (see `autoreply`); null when never read.
    pub auto_replies: Value,
}
pub fn val(v: &Value, path: &str) -> String {
    v.pointer(path)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}
pub fn uid() -> String {
    Uuid::new_v4().simple().to_string()
}
/// A save started from a copy of a draft that has been saved again since.
pub const STALE_DRAFT: &str =
    "This draft was saved again after you opened it. Close it and open the draft again to see the latest version.";
/// A change counter threads can wait on. The store bumps `calendar` on every
/// change to events, calendar lists or calendar visibility, so the reminder
/// clock wakes at once for those and sleeps through mail traffic.
#[derive(Default)]
pub struct Signal {
    /// (changes so far, closed)
    state: Mutex<(u64, bool)>,
    cv: Condvar,
}
impl Signal {
    fn lock(&self) -> std::sync::MutexGuard<'_, (u64, bool)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn bump(&self) {
        let mut s = self.lock();
        s.0 = s.0.wrapping_add(1);
        self.cv.notify_all();
    }
    /// Wakes every waiter for good; used when Bareed shuts down.
    pub fn close(&self) {
        self.lock().1 = true;
        self.cv.notify_all();
    }
    pub fn current(&self) -> u64 {
        self.lock().0
    }
    pub fn closed(&self) -> bool {
        self.lock().1
    }
    /// Waits until the count moves past `seen`, the signal closes or `timeout`
    /// passes. Returns the count and whether the signal is closed.
    pub fn wait(&self, seen: u64, timeout: Duration) -> (u64, bool) {
        let guard = self.lock();
        let (guard, _) = self
            .cv
            .wait_timeout_while(guard, timeout, |s| s.0 == seen && !s.1)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}
thread_local! {
    /// The store (by address) whose calendar signals this thread is holding
    /// back, and whether any were held. See `Store::calendar_batch`.
    static BATCH: std::cell::Cell<Option<(usize, bool)>> = const { std::cell::Cell::new(None) };
}
/// Calendar changes made on this thread are signalled once, on `flush` or
/// when the batch ends, instead of once per event.
pub struct CalendarBatch<'a>(&'a Store);
impl CalendarBatch<'_> {
    /// Signals the changes held so far, if any.
    pub fn flush(&self) {
        let held = BATCH.with(|b| match b.get() {
            Some((store, held)) if store == self.0.address() => {
                b.set(Some((store, false)));
                held
            }
            _ => false,
        });
        if held {
            self.0.calendar.bump();
        }
    }
}
impl Drop for CalendarBatch<'_> {
    fn drop(&mut self) {
        self.flush();
        BATCH.with(|b| b.set(None));
    }
}
pub struct Store {
    db: TransactionDB,
    cipher: Fernet,
    pub root: PathBuf,
    pub revision: AtomicU64,
    /// Bumped on calendar changes only; see `Signal`.
    pub calendar: Signal,
    search_key: [u8; 32],
    /// Per account, bumped when a change to automatic replies starts and
    /// when it is stored; see `store_auto_replies`.
    auto_reply_versions: Mutex<std::collections::HashMap<String, u64>>,
}
type Tx<'a> = Transaction<'a, TransactionDB>;
// Length-prefixed components keep arbitrary provider IDs and folder names distinct.
fn key(parts: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(&(p.len() as u32).to_be_bytes());
        out.extend_from_slice(p.as_bytes());
    }
    out
}
#[cfg(test)]
fn folders() -> Value {
    json!(["Inbox", "Sent", "Archive", "Trash"]
        .map(|name| json!({"id":name,"name":name,"role":name.to_lowercase()})))
}
fn latest_id() -> String {
    format!("{:016x}{}", Utc::now().timestamp_micros(), uid())
}
impl Store {
    #[cfg(test)]
    pub fn test_held_write(&self) {
        self.seed().unwrap();
        let (tx_ready, rx_ready) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let tx = self.db.transaction();
                let k = key(&["settings", "theme"]);
                tx.get_for_update(&k, true).unwrap();
                tx.put(k, b"Dark").unwrap();
                tx_ready.send(()).unwrap();
                held.recv_timeout(std::time::Duration::from_secs(4))
                    .unwrap();
                tx.commit().unwrap();
            });
            rx_ready.recv().unwrap();
            assert_eq!(self.theme().unwrap(), "System");
            assert!(!self
                .mail("sample", "Inbox", "", 0, false, false, &|| false)
                .unwrap()
                .is_empty());
            self.save_item("unrelated", "tasks", json!({"title":"Independent writer"}))
                .unwrap();
            release.send(()).unwrap();
        });
    }
    pub fn open(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        let cipher = vault::open(root)?;
        let mut opts = Options::default();
        opts.create_if_missing(true);
        opts.set_write_buffer_size(2 << 20);
        opts.set_max_write_buffer_number(3);
        opts.set_max_background_jobs(2);
        opts.set_max_open_files(64);
        opts.set_max_total_wal_size(16 << 20);
        let mut table = BlockBasedOptions::default();
        table.set_block_cache(&Cache::new_lru_cache(4 << 20));
        table.set_bloom_filter(10.0, false);
        opts.set_block_based_table_factory(&table);
        let mut txn = TransactionDBOptions::default();
        txn.set_default_lock_timeout(2000);
        let db = TransactionDB::open(&opts, &txn, root.join("mail.rocks"))?;
        let tag_key = key(&["settings", "search-key"]);
        let bytes = match db.get(&tag_key)? {
            Some(e) => cipher
                .decrypt(std::str::from_utf8(&e)?)
                .map_err(|_| "Cannot open search key")?,
            None => {
                let bytes = Zeroizing::new(Fernet::generate_key());
                db.put(&tag_key, cipher.encrypt(bytes.as_bytes()))?;
                bytes.as_bytes().to_vec()
            }
        };
        let search_key = Sha256::digest(Zeroizing::new(bytes).as_slice()).into();
        let store = Self {
            db,
            cipher,
            root: root.to_owned(),
            revision: AtomicU64::new(0),
            calendar: Signal::default(),
            search_key,
            auto_reply_versions: Default::default(),
        };
        // Retire only the built-in account. Keep any user-created drafts and
        // organizer records in the encrypted profile, outside the account list.
        let demo = key(&["account", "sample"]);
        if let Some(data) = store.db.get(&demo)? {
            if store.unpack(&data)?["provider"] == "sample" {
                store.db.delete(demo)?;
            }
        }
        // A token cache that can't be read only means that account signs in again.
        #[cfg(windows)]
        let _ = store.adopt_msal_tokens();
        store.resync_outlook_for_html()?;
        Ok(store)
    }
    /// Bareed 0.5.2 and earlier synced Outlook mail as plain text. Forget each
    /// Outlook account's sync checkpoints once, so the next sync fetches every
    /// message again, with its formatting.
    fn resync_outlook_for_html(&self) -> Result<()> {
        let done = key(&["settings", "outlook-html-bodies"]);
        if self.db.get(&done)?.is_some() {
            return Ok(());
        }
        for row in self.rows(key(&["account"])) {
            let config = self.unpack(&row?.1)?;
            if config["provider"] != "outlook" {
                continue;
            }
            let cursors: Vec<Box<[u8]>> = self
                .rows(key(&["cursor", &val(&config, "/id")]))
                .map(|r| r.map(|(k, _)| k))
                .collect::<std::result::Result<_, _>>()?;
            for cursor in cursors {
                self.db.delete(cursor)?;
            }
        }
        self.db.put(done, b"1")?;
        Ok(())
    }
    /// Bareed 0.4 and earlier kept Microsoft sign-ins in a DPAPI-protected
    /// MSAL cache next to the profile. Carry each Outlook account's refresh
    /// token over once, so upgrading doesn't ask everyone to sign in again,
    /// then clear the old copies. Runs at every open, so a cleanup that
    /// failed (a locked file, say) is simply tried again.
    #[cfg(windows)]
    fn adopt_msal_tokens(&self) -> Result<()> {
        let mut waiting = std::collections::HashSet::new();
        for row in self.rows(key(&["account"])) {
            let config = self.unpack(&row?.1)?;
            let client = val(&config, "/clientId");
            let home = val(&config, "/homeId");
            if config["provider"] != "outlook" || Uuid::parse_str(&client).is_err() || home.is_empty() {
                continue;
            }
            if !config["oauth"]["refreshToken"].is_string() {
                let token = self.read_msal(&client).ok().and_then(|cache| {
                    cache["RefreshToken"].as_object()?.values().find_map(|t| {
                        (t["home_account_id"] == home.as_str() && t["client_id"] == client.as_str())
                            .then(|| t["secret"].as_str().map(str::to_owned))
                            .flatten()
                    })
                });
                let Some(secret) = token else {
                    // Keep the cache for an account whose token can't be read yet.
                    waiting.insert(client);
                    continue;
                };
                let oauth = json!({"oauth":{"refreshToken":secret}});
                self.merge_credentials(&val(&config, "/id"), &oauth, None)?;
            }
            // The token lives only in the encrypted account record now.
            let _ = self.forget_msal_account(&config);
        }
        // Whole caches nobody waits on any more, including entries of
        // mailboxes removed since, and interrupted rewrites.
        for entry in fs::read_dir(&self.root)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix("msal-") else { continue };
            let client = rest.strip_suffix(".tmp").unwrap_or(rest);
            if rest.ends_with(".tmp") || !waiting.contains(client) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    fn read_msal(&self, client: &str) -> Result<Value> {
        let blob = fs::read(self.root.join(format!("msal-{client}")))?;
        Ok(serde_json::from_slice(&vault::unprotect(&blob)?)?)
    }
    /// Removes one account's entries from the old MSAL cache, keeping the
    /// other accounts it holds, and deletes the file once it holds none.
    #[cfg(windows)]
    fn forget_msal_account(&self, config: &Value) -> Result<()> {
        let client = val(config, "/clientId");
        let home = val(config, "/homeId");
        if config["provider"] != "outlook" || Uuid::parse_str(&client).is_err() || home.is_empty() {
            return Ok(());
        }
        let path = self.root.join(format!("msal-{client}"));
        if !path.exists() {
            return Ok(());
        }
        let mut cache = self.read_msal(&client)?;
        let mut left = 0;
        for section in ["AccessToken", "RefreshToken", "IdToken", "Account"] {
            if let Some(entries) = cache[section].as_object_mut() {
                entries.retain(|_, e| e["home_account_id"] != home.as_str());
                left += entries.len();
            }
        }
        if left == 0 {
            fs::remove_file(&path)?;
            return Ok(());
        }
        let plain = Zeroizing::new(cache.to_string().into_bytes());
        let tmp = path.with_extension("tmp");
        let written = vault::protect(&plain)
            .and_then(|blob| Ok(fs::write(&tmp, &*blob)?))
            .and_then(|()| Ok(fs::rename(&tmp, &path)?));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }
    fn pack(&self, v: &Value) -> Vec<u8> {
        self.cipher.encrypt(v.to_string().as_bytes()).into_bytes()
    }
    fn unpack(&self, bytes: &[u8]) -> Result<Value> {
        let plain = Zeroizing::new(
            self.cipher
                .decrypt(std::str::from_utf8(bytes)?)
                .map_err(|_| "Cannot authenticate cached record")?,
        );
        Ok(serde_json::from_slice(&plain)?)
    }
    fn rows(
        &self,
        prefix: Vec<u8>,
    ) -> impl Iterator<Item = std::result::Result<(Box<[u8]>, Box<[u8]>), rocksdb::Error>> + '_
    {
        let mut opts = ReadOptions::default();
        let mut upper = prefix.clone();
        while upper.last() == Some(&255) {
            upper.pop();
        }
        if let Some(last) = upper.last_mut() {
            *last += 1;
            opts.set_iterate_upper_bound(upper);
        }
        opts.set_iterate_lower_bound(prefix.clone());
        self.db
            .iterator_opt(IteratorMode::From(&prefix, Direction::Forward), opts)
    }
    fn commit(&self, tx: Tx) -> Result<()> {
        tx.commit()?;
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }
    fn record_key(account: &str, kind: &str, id: &str) -> Vec<u8> {
        key(&["record", account, kind, id])
    }
    #[cfg(test)]
    pub fn seed(&self) -> Result<()> {
        if self.db.get(key(&["account", "sample"]))?.is_some() {
            return Ok(());
        }
        let tx = self.db.transaction();
        tx.put(key(&["account","sample"]),self.pack(&json!({"id":"sample","email":"Sample mailbox","provider":"sample","folders":folders()})))?;
        let rows: Vec<Value> = serde_json::from_str(include_str!("../assets/sample.json"))?;
        for row in rows {
            let id = row["id"].to_string();
            let sender = val(&row, "/sender");
            let body = ["body", "steps", "closing"]
                .iter()
                .filter_map(|k| row[*k].as_array())
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n\n");
            let msg = json!({"id":id,"folder":"Inbox","subject":row["subject"],"isRead":row["unread"]==false,"flagged":row["liked"],"categories":[],
                           "from":{"emailAddress":{"name":sender,"address":format!("{}@example.com",sender.to_lowercase().replace(' ',"."))}},
                           "body":{"content":body},"receivedDateTime":(Utc::now()-chrono::Duration::hours(row["id"].as_i64().unwrap_or(1))).to_rfc3339()});
            self.write_mail(&tx, "sample", &id, None, &msg)?;
        }
        for (kind, v) in [
            (
                "people",
                json!({"displayName":"Nina Novak","emailAddresses":[{"address":"nina.novak@example.com"}]}),
            ),
            (
                "tasks",
                json!({"title":"Confirm lunch with Nina","status":"notStarted"}),
            ),
            (
                "calendar",
                json!({"subject":"Family dinner planning","start":{"dateTime":format!("{}T18:00:00Z",Utc::now().date_naive())},"end":{"dateTime":format!("{}T18:30:00Z",Utc::now().date_naive())}}),
            ),
            (
                "Rules",
                json!({"name":"Flag reservations","mode":"all","enabled":true,"stop":false,"conditions":[{"field":"subject","op":"wildcard","value":"*reservation*"}],"actions":[{"type":"flag"}],"exceptions":[]}),
            ),
        ] {
            let mut item = v;
            let id = latest_id();
            item["id"] = json!(id);
            tx.put(Self::record_key("sample", kind, &id), self.pack(&item))?;
        }
        self.commit(tx)
    }
    pub fn accounts(&self) -> Result<Vec<Account>> {
        let mut out = vec![];
        for row in self.rows(key(&["account"])) {
            let v = self.unpack(&row?.1)?;
            let id = val(&v, "/id");
            out.push(Account {
                signature: self.signature(&id)?,
                auto_replies: self.auto_replies(&id)?,
                id,
                email: val(&v, "/email"),
                provider: val(&v, "/provider"),
                folders: v["folders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|f| (val(f, "/id"), val(f, "/name"), val(f, "/role")))
                    .collect(),
            });
        }
        Ok(out)
    }
    pub fn config(&self, account: &str) -> Result<Value> {
        self.unpack(
            &self
                .db
                .get(key(&["account", account]))?
                .ok_or("Account not found")?,
        )
    }
    #[cfg(test)]
    pub fn save_config(&self, id: &str, config: &Value) -> Result<()> {
        let tx = self.db.transaction();
        tx.put(key(&["account", id]), self.pack(config))?;
        self.commit(tx)
    }
    /// Saves rotated sign-in tokens from a provider job into the account
    /// record. A mailbox removed meanwhile stays removed.
    /// `previous` is the refresh token the job started from. If the account
    /// holds a different one by now (a reconnect, or another job's rotation),
    /// that newer sign-in wins and this patch is dropped.
    pub fn merge_credentials(&self, account: &str, patch: &Value, previous: Option<&str>) -> Result<()> {
        let k = key(&["account", account]);
        let tx = self.db.transaction();
        let Some(raw) = tx.get_for_update(&k, true)? else {
            return Ok(());
        };
        let mut config = self.unpack(&raw)?;
        if config["oauth"]["refreshToken"].as_str() != previous {
            return Ok(());
        }
        for (name, value) in patch.as_object().ok_or("Invalid credentials")? {
            if !matches!(name.as_str(), "oauth") {
                return Err("Unexpected credential field".into());
            }
            config[name] = value.clone();
        }
        tx.put(k, self.pack(&config))?;
        self.commit(tx)
    }
    pub fn connect_account(&self, mut config: Value) -> Result<String> {
        let provider = val(&config, "/provider");
        let identity = if provider == "outlook" {
            val(&config, "/homeId")
        } else {
            json!([
                val(&config, "/imapHost").to_lowercase(),
                config["imapPort"].to_string(),
                config["username"]
            ])
            .to_string()
        };
        if identity.is_empty() {
            return Err("Provider did not identify this account".into());
        }
        let lookup = key(&[
            "identity",
            &provider,
            &format!("{:x}", Sha256::digest(identity.as_bytes())),
        ]);
        let tx = self.db.transaction();
        let id = tx
            .get_for_update(&lookup, true)?
            .map(String::from_utf8)
            .transpose()?
            .unwrap_or_else(uid);
        config["id"] = json!(id);
        tx.put(lookup, id.as_bytes())?;
        tx.put(key(&["account", &id]), self.pack(&config))?;
        self.commit(tx)?;
        Ok(id)
    }
    /// Deletes a mailbox and everything cached for it in one transaction.
    /// Callers must hold the account's sync claims so no sync writes behind it.
    pub fn remove_account(&self, account: &str) -> Result<()> {
        let tx = self.db.transaction();
        let k = key(&["account", account]);
        let config = self.unpack(&tx.get_for_update(&k, true)?.ok_or("Account not found")?)?;
        tx.delete(&k)?;
        for family in [
            "auto-replies", "brief", "calendars", "cursor", "dirty", "label", "list", "organizer-version", "pending", "record",
            "reminded", "remote", "search", "sequence", "signature",
        ] {
            for row in self.rows(key(&[family, account])) {
                tx.delete(row?.0)?;
            }
        }
        for row in self.rows(key(&["identity", &val(&config, "/provider")])) {
            let (k, v) = row?;
            if &*v == account.as_bytes() {
                tx.delete(k)?;
            }
        }
        self.commit(tx)?;
        self.calendar.bump();
        // A mailbox removed before Bareed ever adopted its old sign-in.
        #[cfg(windows)]
        let _ = self.forget_msal_account(&config);
        Ok(())
    }
    pub fn change_folders(
        &self,
        account: &str,
        replace: Option<&Value>,
        new_name: Option<&str>,
    ) -> Result<()> {
        let k = key(&["account", account]);
        let tx = self.db.transaction();
        let mut config = self.unpack(&tx.get_for_update(&k, true)?.ok_or("Account missing")?)?;
        if let Some(rows) = replace {
            config["folders"] = rows.clone();
        }
        if let Some(name) = new_name {
            let folders = config["folders"].as_array_mut().ok_or("Invalid folders")?;
            if folders
                .iter()
                .any(|f| val(f, "/name").eq_ignore_ascii_case(name))
            {
                return Err("Folder already exists".into());
            }
            folders.push(json!({"id":name,"name":name,"role":""}));
        }
        tx.put(k, self.pack(&config))?;
        self.commit(tx)
    }
    pub fn organizer_version(&self, account: &str, kind: &str) -> Result<Vec<u8>> {
        Ok(self
            .db
            .get(key(&["organizer-version", account, kind]))?
            .unwrap_or_default())
    }
    fn mark_organizer_edit(tx: &Tx, account: &str, kind: &str) -> Result<()> {
        if matches!(kind, "calendar" | "people" | "tasks") {
            tx.put(key(&["organizer-version", account, kind]), uid().as_bytes())?;
        }
        Ok(())
    }
    // A user edit made after fetching began takes precedence over every stale response.
    pub fn cache_organizer(
        &self,
        account: &str,
        kind: &str,
        version: &[u8],
        id: &str,
        item: Option<&Value>,
    ) -> Result<()> {
        let tx = self.db.transaction();
        let actual = tx
            .get_for_update(key(&["organizer-version", account, kind]), true)?
            .unwrap_or_default();
        if actual != version {
            return Ok(());
        }
        let k = Self::record_key(account, kind, id);
        if let Some(item) = item {
            if let Some(old) = tx.get_for_update(&k, true)? {
                if self.unpack(&old)? == *item {
                    return Ok(());
                }
            }
            tx.put(k, self.pack(item))?;
        } else {
            tx.delete(k)?;
        }
        self.commit(tx)?;
        self.changed(kind);
        Ok(())
    }
    fn changed(&self, kind: &str) {
        if kind == "calendar" {
            self.calendar_changed();
        }
    }
    fn address(&self) -> usize {
        self as *const Self as usize
    }
    /// Wakes the reminder clock, unless this thread is batching changes.
    fn calendar_changed(&self) {
        let held = BATCH.with(|b| match b.get() {
            Some((store, _)) if store == self.address() => {
                b.set(Some((store, true)));
                true
            }
            _ => false,
        });
        if !held {
            self.calendar.bump();
        }
    }
    /// Starts holding back calendar change signals made on this thread, for
    /// a provider refresh that writes many events. Other threads (the user's
    /// edits, visibility changes) still signal at once.
    pub fn calendar_batch(&self) -> CalendarBatch<'_> {
        BATCH.with(|b| b.set(Some((self.address(), false))));
        CalendarBatch(self)
    }
    pub fn prune_organizer(
        &self,
        account: &str,
        kind: &str,
        version: &[u8],
        seen: &std::collections::HashSet<String>,
        covered: &dyn Fn(&Value) -> bool,
    ) -> Result<()> {
        for row in self.rows(key(&["record", account, kind])) {
            let v = self.unpack(&row?.1)?;
            let id = val(&v, "/id");
            if !seen.contains(&id) && covered(&v) {
                self.cache_organizer(account, kind, version, &id, None)?;
            }
        }
        Ok(())
    }
    /// Keeps what Microsoft said about a message's meeting on the message,
    /// so the answer buttons need asking once. A later sync keeps it too.
    pub fn note_meeting(&self, account: &str, id: &str, meeting: &Value) -> Result<()> {
        let tx = self.db.transaction();
        let k = Self::record_key(account, "Mail", id);
        let mut msg = self.unpack(&tx.get_for_update(&k, true)?.ok_or("This item is no longer available.")?)?;
        if msg["meeting"] == *meeting {
            return Ok(());
        }
        msg["meeting"] = meeting.clone();
        tx.put(k, self.pack(&msg))?;
        self.commit(tx)
    }
    pub fn record(&self, account: &str, kind: &str, id: &str) -> Result<Value> {
        self.unpack(
            &self
                .db
                .get(Self::record_key(account, kind, id))?
                .ok_or("This item is no longer available.")?,
        )
    }
    fn tokens(&self, text: &str) -> BTreeSet<String> {
        use hmac::{Hmac, Mac};
        let chars: Vec<_> = text.to_lowercase().chars().collect();
        chars
            .windows(3)
            .map(|w| {
                let mut tag = Hmac::<Sha256>::new_from_slice(&self.search_key).unwrap();
                tag.update(w.iter().collect::<String>().as_bytes());
                format!("{:x}", tag.finalize().into_bytes())[..20].to_owned()
            })
            .collect()
    }
    fn listing(&self, account: &str, id: &str, msg: &Value) -> (Vec<Vec<u8>>, Value) {
        let folder = val(msg, "/folder");
        let date = val(msg, "/receivedDateTime");
        let stamp = DateTime::parse_from_rfc3339(&date)
            .map(|d| d.timestamp_micros())
            .unwrap_or(0);
        let sort = format!("{:016x}", !(stamp.max(0) as u64));
        let mut sender = val(msg, "/from/emailAddress/name");
        let address = val(msg, "/from/emailAddress/address");
        if sender.is_empty() {
            sender = address.clone();
        }
        let title = val(msg, "/subject");
        let preview: String = msg
            .pointer("/body/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(120)
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
        let brief = json!({"id":id,"title":title,"sender":sender,"address":address,"date":date,"read":msg["isRead"],"preview":preview});
        let mut keys = vec![key(&["list", account, &folder, &sort, id])];
        if msg["flagged"] == true {
            keys.push(key(&["list", account, "@star", &sort, id]));
        }
        for cat in msg["categories"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            keys.push(key(&["label", account, cat, &sort, id]));
        }
        for t in self.tokens(&format!("{title} {sender} {address}")) {
            keys.push(key(&["search", account, &folder, &t, &sort, id]));
        }
        (keys, brief)
    }
    fn write_mail(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        old: Option<&Value>,
        msg: &Value,
    ) -> Result<()> {
        if let Some(old) = old {
            for k in self.listing(account, id, old).0 {
                tx.delete(k)?;
            }
        }
        let (keys, brief) = self.listing(account, id, msg);
        let encoded = self.pack(&brief);
        let summary_key = key(&["brief", account, id]);
        tx.put(&summary_key, encoded)?;
        for k in keys {
            tx.put(k, &summary_key)?;
        }
        tx.put(Self::record_key(account, "Mail", id), self.pack(msg))?;
        Ok(())
    }
    pub fn mail(
        &self,
        account: &str,
        folder: &str,
        query: &str,
        page: usize,
        flagged: bool,
        label: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        let query = query.to_lowercase();
        let tokens = self.tokens(&query);
        let prefix = if !flagged && !label && !tokens.is_empty() {
            // Probe a few entries per trigram to choose a selective posting list.
            // Actual matches are always verified against the authenticated summary.
            let mut best = Vec::new();
            let mut smallest = usize::MAX;
            for token in tokens.iter().take(128) {
                let prefix = key(&["search", account, folder, token]);
                let n = self.rows(prefix.clone()).take(smallest.min(16)).count();
                if n < smallest {
                    smallest = n;
                    best = prefix;
                }
                if n == 0 {
                    break;
                }
            }
            best
        } else {
            key(&[
                if label { "label" } else { "list" },
                account,
                if flagged { "@star" } else { folder },
            ])
        };
        let mut out = vec![];
        let mut skip = page * PAGE;
        let snapshot = self.db.snapshot();
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
            if cancelled() {
                break;
            }
            let ptr = hit?.1;
            if query.is_empty() && skip > 0 {
                skip -= 1;
                continue;
            }
            let Some(bytes) = snapshot.get(ptr)? else {
                continue;
            };
            let v = self.unpack(&bytes)?;
            let title = val(&v, "/title");
            let sender = val(&v, "/sender");
            if !query.is_empty()
                && ![&title, &sender, &val(&v, "/address")]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
            {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            out.push(Entry {
                id: val(&v, "/id"),
                title,
                subtitle: sender,
                meta: val(&v, "/date").chars().take(10).collect(),
                unread: v["read"] != true,
                preview: val(&v, "/preview"),
            });
            if out.len() > PAGE {
                break;
            }
        }
        Ok(out)
    }
    pub fn month(&self,account:&str,date:chrono::NaiveDate,query:&str,cancelled:&dyn Fn()->bool)->Result<crate::calendar::Month>{
        // Events in calendars switched off in the calendar list stay out of the grid.
        let hidden=self.hidden_calendars(account)?;
        let events=self.rows(key(&["record",account,"calendar"])).take_while(|_|!cancelled()).map(|row| self.unpack(&row?.1))
            .filter(|v| v.as_ref().map_or(true, |v| !hidden.contains(&val(v,"/calendarId"))));
        let mut month=crate::calendar::month(date,query,events)?;
        month.calendars=self.calendars(account)?.iter().map(|c| crate::calendar::Source::from(c,&hidden)).collect();
        Ok(month)
    }
    /// Every stored event of one account (or of the local calendar).
    pub fn events(&self, account: &str) -> Result<Vec<Value>> {
        self.rows(key(&["record", account, "calendar"])).map(|row| self.unpack(&row?.1)).collect()
    }
    /// The account's calendars as the provider last listed them.
    pub fn calendars(&self, account: &str) -> Result<Vec<Value>> {
        Ok(match self.db.get(key(&["calendars", account, "list"]))? {
            Some(data) => self.unpack(&data)?.as_array().cloned().unwrap_or_default(),
            None => vec![],
        })
    }
    pub fn set_calendars(&self, account: &str, list: &Value) -> Result<()> {
        if !list.is_array() {
            return Err("Microsoft returned an incomplete calendar list.".into());
        }
        let tx = self.db.transaction();
        let k = key(&["calendars", account, "list"]);
        if let Some(old) = tx.get_for_update(&k, true)? {
            if self.unpack(&old)? == *list {
                return Ok(());
            }
        }
        tx.put(k, self.pack(list))?;
        self.commit(tx)?;
        self.calendar_changed();
        Ok(())
    }
    pub fn hidden_calendars(&self, account: &str) -> Result<std::collections::HashSet<String>> {
        Ok(match self.db.get(key(&["calendars", account, "hidden"]))? {
            Some(data) => serde_json::from_slice::<Vec<String>>(&data)?.into_iter().collect(),
            None => Default::default(),
        })
    }
    /// Switches one calendar on or off in the calendar view.
    pub fn show_calendar(&self, account: &str, id: &str, shown: bool) -> Result<()> {
        let tx = self.db.transaction();
        let k = key(&["calendars", account, "hidden"]);
        let mut hidden: BTreeSet<String> = match tx.get_for_update(&k, true)? {
            Some(data) => serde_json::from_slice(&data)?,
            None => BTreeSet::new(),
        };
        if shown {
            hidden.remove(id);
        } else {
            hidden.insert(id.to_owned());
        }
        tx.put(k, serde_json::to_vec(&hidden)?)?;
        self.commit(tx)?;
        self.calendar.bump();
        Ok(())
    }
    /// Reminders already shown for one account, kept across restarts.
    pub fn reminded(&self, account: &str) -> Result<std::collections::HashSet<String>> {
        let prefix = key(&["reminded", account]);
        let mut out = std::collections::HashSet::new();
        for row in self.rows(prefix.clone()) {
            let (k, _) = row?;
            let rest = &k[prefix.len()..];
            if rest.len() >= 4 {
                out.insert(String::from_utf8_lossy(&rest[4..]).into_owned());
            }
        }
        Ok(out)
    }
    /// Records a reminder as shown. Not a user change: the revision stays, so
    /// the views do not redraw for it.
    pub fn mark_reminded(&self, account: &str, reminder: &str, end: DateTime<Utc>) -> Result<()> {
        self.db.put(key(&["reminded", account, reminder]), end.timestamp().to_be_bytes())?;
        Ok(())
    }
    /// Forgets shown reminders of events that ended before `before`.
    pub fn forget_reminded(&self, before: DateTime<Utc>) -> Result<()> {
        for row in self.rows(key(&["reminded"])) {
            let (k, v) = row?;
            let end = i64::from_be_bytes(v.as_ref().try_into().unwrap_or([0; 8]));
            if end < before.timestamp() {
                self.db.delete(k)?;
            }
        }
        Ok(())
    }
    pub fn sync_minutes(&self)->Result<i32>{
        Ok(match self.db.get(key(&["settings","sync-minutes"]))?.as_deref() {
            Some([v @ (0|1|5|15)])=>*v as i32,_=>1,
        })
    }
    pub fn set_sync_minutes(&self,n:i32)->Result<()>{
        if !matches!(n,0|1|5|15){return Err("Unsupported sync interval".into())}
        self.db.put(key(&["settings","sync-minutes"]),[n as u8])?;
        Ok(())
    }
    pub fn items(
        &self,
        account: &str,
        kind: &str,
        query: &str,
        page: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        let mut out = vec![];
        let mut skip = page * PAGE;
        let query = query.to_lowercase();
        for hit in self.rows(key(&["record", account, kind])) {
            if cancelled() {
                break;
            }
            let v = self.unpack(&hit?.1)?;
            let (title, subtitle) = match kind {
                "Rules" => (
                    val(&v, "/name"),
                    format!(
                        "{} · {}",
                        if v["enabled"] == true {
                            "Enabled"
                        } else {
                            "Disabled"
                        },
                        val(&v, "/conditions/0/value")
                    ),
                ),
                "people" => (
                    val(&v, "/displayName"),
                    val(&v, "/emailAddresses/0/address"),
                ),
                "tasks" => (val(&v, "/title"), val(&v, "/status")),
                "calendar" => (val(&v, "/subject"), val(&v, "/start/dateTime")),
                _ => (val(&v, "/subject"), val(&v, "/to")),
            };
            if !format!("{title} {subtitle}")
                .to_lowercase()
                .contains(&query)
            {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            out.push(Entry {
                id: val(&v, "/id"),
                title,
                subtitle,
                ..Default::default()
            });
            if out.len() > PAGE {
                break;
            }
        }
        Ok(out)
    }
    /// An account's signature, kept encrypted like its other settings.
    pub fn signature(&self, account: &str) -> Result<crate::signature::Signature> {
        match self.db.get(key(&["signature", account]))? {
            Some(raw) => Ok(serde_json::from_value(self.unpack(&raw)?)?),
            None => Ok(Default::default()),
        }
    }
    pub fn set_signature(&self, account: &str, signature: &crate::signature::Signature) -> Result<()> {
        self.put_account_setting("signature", account, &serde_json::to_value(signature)?)
    }
    /// The automatic replies setting last read from or saved to Microsoft.
    pub fn auto_replies(&self, account: &str) -> Result<Value> {
        match self.db.get(key(&["auto-replies", account]))? {
            Some(raw) => self.unpack(&raw),
            None => Ok(Value::Null),
        }
    }
    pub fn set_auto_replies(&self, account: &str, setting: &Value) -> Result<()> {
        self.put_account_setting("auto-replies", account, setting)
    }
    /// The automatic replies version of `account` now: a read started at
    /// this version may store what it read only while it is still current.
    pub fn auto_reply_version(&self, account: &str) -> u64 {
        self.auto_reply_versions.lock().unwrap().get(account).copied().unwrap_or(0)
    }
    /// A change to `account`'s automatic replies is about to be sent: reads
    /// already under way can no longer be trusted.
    pub fn begin_auto_reply_change(&self, account: &str) -> u64 {
        let mut versions = self.auto_reply_versions.lock().unwrap();
        let v = versions.entry(account.to_owned()).or_insert(0);
        *v += 1;
        *v
    }
    /// Stores a setting Microsoft returned. `read_at` is the version a read
    /// started at (None for a change the user made, which always stores and
    /// makes a new version). Returns whether it was stored and the version
    /// it stands at; a read overtaken by a change is not stored.
    pub fn store_auto_replies(&self, account: &str, setting: &Value, read_at: Option<u64>) -> Result<(bool, u64)> {
        let mut versions = self.auto_reply_versions.lock().unwrap();
        let v = versions.entry(account.to_owned()).or_insert(0);
        if read_at.is_some_and(|seen| seen != *v) {
            return Ok((false, *v));
        }
        self.set_auto_replies(account, setting)?;
        if read_at.is_none() {
            *v += 1;
        }
        Ok((true, *v))
    }
    /// Writes one encrypted per-account setting, only while the account exists.
    fn put_account_setting(&self, family: &str, account: &str, v: &Value) -> Result<()> {
        let tx = self.db.transaction();
        if tx.get_for_update(key(&["account", account]), true)?.is_none() {
            return Err("Account not found".into());
        }
        tx.put(key(&[family, account]), self.pack(v))?;
        self.commit(tx)
    }
    pub fn theme(&self) -> Result<String> {
        Ok(self
            .db
            .get(key(&["settings", "theme"]))?
            .and_then(|s| String::from_utf8(s).ok())
            .unwrap_or_else(|| "System".into()))
    }
    pub fn set_theme(&self, v: &str) -> Result<()> {
        self.db.put(key(&["settings", "theme"]), v.as_bytes())?;
        Ok(())
    }
    fn queued(&self, tx: &Tx, account: &str, id: &str, action: &Value) -> Result<()> {
        let seq_key = key(&["sequence", account]);
        let prev = tx
            .get_for_update(&seq_key, true)?
            .map(|b| b.try_into().map(u64::from_be_bytes))
            .transpose()
            .map_err(|_| "Invalid queue sequence")?
            .unwrap_or(0);
        let seq = prev.checked_add(1).ok_or("Queue sequence overflow")?;
        tx.put(seq_key, seq.to_be_bytes())?;
        let dirty = key(&["dirty", account, id]);
        let count = tx
            .get_for_update(&dirty, true)?
            .map(|b| b.try_into().map(u64::from_be_bytes))
            .transpose()
            .map_err(|_| "Invalid queue count")?
            .unwrap_or(0);
        tx.put(dirty, (count + 1).to_be_bytes())?;
        tx.put(
            key(&["pending", account, &format!("{seq:016x}")]),
            self.pack(&json!({"message":id,"action":action,"sequence":seq})),
        )?;
        Ok(())
    }
    fn apply(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        msg: &mut Value,
        action: &Value,
    ) -> Result<()> {
        let (field, value) = match val(action, "/type").as_str() {
            "mark read" => ("isRead", json!(true)),
            "mark unread" => ("isRead", json!(false)),
            "flag" => ("flagged", json!(true)),
            "unflag" => ("flagged", json!(false)),
            "move" => ("folder", action["value"].clone()),
            "categorize" => {
                let mut cats = msg["categories"].as_array().cloned().unwrap_or_default();
                if !cats.contains(&action["value"]) {
                    cats.push(action["value"].clone());
                }
                ("categories", json!(cats))
            }
            _ => return Err("Unknown mail action".into()),
        };
        if msg[field] != value {
            msg[field] = value;
            if account != "sample" {
                self.queued(tx, account, id, action)?;
            }
        }
        Ok(())
    }
    pub fn mail_action(&self, account: &str, id: &str, action: Value) -> Result<()> {
        let tx = self.db.transaction();
        let bytes = tx
            .get_for_update(Self::record_key(account, "Mail", id), true)?
            .ok_or("Message not found")?;
        let old = self.unpack(&bytes)?;
        let mut msg = old.clone();
        self.apply(&tx, account, id, &mut msg, &action)?;
        if old != msg {
            self.write_mail(&tx, account, id, Some(&old), &msg)?;
        }
        self.commit(tx)
    }
    /// Keeps the files downloaded for a message (and notes on any skipped),
    /// unless the message changed remote copy in the meantime.
    pub fn set_attachments(&self, account: &str, id: &str, remote: &str, files: Value, skipped: Value) -> Result<()> {
        let tx = self.db.transaction();
        let bytes = tx
            .get_for_update(Self::record_key(account, "Mail", id), true)?
            .ok_or("This message is no longer available.")?;
        let old = self.unpack(&bytes)?;
        if val(&old, "/remote") != remote {
            return Err("This message moved while its attachments downloaded. Try again.".into());
        }
        let mut msg = old.clone();
        msg["attachments"] = files;
        msg["attachmentsSkipped"] = skipped;
        self.write_mail(&tx, account, id, Some(&old), &msg)?;
        self.commit(tx)
    }
    pub fn save_item(&self, account: &str, kind: &str, item: Value) -> Result<String> {
        Ok(val(&self.store_item(account, kind, item, false)?, "/id"))
    }
    /// Stores an item. A draft carrying `revision` is stored only if that is
    /// still its stored revision; every stored draft gets the next one.
    pub fn store_item(
        &self,
        account: &str,
        kind: &str,
        mut item: Value,
        claim: bool,
    ) -> Result<Value> {
        let id = item["id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(latest_id);
        let k = Self::record_key(account, kind, &id);
        let tx = self.db.transaction();
        Self::mark_organizer_edit(&tx, account, kind)?;
        if let Some(data) = tx.get_for_update(&k, true)? {
            let old = self.unpack(&data)?;
            if old["delivery"].is_string() {
                return Err("Check this draft's delivery status before editing.".into());
            }
            if kind == "drafts" {
                // A save names the revision its form started from; any other
                // save since then wins, and this one is refused whole.
                let current = old["revision"].as_u64().unwrap_or(0);
                if let Some(expected) = item.get("revision") {
                    if expected.as_u64() != Some(current) {
                        return Err(STALE_DRAFT.into());
                    }
                }
                item["revision"] = json!(current + 1);
                for field in ["attachments", "html"] {
                    if item.get(field).is_none() {
                        if let Some(v) = old.get(field) {
                            item[field] = v.clone();
                        }
                    }
                }
            }
        } else if kind == "drafts" && item["id"].is_string() {
            return Err("Draft no longer exists.".into());
        } else if kind == "drafts" {
            item["revision"] = json!(1);
        }
        item["id"] = json!(id);
        if claim {
            item["delivery"] = json!("sending");
        }
        tx.put(k, self.pack(&item))?;
        self.commit(tx)?;
        self.changed(kind);
        Ok(item)
    }
    pub fn remove(&self, account: &str, kind: &str, id: &str) -> Result<()> {
        let tx = self.db.transaction();
        Self::mark_organizer_edit(&tx, account, kind)?;
        let k = Self::record_key(account, kind, id);
        let bytes = tx
            .get_for_update(&k, true)?
            .ok_or("Item no longer exists")?;
        if self.unpack(&bytes)?["delivery"] == "sending" {
            return Err("Submission is in progress".into());
        }
        tx.delete(k)?;
        self.commit(tx)?;
        self.changed(kind);
        Ok(())
    }
    #[cfg(test)]
    pub fn ingest(&self, account: &str, id: &str, msg: Value, rules: &[Value]) -> Result<()> {
        let tx = self.db.transaction();
        let k = Self::record_key(account, "Mail", id);
        if tx.get_for_update(&k, true)?.is_some() {
            return Ok(());
        }
        let mut msg = msg;
        msg["id"] = json!(id);
        for action in crate::rules::actions(rules, &msg) {
            self.apply(&tx, account, id, &mut msg, &action)?;
        }
        self.write_mail(&tx, account, id, None, &msg)?;
        self.commit(tx)
    }
    pub fn rules(&self, account: &str) -> Result<Vec<Value>> {
        self.rows(key(&["record", account, "Rules"]))
            .map(|r| self.unpack(&r?.1))
            .collect()
    }
    pub fn run_rules(&self, account: &str, folder: &str) -> Result<usize> {
        let rules = self.rules(account)?;
        let mut matched = 0;
        for row in self.rows(key(&["list", account, folder])) {
            let ptr = row?.1;
            let Some(brief) = self.db.get(ptr)? else {
                continue;
            };
            let id = val(&self.unpack(&brief)?, "/id");
            let tx = self.db.transaction();
            let Some(data) = tx.get_for_update(Self::record_key(account, "Mail", &id), true)?
            else {
                continue;
            };
            let old = self.unpack(&data)?;
            if old["folder"] != folder {
                continue;
            }
            let mut msg = old.clone();
            let actions = crate::rules::actions(&rules, &msg);
            if actions.is_empty() {
                continue;
            }
            matched += 1;
            for a in actions {
                self.apply(&tx, account, &id, &mut msg, &a)?;
            }
            if old != msg {
                self.write_mail(&tx, account, &id, Some(&old), &msg)?;
                self.commit(tx)?;
            }
        }
        Ok(matched)
    }
    #[cfg(test)]
    pub fn pending(&self, account: &str) -> Result<Vec<(Vec<u8>, Value)>> {
        self.pending_after(account, None)
    }
    pub fn pending_after(
        &self,
        account: &str,
        after: Option<&[u8]>,
    ) -> Result<Vec<(Vec<u8>, Value)>> {
        let prefix = key(&["pending", account]);
        let mut opts = ReadOptions::default();
        opts.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let from = after.unwrap_or(&prefix);
        self.db
            .iterator_opt(IteratorMode::From(from, Direction::Forward), opts)
            .filter(|row| {
                row.as_ref()
                    .map_or(true, |(k, _)| Some(k.as_ref()) != after)
            })
            .take(100)
            .map(|row| {
                let (k, v) = row?;
                Ok((k.to_vec(), self.unpack(&v)?))
            })
            .collect()
    }
    pub fn remote_id(&self, account: &str, remote: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .get(key(&["remote", account, remote]))?
            .map(String::from_utf8)
            .transpose()?)
    }
    pub fn cursors(&self, account: &str) -> Result<Value> {
        let mut cursors = json!({});
        for row in self.rows(key(&["cursor", account])) {
            let item = self.unpack(&row?.1)?;
            cursors[val(&item, "/folder")] = item["value"].clone();
        }
        Ok(cursors)
    }
    pub fn set_cursor(&self, account: &str, folder: &str, value: &Value) -> Result<()> {
        self.db.put(
            key(&["cursor", account, folder]),
            self.pack(&json!({"folder":folder,"value":value})),
        )?;
        Ok(())
    }
    pub fn remove_remote(&self, account: &str, folder: &str, remote: &str) -> Result<()> {
        let tx = self.db.transaction();
        let rk = key(&["remote", account, remote]);
        let Some(ptr) = tx.get_for_update(&rk, true)? else {
            return Ok(());
        };
        let id = String::from_utf8(ptr)?;
        let mk = Self::record_key(account, "Mail", &id);
        let Some(row) = tx.get_for_update(&mk, true)? else {
            return Ok(());
        };
        let msg = self.unpack(&row)?;
        if msg["folder"] != folder
            || msg["remote"] != remote
            || tx.get(key(&["dirty", account, &id]))?.is_some()
        {
            return Ok(());
        }
        for k in self.listing(account, &id, &msg).0 {
            tx.delete(k)?;
        }
        tx.delete(mk)?;
        tx.delete(key(&["brief", account, &id]))?;
        tx.delete(rk)?;
        self.commit(tx)
    }
    pub fn ack(&self, account: &str, id: &str, k: &[u8], remote: &str) -> Result<()> {
        let tx = self.db.transaction();
        let mk = Self::record_key(account, "Mail", id);
        let mut msg = self.unpack(
            &tx.get_for_update(&mk, true)?
                .ok_or("Pending message disappeared")?,
        )?;
        if tx.get_for_update(k, true)?.is_none() {
            return Ok(());
        }
        let old = val(&msg, "/remote");
        if old != remote {
            tx.delete(key(&["remote", account, &old]))?;
            tx.put(key(&["remote", account, remote]), id.as_bytes())?;
            msg["remote"] = json!(remote);
            tx.put(mk, self.pack(&msg))?;
        }
        let dirty = key(&["dirty", account, id]);
        let bytes = tx
            .get_for_update(&dirty, true)?
            .ok_or("Missing queue count")?;
        let count = u64::from_be_bytes(bytes.try_into().map_err(|_| "Invalid queue count")?);
        if count <= 1 {
            tx.delete(dirty)?;
        } else {
            tx.put(dirty, (count - 1).to_be_bytes())?;
        }
        tx.delete(k)?;
        self.commit(tx)
    }
    pub fn merge_remote(
        &self,
        account: &str,
        remote: &str,
        patch: &Value,
        rules: &[Value],
    ) -> Result<()> {
        let tx = self.db.transaction();
        let rk = key(&["remote", account, remote]);
        let id = tx
            .get_for_update(&rk, true)?
            .map(String::from_utf8)
            .transpose()?
            .unwrap_or_else(uid);
        let mk = Self::record_key(account, "Mail", &id);
        let old = tx
            .get_for_update(&mk, true)?
            .map(|b| self.unpack(&b))
            .transpose()?;
        if old.is_some() && tx.get(key(&["dirty", account, &id]))?.is_some() {
            return Ok(());
        }
        if let (Some(previous), Some(changes)) = (&old, patch.as_object()) {
            if changes
                .iter()
                .all(|(k, v)| previous.get(k) == Some(v) || (k == "id" && v == remote))
            {
                return Ok(());
            }
        }
        let mut msg = old.clone().unwrap_or_else(|| json!({}));
        for (k, v) in patch.as_object().ok_or("Malformed provider message")? {
            msg[k] = v.clone();
        }
        msg["id"] = json!(id);
        msg["remote"] = json!(remote);
        if old.as_ref() == Some(&msg) {
            return Ok(());
        }
        if old.is_none() {
            for action in crate::rules::actions(rules, &msg) {
                self.apply(&tx, account, &id, &mut msg, &action)?;
            }
        }
        self.write_mail(&tx, account, &id, old.as_ref(), &msg)?;
        tx.put(rk, id.as_bytes())?;
        self.commit(tx)
    }
    pub fn prune(
        &self,
        account: &str,
        folder: &str,
        seen: &std::collections::HashSet<String>,
    ) -> Result<()> {
        for hit in self.rows(key(&["list", account, folder])) {
            let Some(bytes) = self.db.get(hit?.1)? else {
                continue;
            };
            let id = val(&self.unpack(&bytes)?, "/id");
            let tx = self.db.transaction();
            let mk = Self::record_key(account, "Mail", &id);
            let Some(row) = tx.get_for_update(&mk, true)? else {
                continue;
            };
            let msg = self.unpack(&row)?;
            let remote = val(&msg, "/remote");
            if remote.is_empty()
                || seen.contains(&remote)
                || msg["folder"] != folder
                || tx.get(key(&["dirty", account, &id]))?.is_some()
            {
                continue;
            }
            for k in self.listing(account, &id, &msg).0 {
                tx.delete(k)?;
            }
            tx.delete(mk)?;
            tx.delete(key(&["brief", account, &id]))?;
            tx.delete(key(&["remote", account, &remote]))?;
            self.commit(tx)?;
        }
        Ok(())
    }
    pub fn finish_send(
        &self,
        account: &str,
        id: &str,
        result: &str,
        mut sent: Value,
    ) -> Result<()> {
        let tx = self.db.transaction();
        let k = Self::record_key(account, "drafts", id);
        let Some(bytes) = tx.get_for_update(&k, true)? else {
            return Ok(());
        };
        let mut draft = self.unpack(&bytes)?;
        if draft["delivery"] != "sending" {
            return Ok(());
        }
        match result {
            "ok" => {
                tx.delete(k)?;
                if account == "sample" {
                    sent["id"] = json!(id);
                    self.write_mail(&tx, account, id, None, &sent)?;
                }
            }
            "uncertain" => {
                draft["delivery"] = json!("Check Sent before resending");
                tx.put(k, self.pack(&draft))?;
            }
            _ => {
                draft.as_object_mut().unwrap().remove("delivery");
                tx.put(k, self.pack(&draft))?;
            }
        }
        self.commit(tx)
    }
}

#[cfg(test)]
mod outlook_html_tests {
    use super::*;

    #[test]
    fn outlook_accounts_resync_once_for_formatted_mail() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let outlook = store
            .connect_account(json!({"provider":"outlook","clientId":"5182090e-0573-4349-9975-bb5106527f51",
                "email":"me@outlook.com","homeId":"u.t","folders":[],"oauth":{"refreshToken":"r"}}))
            .unwrap();
        let imap = store
            .connect_account(json!({"email":"a@b.test","provider":"imap","imapHost":"i.b.test","smtpHost":"s.b.test",
                "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"a","password":"p","folders":[]}))
            .unwrap();
        for account in [&outlook, &imap] {
            store.set_cursor(account, "inbox", &json!("https://cursor")).unwrap();
        }
        // A profile from before formatted mail: the migration has not run yet.
        store.db.delete(key(&["settings", "outlook-html-bodies"])).unwrap();
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.cursors(&outlook).unwrap(), json!({}), "Outlook mail is fetched again");
        assert_eq!(store.cursors(&imap).unwrap(), json!({"inbox":"https://cursor"}), "IMAP already had formatting");
        // Only once: later checkpoints survive reopening.
        store.set_cursor(&outlook, "inbox", &json!("https://next")).unwrap();
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.cursors(&outlook).unwrap(), json!({"inbox":"https://next"}));
    }
}
