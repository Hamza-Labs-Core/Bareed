use crate::{
    message_view::{Cancellation, Watched},
    provider::bridge,
    store::{val, AckOutcome, Store},
    Result,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{json, Value};
#[cfg(all(windows, not(test)))]
use std::os::windows::{
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::CommandExt,
};
#[cfg(not(test))]
use std::process::{Child, Command, Stdio};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Write},
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};

pub(crate) mod caldav;
mod copy;
pub(crate) mod live;
/// Meetings by mail: invitations, answers and the user's own meetings.
pub(crate) mod meetings;
mod organizer;
mod organizer_queue;
mod rule_effects;
mod rule_files;
pub(crate) use rule_files::{export as export_rules, import as import_rules};
mod series;
mod shared_calendars;
mod shared_mailboxes;
pub(crate) mod task_sync;

/// The mailboxes that are taken, each with what can stop the job that took it.
static ACTIVE: LazyLock<Mutex<HashMap<String, Option<Watched>>>> = LazyLock::new(Default::default);
/// One lifecycle lock per mailbox. Every job for an account holds it shared;
/// removal holds it exclusively, so no write can land after the account is gone.
static LIFECYCLE: LazyLock<
    Mutex<std::collections::HashMap<String, std::sync::Arc<std::sync::RwLock<()>>>>,
> = LazyLock::new(Default::default);
fn lifecycle(account: &str) -> std::sync::Arc<std::sync::RwLock<()>> {
    LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(account.to_owned())
        .or_default()
        .clone()
}
/// Returns the per-profile, per-account lifecycle RwLock shared with
/// `remove-account` so background indexers cannot race account deletion.
pub fn account_lock(
    root: &std::path::Path,
    account: &str,
) -> std::sync::Arc<std::sync::RwLock<()>> {
    lifecycle(&format!("{}\0{account}", root.display()))
}
/// Returned when a mailbox already has an active sync in progress.
#[derive(Debug)]
pub struct SyncBusy;
impl std::fmt::Display for SyncBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::i18n::tr(
            "This mailbox already has a sync in progress.",
        ))
    }
}
impl std::error::Error for SyncBusy {}

/// The user stopped this job, or closed what it was for. Not a failure.
#[derive(Debug)]
pub(crate) struct SyncCancelled;
impl std::fmt::Display for SyncCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::i18n::tr("Sync canceled."))
    }
}
impl std::error::Error for SyncCancelled {}

thread_local! {
    /// What can stop the job that this thread runs, if anything can.
    static JOB: std::cell::RefCell<Option<Cancellation>> = const { std::cell::RefCell::new(None) };
}
/// While it lives, its token stops what this thread does.
pub(crate) struct JobScope(Option<Cancellation>);
impl JobScope {
    pub(crate) fn enter(token: Option<Cancellation>) -> Self {
        Self(JOB.replace(token))
    }
}
impl Drop for JobScope {
    fn drop(&mut self) {
        JOB.set(self.0.take());
    }
}
fn job_cancelled() -> bool {
    JOB.with_borrow(|job| job.as_ref().is_some_and(Cancellation::is_cancelled))
}
/// Between two steps of a job: an error once it was cancelled. Working offline cancels
/// too, and the mailbox then shows that instead.
fn checkpoint() -> Result<()> {
    if job_cancelled() {
        require_connection()?;
        return Err(Box::new(SyncCancelled));
    }
    Ok(())
}
thread_local! {
    /// How many [`Unstopped`] of this thread began with a connection. They keep it when the
    /// user works offline from then on.
    static STAYS_ONLINE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many [`Claimed`] this thread holds.
    static CLAIMED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// While it lives, neither Cancel nor Work offline nor the end of Bareed stops what this
/// thread does.
struct Unstopped {
    _job: JobScope,
    refresh: bool,
    online: bool,
}
impl Unstopped {
    fn enter() -> Self {
        // What starts offline stays offline.
        let online = !crate::connectivity::POLICY.paused();
        STAYS_ONLINE.set(STAYS_ONLINE.get() + usize::from(online));
        Self {
            _job: JobScope::enter(None),
            refresh: REFRESH_WORKER.replace(false),
            online,
        }
    }
}
impl Drop for Unstopped {
    fn drop(&mut self) {
        REFRESH_WORKER.set(self.refresh);
        STAYS_ONLINE.set(STAYS_ONLINE.get() - usize::from(self.online));
    }
}
/// Runs `step` to its end, whatever happens to the job it is part of.
fn uninterrupted<T>(step: impl FnOnce() -> T) -> T {
    let _unstopped = Unstopped::enter();
    step()
}
/// What [`interruptible`] puts back, also after a panic.
struct Interruptible {
    online: usize,
    claimed: usize,
    refresh: bool,
}
impl Drop for Interruptible {
    fn drop(&mut self) {
        STAYS_ONLINE.set(self.online);
        CLAIMED.set(self.claimed);
        REFRESH_WORKER.set(self.refresh);
    }
}
/// Runs a sync that only shows what was done already. Even after something that had to run
/// to its end, Work offline and the end of Bareed stop it.
fn interruptible<T>(step: impl FnOnce() -> T) -> T {
    let _before = Interruptible {
        online: STAYS_ONLINE.replace(0),
        claimed: CLAIMED.replace(0),
        refresh: REFRESH_WORKER.replace(true),
    };
    step()
}

/// Sign-ins that are being renewed. The server takes the old one only once, so each is
/// finished and saved before the connection is paused or Bareed ends.
static ACTIVE_TOKEN_REFRESHES: AtomicUsize = AtomicUsize::new(0);
thread_local! { static RENEWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
/// A sign-in is being renewed by this thread, until what came back was saved.
struct Renewal;
impl Renewal {
    fn begin() -> Self {
        ACTIVE_TOKEN_REFRESHES.fetch_add(1, SeqCst);
        RENEWS.set(RENEWS.get() + 1);
        Self
    }
}
impl Drop for Renewal {
    fn drop(&mut self) {
        RENEWS.set(RENEWS.get() - 1);
        ACTIVE_TOKEN_REFRESHES.fetch_sub(1, SeqCst);
    }
}
pub(crate) fn refreshing_credentials() -> bool {
    ACTIVE_TOKEN_REFRESHES.load(SeqCst) != 0
}

/// Rule effects and automatic mail that run now. Each was taken off its list, so one that is
/// cut off never runs again.
static ACTIVE_CLAIMS: AtomicUsize = AtomicUsize::new(0);
/// While it lives, Bareed does not end. What this thread does can still be stopped.
struct ExitHold;
impl ExitHold {
    fn enter() -> Self {
        ACTIVE_CLAIMS.fetch_add(1, SeqCst);
        Self
    }
}
impl Drop for ExitHold {
    fn drop(&mut self) {
        ACTIVE_CLAIMS.fetch_sub(1, SeqCst);
    }
}
struct Claimed {
    _unstopped: Unstopped,
    _hold: ExitHold,
}
impl Claimed {
    fn enter() -> Self {
        let _hold = ExitHold::enter();
        CLAIMED.set(CLAIMED.get() + 1);
        Self {
            _unstopped: Unstopped::enter(),
            _hold,
        }
    }
}
impl Drop for Claimed {
    fn drop(&mut self) {
        CLAIMED.set(CLAIMED.get() - 1);
    }
}
/// Whether this thread takes nothing more off a list, because Bareed closes. An update
/// first waits for what the user asked for, and what was taken runs to its end.
fn takes_no_more() -> bool {
    CLAIMED.get() == 0 && crate::stopping() && (REFRESH_WORKER.get() || !crate::updating())
}
/// Something runs that must not be cut off in the middle, also when Bareed closes.
pub(crate) fn must_finish() -> bool {
    refreshing_credentials() || ACTIVE_CLAIMS.load(SeqCst) != 0
}

/// The syncs that wait or run, by profile and mailbox.
static SYNCS: LazyLock<Mutex<HashMap<String, Vec<Watched>>>> = LazyLock::new(Default::default);
/// The token of a new sync for `account`, which `cancel_sync` reaches from now on.
pub(crate) fn sync_token(root: &std::path::Path, account: &str) -> Cancellation {
    let token = Cancellation::default();
    let mut syncs = SYNCS.lock().unwrap_or_else(|e| e.into_inner());
    let list = syncs
        .entry(format!("{}\0{account}", root.display()))
        .or_default();
    list.retain(Watched::runs);
    list.push(token.watch());
    token
}
/// Stops the syncs of one mailbox, also those that still wait for their turn. Returns
/// how many there were.
pub(crate) fn cancel_sync(root: &std::path::Path, account: &str) -> usize {
    let key = format!("{}\0{account}", root.display());
    cancel_syncs(false, |k| k == key)
}
/// Stops the syncs of every mailbox of the profile at `root`.
pub(crate) fn cancel_all_syncs(root: &std::path::Path) -> usize {
    let profile = format!("{}\0", root.display());
    cancel_syncs(true, |k| k.starts_with(&profile))
}
fn cancel_syncs(all: bool, which: impl Fn(&str) -> bool) -> usize {
    let mut syncs = 0;
    let mut all_syncs = SYNCS.lock().unwrap_or_else(|e| e.into_inner());
    all_syncs.retain(|_, list| {
        list.retain(Watched::runs);
        !list.is_empty()
    });
    all_syncs
        .iter()
        .filter(|(key, _)| which(key))
        .for_each(|(_, list)| syncs += list.iter().filter(|sync| sync.cancel()).count());
    drop(all_syncs);
    if syncs > 0 {
        tracing::info!(
            event = "sync.cancel_requested",
            syncs,
            all,
            "Stopping mailbox syncs"
        );
    }
    syncs
}

/// Whether a cancelled sync of this mailbox has not ended yet.
fn sync_ends(root: &std::path::Path, account: &str) -> bool {
    SYNCS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&format!("{}\0{account}", root.display()))
        .is_some_and(|list| list.iter().any(Watched::ends))
}
/// Claims the mailbox for a sync. One that was cancelled a moment ago ends first, however
/// long that takes: the sync asked for after it must not be turned away.
fn claim_after_cancelled(s: &Store, account: &str) -> Result<AccountSync> {
    loop {
        match AccountSync::try_claim(s, account) {
            Ok(claimed) => return Ok(claimed),
            Err(HolderEnds(true)) => {
                goes_on(None)?;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(HolderEnds(false)) => return Err(Box::new(SyncBusy)),
        }
    }
}

pub(crate) struct AccountSync(String);
/// The mailbox is taken. Whether that is by a job that was cancelled, and so ends soon.
struct HolderEnds(bool);
impl AccountSync {
    pub(crate) fn claim(s: &Store, account: &str) -> Result<Self> {
        match Self::try_claim(s, account) {
            Ok(claimed) => Ok(claimed),
            Err(HolderEnds(_)) => Err(Box::new(SyncBusy)),
        }
    }
    /// Claims are per profile: two stores in one process never block each other. Who holds
    /// it is looked up with the claim, so one that ends in between is not taken for busy.
    fn try_claim(s: &Store, account: &str) -> std::result::Result<Self, HolderEnds> {
        let key = format!("{}\0{account}", s.root.display());
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(holder) = active.get(&key) {
            return Err(HolderEnds(holder.as_ref().is_some_and(Watched::ends)));
        }
        let job = JOB.with_borrow(|job| job.as_ref().map(Cancellation::watch));
        active.insert(key.clone(), job);
        Ok(Self(key))
    }
}
impl Drop for AccountSync {
    fn drop(&mut self) {
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}
thread_local! {
    /// The mailboxes whose timed mail this thread holds.
    static TIMED_HELD: std::cell::RefCell<HashSet<String>> = Default::default();
}
/// Holds the timed mail of a mailbox: what is scheduled, waits in the Outbox or can be undone.
/// A thread that holds it can enter again.
struct TimedClaim {
    /// Set for the one that entered first.
    key: Option<String>,
    _guard: Option<AccountSync>,
}
impl TimedClaim {
    fn key(s: &Store, account: &str) -> String {
        format!("{}\0timed/{account}", s.root.display())
    }
    /// Whether this thread holds it.
    fn is_held(s: &Store, account: &str) -> bool {
        let key = Self::key(s, account);
        TIMED_HELD.with_borrow(|held| held.contains(&key))
    }
    /// `None` while another worker holds it.
    fn try_enter(s: &Store, account: &str) -> Option<Self> {
        if Self::is_held(s, account) {
            return Some(Self {
                key: None,
                _guard: None,
            });
        }
        let guard = AccountSync::claim(s, &format!("timed/{account}")).ok()?;
        let key = Self::key(s, account);
        TIMED_HELD.with_borrow_mut(|held| held.insert(key.clone()));
        Some(Self {
            key: Some(key),
            _guard: Some(guard),
        })
    }
    /// Waits up to 3 seconds for another worker, then fails with `busy`, already translated.
    fn wait(s: &Store, account: &str, busy: &'static str) -> Result<Self> {
        let started = Instant::now();
        loop {
            if let Some(entered) = Self::try_enter(s, account) {
                return Ok(entered);
            }
            if started.elapsed() >= Duration::from_secs(3) {
                return Err(busy.into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}
impl Drop for TimedClaim {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            TIMED_HELD.with_borrow_mut(|held| held.remove(&key));
        }
    }
}
/// The listed changes of timed mail whose own worker waits for the [`TimedClaim`]. The window
/// waits for that worker's answer, so a timer pass leaves them to it. Nothing else is locked
/// while this is.
static TIMED_WAITERS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
/// While it lives, this thread waits with the listed change `did`.
pub(crate) struct TimedWaiter(String);
impl TimedWaiter {
    fn key(s: &Store, account: &str, did: &str) -> String {
        format!("{}\0{account}\0{did}", s.root.display())
    }
    fn enter(s: &Store, account: &str, did: &str) -> Self {
        let key = Self::key(s, account, did);
        TIMED_WAITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        Self(key)
    }
    pub(crate) fn is_waiting(s: &Store, account: &str, did: &str) -> bool {
        let key = Self::key(s, account, did);
        TIMED_WAITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&key)
    }
}
impl Drop for TimedWaiter {
    fn drop(&mut self) {
        TIMED_WAITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}
/// Default per-reply deadline for provider IPC reads so a stalled worker
/// cannot hold a queue drain or sync forever.
const IPC_READ_TIMEOUT: Duration = Duration::from_secs(180);
/// How long the removal of a mailbox waits for a sync that was stopped.
const SYNC_ENDS_WITHIN: Duration = Duration::from_secs(5);
/// Longer IPC deadline for large uploads/downloads (`send`, full `attachments`).
const IPC_TRANSFER_TIMEOUT: Duration = Duration::from_secs(960);
/// IPC deadline for interactive/non-grant `connect` (native Proton human
/// verification/2FA/mailbox password prompts, password IMAP, Bridge).
const IPC_CONNECT_TIMEOUT: Duration = Duration::from_secs(660);
/// IPC deadline for post-grant browser OAuth `connect` requests. The 600 s
/// browser sign-in window (`oauth::browser_grant`) runs outside the worker.
const IPC_GRANT_CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
/// Short IPC deadline for reading-pane inline picture fetches.
const IPC_INLINE_TIMEOUT: Duration = Duration::from_secs(30);
/// Short IPC deadline for background contact/directory photo fetches.
const IPC_AVATAR_TIMEOUT: Duration = Duration::from_secs(15);

/// The mail process ended, hung or sent nonsense, rather than answering.
#[derive(Debug)]
struct WorkerLost(String);
impl std::fmt::Display for WorkerLost {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for WorkerLost {}
fn lost(why: impl ToString) -> Box<dyn std::error::Error> {
    Box::new(WorkerLost(why.to_string()))
}
/// How many times one sync starts the mail process again to get past
/// messages that stop it. What was skipped stays skipped, so the next sync
/// goes on from there.
const MAX_RESTARTS: usize = 20;

enum IpcLine {
    Line(zeroize::Zeroizing<Vec<u8>>),
    Eof,
    Oversized,
    Err(std::io::Error),
}

/// Small bound on buffered IPC lines so huge messages (up to `MAX_IPC_LINE`)
/// cannot accumulate in memory while the consumer processes one line.
const IPC_READER_BUFFER: usize = 2;

fn spawn_ipc_reader(mut reader: Box<dyn BufRead + Send>) -> mpsc::Receiver<IpcLine> {
    let (tx, rx) = mpsc::sync_channel(IPC_READER_BUFFER);
    std::thread::spawn(move || {
        use std::io::Read;
        loop {
            let mut buf = zeroize::Zeroizing::new(Vec::new());
            let item = match (&mut reader)
                .take((crate::provider::MAX_IPC_LINE + 1) as u64)
                .read_until(b'\n', &mut buf)
            {
                Ok(0) => IpcLine::Eof,
                Ok(_) if buf.len() > crate::provider::MAX_IPC_LINE => IpcLine::Oversized,
                Ok(_) => IpcLine::Line(buf),
                Err(e) => IpcLine::Err(e),
            };
            let done = !matches!(item, IpcLine::Line(_));
            if tx.send(item).is_err() || done {
                break;
            }
        }
    });
    rx
}

fn ipc_read_timeout(config: &Value, request: &Value) -> Duration {
    #[cfg(test)]
    if let Some(ms) = config["testEnv"]["ipcTimeoutMs"].as_u64() {
        return Duration::from_millis(ms.max(1));
    }
    let _ = config;
    match val(request, "/op").as_str() {
        "contact-photo" => IPC_AVATAR_TIMEOUT,
        "attachments" if request["inline"] == true => IPC_INLINE_TIMEOUT,
        "send" | "attachments" | "message-source" => IPC_TRANSFER_TIMEOUT,
        "connect" if request["grant"].is_object() => IPC_GRANT_CONNECT_TIMEOUT,
        "connect" => IPC_CONNECT_TIMEOUT,
        _ => IPC_READ_TIMEOUT,
    }
}

#[test]
fn provider_wait_preserves_cancel_and_refresh_polling() {
    let ms = Duration::from_millis;
    assert_eq!(provider_wait(ms(500), true, true), ms(100));
    assert_eq!(provider_wait(ms(500), true, false), ms(100));
    assert_eq!(provider_wait(ms(500), false, true), ms(200));
    assert_eq!(provider_wait(ms(500), false, false), ms(500));
    assert_eq!(provider_wait(ms(30), true, true), ms(30));
}

fn provider_wait(remaining: Duration, cancelable: bool, interruptible: bool) -> Duration {
    if cancelable {
        remaining.min(Duration::from_millis(100))
    } else if interruptible {
        remaining.min(Duration::from_millis(200))
    } else {
        remaining
    }
}

thread_local! { static REFRESH_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
pub(crate) fn set_refresh_worker(refresh: bool) {
    REFRESH_WORKER.set(refresh);
}

/// A running provider job speaking newline-delimited JSON.
struct Transport<'a> {
    store: &'a Store,
    account: String,
    /// The refresh token this job started with; a rotation is saved only
    /// over that same token, never over a newer reconnect.
    refresh: Option<String>,
    input: Box<dyn Write>,
    lines: mpsc::Receiver<IpcLine>,
    read_timeout: Duration,
    #[cfg(not(test))]
    child: Child,
    #[cfg(all(windows, not(test)))]
    _job: OwnedHandle,
}
#[cfg(all(windows, not(test)))]
fn provider_job() -> Result<OwnedHandle> {
    use windows_sys::Win32::System::JobObjects::*;
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(handle)
    }
}
impl Drop for Transport<'_> {
    fn drop(&mut self) {
        // Closing stdin ends the worker; the kill covers one stuck in network I/O.
        self.input = Box::new(std::io::sink());
        #[cfg(not(test))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
/// Guard the JSON grant from before process creation through the first
/// write, including early returns from pipe and Windows job setup.
struct ProviderRequest<'a>(&'a mut Value);
impl Drop for ProviderRequest<'_> {
    fn drop(&mut self) {
        if let Some(Value::Object(grant)) = self.0.get_mut("grant") {
            for field in grant.values_mut() {
                if let Value::String(secret) = field {
                    zeroize::Zeroize::zeroize(secret);
                }
            }
        }
    }
}

/// What stops a job while it waits for the mail process. An update alone must not interrupt
/// a change that the user made.
fn goes_on(cancel: Option<&Cancellation>) -> Result<()> {
    if let Some(token) = cancel {
        token.check()?;
    }
    if REFRESH_WORKER.get() && crate::updating() {
        return Err(crate::i18n::tr("Closing Bareed to finish the update...").into());
    }
    require_connection()?;
    if REFRESH_WORKER.get() && crate::stopping() {
        return Err(Box::new(SyncCancelled));
    }
    checkpoint()
}

impl<'a> Transport<'a> {
    fn open(store: &'a Store, config: &Value, mut request: Value) -> Result<Self> {
        Self::open_request(store, config, ProviderRequest(&mut request))
    }
    #[cfg(not(test))]
    fn open_request(
        store: &'a Store,
        config: &Value,
        request: ProviderRequest<'_>,
    ) -> Result<Self> {
        require_connection()?;
        checkpoint()?;
        let exe = std::env::current_exe()?;
        #[cfg(windows)]
        let job = provider_job()?;
        let mut command = Command::new(exe);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        #[allow(unused_mut)]
        let mut child = command
            .arg("--provider")
            .env("BAREED_LANG", crate::i18n::current_lang().code())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        #[cfg(windows)]
        if unsafe {
            windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(
                job.as_raw_handle(),
                child.as_raw_handle(),
            )
        } == 0
        {
            let error = std::io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
        let reader = BufReader::new(
            child
                .stdout
                .take()
                .ok_or(crate::i18n::tr("Missing provider output"))?,
        );
        let input = child
            .stdin
            .take()
            .ok_or(crate::i18n::tr("Missing provider input"))?;
        let read_timeout = ipc_read_timeout(config, request.0);
        let mut io = Self {
            store,
            account: val(config, "/id"),
            refresh: None,
            input: Box::new(input),
            lines: spawn_ipc_reader(Box::new(reader)),
            read_timeout,
            child,
            #[cfg(windows)]
            _job: job,
        };
        io.start(config, request.0)?;
        Ok(io)
    }
    #[cfg(test)]
    fn open_request(
        store: &'a Store,
        config: &Value,
        request: ProviderRequest<'_>,
    ) -> Result<Self> {
        require_connection()?;
        checkpoint()?;
        if config["testOffline"] == true {
            return Err("Offline fixture".into());
        }
        let (from_parent, to_worker) = std::io::pipe()?;
        let (from_worker, to_parent) = std::io::pipe()?;
        std::thread::spawn(move || {
            let mut io = crate::provider::Io::new(BufReader::new(from_parent), to_parent);
            if let Err(e) = io.receive().and_then(|req| {
                let env = crate::provider::Env::for_tests(&req);
                crate::provider::run(&mut io, req, &env)
            }) {
                let _ = io.emit(&crate::provider::provider_error(e.as_ref()));
            }
        });
        let read_timeout = ipc_read_timeout(config, request.0);
        let mut io = Self {
            store,
            account: val(config, "/id"),
            refresh: None,
            input: Box::new(to_worker),
            lines: spawn_ipc_reader(Box::new(BufReader::new(from_worker))),
            read_timeout,
        };
        io.start(config, request.0)?;
        Ok(io)
    }
    fn start(&mut self, config: &Value, request: &mut Value) -> Result<()> {
        let mut config = config.clone();
        // Callers may hold a copy from before an earlier job rotated the
        // tokens; always hand over the sign-in the store holds now.
        if !self.account.is_empty() {
            if let Ok(current) = self.store.config(&self.account) {
                config["oauth"] = current["oauth"].clone();
            }
            if config["provider"] == "outlook" {
                let mounted = self.store.mailbox_addresses(&self.account)?;
                if mounted.as_object().is_some_and(|m| !m.is_empty()) {
                    config["sharedMailboxes"] = mounted;
                }
            }
        }
        self.refresh = config["oauth"]["refreshToken"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        request["coordinateRefresh"] = json!(!self.account.is_empty() && self.refresh.is_some());
        request["config"] = config;
        self.write(request)
    }
    fn write(&mut self, v: &Value) -> Result<()> {
        require_connection()?;
        serde_json::to_writer(&mut self.input, v)?;
        self.input.write_all(b"\n")?;
        self.input.flush()?;
        Ok(())
    }
    fn read(&mut self) -> Result<Value> {
        self.read_cancelable(None)
    }
    /// Reads the answer for the message that is shown. Another selection stops it, but not
    /// in the middle of renewing a sign-in: the mail process ends with this transport.
    fn read_selected(&mut self, selection: Option<Selection<'_>>) -> Result<Value> {
        let cancel = selection.map(|_| Cancellation::default());
        let _stop = selection
            .zip(cancel.clone())
            .map(|(current, token)| watch_selection(current, move || token.cancel()))
            .transpose()?;
        let answer = self.read_cancelable(cancel.as_ref()).and_then(checked);
        if outdated(selection) {
            return Err(crate::i18n::tr("Selection changed.").into());
        }
        answer
    }
    fn read_cancelable(&mut self, cancel: Option<&Cancellation>) -> Result<Value> {
        let deadline = Instant::now() + self.read_timeout;
        // Separate from the lifecycle lock: only the token exchange and its
        // commit are exclusive. Mail I/O can continue on other workers.
        let lock = lifecycle(&format!(
            "{}\0{}\0oauth",
            self.store.root.display(),
            self.account
        ));
        let mut refresh_guard = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(lost(crate::i18n::tr(
                    "The mail provider took too long to respond.",
                )));
            }
            // Nothing interrupts an in-flight token exchange and commit: not Cancel, not
            // Work offline, not the end of Bareed. The old token works no more.
            if refresh_guard.is_none() {
                goes_on(cancel)?;
            }
            let cancelable = cancel.is_some() || JOB.with_borrow(Option::is_some);
            let wait = provider_wait(remaining, cancelable, REFRESH_WORKER.get())
                .min(Duration::from_millis(200));
            let buf = match self.lines.recv_timeout(wait) {
                Ok(IpcLine::Line(buf)) => buf,
                Ok(IpcLine::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(lost(crate::i18n::tr(
                        "The mail provider process ended before confirming the operation.",
                    )));
                }
                Ok(IpcLine::Oversized) => {
                    return Err(lost(crate::i18n::tr(
                        "The mail provider sent an oversized IPC response.",
                    )));
                }
                Ok(IpcLine::Err(e)) => return Err(lost(e)),
                Err(mpsc::RecvTimeoutError::Timeout) if wait < remaining => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(lost(crate::i18n::tr(
                        "The mail provider took too long to respond.",
                    )));
                }
            };
            let event: Value = serde_json::from_slice(&buf).map_err(lost)?;
            if event["providerPanic"] == true {
                crate::diagnostics::report_provider_panic(&event);
                return Err(lost(crate::i18n::tr(
                    "The mail provider process ended before confirming the operation.",
                )));
            }
            if event["refreshProton"] == true {
                goes_on(cancel)?;
                // Its token exchange and what it saves belong together.
                let renewed = uninterrupted(|| {
                    refresh_proton(self.store, &self.account, self.refresh.as_deref())
                });
                let next = match renewed {
                    Ok(next) => next,
                    Err(e) => {
                        self.write(
                            &json!({"error":e.to_string(),"unreachable":e.is::<Offline>()}),
                        )?;
                        continue;
                    }
                };
                self.refresh = next["refreshToken"].as_str().map(str::to_owned);
                self.write(&next)?;
                continue;
            }
            if event["beginRefresh"] == true {
                if refresh_guard.is_some() || self.account.is_empty() {
                    return Err(crate::i18n::tr("Unexpected token refresh request.").into());
                }
                let exclusive = lock.write().unwrap_or_else(|e| e.into_inner());
                goes_on(cancel)?;
                refresh_guard = Some((exclusive, Renewal::begin()));
                let current = self.store.config(&self.account)?;
                self.refresh = current["oauth"]["refreshToken"].as_str().map(str::to_owned);
                self.write(&current["oauth"])?;
                continue;
            }
            if event["endRefresh"] == true {
                refresh_guard = None;
                continue;
            }
            // Rotated sign-in tokens are saved before anything that depends on them.
            if let Some(patch) = event.get("credentials") {
                if !self.account.is_empty()
                    && self.store.merge_credentials(
                        &self.account,
                        patch,
                        self.refresh.as_deref(),
                    )?
                {
                    if let Some(next) = patch["oauth"]["refreshToken"].as_str() {
                        self.refresh = Some(next.to_owned());
                    }
                    tracing::info!(
                        event = "oauth.token_refreshed",
                        "Persisted refreshed account credentials"
                    );
                }
                refresh_guard = None;
                if event["ok"] == true {
                    return Ok(event);
                }
                continue;
            }
            return Ok(event);
        }
    }
}
#[cfg(test)]
pub(crate) fn checked_reply(v: Value) -> Result<Value> {
    checked(v)
}
/// No server answered: the connection is down.
#[derive(Debug)]
pub(crate) struct Offline(String);

fn require_connection() -> Result<()> {
    // A sign-in that is being renewed is finished and saved first, and what was taken off a
    // list while there was a connection runs to its end.
    if RENEWS.get() == 0 && STAYS_ONLINE.get() == 0 && crate::connectivity::POLICY.paused() {
        return Err(Box::new(Offline(
            crate::i18n::tr("Working offline").to_string(),
        )));
    }
    Ok(())
}

impl std::fmt::Display for Offline {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Offline {}
fn checked(v: Value) -> Result<Value> {
    if v["notApplied"] == true
        || v["outcomeUnknown"] == true
        || v["createConfirmed"] == true
        || v["deactivatedButDeleteFailed"] == true
    {
        return Ok(v);
    }
    if let Some(e) = v["error"].as_str() {
        if v["needsConsent"] == true && e == crate::server_rules::CONSENT {
            return Ok(json!({
                "notApplied": true,
                "needsConsent": true,
                "detail": e,
                "conflict": false,
            }));
        }
        if e == crate::categories::NEEDS_CONSENT || e == crate::provider::oauth::EXPIRED {
            return Err(crate::store::terminal_err(crate::i18n::tr_str(e)));
        }
        if v["unreachable"] == true {
            return Err(Box::new(Offline(crate::i18n::tr_str(e))));
        }
        return Err(crate::i18n::tr_str(e).into());
    }
    Ok(v)
}
/// Bareed's own Microsoft identity platform registration (a public client ID,
/// not a secret). BAREED_MS_CLIENT_ID overrides it for test registrations.
const MICROSOFT_CLIENT_ID: &str = "5182090e-0573-4349-9975-bb5106527f51";
pub fn microsoft_client_id() -> Result<String> {
    let id = std::env::var("BAREED_MS_CLIENT_ID")
        .ok()
        .or(option_env!("BAREED_MS_CLIENT_ID").map(str::to_owned))
        .unwrap_or_else(|| MICROSOFT_CLIENT_ID.to_owned());
    let id = id.trim();
    if uuid::Uuid::parse_str(id).is_err() {
        return Err(crate::i18n::tr(
            "Microsoft sign-in isn't available in this build of Bareed yet.",
        )
        .into());
    }
    Ok(id.to_owned())
}
// Only hold a lock during rotation. Other workers can still read mail.
fn refresh_proton(s: &Store, account: &str, previous: Option<&str>) -> Result<Value> {
    use std::sync::{Arc, LazyLock, Mutex, Weak};
    type Locks = std::collections::HashMap<(std::path::PathBuf, String), Weak<Mutex<()>>>;
    static LOCKS: LazyLock<Mutex<Locks>> = LazyLock::new(Default::default);
    let lock = {
        let mut locks = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        locks.retain(|_, v| v.strong_count() > 0);
        let entry = locks
            .entry((s.root.clone(), account.to_owned()))
            .or_default();
        let lock = entry.upgrade().unwrap_or_default();
        *entry = Arc::downgrade(&lock);
        lock
    };
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let c = s.config(account)?;
    if c["provider"] != "proton-native" {
        return Err(crate::i18n::tr("Invalid refresh request").into());
    }
    if c["oauth"]["refreshToken"].as_str() == previous {
        require_connection()?;
        let _renewal = Renewal::begin();
        call(s, &c, json!({"op":"refresh"}))?;
    }
    Ok(s.config(account)?["oauth"].take())
}
pub(crate) fn proton_body(
    s: &Store,
    account: &str,
    record: &mut Value,
    selection: Option<Selection<'_>>,
) -> Result<()> {
    let lock = account_lock(&s.root, account);
    let _guard = lock.read().unwrap_or_else(|e| e.into_inner());
    proton_body_locked(s, account, record, selection)
}

fn proton_body_locked(
    s: &Store,
    account: &str,
    record: &mut Value,
    selection: Option<Selection<'_>>,
) -> Result<()> {
    // Show cached Proton bodies immediately without blocking display even if
    // `policyEvidenceVersion` is obsolete; obsolete policy evidence is refreshed
    // lazily in the background via `policy_headers` (same quiet path as Graph).
    if record["protonBody"] != true || record["body"].is_object() {
        return Ok(());
    }
    let remote = required(record, "/remote")?;
    if outdated(selection) {
        return Err(crate::i18n::tr("Selection changed.").into());
    }
    let mut transport =
        Transport::open(s, &s.config(account)?, json!({"op":"body","remote":remote}))?;
    let patch = transport.read_selected(selection)?;
    *record = s.cache_proton_body(account, &required(record, "/id")?, &remote, &patch)?;
    Ok(())
}
/// One browser attempt, shared with the form. Cancellation and committing
/// the account race at a single transition, without taking a UI-thread lock.
#[derive(Clone, Default)]
pub struct SignIn(std::sync::Arc<std::sync::atomic::AtomicU8>);

impl SignIn {
    const ACTIVE: u8 = 0;
    const CANCELLED: u8 = 1;
    const SAVING: u8 = 2;

    fn transition(&self, state: u8) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.0
            .compare_exchange(Self::ACTIVE, state, SeqCst, SeqCst)
            .is_ok()
    }

    pub fn cancel(&self) -> bool {
        self.transition(Self::CANCELLED)
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst) == Self::CANCELLED
    }

    #[cfg(test)]
    fn save(&self, store: &Store, connected: Value) -> Result<Value> {
        self.save_for(store, connected, None)
    }

    pub(crate) fn save_for(
        &self,
        store: &Store,
        connected: Value,
        expected_account: Option<&str>,
    ) -> Result<Value> {
        let account = connected["account"].clone();
        required(&account, "/email")?;
        if !self.transition(Self::SAVING) {
            return Err(crate::i18n::tr("Sign-in was cancelled.").into());
        }
        Ok(json!({"account":store.connect_account_matching(account, expected_account)?}))
    }
}

/// The desktop owns the listener and launches the browser outside the
/// provider's Windows kill-on-close job. Only the short-lived grant crosses
/// the pipe. Exchange, identity checks and folder discovery stay isolated.
pub fn browser_connect(
    s: &Store,
    mut config: Value,
    attempt: &SignIn,
    mut progress: impl FnMut(u64),
) -> Result<Value> {
    require_connection()?;
    let expected_account = take_expected_account(&mut config);
    if config["provider"] == "outlook" {
        config["clientId"] = json!(microsoft_client_id()?);
        // Shared mailboxes stay open through a reconnect.
        if let Some(before) = expected_account
            .as_deref()
            .map(|id| s.try_config(id))
            .transpose()?
            .flatten()
        {
            config["priorScope"] = before["oauth"]["scope"].clone();
        }
    }
    #[cfg(test)]
    let env = crate::provider::Env::for_tests(&json!({"config":config}));
    #[cfg(not(test))]
    let env = crate::provider::Env::default();
    let grant = crate::provider::oauth::browser_grant(&config, &env, || {
        attempt.cancelled() || crate::connectivity::POLICY.paused()
    })?;
    if attempt.cancelled() {
        return Err(crate::i18n::tr("Sign-in was cancelled.").into());
    }
    progress(0);
    let transport = Transport::open(s, &config, json!({"op":"connect","grant":grant}))?;
    drop(grant);
    // Connect has one terminal reply. Keep ownership of the transport here
    // so timeout or cancellation drops it and reaps a blocked provider.
    // Allow time after code redemption for a recursive Graph folder walk
    // or a large Gmail label listing.
    let event = sign_in_reply(&transport.lines, attempt, transport.read_timeout, progress)?;
    attempt.save_for(s, checked(event)?, expected_account.as_deref())
}

fn sign_in_reply(
    lines: &mpsc::Receiver<IpcLine>,
    attempt: &SignIn,
    timeout: Duration,
    mut progress: impl FnMut(u64),
) -> Result<Value> {
    let start = Instant::now();
    let mut last_update = 0;
    loop {
        require_connection()?;
        if attempt.cancelled() {
            return Err(crate::i18n::tr("Sign-in was cancelled.").into());
        }
        if start.elapsed() >= timeout {
            return Err(
                crate::i18n::tr(
                    "Mailbox setup timed out after browser sign-in. Check your connection and try again.",
                )
                .into(),
            );
        }
        let elapsed = start.elapsed().as_secs();
        if elapsed > last_update {
            progress(elapsed);
            last_update = elapsed;
        }
        match lines.recv_timeout(Duration::from_millis(25)) {
            Ok(IpcLine::Line(buf)) => {
                if !buf.is_empty() {
                    return Ok(serde_json::from_slice(&buf)?);
                }
                break;
            }
            Ok(IpcLine::Oversized) => {
                return Err(
                    crate::i18n::tr("The mail provider sent an oversized IPC response.").into(),
                );
            }
            Ok(IpcLine::Err(e)) => return Err(e.into()),
            Ok(IpcLine::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
    Err(crate::i18n::tr("The mail provider closed before confirming sign-in.").into())
}

#[test]
fn handoff_grant_is_wiped_when_provider_cannot_start() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let mut request = json!({"op":"connect","grant":{"code":"abc","verifier":"xyz","redirect":"http://localhost"}});
    let config = json!({"testOffline":true});
    assert!(Transport::open_request(&store, &config, ProviderRequest(&mut request)).is_err());
    assert_eq!(
        request["grant"],
        json!({"code":"","verifier":"","redirect":""})
    );
}

#[test]
fn handoff_saving_wins_against_late_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let attempt = SignIn::default();
    let account = json!({"account":{"provider":"imap","email":"saved@example.test","username":"saved@example.test"}});
    let added = attempt.save(&store, account).unwrap();
    assert!(!attempt.cancel());
    assert!(!attempt.cancelled());
    assert_eq!(
        store.accounts().unwrap()[0].id,
        added["account"].as_str().unwrap()
    );
}

#[test]
fn handoff_cancel_during_provider_wait() {
    let (read, _write) = std::io::pipe().unwrap();
    let lines = spawn_ipc_reader(Box::new(BufReader::new(read)));
    let attempt = SignIn::default();
    let mut cancelled = None;
    let error = sign_in_reply(&lines, &attempt, Duration::from_secs(4), |seconds| {
        assert!(seconds >= 1);
        cancelled = Some(Instant::now());
        assert!(attempt.cancel());
    })
    .unwrap_err();
    assert!(error.to_string().contains("cancelled"));
    assert!(cancelled.unwrap().elapsed() < Duration::from_secs(1));
}

#[test]
fn handoff_stalled_provider_is_bounded_and_cancel_prevents_commit() {
    let (read, _write) = std::io::pipe().unwrap();
    let lines = spawn_ipc_reader(Box::new(BufReader::new(read)));
    let attempt = SignIn::default();
    let err = sign_in_reply(&lines, &attempt, Duration::from_millis(50), |_| {}).unwrap_err();
    assert!(err.to_string().contains("timed out"));
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    assert!(attempt.cancel());
    let account = json!({"account":{"provider":"imap","email":"late@example.test","username":"late@example.test"}});
    assert!(attempt.save(&store, account).is_err());
    assert!(store.accounts().unwrap().is_empty());
}

#[test]
fn provider_panic_ipc_frame_logs_provider_panic_and_returns_worker_lost() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let logs = tempfile::tempdir().unwrap();
    let sub = crate::diagnostics::RedactedFileSubscriber::for_profile(logs.path()).unwrap();
    let site = r"C:\Users\alice\.cargo\registry\src\index.crates.io-abc\ureq-3.1.0\src\run.rs";
    tracing::subscriber::with_default(sub, || {
        crate::diagnostics::set_job_provider("outlook");
        crate::diagnostics::set_job_stage("transport_open");
        for kind in ["index_oob", "alice@contoso.com"] {
            let frame = json!({"providerPanic":true,"site":site,"line":41,"col":9,"kind":kind});
            let mut io = Transport {
                store: &store,
                account: String::new(),
                refresh: None,
                input: Box::new(std::io::sink()),
                lines: spawn_ipc_reader(Box::new(std::io::Cursor::new(
                    format!("{frame}\n").into_bytes(),
                ))),
                read_timeout: Duration::from_secs(5),
            };
            // The sync starts the mail process again, or skips a message, on this error alone.
            let error = io.read().unwrap_err();
            assert!(error.is::<WorkerLost>(), "{error}");
        }
    });
    let log = std::fs::read_to_string(logs.path().join("logs").join("bareed.log")).unwrap();
    let told: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("event=provider.panic"))
        .collect();
    assert_eq!(told.len(), 2, "{log}");
    for (line, kind) in told.iter().zip(["index_oob", "other"]) {
        for part in [
            "ERROR".to_owned(),
            "provider=\"outlook\"".into(),
            "stage=\"transport_open\"".into(),
            "panic_site=\"ureq-3.1.0/src/run.rs\"".into(),
            " line=\"41\"".into(),
            " col=\"9\"".into(),
            format!("kind=\"{kind}\""),
        ] {
            assert!(line.contains(&part), "{part}: {line}");
        }
    }
    assert!(!log.contains("alice"), "{log}");
}

#[test]
fn ipc_connect_timeout_keeps_660s_for_non_grant_and_90s_for_oauth_grant() {
    assert_eq!(
        ipc_read_timeout(
            &json!({"provider":"outlook"}),
            &json!({"op":"connect","grant":{"code":"abc","verifier":"xyz","redirect":"http://127.0.0.1"}}),
        ),
        Duration::from_secs(90),
    );
    assert_eq!(
        ipc_read_timeout(
            &json!({"provider":"proton-native"}),
            &json!({"op":"connect"})
        ),
        Duration::from_secs(660),
    );
    assert_eq!(
        ipc_read_timeout(&json!({"provider":"imap"}), &json!({"op":"connect"})),
        Duration::from_secs(660),
    );
    assert_eq!(
        ipc_read_timeout(
            &json!({"provider":"imap"}),
            &json!({"op":"connect","grant":null})
        ),
        Duration::from_secs(660),
    );
    // Ungranted OAuth and Proton Bridge connects must keep the long timeout
    // even if the timeout ever branches on the provider.
    assert_eq!(
        ipc_read_timeout(&json!({"provider":"outlook"}), &json!({"op":"connect"})),
        Duration::from_secs(660),
    );
    assert_eq!(
        ipc_read_timeout(
            &json!({"provider":"imap","google":true}),
            &json!({"op":"connect"})
        ),
        Duration::from_secs(660),
    );
    assert_eq!(
        ipc_read_timeout(&json!({"provider":"proton"}), &json!({"op":"connect"})),
        Duration::from_secs(660),
    );
    assert_eq!(
        ipc_read_timeout(&json!({}), &json!({"op":"sync"})),
        Duration::from_secs(180),
    );
    assert_eq!(
        ipc_read_timeout(&json!({}), &json!({"op":"send"})),
        Duration::from_secs(960),
    );
    assert_eq!(
        ipc_read_timeout(&json!({}), &json!({"op":"attachments","inline":true})),
        Duration::from_secs(30),
    );
    assert_eq!(
        ipc_read_timeout(
            &json!({"testEnv":{"ipcTimeoutMs":250}}),
            &json!({"op":"connect","grant":{"code":"abc"}}),
        ),
        Duration::from_millis(250),
    );
}

fn reconstructed_details(message: &Value, config: &Value) -> Result<Value> {
    let headers = crate::message_view::local(message, false)?;
    let mut details = crate::message_view::details_with_host(&headers, message, config, None)?;
    details["reconstructed"] = json!(true);
    Ok(details)
}

fn read_source(
    s: &Store,
    config: &Value,
    remote: &str,
    cancel: Option<&crate::message_view::Cancellation>,
    out: &mut impl Write,
) -> Result<bool> {
    let export = cancel.is_some();
    use base64::Engine;
    let mut transport = Transport::open(
        s,
        config,
        json!({"op":"message-source","remote":remote,"export":export}),
    )?;
    let mut count = 0u64;
    loop {
        let event = checked(transport.read_cancelable(cancel)?)?;
        if event["tooLarge"] == true && !export {
            return Ok(false);
        }
        if let Some(done) = event["done"].as_u64() {
            if count != done {
                return Err(crate::i18n::tr("Incomplete message source.").into());
            }
            return Ok(true);
        }
        let data = event["source"]
            .as_str()
            .ok_or(crate::i18n::tr("Missing message source."))?;
        let chunk = base64::engine::general_purpose::STANDARD.decode(data)?;
        count += chunk.len() as u64;
        if !export && count > crate::provider::SOURCE_LIMIT as u64 {
            return Ok(false);
        }
        out.write_all(&chunk)?;
    }
}

pub(crate) fn import_mail(
    s: &Store,
    account: &str,
    folder: &str,
    path: &std::path::Path,
) -> Result<()> {
    use base64::Engine as _;
    let bytes = crate::mail_files::read(path)?;
    let parsed = mail_parser::MessageParser::default()
        .parse(&bytes)
        .ok_or(crate::i18n::tr("Invalid mail file"))?;
    if parsed.subject().is_none() && parsed.from().is_none() && parsed.to().is_none() {
        return Err(crate::i18n::tr("Invalid mail file").into());
    }
    let date = parsed
        .date()
        .and_then(|d| chrono::DateTime::from_timestamp(d.to_timestamp(), 0))
        .unwrap_or_else(chrono::Utc::now);
    let mut message = crate::provider::mime::read(&bytes, date.fixed_offset());
    message["folder"] = json!(folder);
    message["isRead"] = json!(true);
    message["importedSource"] = json!(base64::engine::general_purpose::STANDARD.encode(&bytes));
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    if !s
        .accounts()?
        .iter()
        .any(|a| a.id == account && a.folders.iter().any(|f| f.0 == folder))
    {
        return Err(crate::i18n::tr("Folder unavailable").into());
    }
    let attachment_count = message["attachments"].as_array().map_or(0, Vec::len);
    s.import_mail(account, message)?;
    tracing::info!(
        event = "mail.import",
        bytes = bytes.len(),
        attachments = attachment_count
    );
    Ok(())
}

pub fn message_source(
    s: &std::sync::Arc<Store>,
    account: &str,
    id: &str,
) -> Result<crate::message_view::Source> {
    use crate::message_view::Source;
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    let message = s.record(account, "Mail", id)?;
    if let Some(raw) = message["importedSource"].as_str() {
        use base64::Engine as _;
        return Ok(Source::new(
            base64::engine::general_purpose::STANDARD.decode(raw)?,
        ));
    }
    let config = s.config(account)?;
    let remote = val(&message, "/remote");
    if remote.trim().is_empty() || config["provider"] == "sample" {
        return Source::reconstructed(&message);
    }
    let mut bytes = Vec::new();
    let source = if message["size"]
        .as_u64()
        .is_some_and(|n| n > crate::provider::SOURCE_LIMIT as u64)
        || !read_source(s, &config, &remote, None, &mut bytes)?
    {
        Source::remote(s.clone(), account, id, remote)
    } else {
        let protection = if matches!(config["provider"].as_str(), Some("imap" | "outlook")) {
            crate::provider::protection::inspect(
                &bytes,
                &val(&config, "/email"),
                &s.protection_keys(account)?.0,
            )
        } else {
            None
        };
        Source::new(bytes).with_protection(protection)
    };
    Ok(source.for_provider(&val(&config, "/provider")))
}

/// Asks the server for older mail that is not on this computer and keeps what
/// it finds in its folder, like synced mail. `cancel` ends the mail process,
/// and nothing is kept from then on.
pub(crate) fn search_online(
    s: &Store,
    account: &str,
    body: &Value,
    cancel: &Cancellation,
) -> Result<Value> {
    require_connection()?;
    let _scope = JobScope::enter(Some(cancel.clone()));
    checkpoint()?;
    let started = std::time::Instant::now();
    let config = s.config(account)?;
    let provider = val(&config, "/provider");
    let (mut hits, mut added) = (0usize, 0usize);
    let outcome = (|| -> Result<Value> {
        let mut t = Transport::open(
            s,
            &config,
            json!({"op":"search-online","ask":body["ask"],"folders":body["folders"]}),
        )?;
        let labels = label_folder_ids(&config["folders"]);
        let meta = s.sync_meta(account);
        loop {
            let mut event = checked(t.read()?)?;
            if let Some(found) = event["hits"].as_array() {
                hits += found.len();
                let mut need = vec![];
                for remote in found.iter().filter_map(Value::as_str) {
                    if s.remote_id(account, remote)?.is_none() {
                        need.push(remote);
                    }
                }
                t.write(&json!(need))?;
            } else if event["message"].is_object() {
                let msg = &mut event["message"];
                if provider == "proton" {
                    msg["categories"] =
                        s.bridge_categories(account, &labels, &required(msg, "/bridgeKey")?)?;
                }
                let remote = required(msg, "/remote")?;
                checkpoint()?;
                // No rules and no alerts: this is old mail.
                s.merge_synced(account, &remote, msg, &[], &labels, &meta)?;
                added += 1;
            } else if event["ok"] == true {
                return Ok(event);
            }
        }
    })();
    tracing::info!(
        event = "search.server",
        provider = %provider,
        hits,
        added,
        success = outcome.is_ok(),
        cancelled = cancel.is_cancelled(),
        unable = outcome
            .as_ref()
            .ok()
            .and_then(|end| end["unable"].as_str())
            .unwrap_or(""),
        milliseconds = started.elapsed().as_millis() as u64,
        "Searched mail on the server"
    );
    let end = outcome?;
    Ok(json!({"hits":hits,"added":added,"more":end["more"] == true,
        "partial":end["partial"] == true,"unread":end["unread"],"unable":end["unable"]}))
}

/// What the reading pane says about a signed or encrypted message: its whole
/// source is read again, as only those bytes can be checked.
pub(crate) fn message_trust(s: &Store, account: &str, id: &str) -> Result<Value> {
    let config = s.config(account)?;
    if !matches!(config["provider"].as_str(), Some("imap" | "outlook")) {
        return Ok(Value::Null);
    }
    let message = s.record(account, "Mail", id)?;
    let mut bytes = Vec::new();
    if let Some(raw) = message["importedSource"].as_str() {
        use base64::Engine as _;
        bytes = base64::engine::general_purpose::STANDARD.decode(raw)?;
    } else {
        let remote = val(&message, "/remote");
        if remote.trim().is_empty() || !read_source(s, &config, &remote, None, &mut bytes)? {
            return Ok(Value::Null);
        }
    }
    let ring = s.protection_keys(account)?;
    Ok(
        crate::provider::protection::trust::check(&bytes, &val(&config, "/email"), &ring.0)
            .unwrap_or(Value::Null),
    )
}

pub fn save_message_source(
    s: &Store,
    account: &str,
    id: &str,
    remote: &str,
    path: &std::path::Path,
    cancel: &crate::message_view::Cancellation,
) -> Result<()> {
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    if s.record(account, "Mail", id)?["remote"] != remote {
        return Err(crate::i18n::tr("The message has moved. Sync and open it again.").into());
    }
    crate::message_view::atomic_save(path, cancel, |file| {
        read_source(s, &s.config(account)?, remote, Some(cancel), file)?;
        Ok(())
    })
}

/// Removes the account a reconnect must sign in to from a connect request,
/// so the provider never sees it and the store can hold the sign-in to it.
fn take_expected_account(config: &mut Value) -> Option<String> {
    config
        .as_object_mut()
        .and_then(|o| o.remove("expectedAccount"))
        .and_then(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
}
/// Claims the account's sync lock before mutating folders or relocating cache
/// state so folder renames/moves never race with an in-flight account sync.
fn claim_folder_sync(s: &Store, account: &str) -> Result<AccountSync> {
    let started = std::time::Instant::now();
    let timeout = if cfg!(test) {
        std::time::Duration::from_millis(150)
    } else {
        std::time::Duration::from_secs(3)
    };
    loop {
        if let Ok(guard) = AccountSync::claim(s, account) {
            return Ok(guard);
        }
        if started.elapsed() >= timeout {
            return Err(crate::i18n::tr(
                "This mailbox is syncing right now. Try the folder change again shortly.",
            )
            .into());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Whether `provider` can atomically enforce conditional empty-only folder
/// deletion without a TOCTOU race with concurrent mail delivery or subfolders.
fn supports_atomic_if_empty_delete(provider: &str) -> bool {
    provider == "sample"
}

fn has_hierarchy_prefix(folder: &str, root: &str, delim: &str) -> bool {
    if !delim.is_empty() {
        return folder.starts_with(&format!("{root}{delim}"));
    }
    [" / ", "/", "."]
        .iter()
        .any(|d| folder.starts_with(&format!("{root}{d}")))
}

#[derive(Default)]
struct SampleFolderOutcome {
    rows: Value,
    created_id: Option<String>,
    renamed: Option<(String, String, String)>,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct ServerRuleSync {
    updated: usize,
    failed: usize,
    list_failed: bool,
}

/// A folder of the folder pane created under another, renamed, deleted,
/// moved or copied. The provider does it and lists the folders again. A
/// folder whose ID changed (IMAP names are IDs) takes its cached mail and
/// its sync state along, so nothing is downloaded again, and every rule
/// that names a renamed or moved folder, Bareed's or the server's, is
/// pointed at it again. The change can be undone (`undo` in the body says
/// how), but a folder made by Undo's own change can't be.
fn folder_change(s: &Store, account: &str, op: &str, b: &Value) -> Result<Value> {
    let _sync_guard = claim_folder_sync(s, account)?;
    s.resume_folder_relocation(account)?;
    let config = s.config(account)?;
    let provider = val(&config, "/provider");
    let id = val(b, "/id");
    if op != "folder" {
        required(b, "/id")?;
    }
    if [&id, &val(b, "/parent")]
        .into_iter()
        .any(|f| crate::store::mailboxes::owner(f).is_some())
    {
        return Err(crate::i18n::tr(crate::workspace::folders::SHARED_FOLDER).into());
    }
    if matches!(op, "folder" | "folder-rename") && required(b, "/name")?.trim().is_empty() {
        return Err(crate::i18n::tr("Name the folder.").into());
    }
    let before_rows: Vec<Value> = config["folders"].as_array().cloned().unwrap_or_default();
    let before: Vec<String> = before_rows.iter().map(|f| val(f, "/id")).collect();
    // Revalidate folder identity (ID, monotonic local instance token, and IMAP
    // UIDVALIDITY when known) before executing an undo action so Undo never
    // acts on a deleted-and-recreated folder at the same path.
    if b["undoing"] == true {
        if let Some(expected) = b["expectedId"].as_str() {
            if expected != id {
                return Err(
                    crate::i18n::tr("This folder has changed, so the undo was skipped.").into(),
                );
            }
        }
        if !before.iter().any(|f| f == &id) {
            return Err(
                crate::i18n::tr("This folder has changed, so the undo was skipped.").into(),
            );
        }
        if let Some(expected_token) = b["expectedToken"].as_u64() {
            if s.folder_instance_token(account, &id)? != Some(expected_token) {
                return Err(
                    crate::i18n::tr("This folder has changed, so the undo was skipped.").into(),
                );
            }
        }
        if let Some(expected_validity) = b["expectedValidity"].as_u64() {
            if s.folder_cursor_validity(account, &id)? != Some(expected_validity) {
                return Err(
                    crate::i18n::tr("This folder has changed, so the undo was skipped.").into(),
                );
            }
        }
    }
    // Undoing a new folder takes it away only while nothing is in it, and
    // only on providers that can enforce empty-only deletion atomically.
    if b["ifEmpty"] == true {
        if !supports_atomic_if_empty_delete(&provider) {
            return Err(crate::i18n::tr(
                "This mail server can't safely confirm the folder is empty before deleting it, so it was kept.",
            )
            .into());
        }
        if !s.folder_message_ids(account, &id)?.is_empty()
            || before
                .iter()
                .any(|f| f != &id && has_hierarchy_prefix(f, &id, ""))
        {
            return Err(crate::i18n::tr("Mail is in this folder now, so it was kept.").into());
        }
    }
    let (rows, created_id, authoritative_rename) = if provider == "sample" {
        let out = sample_folders(&config, op, b)?;
        (out.rows, out.created_id, out.renamed)
    } else {
        let mut req = json!({"op":op,"id":id,"name":b["name"],"parent":b["parent"]});
        if b["permanent"] == true {
            req["permanent"] = json!(true);
        } else if op == "folder-delete" {
            // Deleted into Deleted Items: the provider needs to know which.
            req["trash"] = json!(config["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|f| f["role"] == "trash")
                .map(|f| val(f, "/id"))
                .unwrap_or_default());
        }
        if b["ifEmpty"] == true {
            req["ifEmpty"] = json!(true);
        }
        if b["undoing"] == true {
            if let Some(expected_validity) = b["expectedValidity"].as_u64() {
                req["expectedValidity"] = json!(expected_validity);
            }
        }
        let reply = call(s, &config, req)?;
        let created_id = (reply["created"] == true)
            .then(|| val(&reply, "/createdId"))
            .filter(|cid| !cid.is_empty());
        let renamed = match (reply["renamedFrom"].as_str(), reply["renamedTo"].as_str()) {
            (Some(from), Some(to)) if !from.is_empty() && !to.is_empty() => {
                Some((from.to_owned(), to.to_owned(), val(&reply, "/delimiter")))
            }
            _ => None,
        };
        (reply["folders"].clone(), created_id, renamed)
    };
    if !rows.is_array() {
        return Err(crate::i18n::tr("The mail server did not list the folders.").into());
    }
    let after: std::collections::HashSet<String> = rows
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| val(f, "/id"))
        .collect();
    let auth_ref = authoritative_rename
        .as_ref()
        .map(|(f, t, d)| (f.as_str(), t.as_str(), d.as_str()));
    let renamed = if matches!(op, "folder-rename" | "folder-move") {
        renamed_folders_checked(&id, &before, &after, auth_ref)?
    } else {
        Default::default()
    };
    let trashed = if op == "folder-delete" && b["permanent"] != true {
        renamed_folders_checked(&id, &before, &after, auth_ref)?
    } else {
        Default::default()
    };
    let names = folder_name_changes(&before_rows, &rows, &renamed);
    let (pins, sorted) = (s.favorite_folders(account)?, s.folder_sort(account)?);
    let mut all_moves = renamed.clone();
    for (old, new) in &trashed {
        all_moves.insert(old.clone(), new.clone());
    }
    let gone: Vec<String> = before
        .iter()
        .filter(|f| !after.contains(*f) && !all_moves.contains_key(*f))
        .cloned()
        .collect();
    let local = s.relocate_folders(account, &rows, pins, sorted, &all_moves, &renamed, &gone)?;
    let mut out = json!({"ok":true,"folders":rows,"renamed":renamed});
    if matches!(op, "folder-rename" | "folder-move") {
        let srv = server_rule_folders(s, &config, &names);
        let mut note = String::new();
        if local + srv.updated > 0 {
            note = crate::i18n::tr_n(
                "Updated {} rule that names this folder.",
                "Updated {} rules that name this folder.",
                (local + srv.updated) as i64,
            );
        }
        if srv.list_failed {
            if !note.is_empty() {
                note.push(' ');
            }
            note.push_str(crate::i18n::tr(
                "Could not check server rules for the old folder; check them in Rules.",
            ));
            out["serverRulesFailed"] = json!(true);
        }
        if srv.failed > 0 {
            if !note.is_empty() {
                note.push(' ');
            }
            note.push_str(&crate::i18n::tr_n(
                "{} server rule still names the old folder; check it in Rules.",
                "{} server rules still name the old folder; check them in Rules.",
                srv.failed as i64,
            ));
            out["serverRulesFailed"] = json!(true);
        }
        out["rulesUpdated"] = json!(local + srv.updated);
        if !note.is_empty() {
            out["note"] = json!(note);
        }
    }
    if b["undoing"] != true {
        let moved_ids = if op == "folder-delete" {
            &trashed
        } else {
            &renamed
        };
        if let Some(mut inverse) = folder_inverse(
            &provider,
            op,
            b,
            &before,
            &after,
            moved_ids,
            created_id.as_deref(),
        ) {
            stamp_folder_undo_identity(s, account, &mut inverse)?;
            s.record_folder_undo(account, inverse);
            out["undoable"] = json!(true);
        }
    }
    Ok(out)
}

/// Captures the immutable folder instance generation token (and IMAP
/// `UIDVALIDITY` when known) on a folder Undo inverse so Undo refuses to act
/// if the folder is deleted and later recreated at the same path.
fn stamp_folder_undo_identity(s: &Store, account: &str, inverse: &mut Value) -> Result<()> {
    let target_id = val(inverse, "/body/id");
    if target_id.is_empty() {
        return Ok(());
    }
    if let Some(token) = s.ensure_folder_instance_token(account, &target_id)? {
        inverse["body"]["expectedToken"] = json!(token);
    }
    if let Some(validity) = s.folder_cursor_validity(account, &target_id)? {
        inverse["body"]["expectedValidity"] = json!(validity);
    }
    Ok(())
}
/// The folder job that puts a folder change back, from what the pane
/// knew before it (`undo`: the folder's parent and name then): a new
/// folder goes again only on providers with atomic empty-only deletion
/// and confirmed new creation; a renamed one takes its name back, a moved
/// one or one deleted to Deleted Items goes back where it was. A folder
/// deleted for good, or copied, has none.
fn folder_inverse(
    provider: &str,
    op: &str,
    b: &Value,
    before: &[String],
    after: &std::collections::HashSet<String>,
    renamed: &std::collections::HashMap<String, String>,
    created_id: Option<&str>,
) -> Option<Value> {
    let undo = b.get("undo").filter(|u| u.is_object())?;
    let id = val(b, "/id");
    let now_id = renamed.get(&id).cloned().unwrap_or_else(|| id.clone());
    let body = match op {
        "folder" => {
            if !supports_atomic_if_empty_delete(provider) {
                return None;
            }
            let made = created_id.filter(|cid| !cid.is_empty())?;
            if before.iter().any(|f| f == made) || !after.contains(made) {
                return None;
            }
            json!({"id":made,"permanent":true,"ifEmpty":true,"expectedId":made})
        }
        "folder-rename" if after.contains(&now_id) => {
            json!({"id":now_id,"name":undo["name"],"expectedId":now_id})
        }
        "folder-move" if after.contains(&now_id) => {
            json!({"id":now_id,"parent":undo["parent"],"expectedId":now_id})
        }
        "folder-delete" if b["permanent"] != true && after.contains(&now_id) => {
            json!({"id":now_id,"parent":undo["parent"],"expectedId":now_id})
        }
        _ => return None,
    };
    let op = match op {
        "folder" => "folder-delete",
        "folder-delete" => "folder-move",
        other => other,
    };
    Some(json!({"op":op,"body":body}))
}
/// The folders whose full name changed (old name to new), for rules
/// that name folders by name: Sieve's `fileinto`.
fn folder_name_changes(
    before: &[Value],
    after: &Value,
    renamed: &std::collections::HashMap<String, String>,
) -> Vec<(String, String)> {
    let now: std::collections::HashMap<String, String> = after
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| (val(f, "/id"), val(f, "/name")))
        .collect();
    let mut out = vec![];
    for f in before {
        let (id, name) = (val(f, "/id"), val(f, "/name"));
        let to = renamed.get(&id).unwrap_or(&id);
        if let Some(new) = now.get(to).filter(|n| **n != name && !name.is_empty()) {
            out.push((name, new.clone()));
        }
    }
    out
}
/// Points the server's Sieve rules (IMAP's ManageSieve, Proton's filters)
/// that file into a renamed folder at its new name. Microsoft and Gmail
/// rules name folders by ID, which stays. Distinguishes unsupported providers
/// from failed rule discovery or update failures.
fn server_rule_folders(s: &Store, config: &Value, names: &[(String, String)]) -> ServerRuleSync {
    if names.is_empty()
        || !matches!(config["provider"].as_str(), Some("imap" | "proton-native"))
        || config["google"] == true
    {
        return ServerRuleSync::default();
    }
    let list = match call(
        s,
        config,
        json!({"op":"server-rules","change":{"kind":"list"}}),
    ) {
        Ok(list) => list,
        Err(_) => {
            return ServerRuleSync {
                updated: 0,
                failed: 0,
                list_failed: true,
            };
        }
    };
    if list["unsupported"] == true {
        return ServerRuleSync::default();
    }
    let Some(rules) = list["rules"].as_array() else {
        return ServerRuleSync {
            updated: 0,
            failed: 0,
            list_failed: true,
        };
    };
    let (mut updated, mut failed) = (0, 0);
    for rule in rules {
        let (field, script) = match (rule["script"].as_str(), rule["Sieve"].as_str()) {
            (Some(x), _) => ("script", x),
            (None, Some(x)) => ("Sieve", x),
            _ => continue,
        };
        let Some(new) = crate::server_rules::rename_fileinto(script, names) else {
            continue;
        };
        let mut patch = json!({});
        patch[field] = json!(new);
        match call(
            s,
            config,
            json!({"op":"server-rules","change":{"kind":"update","before":rule,"patch":patch}}),
        ) {
            Ok(v)
                if v["notApplied"] != true
                    && v["outcomeUnknown"] != true
                    && v["conflict"] != true
                    && v["unsupported"] != true =>
            {
                updated += 1
            }
            _ => failed += 1,
        }
    }
    ServerRuleSync {
        updated,
        failed,
        list_failed: false,
    }
}
/// The new IDs of folder `id` and its hierarchy-delimited subfolders where the
/// folder's name is its ID (IMAP/sample). Uses authoritative old/new IDs and
/// delimiter from the provider when available, and rejects ambiguity instead
/// of guessing the shortest fresh folder ID.
fn renamed_folders_checked(
    id: &str,
    before: &[String],
    after: &std::collections::HashSet<String>,
    authoritative: Option<(&str, &str, &str)>,
) -> Result<std::collections::HashMap<String, String>> {
    let mut out = std::collections::HashMap::new();
    if after.contains(id) {
        return Ok(out);
    }
    if let Some((old, new, delim)) = authoritative {
        if old != id || new.is_empty() || !after.contains(new) {
            return Err(
                crate::i18n::tr("The mail server returned an unexpected renamed folder.").into(),
            );
        }
        out.insert(id.to_owned(), new.to_owned());
        if !delim.is_empty() {
            for f in before {
                if f != id && has_hierarchy_prefix(f, id, delim) && !after.contains(f) {
                    let mapped = format!("{new}{}", &f[id.len()..]);
                    if !after.contains(&mapped) {
                        return Err(crate::i18n::tr(
                            "The mail server returned an unexpected renamed folder.",
                        )
                        .into());
                    }
                    out.insert(f.clone(), mapped);
                }
            }
        }
        return Ok(out);
    }
    let under: Vec<&String> = before
        .iter()
        .filter(|f| (f.as_str() == id || has_hierarchy_prefix(f, id, "")) && !after.contains(*f))
        .collect();
    let fresh: Vec<&String> = after.iter().filter(|f| !before.contains(*f)).collect();
    let matching: Vec<&String> = fresh
        .into_iter()
        .filter(|root| {
            under
                .iter()
                .all(|f| after.contains(&format!("{root}{}", &f[id.len()..])))
        })
        .collect();
    match matching.as_slice() {
        [root] => {
            for f in under {
                out.insert(f.clone(), format!("{root}{}", &f[id.len()..]));
            }
            Ok(out)
        }
        _ => Err(crate::i18n::tr("The mail server returned an unexpected renamed folder.").into()),
    }
}
/// The sample mailbox's folders after a folder command: names are IDs, and
/// a subfolder's name is its parent's, " / ", then its own, as Outlook's are.
fn sample_folders(config: &Value, op: &str, b: &Value) -> Result<SampleFolderOutcome> {
    let mut rows: Vec<Value> = config["folders"].as_array().cloned().unwrap_or_default();
    let id = val(b, "/id");
    let parent = val(b, "/parent");
    let under = |p: &str, name: &str| {
        if p.is_empty() {
            name.to_owned()
        } else {
            format!("{p} / {name}")
        }
    };
    let inside = |f: &str, root: &str| f == root || f.starts_with(&format!("{root} / "));
    let own = |f: &str| f.rsplit(" / ").next().unwrap_or(f).to_owned();
    let exists = |rows: &[Value], name: &str| {
        rows.iter()
            .any(|f| val(f, "/id").eq_ignore_ascii_case(name))
    };
    let mut created_id = None;
    let mut renamed = None;
    match op {
        "folder" => {
            let name = under(&parent, &required(b, "/name")?);
            if exists(&rows, &name) {
                return Err(crate::i18n::tr("Folder already exists.").into());
            }
            rows.push(json!({"id":name,"name":name,"role":""}));
            created_id = Some(name);
        }
        "folder-delete" => {
            if b["ifEmpty"] == true
                && rows.iter().any(|f| {
                    let fid = val(f, "/id");
                    fid != id && inside(&fid, &id)
                })
            {
                return Err(crate::i18n::tr("Mail is in this folder now, so it was kept.").into());
            }
            rows.retain(|f| !inside(&val(f, "/id"), &id));
        }
        "folder-rename" | "folder-move" => {
            if op == "folder-move" && inside(&parent, &id) {
                return Err(crate::i18n::tr("A folder can't go inside itself.").into());
            }
            let base = match op {
                "folder-rename" => under(
                    id.rsplit_once(" / ").map(|p| p.0).unwrap_or(""),
                    &required(b, "/name")?,
                ),
                _ => under(&parent, &own(&id)),
            };
            if exists(&rows, &base) {
                return Err(crate::i18n::tr("Folder already exists.").into());
            }
            for f in rows.iter_mut() {
                let fid = val(f, "/id");
                if inside(&fid, &id) {
                    let renamed_id = format!("{base}{}", &fid[id.len()..]);
                    f["id"] = json!(renamed_id);
                    f["name"] = json!(renamed_id);
                }
            }
            renamed = Some((id, base, " / ".to_owned()));
        }
        "folder-copy" => {
            let base = under(&parent, &own(&id));
            if exists(&rows, &base) {
                return Err(crate::i18n::tr("Folder already exists.").into());
            }
            rows.push(json!({"id":base,"name":base,"role":""}));
        }
        _ => return Err(crate::i18n::tr("Unknown operation.").into()),
    }
    Ok(SampleFolderOutcome {
        rows: Value::Array(rows),
        created_id,
        renamed,
    })
}
/// Marks every message of the folders read, as Outlook's Mark all as read
/// does, through the same folder work as Empty folder.
fn mark_folders_read(s: &Store, account: &str, b: &Value, now: DateTime<Utc>) -> Result<Value> {
    let folders: Vec<String> = b["folders"]
        .as_array()
        .ok_or(crate::i18n::tr("Choose a mail folder"))?
        .iter()
        .filter_map(|f| f.as_str().map(str::to_owned))
        .collect();
    let mut marked = 0u64;
    let mut failed = None;
    for folder in &folders {
        let snapshot = s.folder_snapshot(account)?;
        let check = json!({"folder":format!("provider:{folder}"),
            "incarnation":snapshot["incarnation"],"revision":snapshot["revision"],"offline":true});
        let mut event = match s.start_folder(account, &check, true, || true) {
            Ok(event) => event,
            Err(e) if folders.len() > 1 => {
                failed.get_or_insert(e.to_string());
                continue;
            }
            Err(e) => return Err(e),
        };
        while event["more"] == true {
            event = s.folder_command(account, &event, "folder-step")?;
        }
        if event["phase"] == "queued" {
            flush_tracking(s, account, now.timestamp(), &mut event)?;
            event = s.latest_folder(&event)?;
        }
        marked += event["committed"].as_u64().unwrap_or(0);
    }
    let mut result = json!({"ok":true,"note":crate::i18n::tr_n(
        "Marked {} message as read.",
        "Marked {} messages as read.",
        marked as i64,
    )});
    if marked == 0 {
        if let Some(e) = failed {
            result["note"] = json!(e);
        }
    }
    Ok(result)
}
pub(crate) fn call(s: &Store, c: &Value, req: Value) -> Result<Value> {
    checked(call_value(s, c, req)?)
}
/// The mail process's answer as it is, with the status of a refusal.
fn call_value(s: &Store, c: &Value, req: Value) -> Result<Value> {
    Transport::open(s, c, req)?.read()
}
/// The account's server rules as the server lists them now, for a copy to
/// Bareed rules.
#[cfg(not(test))]
fn fresh_server_rules(s: &Store, config: &Value, _req: &Value) -> Result<Value> {
    call(
        s,
        config,
        json!({"op":"server-rules","change":{"kind":"list"}}),
    )
}
/// There is no server in tests: it lists the rules the request holds.
#[cfg(test)]
fn fresh_server_rules(s: &Store, _config: &Value, req: &Value) -> Result<Value> {
    if let Some(meanwhile) = WHILE_LISTING.with(|c| c.borrow_mut().take()) {
        meanwhile(s);
    }
    let rules = req["all"]
        .as_array()
        .filter(|all| !all.is_empty())
        .or_else(|| req["rules"].as_array())
        .cloned()
        .unwrap_or_default();
    Ok(json!({"rules": rules, "capabilities": req["capabilities"]}))
}
#[cfg(test)]
thread_local! {
    /// What happens in the store while the server is asked for its rules,
    /// once: a test's stand-in for the reader working in the meantime.
    pub(crate) static WHILE_LISTING: std::cell::RefCell<Option<Box<dyn FnOnce(&Store)>>> =
        const { std::cell::RefCell::new(None) };
}
/// Changes Bareed rule `id` as it is stored at that moment, with its
/// versions, in one step (see `Store::change_rule`). A rule that is no
/// longer there is an error.
fn change_stored_rule(
    s: &Store,
    account: &str,
    id: &str,
    how: impl FnMut(&mut Value) -> Result<bool>,
) -> Result<()> {
    match s.change_rule(account, id, how)? {
        Some(_) => Ok(()),
        None => Err(crate::i18n::tr("This item is no longer available.").into()),
    }
}
/// Stores a Bareed rule, and the versions it carries beside it: the rule
/// itself, which is read each time the rules run, stays small.
fn save_rule_with_versions(s: &Store, account: &str, mut rule: Value) -> Result<String> {
    let versions = rule
        .as_object_mut()
        .and_then(|o| o.remove("history"))
        .and_then(|kept| kept.as_array().cloned())
        .unwrap_or_default();
    let id = s.save_item(account, "Rules", rule)?;
    s.set_rule_versions(account, &id, &versions)?;
    Ok(id)
}
/// Removes a Bareed rule, the versions kept beside it, and its send-tracking state.
fn remove_rule(s: &Store, account: &str, id: &str) -> Result<()> {
    s.remove(account, "Rules", id)?;
    s.set_rule_versions(account, id, &[])?;
    let _ = s.clear_rule_send_state(account, id)?;
    Ok(())
}
/// The Bareed rules of `account` that are linked copies, as a listing of its
/// server rules names them, so a server rule can say it has one.
fn linked_copies(s: &Store, account: &str) -> Result<Value> {
    use crate::server_rules::linked;
    let copies: Vec<Value> = s
        .rules(account)?
        .iter()
        .filter(|r| linked::linked(r) && r["source"]["account"] == account)
        .map(|r| {
            json!({
                "id": val(r, "/id"),
                "serverId": linked::server_id(r),
                "name": crate::store::display_rule_name(r),
            })
        })
        .collect();
    Ok(json!(copies))
}
/// What a listing of `account`'s server rules (`result`) means for its
/// linked copies: a copy whose server rule changed or is gone is flagged,
/// and one that is as its rule is now loses its flag. A copy that already
/// does what its changed rule copies to (the rule changed only in what the
/// copy leaves out) follows it without a word. Only that is written, on
/// the rule as it is stored at that moment; the copy keeps doing what it
/// did until the reader chooses. The listing then names the copies
/// (`copies`).
///
/// `settled` holds the copies that were as their rules are before this step
/// turned rules off on the server: the turning off is the reader's own
/// doing, not a change to tell them of, so those copies are kept as they are.
pub(crate) fn link_server_rules(
    s: &Store,
    account: &str,
    result: &mut Value,
    settled: Option<&[String]>,
) -> Result<()> {
    use crate::server_rules::{linked, to_local};
    let Some(server) = result["rules"].as_array() else {
        return Ok(());
    };
    let ours = |r: &Value| linked::linked(r) && r["source"]["account"] == account;
    let rules = s.rules(account)?;
    if rules.iter().any(ours) {
        let listed = linked::listed(server);
        let flags = linked::flags(account, &rules, &listed);
        // The rules as copying maps them now, for the copies that changed.
        let planned: Vec<Vec<to_local::Copy>> = if flags.iter().any(|f| f.to.is_some()) {
            let config = s.config(account)?;
            let folders = to_local::folders(&config);
            let cx = to_local::Context {
                account,
                imap: config["provider"] == "imap",
                outlook: config["provider"] == "outlook",
                folders: &folders,
                labels: &result["capabilities"]["labels"],
            };
            to_local::plan_all(server, &[], &[], &cx).0
        } else {
            vec![]
        };
        for r in rules.iter().filter(|r| ours(r)) {
            let id = val(r, "/id");
            let flag = flags.iter().find(|f| f.id == id);
            let server_on = listed
                .iter()
                .find(|(sid, _, _)| sid == linked::server_id(r))
                .is_some_and(|(_, _, on)| *on);
            let same: Option<&to_local::Copy> = flag
                .and_then(|f| f.to.as_ref())
                .and_then(|to| {
                    planned
                        .iter()
                        .flatten()
                        .find(|c| c.server_id == linked::server_id(r) && &c.fingerprint == to)
                })
                .filter(|c| linked::same_work(r, *c));
            let turned_off = flag.is_some_and(|f| f.drift == linked::Drift::Changed)
                && settled.is_some_and(|ids| ids.contains(&id));
            let tell = |rule: &mut Value| -> bool {
                let mut changed = if let Some(c) = same {
                    linked::follow(rule, c)
                } else {
                    let c = linked::set_flag(rule, flag);
                    if turned_off {
                        linked::keep(rule);
                    }
                    c || turned_off
                };
                // Never double-forward when a server rule is re-enabled while its
                // linked Bareed send copy is on.
                if server_on && rule["enabled"] == true && crate::rules::rule_has_send_action(rule)
                {
                    rule["enabled"] = json!(false);
                    let sf = to_local::server_forwards_gap();
                    let gaps = rule["source"]
                        .as_object_mut()
                        .map(|src| src.entry("gaps").or_insert_with(|| json!([])));
                    if let Some(arr) = gaps.and_then(Value::as_array_mut) {
                        if !arr.contains(&sf) {
                            arr.push(sf);
                        }
                    }
                    changed = true;
                }
                changed
            };
            if !tell(&mut r.clone()) {
                continue;
            }
            // The rule may have been changed since the rules were read:
            // only what the listing says of it is written, on the rule as
            // it is stored now, if it is still the copy that was looked
            // at. The rule is held from that read to the write, so a change
            // saved meanwhile is neither lost nor written over.
            s.change_rule(account, &id, |now| {
                Ok(now["source"]["serverId"] == r["source"]["serverId"]
                    && now["source"]["fingerprint"] == r["source"]["fingerprint"]
                    && tell(now))
            })?;
        }
    }
    result["copies"] = linked_copies(s, account)?;
    Ok(())
}

/// Executes a single contact/directory photo fetch through the provider transport
/// under the account lifecycle lock so concurrent account removal never races.
pub(crate) fn provider_contact_photo(s: &Store, account: &str, req: Value) -> Result<Value> {
    let lock = account_lock(&s.root, account);
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    let Some(config) = s.try_config(account)? else {
        return Ok(json!({"noPhoto":true}));
    };
    call(s, &config, req)
}
fn required(v: &Value, path: &str) -> Result<String> {
    let s = val(v, path);
    if s.trim().is_empty() {
        let name = match path {
            "/title" => "a title or subject",
            "/to" => "at least one recipient",
            "/name" => "a name",
            "/email" => "an email address",
            "/start" => "a start time",
            "/end" => "an end time",
            "/folder" => "a folder",
            other => other.trim_start_matches('/'),
        };
        return Err(crate::i18n::tr1("Enter {}.", &crate::i18n::tr_str(name)).into());
    }
    Ok(s)
}
/// The change queue's entry for the server: a move to a Junk folder the
/// server may not have yet asks for it to be created first, whatever made
/// the move (the Junk command, Move, a rule or the blocked senders).
fn for_server(action: &Value, synthetic_junk: Option<&str>) -> Value {
    let mut action = action.clone();
    if action["type"] == "move" && synthetic_junk.is_some_and(|j| action["value"] == j) {
        action["create"] = json!(true);
    }
    action
}
/// A folder's name for status messages; its ID when the account doesn't list it.
fn folder_name(config: &Value, id: &str) -> String {
    config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["id"] == id)
        .map(|f| {
            let name = val(f, "/name");
            if name.is_empty() {
                String::new()
            } else {
                crate::i18n::format_folder_name(id, &name, &val(f, "/role"))
            }
        })
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| id.to_owned())
}
/// The small metadata subset `imap::locate` needs to tell a candidate message
/// apart, keeping bodies, HTML and attachments off the provider IPC pipe.
pub(crate) fn reconcile_identity(m: &Value) -> Value {
    json!({
        "internetMessageId": val(m, "/internetMessageId"),
        "subject": val(m, "/subject"),
        "receivedDateTime": val(m, "/receivedDateTime"),
        "from": {"emailAddress": {"address": val(m, "/from/emailAddress/address")}},
    })
}
fn is_throttle_error(error: &str) -> bool {
    error.contains("HTTP 429") || error.contains("HTTP 503")
}
struct DeferredAck {
    id: String,
    key: Vec<u8>,
    remote: String,
    folder: Option<String>,
    owner: String,
    owner_folder: String,
}

#[allow(clippy::too_many_arguments)]
fn apply_batch_ack(
    s: &Store,
    account: &str,
    group: Vec<(Vec<u8>, String, Value, Value)>,
    ack: &Value,
    failed: &mut HashSet<String>,
    unplaced: &mut HashSet<String>,
    deferred_acks: &mut Vec<DeferredAck>,
    deferred_ids: &mut HashSet<String>,
    first_error: &mut Option<String>,
    classify_throttled: &mut bool,
) -> Result<()> {
    if let Some(error) = ack["error"].as_str() {
        if ack["throttled"] == true || is_throttle_error(error) {
            *classify_throttled = true;
        }
        for (_, gid, _, _) in group {
            failed.insert(gid);
        }
        first_error.get_or_insert_with(|| error.to_owned());
    } else if let Some(results) = ack["results"].as_array() {
        for (idx, (k, gid, _, _)) in group.into_iter().enumerate() {
            let Some(item) = results.get(idx) else {
                failed.insert(gid);
                first_error.get_or_insert_with(|| {
                    crate::i18n::tr("Incomplete batch response from provider.").into()
                });
                continue;
            };
            if let Some(raw) = item["error"].as_str() {
                let error = raw.trim().trim_end_matches('.');
                if item["throttled"] == true || is_throttle_error(raw) {
                    *classify_throttled = true;
                    failed.insert(gid);
                    first_error.get_or_insert_with(|| raw.to_owned());
                } else if item["gone"] == true {
                    s.recheck(account, &gid)?;
                    unplaced.insert(gid);
                } else if item["refused"] == true {
                    s.unqueue(account, &gid, &k, true)?;
                    unplaced.insert(gid);
                    first_error.get_or_insert_with(|| {
                        crate::i18n::tr1("The server refused a change: {}.", &error)
                    });
                } else {
                    failed.insert(gid);
                    first_error.get_or_insert_with(|| raw.to_owned());
                }
            } else {
                match required(item, "/remote") {
                    Ok(remote) => {
                        let folder = item["folder"].as_str();
                        match s.ack_with_folder_outcome(account, &gid, &k, &remote, folder, None)? {
                            AckOutcome::Applied => {}
                            AckOutcome::Deferred {
                                owner,
                                folder: owner_folder,
                            } => {
                                deferred_ids.insert(gid.clone());
                                deferred_acks.push(DeferredAck {
                                    id: gid,
                                    key: k,
                                    remote,
                                    folder: folder.map(str::to_owned),
                                    owner,
                                    owner_folder,
                                });
                            }
                            AckOutcome::Revalidate => {
                                unplaced.insert(gid);
                            }
                        }
                    }
                    Err(e) => {
                        failed.insert(gid);
                        first_error.get_or_insert_with(|| e.to_string());
                    }
                }
            }
        }
    } else {
        for (_, gid, _, _) in group {
            failed.insert(gid);
        }
        first_error.get_or_insert_with(|| {
            crate::i18n::tr("Incomplete batch response from provider.").into()
        });
    }
    Ok(())
}
/// Sends the change queue to the server, oldest first. A change that fails
/// for a passing reason stays queued, with every later change of the same
/// message, for the next round. A change the server refuses for good, or
/// that finds the message gone from where Bareed last saw it, leaves the
/// queue with every later move of the message, and the message is then
/// filed where the server has it, never where Bareed guesses it was. Its
/// other changes wait for that and then replay against the message where it
/// is now. So are messages the server deleted while changes of them waited.
/// A message the server can't place for certain keeps its mark and its
/// changes for a later round; only a confirmed absence deletes it here.
/// Each answer that can't place it puts the next lookup further off (see
/// `store::placement_delay`), up to a day, until the user retries or
/// discards its changes.
#[cfg(test)]
pub(crate) fn drain(s: &Store, account: &str, config: &Value) -> Result<()> {
    drain_at(s, account, config, Utc::now().timestamp())
}
pub(crate) fn drain_at(s: &Store, account: &str, config: &Value, now: i64) -> Result<()> {
    drain_tracking(s, account, config, now, &mut Value::Null)
}
fn drain_tracking(
    s: &Store,
    account: &str,
    config: &Value,
    now: i64,
    event: &mut Value,
) -> Result<()> {
    let synthetic_junk = crate::junk::synthetic(config);
    // Looked for in this sync and not placed: not looked for again until later.
    let mut looked = HashSet::new();
    let mut budget = 4;
    let mut failed = HashSet::new();
    let mut first_error = None;
    // One status line per refused or overtaken move, finished once the
    // message is located: (message, target, line).
    let mut notes: Vec<(String, String, String)> = vec![];
    let mut lines = vec![];
    let mut transport = None;
    fn open<'a>(s: &'a Store, config: &Value, transport: &mut Option<Transport<'a>>) -> Result<()> {
        if transport.is_none() {
            let mut t = Transport::open(s, config, json!({"op":"queue"}))?;
            checked(t.read()?)?;
            *transport = Some(t);
        }
        Ok(())
    }
    fn read_reply(transport: &mut Option<Transport<'_>>) -> Value {
        let res = match transport.as_mut() {
            Some(t) => t.read(),
            None => Err(crate::i18n::tr("The mail provider connection is closed.").into()),
        };
        match res {
            Ok(v) => v,
            Err(e) => {
                // Drop and terminate a stalled or broken worker so the next
                // attempt restarts a fresh provider process.
                *transport = None;
                json!({"error": e.to_string(), "disconnected": true})
            }
        }
    }
    fn send_and_read(transport: &mut Option<Transport<'_>>, msg: &Value) -> Value {
        let write_res = match transport.as_mut() {
            Some(t) => t.write(msg),
            None => Err(crate::i18n::tr("The mail provider connection is closed.").into()),
        };
        if let Err(e) = write_res {
            *transport = None;
            return json!({"error": e.to_string(), "disconnected": true});
        }
        read_reply(transport)
    }
    let is_outlook = config["provider"] == "outlook";
    let mut classify_throttled = false;
    let mut deferred_acks: Vec<DeferredAck> = vec![];
    let mut deferred_ids: HashSet<String> = HashSet::new();
    let retry_deferred = |deferred_acks: &mut Vec<DeferredAck>,
                          deferred_ids: &mut HashSet<String>,
                          unplaced: &mut HashSet<String>|
     -> Result<bool> {
        let mut any_resolved = false;
        loop {
            let mut resolved_round = false;
            let mut remaining = Vec::with_capacity(deferred_acks.len());
            for d in std::mem::take(deferred_acks) {
                match s.ack_with_folder_outcome(
                    account,
                    &d.id,
                    &d.key,
                    &d.remote,
                    d.folder.as_deref(),
                    Some((&d.owner, &d.owner_folder)),
                )? {
                    AckOutcome::Applied => {
                        deferred_ids.remove(&d.id);
                        resolved_round = true;
                        any_resolved = true;
                    }
                    AckOutcome::Revalidate => {
                        deferred_ids.remove(&d.id);
                        unplaced.insert(d.id);
                        resolved_round = true;
                        any_resolved = true;
                    }
                    AckOutcome::Deferred { owner, folder } => {
                        remaining.push(DeferredAck {
                            owner,
                            owner_folder: folder,
                            ..d
                        });
                    }
                }
            }
            *deferred_acks = remaining;
            if !resolved_round || deferred_acks.is_empty() {
                break;
            }
        }
        Ok(any_resolved)
    };
    // A message located or unblocked in one pass replays its waiting changes in the next.
    let mut stop_queue = false;
    for _ in 0..4 {
        // Messages whose place on the server isn't known: their changes are
        // not sent anywhere until it is.
        let mut unplaced: HashSet<String> = s.rechecks(account)?.into_iter().collect();
        let mut after: Option<Vec<u8>> = None;
        loop {
            let batch = s.pending_after(account, after.as_deref())?;
            if batch.is_empty() {
                break;
            }
            let mut i = 0;
            while i < batch.len() {
                if job_cancelled() {
                    stop_queue = true;
                    break;
                }
                let (ref key, ref job) = batch[i];
                let action = &job["action"];
                if action["job"].is_string() {
                    let action_type = val(action, "/type");
                    let start = i;
                    let mut ids = HashSet::new();
                    let mut candidates = vec![];
                    while i < batch.len() && i - start < if is_outlook { 20 } else { 64 } {
                        let (k, p) = &batch[i];
                        let gid = required(p, "/message")?;
                        if p["action"]["job"] != action["job"]
                            || p["action"]["chunk"] != action["chunk"]
                            || !ids.insert(gid.clone())
                        {
                            break;
                        }
                        i += 1;
                        after = Some(k.clone());
                        if !s.is_queued(k)? {
                            continue;
                        }
                        if unplaced.contains(&gid) || deferred_ids.contains(&gid) {
                            continue;
                        }
                        if failed.contains(&gid) || budget == 0 {
                            failed.insert(gid);
                            continue;
                        }
                        candidates.push((k, p, gid));
                    }
                    let pending: Vec<_> = candidates.iter().map(|(_, p, _)| *p).collect();
                    let mut items = s.eligible_folder(account, &pending, now)?;
                    let reply = (|| -> Result<Value> {
                        if items.is_empty() {
                            return Ok(Value::Null);
                        }
                        if items[0]["localDiscard"] != true {
                            open(s, config, &mut transport)?;
                            let t = transport
                                .as_mut()
                                .ok_or(crate::i18n::tr("Provider unavailable"))?;
                            items = s.dispatch_folder(account, &pending, now, |bulk| {
                                t.write(&json!({"bulk":bulk}))
                            })?;
                            if items.is_empty() {
                                return Ok(Value::Null);
                            }
                            if items[0]["localDiscard"] != true {
                                budget -= 1;
                                return checked(t.read()?);
                            }
                        }
                        // Local settlement uses the same receipt checks under the account sync claim.
                        let results: Vec<_> = items
                            .iter()
                            .map(|item| {
                                json!({
                                    "sequence": item["sequence"],
                                    "discardMissing": true,
                                    "gone": true,
                                    "ok": true
                                })
                            })
                            .collect();
                        Ok(json!({"results":results}))
                    })();
                    let reply = match reply {
                        Ok(v) => v,
                        Err(e) => {
                            drop(transport.take());
                            for p in pending {
                                if items.iter().any(|v| v["sequence"] == p["sequence"]) {
                                    s.delay_folder(
                                        account,
                                        p,
                                        now,
                                        &json!({"error":e.to_string()}),
                                    )?;
                                }
                            }
                            return Err(e);
                        }
                    };
                    for (k, p, gid) in candidates {
                        if !items.iter().any(|v| v["sequence"] == p["sequence"]) {
                            failed.insert(gid);
                            continue;
                        }
                        let mut matches = reply["results"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|r| r["sequence"] == p["sequence"]);
                        let r = matches
                            .next()
                            .filter(|_| matches.next().is_none())
                            .unwrap_or(&Value::Null);
                        let success = r["ok"] == true
                            && !r["error"].is_string()
                            && match action_type.as_str() {
                                "purge" => r["gone"] == true,
                                "mark read" => r["remote"] == p["action"]["remote"],
                                "move" => r["remote"].as_str().is_some_and(|id| !id.is_empty()),
                                _ => false,
                            };
                        if r["discardMissing"] == true && r["gone"] == true && r["ok"] == true
                            || success
                            || r["refused"] == true
                                && r["folder"].is_string()
                                && r["isRead"].is_boolean()
                        {
                            if let Some(latest) = s.settle_folder(account, k, p, r)? {
                                if latest["job"] == event["job"] {
                                    *event = latest;
                                }
                            }
                            if r["discardMissing"] == true {
                                failed.insert(gid);
                            }
                        } else {
                            s.delay_folder(account, p, now, r)?;
                            failed.insert(gid);
                            first_error.get_or_insert_with(|| {
                                r["error"]
                                    .as_str()
                                    .unwrap_or_else(|| crate::i18n::tr("Incomplete folder reply"))
                                    .to_owned()
                            });
                        }
                    }
                    continue;
                }
                let id = required(job, "/message")?;
                after = Some(key.clone());
                // Taken out of the queue by an earlier answer in this round.
                if failed.contains(&id)
                    || unplaced.contains(&id)
                    || deferred_ids.contains(&id)
                    || !s.is_queued(key)?
                {
                    i += 1;
                    continue;
                }
                let action_type = val(&job["action"], "/type");
                let provider = val(config, "/provider");
                let local_only_category =
                    matches!(action_type.as_str(), "categorize" | "uncategorize")
                        && (provider == "proton"
                            || (provider == "imap"
                                && crate::provider::mime::category_flag_checked(&val(
                                    &job["action"],
                                    "/value",
                                ))
                                .is_none()));
                if local_only_category {
                    let remote = s
                        .mail_record(account, &id)?
                        .map(|m| val(&m, "/remote"))
                        .unwrap_or_default();
                    match s.ack_with_folder_outcome(account, &id, key, &remote, None, None)? {
                        AckOutcome::Applied => {}
                        AckOutcome::Deferred {
                            owner,
                            folder: owner_folder,
                        } => {
                            deferred_ids.insert(id.clone());
                            deferred_acks.push(DeferredAck {
                                id,
                                key: key.clone(),
                                remote,
                                folder: None,
                                owner,
                                owner_folder,
                            });
                        }
                        AckOutcome::Revalidate => {
                            unplaced.insert(id);
                        }
                    }
                    i += 1;
                    continue;
                }
                // Group consecutive Outlook `classify` actions (distinct messages,
                // up to Graph's 20-item `$batch` limit) so bulk reclassifications
                // travel in batched calls instead of thousands of single PATCHes.
                if is_outlook && val(job, "/action/type") == "classify" {
                    if s.coalesce_classify(account, &id, key)? {
                        i += 1;
                        continue;
                    }
                    if classify_throttled {
                        failed.insert(id);
                        i += 1;
                        continue;
                    }
                    let mut group: Vec<(Vec<u8>, String, Value, Value)> = vec![];
                    let mut seen_ids = HashSet::new();
                    let mut j = i;
                    while j < batch.len() && group.len() < crate::provider::graph::BATCH_LIMIT {
                        let (ref gk, ref gjob) = batch[j];
                        let gid = required(gjob, "/message")?;
                        if failed.contains(&gid)
                            || unplaced.contains(&gid)
                            || deferred_ids.contains(&gid)
                            || !s.is_queued(gk)?
                        {
                            after = Some(gk.clone());
                            j += 1;
                            continue;
                        }
                        if val(gjob, "/action/type") != "classify" {
                            break;
                        }
                        if s.coalesce_classify(account, &gid, gk)? {
                            after = Some(gk.clone());
                            j += 1;
                            continue;
                        }
                        if !seen_ids.insert(gid.clone()) {
                            break;
                        }
                        let m = match s.mail_record(account, &gid) {
                            Ok(Some(m)) => m,
                            Ok(None) => {
                                s.drop_orphan(account, &gid, gk)?;
                                after = Some(gk.clone());
                                j += 1;
                                continue;
                            }
                            Err(e) => {
                                failed.insert(gid);
                                first_error.get_or_insert_with(|| e.to_string());
                                after = Some(gk.clone());
                                j += 1;
                                continue;
                            }
                        };
                        group.push((gk.clone(), gid, gjob["action"].clone(), m));
                        after = Some(gk.clone());
                        j += 1;
                    }
                    i = j;
                    if group.is_empty() {
                        continue;
                    }
                    open(s, config, &mut transport)?;
                    if group.len() == 1 {
                        let (k, gid, action, m) = group.into_iter().next().unwrap();
                        let ack = send_and_read(
                            &mut transport,
                            &json!({"remote":m["remote"],"action":action}),
                        );
                        if let Some(raw) = ack["error"].as_str() {
                            let error = raw.trim().trim_end_matches('.');
                            if ack["throttled"] == true || is_throttle_error(raw) {
                                classify_throttled = true;
                                failed.insert(gid);
                                first_error.get_or_insert_with(|| raw.to_owned());
                            } else if ack["disconnected"] == true {
                                failed.insert(gid);
                                first_error.get_or_insert_with(|| raw.to_owned());
                                transport = None;
                                stop_queue = true;
                                break;
                            } else if ack["gone"] == true {
                                s.recheck(account, &gid)?;
                                unplaced.insert(gid);
                            } else if ack["refused"] == true {
                                s.unqueue(account, &gid, &k, true)?;
                                unplaced.insert(gid);
                                first_error.get_or_insert_with(|| {
                                    crate::i18n::tr1("The server refused a change: {}.", &error)
                                });
                            } else {
                                failed.insert(gid);
                                first_error.get_or_insert_with(|| raw.to_owned());
                            }
                        } else {
                            let remote = required(&ack, "/remote")?;
                            let folder = ack["folder"].as_str();
                            match s
                                .ack_with_folder_outcome(account, &gid, &k, &remote, folder, None)?
                            {
                                AckOutcome::Applied => {}
                                AckOutcome::Deferred {
                                    owner,
                                    folder: owner_folder,
                                } => {
                                    deferred_ids.insert(gid.clone());
                                    deferred_acks.push(DeferredAck {
                                        id: gid,
                                        key: k,
                                        remote,
                                        folder: folder.map(str::to_owned),
                                        owner,
                                        owner_folder,
                                    });
                                }
                                AckOutcome::Revalidate => {
                                    unplaced.insert(gid);
                                }
                            }
                        }
                    } else {
                        let payload: Vec<Value> = group
                            .iter()
                            .map(|(_, _, action, m)| json!({"remote": m["remote"], "action": action}))
                            .collect();
                        let ack = send_and_read(&mut transport, &json!({"batch": payload}));
                        apply_batch_ack(
                            s,
                            account,
                            group,
                            &ack,
                            &mut failed,
                            &mut unplaced,
                            &mut deferred_acks,
                            &mut deferred_ids,
                            &mut first_error,
                            &mut classify_throttled,
                        )?;
                        if ack["disconnected"] == true {
                            transport = None;
                            stop_queue = true;
                            break;
                        }
                    }
                    continue;
                }
                i += 1;
                let key = key.clone();
                let mut job = job.clone();
                let is_move = job["action"]["type"] == "move";
                // Coalesce chained moves (e.g. A -> Junk -> B) or repeated
                // classify ops before sending anything.
                if is_move && s.coalesce_move(account, &id, &key)? {
                    continue;
                }
                if job["action"]["type"] == "classify" && s.coalesce_classify(account, &id, &key)? {
                    continue;
                }
                let resolve = || -> Result<String> {
                    if let Some(folder) =
                        crate::timed::folder(&s.config(account)?, "name", "Snoozed")
                    {
                        return Ok(folder);
                    }
                    let response = call(
                        s,
                        config,
                        json!({"op":"folder","name":"Snoozed","ensure":true}),
                    )?;
                    s.change_folders(account, Some(&response["folders"]), None)?;
                    crate::timed::folder(&s.config(account)?, "name", "Snoozed")
                        .ok_or_else(|| crate::i18n::tr("Cannot find Snoozed folder").into())
                };
                if (is_move && job["action"]["value"] == "@snoozed")
                    || job["action"]["source"] == "@snoozed"
                {
                    let target = match resolve() {
                        Ok(target) => target,
                        Err(e) => {
                            failed.insert(id);
                            first_error.get_or_insert_with(|| e.to_string());
                            continue;
                        }
                    };
                    if is_move && job["action"]["value"] == "@snoozed" {
                        s.mail_action(account, &id, json!({"type":"resolve","value":target}))?;
                        job["action"]["value"] = json!(target);
                    } else {
                        job["action"]["source"] = json!(target);
                    }
                }
                let m = match s.mail_record(account, &id) {
                    Ok(Some(m)) => m,
                    // Orphan op whose Mail record is gone: drop it so it never
                    // bricks the rest of the account's queue.
                    Ok(None) => {
                        s.drop_orphan(account, &id, &key)?;
                        continue;
                    }
                    Err(e) => {
                        failed.insert(id);
                        first_error.get_or_insert_with(|| e.to_string());
                        continue;
                    }
                };
                open(s, config, &mut transport)?;
                let mut action = for_server(&job["action"], synthetic_junk.as_deref());
                let timed = action["source"].is_string();
                let archive = crate::provider::imap::archive_move(config, &action);
                if timed || archive {
                    action["messageId"] = m["internetMessageId"].clone();
                }
                if timed {
                    action["identity"] = reconcile_identity(&m);
                    if is_move {
                        if job["attempted"] == true {
                            action["attempted"] = json!(true);
                        } else {
                            action["checkpoint"] = json!(true);
                        }
                    }
                }
                // Send only the remote ID and action — never the full Mail record.
                let mut ack = send_and_read(
                    &mut transport,
                    &json!({"remote":m["remote"],"action":action}),
                );
                let mut aborted_missing = false;
                loop {
                    if let Some(folder) = ack["cursor"].as_str() {
                        s.set_cursor(account, folder, &ack["value"])?;
                        ack = read_reply(&mut transport);
                    } else if ack["prepared"] == true {
                        let proceed = if timed && is_move {
                            match s.mark_move_attempted(account, &id, &key) {
                                Ok(Some(_)) => true,
                                Ok(None) => {
                                    aborted_missing = true;
                                    false
                                }
                                Err(e) => {
                                    if let Some(t) = transport.as_mut() {
                                        let _ = t.write(&json!({"continue": false}));
                                    }
                                    return Err(e);
                                }
                            }
                        } else {
                            false
                        };
                        ack = send_and_read(&mut transport, &json!({"continue": proceed}));
                    } else {
                        break;
                    }
                }
                if aborted_missing {
                    continue;
                }
                if timed && !archive && ack["gone"] == true && ack.get("error").is_none() {
                    if s.source_gone(account, &id, &key, &ack)? {
                        unplaced.insert(id.clone());
                    } else {
                        failed.insert(id);
                    }
                    continue;
                }
                if ack["queueRefusal"] == true && config["provider"] == "proton-native" {
                    let attempts = s.count_queue_refusal(&key)?;
                    tracing::warn!(attempts, "Proton refused a queued change");
                    if attempts == 0 {
                        continue;
                    }
                    if attempts < 3 {
                        first_error.get_or_insert_with(|| {
                            crate::i18n::tr(
                                "Proton refused a change. Bareed will try again on the next sync.",
                            )
                            .to_owned()
                        });
                        // A session-wide 403 must not consume every waiting job's budget.
                        stop_queue = true;
                        break;
                    }
                    ack["refused"] = json!(true);
                }
                let Some(raw) = ack["error"].as_str() else {
                    let remote = if archive && ack["gone"] == true {
                        String::new()
                    } else {
                        required(&ack, "/remote")?
                    };
                    let folder = ack["folder"].as_str();
                    let outcome = if archive {
                        s.ack_with_flags(account, &id, &key, &remote, &ack["flags"])?
                    } else {
                        s.ack_with_folder_outcome(account, &id, &key, &remote, folder, None)?
                    };
                    match outcome {
                        AckOutcome::Applied => {}
                        AckOutcome::Deferred {
                            owner,
                            folder: owner_folder,
                        } => {
                            deferred_ids.insert(id.clone());
                            deferred_acks.push(DeferredAck {
                                id,
                                key,
                                remote,
                                folder: folder.map(str::to_owned),
                                owner,
                                owner_folder,
                            });
                        }
                        AckOutcome::Revalidate => {
                            unplaced.insert(id);
                        }
                    }
                    if archive {
                        // Re-read later actions after the merge changes their owner.
                        break;
                    }
                    continue;
                };
                if timed && is_move && ack["notExecuted"] == true && ack["disconnected"] != true {
                    s.clear_move_attempted(account, &id, &key)?;
                }
                if ack["throttled"] == true || ack["disconnected"] == true {
                    failed.insert(id);
                    first_error.get_or_insert_with(|| raw.to_owned());
                    if ack["disconnected"] == true {
                        transport = None;
                    }
                    stop_queue = true;
                    break;
                }
                if timed {
                    failed.insert(id);
                    first_error.get_or_insert_with(|| raw.to_owned());
                    continue;
                }
                let error = raw.trim().trim_end_matches('.');
                let target_id = val(&job, "/action/value");
                let target = folder_name(config, &target_id);
                if ack["gone"] == true && is_move {
                    // Keep any move queued concurrently while this request was
                    // in flight, and mark recheck atomically in one transaction.
                    s.unqueue(account, &id, &key, true)?;
                    unplaced.insert(id.clone());
                    notes.push((id, target, String::new()));
                } else if ack["gone"] == true {
                    // Kept: sent again once the message's new place is known.
                    s.recheck(account, &id)?;
                    unplaced.insert(id.clone());
                } else if ack["refused"] == true && is_move {
                    // Keep any move queued concurrently after this in-flight move,
                    // and mark recheck (with destination) atomically.
                    s.unqueue(account, &id, &key, true)?;
                    unplaced.insert(id.clone());
                    let line = crate::i18n::tr2(
                        "The server refused to move a message to {}: {}.",
                        &target,
                        &error,
                    );
                    notes.push((id, target, line));
                } else if ack["refused"] == true {
                    // Reconcile refused non-move ops on both Graph and IMAP so
                    // Graph's delta sync doesn't leave local flags stuck stale.
                    s.unqueue(account, &id, &key, true)?;
                    unplaced.insert(id.clone());
                    first_error.get_or_insert_with(|| {
                        crate::i18n::tr1("The server refused a change: {}.", &error)
                    });
                } else {
                    failed.insert(id);
                    first_error.get_or_insert_with(|| raw.to_owned());
                }
            }
            if stop_queue {
                break;
            }
        }
        let mut resolved_deferred =
            retry_deferred(&mut deferred_acks, &mut deferred_ids, &mut unplaced)?;
        if stop_queue {
            break;
        }
        // File marked messages where the server has them.
        let mut located = false;
        for id in s.rechecks(account)? {
            if job_cancelled() {
                stop_queue = true;
                break;
            }
            if failed.contains(&id) || looked.contains(&id) || deferred_ids.contains(&id) {
                continue;
            }
            // Not yet due for another look: its changes keep waiting.
            let recheck_note = s.recheck_note(account, &id)?;
            if !crate::store::placement_due(&recheck_note, now) {
                continue;
            }
            let queued = s.queued_actions(account, &id)?;
            let discarded = recheck_note["discarded"] == true && queued.is_empty();
            let m = match s.mail_record(account, &id) {
                Ok(Some(m)) => m,
                // Deleted here already: nothing left to file.
                Ok(None) => {
                    s.settle(account, &id, &json!({"gone":true}))?;
                    continue;
                }
                // Unreadable here: keep the mark and try again later.
                Err(e) => {
                    first_error.get_or_insert_with(|| e.to_string());
                    continue;
                }
            };
            // A move still waiting, never sent: the user's last word on where it goes.
            let waiting = queued
                .into_iter()
                .rev()
                .find(|a| a["type"] == "move")
                .map(|a| a["value"].clone())
                .or_else(|| Some(recheck_note["moved"].clone()).filter(|m| m.is_string()));
            open(s, config, &mut transport)?;
            let place = send_and_read(
                &mut transport,
                &json!({"reconcile":true,"remote":m["remote"],"message":reconcile_identity(&m)}),
            );
            if place["throttled"] == true {
                if let Some(raw) = place["error"].as_str() {
                    first_error.get_or_insert_with(|| raw.to_owned());
                }
                stop_queue = true;
                break;
            }
            // Nobody looked: the answer was not waited for.
            if place["disconnected"] == true && job_cancelled() {
                transport = None;
                stop_queue = true;
                break;
            }
            let note = notes
                .iter()
                .position(|n| n.0 == id)
                .map(|i| notes.remove(i));
            let unsure = place["unsure"].as_str().or(place["error"].as_str());
            if let Some(why) = unsure {
                // Located next time; the mark and the waiting changes stay.
                // Every lookup that couldn't place it counts, a failed one
                // (the connection broke) too, so the next one waits longer
                // and the message offers Retry and Discard. A failure is
                // reported too; an answer that was none (no Message-ID to
                // look for, several candidates) only with a refusal.
                looked.insert(id.clone());
                if place["error"].is_string() {
                    first_error.get_or_insert_with(|| why.to_owned());
                }
                if discarded {
                    // For a discarded Outlook message waiting on a targeted
                    // authoritative GET: back off on both transient errors and
                    // `unsure`, and resurface as unplaced if `unsure` persists
                    // past the backoff so the user sees Retry and Discard.
                    s.backoff_discarded(account, &id, why, now, place["unsure"].is_string())?;
                } else {
                    s.unplaced(account, &id, why, now)?;
                    if let Some((_, _, line)) = note.filter(|n| !n.2.is_empty()) {
                        lines.push(crate::i18n::tr1(
                            "{} Bareed couldn't tell where it is on the server yet and will look again.",
                            &line,
                        ));
                    }
                }
                if place["disconnected"] == true {
                    transport = None;
                    stop_queue = true;
                    break;
                }
                continue;
            }
            match s.settle(account, &id, &place) {
                Ok(true) => located = true,
                Ok(false) => {
                    // Put the note back so a refused-move report isn't lost when
                    // settle defers (e.g. another copy under that remote key is dirty).
                    if let Some(n) = note {
                        notes.push(n);
                    }
                    continue;
                }
                Err(e) => {
                    let why = e.to_string();
                    let unsure_server =
                        e.downcast_ref::<crate::store::IncompleteAnswer>().is_some();
                    looked.insert(id.clone());
                    if discarded {
                        let _ = s.backoff_discarded(account, &id, &why, now, unsure_server);
                    } else {
                        let _ = s.unplaced(account, &id, &why, now);
                    }
                    if let Some(n) = note {
                        notes.push(n);
                    }
                    first_error.get_or_insert_with(|| why);
                    continue;
                }
            }
            let gone = place["gone"] == true;
            let Some((_, target, refused)) = note else {
                // Otherwise its waiting move replays from where it is now.
                if let Some(to) = waiting.filter(|_| gone) {
                    lines.push(crate::i18n::tr1(
                        "A message you moved to {} was deleted on the server first.",
                        &folder_name(config, to.as_str().unwrap_or("")),
                    ));
                }
                continue;
            };
            let has_later_move = !gone
                && s.queued_actions(account, &id)?
                    .iter()
                    .any(|a| a["type"] == "move");
            let folder = folder_name(config, &val(&place, "/folder"));
            if refused.is_empty() {
                // The message moved or vanished on the server first.
                if gone {
                    lines.push(crate::i18n::tr1(
                        "A message you moved to {} was deleted on the server first.",
                        &target,
                    ));
                } else if folder != target && !has_later_move {
                    lines.push(crate::i18n::tr2(
                        "A message you moved to {} was moved on the server first. It's in {}.",
                        &target,
                        &folder,
                    ));
                }
            } else if gone {
                lines.push(crate::i18n::tr1(
                    "{} It's no longer on the server.",
                    &refused,
                ));
            } else if has_later_move {
                lines.push(refused);
            } else {
                lines.push(crate::i18n::tr2("{} It's in {}.", &refused, &folder));
            }
        }
        if retry_deferred(&mut deferred_acks, &mut deferred_ids, &mut unplaced)? {
            resolved_deferred = true;
        }
        if stop_queue || (!located && !resolved_deferred) {
            break;
        }
    }
    if !deferred_acks.is_empty() {
        first_error.get_or_insert_with(|| {
            crate::i18n::tr("A message change is waiting for another copy to finish syncing.")
                .into()
        });
    }
    // Refused moves whose message wasn't located.
    lines.extend(notes.into_iter().map(|n| n.2).filter(|l| !l.is_empty()));
    if let Some(mut t) = transport {
        t.write(&Value::Null)?;
        checked(t.read()?)?;
    }
    lines.extend(first_error);
    if !lines.is_empty() {
        return Err(lines.join("\n").into());
    }
    Ok(())
}
/// Sends what waits for a mailbox's calendars, contacts and tasks. Changes that
/// can't go now wait on without a word; a category change that was refused is
/// told, as its rename was, and so are refused steps of a task.
pub(crate) fn drain_calendar_queue(s: &Store, account: &str, config: &Value) -> Result<()> {
    match organizer_queue::drain(
        s,
        account,
        &crate::store::organizer_queue::OrganizerKind::ALL,
    ) {
        Ok(None) => Ok(()),
        Ok(Some(refused)) => Err(refused.into()),
        Err(_) => {
            tracing::debug!(event = "organizer.queue_waits", provider = %val(config, "/provider"), "Queued changes wait for a connection");
            Ok(())
        }
    }
}
/// Resumes a persisted `CategoryRenameMigration` from its last completed step.
/// Caller must hold `s.begin_category_change(account)`.
fn remote_categories(s: &Store, account: &str) -> Result<Vec<crate::categories::Category>> {
    let answer = call(s, &s.config(account)?, json!({"op":"categories"}))?;
    Ok(answer["categories"]
        .as_array()
        .ok_or(crate::i18n::tr(
            "Microsoft didn't return the category list.",
        ))?
        .iter()
        .filter_map(crate::categories::from_graph)
        .collect())
}

// The provider marks failures after submission as uncertain. A broken pipe
// also leaves the checkpoint intact, since the worker may have committed.
fn rename_write(s: &Store, account: &str, request: Value) -> Result<Value> {
    let mut transport = Transport::open(s, &s.config(account)?, request)?;
    let response = transport.read()?;
    if response["uncertain"] == true {
        let err = val(&response, "/error");
        if err == crate::categories::NEEDS_CONSENT || err == crate::provider::oauth::EXPIRED {
            return Err(crate::store::terminal_err(crate::i18n::tr_str(&err)));
        }
        return Err(crate::i18n::tr_str(&err).into());
    }
    Ok(response)
}

fn refused(response: &Value) -> bool {
    response["status"]
        .as_u64()
        .is_some_and(|code| (400..500).contains(&code) && !matches!(code, 401 | 403 | 408 | 429))
        && response["error"] != crate::categories::NEEDS_CONSENT
}

fn reconcile_deleted(
    s: &Store,
    account: &str,
    m: &mut crate::store::CategoryRenameMigration,
) -> Result<()> {
    let Some(original) = s
        .categories(account)?
        .into_iter()
        .find(|c| c.id == m.old_id)
    else {
        s.clear_category_rename_migration(account)?;
        return Err(crate::store::terminal_err(crate::i18n::tr(
            "Category not found.",
        )));
    };
    let matches = |c: &&crate::categories::Category| {
        !c.id.is_empty() && crate::categories::same_name(&c.name, &original.name)
    };
    let list = remote_categories(s, account)?;
    let recovered = if let Some(c) = list.iter().find(matches) {
        c.clone()
    } else {
        let response = rename_write(
            s,
            account,
            json!({
                "op":"category-create","name":original.name,"color":original.color
            }),
        )?;
        if refused(&response) {
            // A concurrent creator can win between the list and restore.
            let fresh = remote_categories(s, account)?;
            let Some(c) = fresh.iter().find(matches) else {
                s.abandon_category_restore(account, fresh)?;
                return Err(crate::i18n::tr("Microsoft refused the rename and restore. The category list was refreshed. Existing assignments were kept.").into());
            };
            c.clone()
        } else {
            crate::categories::Category {
                id: required(&checked(response)?, "/category/id")?,
                ..original.clone()
            }
        }
    };
    let target = recovered.name == m.new_name && recovered.color == m.color;
    let restored = recovered.name == original.name && recovered.color == original.color;
    m.new_id = Some(recovered.id);
    m.new_name = recovered.name;
    m.color = recovered.color;
    m.remote_created = true;
    m.restoring = false;
    if target {
        return s.save_category_rename_migration(account, m);
    }
    s.apply_rename_master_step(account, m)?;
    s.apply_rename_batches(account, m, crate::store::CATEGORY_RENAME_BATCH, 2)?;
    if restored {
        Err(
            crate::i18n::tr("Microsoft refused the rename. The original category was restored.")
                .into(),
        )
    } else {
        Err(crate::i18n::tr1(
            "Microsoft refused the rename. Adopted the server copy of {}.",
            &crate::bidi::strip_bidi_controls(&m.new_name),
        )
        .into())
    }
}

fn rename_on_graph(
    s: &Store,
    account: &str,
    m: &mut crate::store::CategoryRenameMigration,
) -> Result<()> {
    let case_only = crate::categories::same_name(&m.old_name, &m.new_name);
    if case_only && !m.remote_deleted && !m.remote_created {
        // Recover a lost DELETE response before interpreting any later refusal.
        let still_exists = !m.delete_attempted
            || remote_categories(s, account)?
                .iter()
                .any(|c| c.id == m.old_id);
        if still_exists && !m.old_id.is_empty() {
            m.delete_attempted = true;
            s.save_category_rename_migration(account, m)?;
            let response = rename_write(s, account, json!({"op":"category-delete","id":m.old_id}))?;
            if let Err(e) = checked(response) {
                s.clear_category_rename_migration(account)?;
                return Err(e);
            }
        }
        m.remote_deleted = true;
        m.remote_attempted = false;
        s.save_category_rename_migration(account, m)?;
    }
    if m.restoring {
        reconcile_deleted(s, account, m)?;
    }
    if !m.remote_created && m.remote_attempted {
        let list = remote_categories(s, account)?;
        if let Some(c) = list
            .iter()
            .find(|c| c.id != m.old_id && crate::categories::same_name(&c.name, &m.new_name))
        {
            if c.id.is_empty() || c.name != m.new_name || c.color != m.color {
                if !m.remote_deleted {
                    s.clear_category_rename_migration(account)?;
                    return Err(crate::i18n::tr(
                        "A different category already exists with that name.",
                    )
                    .into());
                }
                m.restoring = true;
                s.save_category_rename_migration(account, m)?;
                reconcile_deleted(s, account, m)?;
            } else {
                m.new_id = Some(c.id.clone());
                m.remote_created = true;
                s.save_category_rename_migration(account, m)?;
            }
        }
    }
    if !m.remote_created {
        m.remote_attempted = true;
        s.save_category_rename_migration(account, m)?;
        let response = rename_write(
            s,
            account,
            json!({"op":"category-create","name":m.new_name,"color":m.color}),
        )?;
        let restore = refused(&response);
        match checked(response) {
            Ok(answer) => {
                m.new_id = Some(required(&answer, "/category/id")?);
                m.remote_created = true;
                s.save_category_rename_migration(account, m)?;
            }
            Err(e) if !m.remote_deleted => {
                s.clear_category_rename_migration(account)?;
                return Err(e);
            }
            Err(e) if !restore => {
                // No request reached Graph. Retry the intended name directly.
                m.remote_attempted = false;
                s.save_category_rename_migration(account, m)?;
                return Err(e);
            }
            Err(_) => {
                m.restoring = true;
                s.save_category_rename_migration(account, m)?;
                reconcile_deleted(s, account, m)?;
            }
        }
    }
    if !m.remote_deleted {
        if !m.old_id.is_empty() && m.new_id.as_deref() != Some(m.old_id.as_str()) {
            checked(rename_write(
                s,
                account,
                json!({"op":"category-delete","id":m.old_id}),
            )?)?;
        }
        m.remote_deleted = true;
        s.save_category_rename_migration(account, m)?;
    }
    Ok(())
}

fn resume_category_rename(
    s: &Store,
    account: &str,
    config: Option<&Value>,
) -> Result<(crate::categories::Category, usize)> {
    let mut m = s
        .category_rename_migration(account)?
        .ok_or(crate::i18n::tr("No category rename in progress."))?;
    if config.is_some_and(|c| c["provider"] == "outlook") {
        rename_on_graph(s, account, &mut m)?;
    } else {
        m.remote_attempted = true;
        m.remote_created = true;
        m.remote_deleted = true;
    }
    let updated = s.apply_rename_master_step(account, &mut m)?;
    s.apply_rename_batches(account, &mut m, crate::store::CATEGORY_RENAME_BATCH, 2)?;
    Ok((updated, m.affected_messages))
}
fn label_folder_ids(folders: &Value) -> HashSet<String> {
    folders
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["role"] == "label")
        .map(|f| val(f, "/id"))
        .filter(|id| !id.is_empty())
        .collect()
}

pub(crate) fn flush_moves(s: &Store, account: &str) -> Result<()> {
    flush_moves_at(s, account, Utc::now().timestamp())
}
pub(crate) fn flush_moves_at(s: &Store, account: &str, now: i64) -> Result<()> {
    flush_tracking(s, account, now, &mut Value::Null)
}
fn flush_tracking(s: &Store, account: &str, now: i64, event: &mut Value) -> Result<()> {
    if !s.has_pending_moves(account)? {
        s.mail_retries.reset(account, "");
        return Ok(());
    }
    let Ok(_guard) = AccountSync::claim(s, account) else {
        return Ok(()); // The next due tick retries the durable queue.
    };
    s.mail_retries.run(account, "", now, || {
        let config = s.config(account)?;
        if config["provider"] != "sample" {
            drain_tracking(s, account, &config, now, event)?;
        }
        Ok(())
    })
}
pub(crate) fn reconcile_schedule(s: &Store, account: &str, mut d: Value) -> Result<Option<String>> {
    let id = required(&d, "/id")?;
    let state = call(
        s,
        &s.config(account)?,
        json!({"op":"schedule-state","remote":d["serverSchedule"]}),
    )?;
    match state["state"].as_str() {
        Some("sent") => {
            s.expire_schedule(account, &id, &d["revision"])?;
            return Ok(None);
        }
        // An interrupted Send now has no deferred time. Keep checking the
        // Outbox until it leaves, without ever submitting the draft again.
        Some("pending") if !d["sendAt"].is_number() || !crate::timed::checking(&d) => {
            return Ok(None)
        }
        Some("pending") => (),
        _ => {
            for field in ["sendAt", "serverSchedule"] {
                d.as_object_mut()
                    .ok_or(crate::i18n::tr("Invalid draft"))?
                    .remove(field);
            }
            d["deliveryNote"] =
                json!("Delivery unconfirmed. Check Outlook and Sent before resending.");
        }
    }
    let note = d["deliveryNote"].as_str().map(str::to_owned);
    for field in ["cancelling", "recovering"] {
        d.as_object_mut()
            .ok_or(crate::i18n::tr("Invalid draft"))?
            .remove(field);
    }
    s.store_item(account, "drafts", d, false)?;
    Ok(note)
}
fn sync(s: &Store, account: &str, now: DateTime<Utc>) -> Result<Value> {
    let synced = sync_mail(s, account, now, false);
    let sample = s.config(account)?["provider"] == "sample";
    match &synced {
        // The connection is back: waiting mail goes now rather than at the
        // end of its pause. A sync that works while sending doesn't says
        // nothing new, so the pauses between tries keep growing.
        Ok(_) if !sample && s.online.came_back(account) => {
            let _ = s.wake_outbox(account, now.timestamp());
        }
        Err(e) if e.is::<Offline>() => s.online.lost(account),
        _ => {}
    }
    if synced.is_ok() && !sample {
        // Mail that may have been sent and has shown up in Sent went.
        let _ = s.settle_uncertain(account);
        let _ = take_back_sent_copies(s, account, now);
        if crate::connectivity::POLICY.optional_downloads() {
            let _ = read_sizes(s, account);
            let _ = fetch_headers_for_files(s, account);
        }
    }
    checkpoint()?;
    if s.dav_settings(account)?.is_some() && refresh_organizer(s, account, "calendar").is_err() {
        checkpoint()?;
        tracing::warn!(provider = "caldav", "Background calendar refresh failed");
        if synced.is_ok() {
            return Err(crate::i18n::tr(
                "Mail synced. CalDAV refresh failed. Check the calendar connection.",
            )
            .into());
        }
    }
    // Tasks that could not be read are only as old as they were. Opening them
    // and choosing Refresh tells why.
    if synced.is_ok() && !sample && task_sync::syncs(s, account, &s.config(account)?)? {
        let _ = refresh_organizer(s, account, "tasks");
        checkpoint()?;
    }
    synced
}
/// Sizes asked for after one sync, so the next one is not held up.
const SIZES_AT_ONCE: usize = 200;
/// Asks Microsoft for the sizes it leaves out when it lists mail.
fn read_sizes(s: &Store, account: &str) -> Result<()> {
    let config = s.config(account)?;
    if config["provider"] != "outlook" {
        return Ok(());
    }
    let waiting = s.unsized_mail(account, SIZES_AT_ONCE)?;
    if waiting.is_empty() {
        return Ok(());
    }
    let remotes: Vec<&String> = waiting.iter().map(|w| &w.1).collect();
    let told = call(s, &config, json!({"op":"message-sizes","remotes":remotes}))?;
    let sizes: Vec<_> = waiting
        .into_iter()
        .filter_map(|(id, remote)| {
            told["sizes"]
                .get(&remote)
                .map(Value::as_u64)
                .map(|size| (id, remote, size))
        })
        .collect();
    s.save_sizes(account, &sizes)
}
/// How long the headers of messages with files are asked for after one sync.
const HEADERS_FOR: Duration = Duration::from_secs(20);
/// Fetches the headers of a few messages whose files wait for them, as those
/// downloaded with an earlier version do: the files are read for the search
/// only once it is known whether their message is suspicious.
fn fetch_headers_for_files(s: &Store, account: &str) -> Result<()> {
    let at_once = match s.config(account)?["provider"].as_str() {
        Some("outlook") => 10,
        // Proton sends the whole message with them.
        Some("proton-native") => 3,
        _ => return Ok(()),
    };
    let since = std::time::Instant::now();
    let mut judged = false;
    for id in s.unjudged_mail(account, at_once)? {
        if crate::stopping() || job_cancelled() || since.elapsed() >= HEADERS_FOR {
            break;
        }
        match policy_headers_locked(s, account, &id, None, None, false) {
            Ok(_) => judged = true,
            Err(e) if e.is::<Offline>() || crate::stopping() || job_cancelled() => break,
            // Others go first the next time.
            Err(_) => s.headers_did_not_come(account, &id)?,
        }
    }
    if judged {
        s.files_were_read();
    }
    Ok(())
}
/// Bareed's own Sent copies, where the server's copy arrived after Bareed
/// stopped looking for it: Bareed's goes, never the server's.
fn take_back_sent_copies(s: &Store, account: &str, now: DateTime<Utc>) -> Result<()> {
    let copies = s.sent_copies(account, now.timestamp())?;
    if copies.is_empty() {
        return Ok(());
    }
    let config = s.config(account)?;
    let done = call(s, &config, json!({"op":"sent-duplicates","copies":copies}))?;
    for copy in done["done"].as_array().into_iter().flatten() {
        s.forget_sent_copy(account, copy)?;
    }
    Ok(())
}
/// One bounded write buffer. A checkpoint can lag committed mail (replay
/// is idempotent), but must never precede the membership writes.
struct Snapshot<'a> {
    store: &'a Store,
    account: &'a str,
    scope: String,
    count: u64,
    full: bool,
    pending: Vec<String>,
}
impl Snapshot<'_> {
    fn mark(&mut self, id: String) -> Result<()> {
        if self.full {
            self.pending.push(id);
            if self.pending.len() >= 128 {
                self.flush()?;
            }
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        self.store
            .mark_seen(self.account, &self.scope, &self.pending)?;
        self.pending.clear();
        Ok(())
    }
    fn progress(&mut self, count: u64) {
        self.count = count;
        self.store
            .sync_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.account.to_owned(), (self.scope.clone(), count));
    }
}
impl Drop for Snapshot<'_> {
    fn drop(&mut self) {
        self.store
            .sync_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.account);
    }
}
/// New mail of a sync that rules may still send. It is stored by now and never counts as
/// new again, so whatever ends the sync before that leaves it on the durable list.
struct NewInbox<'a> {
    store: &'a Store,
    account: &'a str,
    ids: Vec<String>,
    /// Bareed does not end before this mail was sent or is on that list.
    hold: Option<ExitHold>,
}
impl NewInbox<'_> {
    /// Before a new message is stored.
    fn expect(&mut self) {
        self.hold.get_or_insert_with(ExitHold::enter);
    }
    /// Whoever takes it sends this mail or puts it off, and keeps the hold until then.
    fn take(&mut self) -> (Vec<String>, Option<ExitHold>) {
        (std::mem::take(&mut self.ids), self.hold.take())
    }
    /// Where all of it arrived. A rule may have moved it since.
    fn folder(&self) -> Result<Option<String>> {
        Ok(self.store.config(self.account)?["folders"]
            .as_array()
            .and_then(|fs| fs.iter().find(|f| f["role"] == "inbox"))
            .map(|f| val(f, "/id")))
    }
}
impl Drop for NewInbox<'_> {
    fn drop(&mut self) {
        if !self.ids.is_empty() {
            let folder = self.folder().unwrap_or_default();
            put_off_rule_sends(self.store, self.account, &self.ids, folder.as_deref());
        }
    }
}
fn sync_mail(s: &Store, account: &str, now: DateTime<Utc>, refresh_rights: bool) -> Result<Value> {
    let _guard = claim_after_cancelled(s, account)?;
    s.resume_folder_relocation(account)?;
    let config = s.config(account)?;
    if config["provider"] == "sample" {
        return Ok(json!({}));
    }
    let provider_kind = val(&config, "/provider");
    crate::diagnostics::set_job_provider(&provider_kind);
    tracing::info!(
        event = "sync.mail.start",
        provider = %provider_kind,
        "Starting mailbox sync"
    );
    require_connection()?;
    let months = crate::connectivity::POLICY.months();
    crate::diagnostics::set_job_stage("prepare_history");
    s.prepare_history(account, months)?;
    crate::diagnostics::set_job_stage("drain_queue");
    let queue_result = drain_at(s, account, &config, now.timestamp());
    checkpoint()?;
    let overrides_version = s.override_version(account);
    if queue_result.is_ok() {
        s.mail_retries.reset(account, "");
    }
    crate::diagnostics::set_job_stage("category_rename");
    let mut rename_error = None;
    if config["provider"] == "outlook"
        && config["categoryConsentMissing"] != true
        && s.category_rename_migration(account)?.is_some()
    {
        if let Some(_edit) = s.try_begin_category_change(account) {
            if let Err(error) = resume_category_rename(s, account, Some(&config)) {
                // Keep syncing mail, but report a refused rename to the caller.
                if s.category_rename_migration(account)?.is_none() {
                    rename_error = Some(error);
                }
            }
        }
    }
    checkpoint()?;
    crate::diagnostics::set_job_stage("drain_calendar_queue");
    let cal_queue_result = drain_calendar_queue(s, account, &config);
    checkpoint()?;
    crate::diagnostics::set_job_stage("load_rules_cursors");
    let cat_version = s.category_version(account);
    let rules = s.rules(account)?;
    // Blocked senders' new inbox mail goes to Junk; safe senders' never
    // does. The lists are read as each message is stored (merge_incoming_synced),
    // so a sender blocked or trusted while this sync runs counts at once.
    let mut junk = Store::folder_with_role(&mut config.clone(), crate::junk::ROLE);
    let mut snapshot = Snapshot {
        store: s,
        account,
        scope: String::new(),
        count: 0,
        full: false,
        pending: Vec::with_capacity(128),
    };
    let mut fresh = vec![];
    let mut new_inbox = NewInbox {
        store: s,
        account,
        ids: vec![],
        hold: None,
    };
    let (mut cursors, mut scan_gens) = s.cursors_with_scan_gens(account)?;
    if refresh_rights && config["provider"] == "imap" {
        for cursor in cursors
            .as_object_mut()
            .into_iter()
            .flat_map(|m| m.values_mut())
            .filter(|v| v.is_object())
        {
            cursor["checkedAt"] = json!(0);
        }
    }
    let mut begun = HashSet::new();
    let bridge = config["provider"] == "proton";
    let mut meta = s.sync_meta(account);
    let mut proton_folders: HashSet<String> = config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| val(f, "/id"))
        .collect();
    let bridge_generation = crate::store::uid();
    let mut bridge_label_folders = label_folder_ids(&config["folders"]);
    let recover_images = crate::connectivity::POLICY.optional_downloads()
        && config["provider"] != "outlook"
        && s.needs_picture_sync(account)?;
    let mut pending_headers = if recover_images {
        s.pending_policy_headers(account)?
    } else {
        Default::default()
    };
    let mut header_progress = false;
    // If an earlier policy-backfill sync was interrupted with outstanding
    // header fetches, strip saved mid-folder scan checkpoints so this pass
    // rescans from the top rather than resuming past those missing messages.
    let open = |cursors: &Value, rescan: bool, skip: &std::collections::HashMap<String, u64>| {
        let mut sync_cursors = cursors.clone();
        if rescan {
            if let Some(map) = sync_cursors.as_object_mut() {
                for state in map.values_mut() {
                    if let Some(obj) = state.as_object_mut() {
                        obj.remove("scan");
                    }
                }
            }
        }
        Transport::open(
            s,
            &config,
            json!({
                "op": "sync",
                "cursors": sync_cursors,
                "backfill": s.conversation_backfill(account)?,
                "policyBackfill": recover_images,
                "skip": skip
            }),
        )
    };
    // What the folders were synced to before this sync, whatever part of it
    // is done when the mail process has to be started again.
    let known = cursors.clone();
    // The message the mail process is on, and those that stopped it.
    let mut reading: Option<String> = None;
    let mut skip = std::collections::HashMap::<String, u64>::new();
    let mut restarts = 0;
    crate::diagnostics::set_job_stage("transport_open");
    let mut t = open(
        &cursors,
        recover_images && !pending_headers.is_empty(),
        &skip,
    )?;
    loop {
        let event = match t.read() {
            Err(e) if e.is::<WorkerLost>() && restarts < MAX_RESTARTS && reading.is_some() => {
                let attempt = skip.entry(reading.take().unwrap_or_default()).or_default();
                *attempt += 1;
                if *attempt > 2 {
                    return Err(e);
                }
                restarts += 1;
                tracing::warn!(account, error = %e, "skipping a message that stopped the mail process");
                drop(t);
                snapshot.flush()?;
                snapshot.full = false;
                begun.clear();
                (cursors, scan_gens) = s.cursors_with_scan_gens(account)?;
                crate::diagnostics::set_job_stage("transport_open");
                t = open(
                    &cursors,
                    recover_images && !pending_headers.is_empty(),
                    &skip,
                )?;
                continue;
            }
            event => event?,
        };
        let mut event = checked(event)?;
        if let Some(remote) = event["reading"].as_str() {
            reading = Some(remote.to_owned());
            continue;
        }
        reading = None;
        if event["ok"] == true {
            break;
        }
        if event["mailbox"].is_string() {
            shared_mailboxes::synced(s, account, &event)?;
            meta = s.sync_meta(account);
            continue;
        }
        let inbox = event["incoming"] == true;
        if event["folders"].is_array() {
            crate::diagnostics::set_job_stage("event_folders");
            proton_folders.extend(
                event["folders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|f| val(f, "/id")),
            );
            bridge_label_folders = label_folder_ids(&event["folders"]);
            s.change_folders(account, Some(&event["folders"]), None)?;
            junk = s.junk_folder(account)?;
            meta = s.sync_meta(account);
        } else if let Some(list) = event["providerAliases"].as_array() {
            crate::diagnostics::set_job_stage("event_aliases");
            let aliases: Vec<String> = list
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let fetched_at = event["providerAliasesFetchedAt"].as_i64();
            let _ = s.set_provider_aliases(account, &aliases, fetched_at);
            if event["aliasNames"].is_object() {
                let _ = s.set_alias_names(account, &event["aliasNames"]);
            }
            tracing::info!(
                event = "aliases.found",
                provider = %val(&config, "/provider"),
                aliases = aliases.len(),
                "Read the addresses this account can send from"
            );
            meta = s.sync_meta(account);
        } else if let Some(list) = event["providerAliasesMerge"].as_array() {
            crate::diagnostics::set_job_stage("event_aliases");
            let aliases: Vec<String> = list
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let fetched_at = event["providerAliasesFetchedAt"].as_i64();
            let _ = s.merge_provider_aliases(account, &aliases, fetched_at);
            meta = s.sync_meta(account);
        } else if let Some(attempted_at) = event["providerAliasesAttemptedAt"].as_i64() {
            crate::diagnostics::set_job_stage("event_aliases");
            let _ = s.note_provider_aliases_attempt(account, attempted_at);
        } else if let Some(list) = event["masterCategories"].as_array() {
            crate::diagnostics::set_job_stage("event_categories");
            let cats: Vec<crate::categories::Category> = list
                .iter()
                .filter_map(|item| {
                    let mut c = crate::categories::from_graph(item)?;
                    if config["provider"] == "proton-native" {
                        let color = val(item, "/color");
                        if color.len() == 7
                            && color.starts_with('#')
                            && color[1..].bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            c.color = color;
                        }
                    }
                    Some(c)
                })
                .collect();
            s.store_synced_categories(account, &cats, cat_version)?;
        } else if let Some(fid) = event["scan"].as_str() {
            crate::diagnostics::set_job_stage("event_scan");
            snapshot.flush()?;
            s.set_scan_if_gen(
                account,
                fid,
                &event["value"],
                scan_gens.get(fid).copied().unwrap_or(0),
            )?;
            snapshot.progress(event["value"]["count"].as_u64().unwrap_or_default());
        } else if let Some(fid) = event["cursor"].as_str() {
            crate::diagnostics::set_job_stage("event_cursor");
            snapshot.flush()?;
            if bridge && bridge_label_folders.contains(fid) {
                s.finish_bridge_label(account, fid, &bridge_generation)?;
            }
            s.set_cursor(account, fid, &event["value"])?;
            if event["value"].is_string()
                && (begun.contains(fid) || config["provider"] == "proton-native")
            {
                // A completed delta can also retire MOVE receipts.
                s.clear_seen(account, fid)?;
                snapshot.full = false;
                if config["provider"] == "outlook" {
                    s.folder_coverage(
                        account,
                        fid,
                        &json!({"read":true,"move":true,"purge":true,"writable":true}),
                    )?;
                }
            }
        } else if event["protonSnapshotComplete"] == true && config["provider"] == "proton-native" {
            crate::diagnostics::set_job_stage("event_end");
            snapshot.flush()?;
            for old in proton_folders.drain() {
                s.prune_snapshot(account, &old, "proton")?;
            }
        } else if let Some(remote) = event["protonRemoved"].as_str() {
            crate::diagnostics::set_job_stage("event_removed");
            if let Some(id) = s.remote_id(account, remote)? {
                let msg = s.record(account, "Mail", &id)?;
                s.remove_remote(account, &required(&msg, "/folder")?, remote)?;
            }
        } else if let Some(remote) = event["removed"].as_str() {
            crate::diagnostics::set_job_stage("event_removed");
            s.remove_remote(account, &required(&event, "/folder")?, remote)?;
        } else if let Some(fid) = event["labelStart"].as_str() {
            crate::diagnostics::set_job_stage("event_labels");
            snapshot.scope = fid.to_owned();
            snapshot.progress(0);
            s.clear_bridge_members(account, fid)?;
        } else if let Some(fid) = event["labelHeads"].as_str() {
            crate::diagnostics::set_job_stage("event_labels");
            let ids = event["uids"]
                .as_array()
                .ok_or(crate::i18n::tr("Missing Bridge UIDs"))?;
            t.write(&s.bridge_keys(account, fid, &event["validity"], ids)?)?;
        } else if let Some(fid) = event["labelKeys"].as_str() {
            crate::diagnostics::set_job_stage("event_labels");
            s.bridge_page(account, fid, &event, &bridge_generation)?;
            snapshot
                .progress(snapshot.count + event["keys"].as_object().map_or(0, |m| m.len() as u64));
        } else if let Some(fid) = event["begin"].as_str() {
            crate::diagnostics::set_job_stage("event_begin");
            let restarted = !begun.insert(fid.to_owned());
            snapshot.scope = fid.to_owned();
            snapshot.pending.clear();
            let saved = &cursors[fid];
            let graph_page = !restarted && saved["next"].is_string();
            snapshot.full = restarted
                || event["full"] == true
                || (!saved.is_string() && (!graph_page || saved["full"] == true));
            if snapshot.full {
                if !graph_page && event["resume"] != true {
                    // Invalidate the continuation before deleting its marks.
                    // A failure on the new first page must restart from entry.
                    if restarted && config["provider"] == "outlook" {
                        s.set_cursor(account, fid, &Value::Null)?;
                    } else if saved["scan"].is_object() {
                        s.set_scan_if_gen(
                            account,
                            fid,
                            &Value::Null,
                            scan_gens.get(fid).copied().unwrap_or(0),
                        )?;
                    }
                    // A new snapshot supersedes all earlier MOVE receipts.
                    // Resumes retain theirs, and later receipts mark this pass.
                    s.clear_seen(account, fid)?;
                }
                s.folder_coverage(account, fid, &Value::Null)?;
            }
            snapshot.progress(
                if graph_page {
                    saved["count"].as_u64()
                } else {
                    event["count"].as_u64()
                }
                .unwrap_or_default(),
            );
        } else if let Some(heads) = event["heads"].as_array() {
            crate::diagnostics::set_job_stage("event_heads");
            let mut need = vec![];
            let mut need_headers = vec![];
            for h in heads {
                let remote = required(h, "/remote")?;
                if let Some(id) = s.remote_id(account, &remote)? {
                    let mut patch = h.clone();
                    if bridge || recover_images {
                        let old = s.record(account, "Mail", &id)?;
                        if recover_images && !old["pictureHtml"].is_string() {
                            // Legacy HTML/MIME parts lost image sources: need full body.
                            need.push(remote);
                            continue;
                        }
                        if bridge {
                            let Some(key) = old["bridgeKey"].as_str() else {
                                need.push(remote);
                                continue;
                            };
                            patch["categories"] =
                                s.bridge_categories(account, &bridge_label_folders, key)?;
                        }
                        if recover_images
                            && old["policyEvidenceVersion"].as_u64()
                                != Some(crate::pictures::POLICY_EVIDENCE_VERSION)
                        {
                            // Cached message already has pictureHtml: backfill only bounded policy headers.
                            // Persist the outstanding key before requesting so an interrupted sync
                            // never loses track of it or lets a scan checkpoint skip past it.
                            s.add_pending_policy_header(account, &remote)?;
                            pending_headers.insert(remote.clone());
                            need_headers.push(remote.clone());
                        }
                    }
                    let id = s.merge_synced(
                        account,
                        &remote,
                        &patch,
                        &[],
                        &bridge_label_folders,
                        &meta,
                    )?;
                    snapshot.mark(id)?;
                } else {
                    need.push(remote);
                }
            }
            if need_headers.is_empty() {
                t.write(&json!(need))?;
            } else {
                t.write(&json!({"bodies": need, "headers": need_headers}))?;
            }
        } else if let Some(policy) = event.get("policy") {
            crate::diagnostics::set_job_stage("event_policy");
            let remote = required(policy, "/remote")?;
            if let Some(id) = s.remote_id(account, &remote)? {
                match s.cache_policy_headers(account, &id, &remote, policy) {
                    Ok(_) => {
                        pending_headers.remove(&remote);
                        let _ = s.clear_pending_policy_header(account, &remote);
                        header_progress = true;
                        snapshot.mark(id)?;
                    }
                    // A message that was deleted or moved mid-sync (changing its remote key)
                    // cannot receive headers for its old remote copy; skip it here so the
                    // destination folder sync or snapshot prune handles the new state.
                    Err(e) if e.is::<crate::store::PolicyTargetGone>() => {
                        pending_headers.remove(&remote);
                        let _ = s.clear_pending_policy_header(account, &remote);
                    }
                    Err(e) => return Err(e),
                }
            } else {
                // Message was already removed or re-keyed mid-sync; skip it.
                pending_headers.remove(&remote);
                let _ = s.clear_pending_policy_header(account, &remote);
            }
        } else if let Some(msg) = event.get_mut("message") {
            crate::diagnostics::set_job_stage("event_message");
            if bridge {
                msg["categories"] = s.bridge_categories(
                    account,
                    &bridge_label_folders,
                    &required(msg, "/bridgeKey")?,
                )?;
            }
            let remote = required(msg, "/remote")?;
            if crate::connectivity::outside_history(msg, now, months)
                && s.remote_id(account, &remote)?.is_none()
            {
                continue;
            }
            // Historical Inbox messages cannot trigger a notification.
            // Avoid rereading and decrypting every body on the first import.
            let alerts = crate::alerts::PREFS
                .read()
                .unwrap_or_else(|e| e.into_inner());
            let enabled =
                alerts.enabled(account, &val(msg, "/folder"), inbox) && !alerts.quiet_now();
            drop(alerts);
            let is_new = new_inbox_arrival(s, account, &remote, inbox || enabled)?;
            let incoming =
                enabled && fresh.len() < 100 && is_new && worth_notifying(msg, msg, Utc::now());
            let folder_id = val(msg, "/folder");
            let had_folder_cursor = (!folder_id.is_empty() && !known[&folder_id].is_null())
                || (config["provider"] == "proton-native" && !known["proton"].is_null());
            let for_rules = inbox && is_new && had_folder_cursor;
            if for_rules {
                new_inbox.expect();
            }
            let id = if inbox {
                s.merge_incoming_synced(
                    account,
                    &remote,
                    msg,
                    &rules,
                    junk.as_deref(),
                    &bridge_label_folders,
                    &meta,
                )?
            } else {
                s.merge_synced(account, &remote, msg, &[], &bridge_label_folders, &meta)?
            };
            if for_rules {
                new_inbox.ids.push(id.clone());
            }
            snapshot.mark(id)?;
            snapshot.progress(snapshot.count + 1);
            if incoming {
                if let Some(id) = s.remote_id(account, &remote)? {
                    let stored = s.record(account, "Mail", &id)?;
                    if worth_notifying(&stored, msg, chrono::Utc::now())
                        && crate::alerts::PREFS
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .accepts(account, &stored)
                    {
                        fresh.push(json!({
                            "id": id, "folder": stored["folder"], "inbox": inbox,
                            "from": first_text(&stored, &["/from/emailAddress/name", "/from/emailAddress/address"]),
                            "subject": val(&stored, "/subject"),
                        }));
                    }
                }
            }
        } else if let Some(fid) = event["end"].as_str() {
            crate::diagnostics::set_job_stage("event_end");
            snapshot.flush()?;
            s.prune_snapshot(account, fid, fid)?;
            if config["provider"] != "outlook" {
                s.set_scan_if_gen(
                    account,
                    fid,
                    &event["unchanged"],
                    scan_gens.get(fid).copied().unwrap_or(0),
                )?;
                s.clear_seen(account, fid)?;
            }
            if event["coverage"].is_object() {
                s.folder_coverage(account, fid, &event["coverage"])?;
            }
        } else if let Some(listed) = event["conversations"].as_array() {
            crate::diagnostics::set_job_stage("event_conversations");
            s.set_conversation_ids(account, listed)?;
        } else if let Some(fid) = event["backfilled"].as_str() {
            crate::diagnostics::set_job_stage("event_conversations");
            s.backfilled_folder(account, fid, None)?;
        } else if let Some(fid) = event["backfillPage"]["folder"].as_str() {
            crate::diagnostics::set_job_stage("event_conversations");
            s.backfilled_folder(account, fid, Some(&event["backfillPage"]))?;
        } else if event["backfillFinished"] == true {
            crate::diagnostics::set_job_stage("event_conversations");
            s.backfill_finished(account)?;
        } else if let Some(overrides) = event["classificationOverrides"].as_array() {
            crate::diagnostics::set_job_stage("event_overrides");
            s.sync_sender_overrides(account, overrides, Some(overrides_version))?;
        }
    }
    // Messages moved to Junk on sync and per-message rule send claims are
    // remembered for a while, not forever.
    crate::diagnostics::set_job_stage("post_prune");
    let now_ts = chrono::Utc::now().timestamp();
    s.prune_junk_filtered(account, now_ts - crate::junk::FILTERED_DAYS * 86_400)?;
    s.prune_rule_send_state(account, now_ts - crate::rules::RULE_SENT_RETENTION_SECS)?;
    s.prune_layout(account)?;
    crate::diagnostics::set_job_stage("run_sweeps");
    s.run_sweeps(account, Utc::now().timestamp_micros())?;
    crate::diagnostics::set_job_stage("send_for_rules");
    let rule_sends = if !new_inbox.ids.is_empty() {
        // These all arrived in the inbox. A rule may have moved them since, and
        // it still sends what it said it would.
        let inbox_folder = new_inbox.folder()?;
        // From here on `send_for_rules` puts off what it does not get to.
        let (new_inbox_ids, _hold) = new_inbox.take();
        send_for_rules(
            s,
            account,
            &new_inbox_ids,
            SendFor::Folder(inbox_folder.as_deref()),
            now,
            false,
            false,
        )
        .unwrap_or_else(|e| {
            tracing::warn!(account, error = %e, "rule send execution failed after sync");
            RuleSendReport::default()
        })
    } else {
        RuleSendReport::default()
    };
    checkpoint()?;
    crate::diagnostics::set_job_stage("sync_finish");
    if let Err(e) = queue_result {
        tracing::warn!(
            event = "sync.mail.queue_error",
            provider = %provider_kind,
            error = %e,
            "Queued mail action failed during sync"
        );
        return Err(e);
    }
    if recover_images {
        // Only advance the account migration marker when every requested existing
        // message was stored with the current policyEvidenceVersion, or has gone
        // (deleted/pruned/moved to a different remote key).
        // Retry budget: if 3 consecutive complete syncs make no header progress
        // because the server never returns headers for the remaining messages,
        // cache empty evidence (allow) on those messages and finish the migration
        // so the account does not re-scan every folder forever.
        let mut still_missing: Vec<(String, String)> = Vec::new();
        for remote in &pending_headers {
            let mut present_and_missing_evidence = false;
            if let Some(id) = s.remote_id(account, remote)? {
                if let Some(rec) = s.record_if_present(account, "Mail", &id)? {
                    if val(&rec, "/remote") == *remote
                        && rec["policyEvidenceVersion"].as_u64()
                            != Some(crate::pictures::POLICY_EVIDENCE_VERSION)
                    {
                        present_and_missing_evidence = true;
                        still_missing.push((id, remote.clone()));
                    }
                }
            }
            if !present_and_missing_evidence {
                let _ = s.clear_pending_policy_header(account, remote);
            }
        }
        if still_missing.is_empty() {
            s.pictures_synced(account)?;
        } else if header_progress {
            s.set_picture_sync_retries(account, 0)?;
        } else {
            let retries = s.picture_sync_retries(account)?.saturating_add(1);
            if retries >= 3 {
                let mut empty = json!({});
                crate::pictures::apply_policy_headers(&mut empty, std::iter::empty());
                for (id, remote) in &still_missing {
                    match s.cache_policy_headers(account, id, remote, &empty) {
                        Ok(_) => {}
                        Err(e) if e.is::<crate::store::PolicyTargetGone>() => {}
                        Err(e) => return Err(e),
                    }
                }
                s.pictures_synced(account)?;
            } else {
                s.set_picture_sync_retries(account, retries)?;
            }
        }
    }
    if let Err(e) = cal_queue_result {
        tracing::warn!(
            event = "sync.mail.calendar_queue_error",
            provider = %provider_kind,
            error = %e,
            "Queued calendar update failed during sync"
        );
        return Err(e);
    }
    if let Some(error) = rename_error {
        tracing::warn!(
            event = "sync.mail.category_rename_error",
            provider = %provider_kind,
            error = %error,
            "Category rename migration failed during sync"
        );
        return Err(error);
    }
    tracing::info!(
        event = "sync.mail.done",
        provider = %provider_kind,
        fresh = fresh.len(),
        "Completed mailbox sync"
    );
    Ok(json!({
        "newMail": fresh,
        "unplaced": s.unplaced_count(account)?,
        "ruleSends": rule_sends.sent,
        "rulesPaused": rule_sends.paused,
        "ruleSendsSkipped": rule_sends.skipped,
        "ruleSendsRetrying": rule_sends.retrying,
    }))
}

/// Retry placing or Discard waiting changes, on a message the change queue
/// couldn't find on the server for certain. Retry looks again at the next
/// sync; discarding drops its waiting changes, and the next sync shows the
/// message as the server has it.
fn placement(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let id = required(b, "/message")?;
    let status = if b["discard"] == true {
        match s.discard_unplaced(account, &id)? {
            None => crate::i18n::tr("This message isn't waiting to be found on the server.").to_owned(),
            Some(n) => crate::i18n::tr_n(
                "Discarded {} waiting change. The next sync shows the message as the server has it.",
                "Discarded {} waiting changes. The next sync shows the message as the server has it.",
                n as i64,
            ),
        }
    } else if s.retry_placement(account, &id)? {
        crate::i18n::tr("Bareed looks for this message on the server again at the next sync.")
            .to_owned()
    } else {
        crate::i18n::tr("This message isn't waiting to be found on the server.").to_owned()
    };
    Ok(json!({"ok":true,"status":status}))
}

/// Block sender or Never block sender, from a message: the address joins
/// one list and leaves the other. Blocking moves the sender's mail in the
/// inbox and in the folder shown (`folder`) to Junk; trusting moves those
/// of the `messages` acted on that are in Junk and from that sender (a
/// conversation row carries everyone's) to the inbox. Each move goes to the
/// server through the change queue.
fn junk_sender(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let raw_str = val(b, "/address");
    let raw = crate::junk::RawSender::new(&raw_str);
    let list_name = val(b, "/list");
    if list_name == "unblock" {
        let address = raw
            .block_store_entry()
            .ok_or(crate::i18n::tr(crate::junk::NO_ADDRESS))?;
        let _ = s.config(account)?;
        s.set_blocked_sender_raw(account, raw, false)?;
        let senders = s.junk_senders(account)?;
        let version = s.junk_senders_version(account)?;
        let safe_addr = crate::bidi::safe_address(&address);
        let status = if senders.sender_is_blocked(raw) {
            if let Some(domain) = senders.blocking_domain(&address) {
                let safe_domain = crate::bidi::isolate_ltr(&domain);
                crate::i18n::tr_fmt(
                    "{} is blocked by the domain entry {}. Remove it in Accounts \u{2192} Junk email or More \u{2192} Junk email options\u{2026}",
                    &[&safe_addr, &safe_domain],
                )
            } else {
                crate::i18n::tr1(
                    "{} is still blocked. Remove it in Accounts \u{2192} Junk email or More \u{2192} Junk email options\u{2026}",
                    &safe_addr,
                )
            }
        } else {
            crate::i18n::tr1("Unblocked {}.", &safe_addr)
        };
        return Ok(json!({"ok":true,"junk":senders,"version":version,"status":status}));
    }
    let block = match list_name.as_str() {
        "blocked" => true,
        "safe" => false,
        _ => return Err(crate::i18n::tr("Unknown sender list.").into()),
    };
    let address = if block {
        raw.block_store_entry()
            .ok_or(crate::i18n::tr(crate::junk::NO_ADDRESS))?
    } else {
        raw.trust_address()
            .map(|tk| tk.as_str().to_owned())
            .ok_or(crate::i18n::tr(crate::junk::NO_ADDRESS))?
    };
    let mut config = s.config(account)?;
    let requested_folder = val(b, "/folder");
    if block
        && (requested_folder == "@star"
            || config["folders"].as_array().into_iter().flatten().any(|f| {
                f["id"] == requested_folder
                    && matches!(val(f, "/role").as_str(), "label" | "starred" | "all")
            }))
    {
        return Err(crate::i18n::tr("Block sender isn't available in Starred or label views (including All Mail). Open the message's folder first.").into());
    }
    let (senders, version) = s.change_junk_senders(account, |list| {
        if block {
            list.block_raw(raw)
        } else {
            list.trust_raw(raw)
        }
    })?;
    let junk = Store::folder_with_role(&mut config, crate::junk::ROLE).unwrap_or_default();
    let inbox = Store::folder_with_role(&mut config, "inbox").unwrap_or_default();
    let shown_addr = if crate::i18n::is_rtl() {
        crate::bidi::safe_address(&address)
    } else {
        crate::bidi::strip_bidi_controls(&address)
    };
    let status = if block {
        let mut folders = vec![inbox];
        folders.push(requested_folder);
        folders.retain(|f| !f.is_empty());
        folders.dedup();
        let moved = s.junk_sender_mail_raw(account, raw, &folders, &junk)?;
        match moved {
            0 => crate::i18n::tr1("Blocked {}.", &shown_addr),
            n => crate::i18n::tr_n(
                "Blocked {addr} and moved {} message to Junk.",
                "Blocked {addr} and moved {} messages to Junk.",
                n as i64,
            )
            .replace("{addr}", &shown_addr),
        }
    } else {
        let ids: Vec<String> = b["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let mut moved = s.move_sender_mail_raw(account, raw, &ids, &junk, &inbox, false)?;
        // Rescue messages still sitting under Graph's well-known "junkemail" alias.
        if config["provider"] == "outlook" && !junk.eq_ignore_ascii_case("junkemail") {
            moved += s.move_sender_mail_raw(account, raw, &ids, "junkemail", &inbox, false)?;
        }
        if moved > 0 {
            crate::i18n::tr1(
                "Bareed won't move mail from {} to Junk. Moved back to the inbox.",
                &shown_addr,
            )
        } else {
            crate::i18n::tr1("Bareed won't move mail from {} to Junk.", &shown_addr)
        }
    };
    Ok(json!({"ok":true,"junk":senders,"version":version,"status":status}))
}

/// The calendar a new event goes to when none was picked: the default one,
/// or the only one that takes new events. Empty when the list doesn't say.
pub fn default_calendar(list: &[Value]) -> String {
    let writable: Vec<&Value> = list
        .iter()
        .filter(|c| c["canEdit"] != false && !val(c, "/id").is_empty())
        .collect();
    writable
        .iter()
        .find(|c| c["isDefaultCalendar"] == true)
        .or(if writable.len() == 1 {
            writable.first()
        } else {
            None
        })
        .map(|c| val(c, "/id"))
        .unwrap_or_default()
}

/// Some calendars of a mailbox could not be read; the others were saved.
#[derive(Debug)]
pub struct CalendarsFailed {
    /// The calendars that failed, by ID.
    pub ids: Vec<String>,
    pub message: String,
}
impl std::fmt::Display for CalendarsFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for CalendarsFailed {}

fn calendar_master(s: &Store, account: &str, id: &str, calendar: &Value) -> Result<Value> {
    let config = if account == crate::calendar::LOCAL {
        Value::Null
    } else {
        s.config(account)?
    };
    let master = if config["provider"] == "outlook" {
        let mut master = call(
            s,
            &config,
            json!({"op":"organizer","kind":"calendar","readMaster":true,
            "id":id,"calendar":calendar}),
        )?;
        master["calendarId"] = calendar.clone();
        shared_calendars::discreet(s, account, &mut master)?;
        master
    } else {
        s.record(account, "calendar", id)?
    };
    if !crate::calendar::is_series_master(&master) {
        return Err(crate::i18n::tr("Could not load the recurring series.").into());
    }
    Ok(master)
}

/// Fetches one organizer collection from the provider and prunes what it no
/// longer has. For calendars, each calendar counts on its own: events are
/// pruned only from calendars read in full, events of calendars no longer
/// listed are removed, and calendars that failed are reported after the
/// others are saved.
fn refresh_organizer(s: &Store, account: &str, kind: &str) -> Result<()> {
    refresh_organizer_range(s, account, kind, None)
}

fn refresh_organizer_range(
    s: &Store,
    account: &str,
    kind: &str,
    range: Option<&Value>,
) -> Result<()> {
    if !matches!(kind, "calendar" | "people" | "tasks") {
        return Err(crate::i18n::tr("Unknown collection.").into());
    }
    let _guard = AccountSync::claim(s, &format!("{account}/{kind}"))?;
    let config = s.config(account)?;
    if kind == "calendar" && config["provider"] != "outlook" {
        if let Some(settings) = s.dav_settings(account)? {
            // What waits goes first, so the list has it.
            let _ = organizer_queue::drain(
                s,
                account,
                &[crate::store::organizer_queue::OrganizerKind::Calendar],
            );
            return caldav::refresh(s, account, &settings);
        }
        return Ok(());
    }
    if kind == "tasks" && config["provider"] != "outlook" {
        return task_sync::refresh(s, account, &config);
    }
    let dav = kind == "people" && crate::contacts::dav(&config);
    if kind == "people" && !dav && config["provider"] != "outlook" {
        return Err(crate::i18n::tr(
            "Configure a CardDAV address book or use a Microsoft account.",
        )
        .into());
    }
    let cal_queue_result = if kind == "calendar" {
        drain_calendar_queue(s, account, &config)
    } else {
        // Steps of a task that were refused are told once the list is read.
        match crate::store::organizer_queue::OrganizerKind::parse(kind)
            .map(|queued| organizer_queue::drain(s, account, &[queued]))
        {
            Some(Ok(Some(refused))) => Err(refused.into()),
            _ => Ok(()),
        }
    };
    let version = s.organizer_version(account, kind)?;
    let mut seen = HashSet::new();
    // Calendar sync covers a window; only events starting inside it may be pruned.
    let now = Utc::now();
    let window = if let Some(range) = range {
        let date = |key| {
            val(range, key)
                .parse::<NaiveDate>()
                .ok()
                .filter(|day| *day > NaiveDate::MIN && *day < NaiveDate::MAX)
                .ok_or(crate::i18n::tr("Invalid calendar range."))
        };
        let (start, end) = (date("/start")?, date("/end")?);
        if end <= start {
            return Err(crate::i18n::tr("Invalid calendar range.").into());
        }
        tracing::debug!(
            days = (end - start).num_days(),
            "Loading visible calendar range"
        );
        // Pad UTC midnight boundaries for viewers on either side of UTC.
        let midnight = |d: NaiveDate| d.and_time(chrono::NaiveTime::MIN).and_utc();
        (
            midnight(start) - chrono::Duration::days(1),
            midnight(end) + chrono::Duration::days(1),
        )
    } else {
        (
            now - chrono::Duration::days(crate::calendar::SYNC_WINDOW_BACK_DAYS),
            now + chrono::Duration::days(crate::calendar::SYNC_WINDOW_AHEAD_DAYS),
        )
    };
    let mut t = Transport::open(
        s,
        &config,
        json!({"op":"list-organizer","kind":kind,
               "mounted":if kind == "calendar" { shared_calendars::mounted(s, account)? } else { Value::Null },
               "start":window.0.format("%Y-%m-%dT00:00:00Z").to_string(),
               "end":window.1.format("%Y-%m-%dT00:00:00Z").to_string()}),
    )?;
    // The reminder clock hears once per calendar read, not once per event.
    let batch = s.calendar_batch();
    let mut listed: Option<HashSet<String>> = None;
    // Calendars whose private events may not be told.
    let mut discreet = HashSet::new();
    let mut done = HashSet::new();
    let mut failed = vec![];
    loop {
        let event = checked(t.read()?)?;
        if event["ok"] == true {
            break;
        }
        if let Some(list) = event["calendars"].as_array() {
            shared_calendars::listed(s, account, &event["calendars"])?;
            listed = Some(list.iter().map(|c| val(c, "/id")).collect());
            discreet = list
                .iter()
                .filter(|c| !crate::calendar::shared::shows_private(c))
                .map(|c| val(c, "/id"))
                .collect();
            continue;
        }
        if let Some(id) = event["calendarDone"].as_str() {
            done.insert(id.to_owned());
            shared_calendars::note_read(s, account, id)?;
            batch.flush();
            continue;
        }
        if let Some(id) = event["calendarFailed"].as_str() {
            if event["revoked"] == true {
                shared_calendars::note_access_lost(s, account, id)?;
            }
            batch.flush();
            failed.push((
                id.to_owned(),
                format!(
                    "{} ({})",
                    val(&event, "/name"),
                    val(&event, "/reason").trim_end_matches('.')
                ),
            ));
            continue;
        }
        let item = &event["item"];
        let id = required(item, "/id")?;
        s.cache_organizer(account, kind, &version, &id, Some(item))?;
        seen.insert(id);
    }
    drop(t);
    let in_window = |v: &Value| {
        crate::calendar::event_in(&Utc, v.clone()).is_some_and(|e| {
            let (start, end) = (e.start.and_utc(), e.end.and_utc());
            end > window
                .0
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                && start
                    < window
                        .1
                        .date_naive()
                        .and_hms_opt(0, 0, 0)
                        .unwrap()
                        .and_utc()
        })
    };
    let covered = |v: &Value| {
        if dav {
            return val(v, "/id").starts_with("dav:");
        }
        if kind != "calendar" {
            return true;
        }
        let calendar = val(v, "/calendarId");
        match &listed {
            // The calendar was deleted or unshared: all its events go.
            Some(list) if !calendar.is_empty() && !list.contains(&calendar) => true,
            // A date taken out of a series stays out while the series here
            // still has it, though the provider has nothing there to list.
            Some(_) if series::is_gap(v) => !series::fills_gap(s, account, v),
            // What may no longer be seen goes, whatever its date.
            Some(_)
                if discreet.contains(&calendar)
                    && done.contains(&calendar)
                    && crate::calendar::shared::tells_private(v) =>
            {
                true
            }
            // Saved before Bareed knew its calendar: only a complete read
            // of every calendar shows it is gone.
            Some(_) if calendar.is_empty() => failed.is_empty() && in_window(v),
            Some(_) => done.contains(&calendar) && in_window(v),
            None => in_window(v),
        }
    };
    s.prune_organizer(account, kind, &version, &seen, &covered)?;
    drop(batch);
    if !failed.is_empty() {
        let text: Vec<&str> = failed.iter().map(|f| f.1.as_str()).collect();
        return Err(Box::new(CalendarsFailed {
            ids: failed.iter().map(|f| f.0.clone()).collect(),
            message: crate::i18n::tr1(
                "Some calendars couldn't be refreshed: {}.",
                &text.join("; "),
            ),
        }));
    }
    cal_queue_result?;
    Ok(())
}

/// Answers a meeting invitation, from the calendar (`event`) or from the
/// invitation message (`message`, a local mail ID). Microsoft must confirm
/// first; only then does the local copy change. A failure changes nothing.
fn respond(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let response = val(b, "/response");
    if !matches!(
        response.as_str(),
        "accept" | "tentativelyAccept" | "decline" | "remove"
    ) {
        return Err(crate::i18n::tr("Unknown meeting response.").into());
    }
    if account == crate::calendar::LOCAL {
        return Err(crate::i18n::tr("Select a meeting invitation first.").into());
    }
    let config = s.config(account)?;
    if config["provider"] != "outlook" {
        return meetings::answer(s, account, &config, b);
    }
    if response == "remove" {
        return Err(crate::i18n::tr("Unknown meeting response.").into());
    }
    let mut request = json!({"op":"rsvp","response":response,"comment":val(b, "/comment"),"sendResponse":b["sendResponse"] != false});
    if b["proposed"].is_object() {
        request["proposed"] = b["proposed"].clone();
    }
    let event = val(b, "/event");
    if !event.is_empty() {
        // Someone else's calendar is answered for in its owner's mailbox.
        if let Some(stored) = s.record_if_present(account, "calendar", &event)? {
            request["calendar"] = stored["calendarId"].clone();
        }
        request["event"] = json!(event);
    } else {
        let message = s.record(account, "Mail", &required(b, "/message")?)?;
        request["message"] = json!(required(&message, "/remote")?);
    }
    let answer = call(s, &config, request)?;
    let event = val(&answer, "/event");
    // An invitation to a series answers its master, which the calendar never
    // stores: its cached occurrences change with it.
    let mut matched = false;
    for stored in s.events(account)? {
        let id = val(&stored, "/id");
        if event.is_empty() || (id != event && val(&stored, "/seriesMasterId") != event) {
            continue;
        }
        let _guard = s.lock_event(account, &id);
        let Some(mut stored) = s.record_if_present(account, "calendar", &id)? else {
            continue;
        };
        if id != event && val(&stored, "/seriesMasterId") != event {
            continue;
        }
        matched = true;
        if response == "decline" {
            // Microsoft takes a declined meeting off the calendar.
            s.remove(account, "calendar", &id)?;
        } else {
            let status = if response == "accept" {
                "accepted"
            } else {
                "tentativelyAccepted"
            };
            stored["responseStatus"] = json!({"response":status,"time":Utc::now().to_rfc3339()});
            s.save_item(account, "calendar", stored)?;
        }
    }
    // A meeting accepted before the calendar ever fetched it: fetch it now so
    // it shows and reminds. The answer already went through, so a failed
    // fetch only waits for the next calendar refresh.
    if !matched && response != "decline" {
        let _ = refresh_organizer(s, account, "calendar");
    }
    Ok(json!({"ok":true,"response":response,"proposed":b["proposed"].is_object()}))
}

/// IDLE and polling may both request the same sync, including after a
/// reconnect. Use the durable per-account identity before merging the row.
fn new_inbox_arrival(s: &Store, account: &str, remote: &str, inbox: bool) -> Result<bool> {
    Ok(inbox && s.remote_id(account, remote)?.is_none())
}

/// A message just synced into the inbox deserves a notification if it is
/// still unread and still in the inbox after the rules ran, and arrived in the
/// last two hours, so the first sync of a mailbox does not announce its history.
fn worth_notifying(stored: &Value, synced: &Value, now: chrono::DateTime<chrono::Utc>) -> bool {
    let received = chrono::DateTime::parse_from_rfc3339(&val(stored, "/receivedDateTime"));
    stored["isRead"] != true
        && stored["folder"] == synced["folder"]
        && received.is_ok_and(|r| now.signed_duration_since(r) < chrono::Duration::hours(2))
}

fn first_text(v: &Value, pointers: &[&str]) -> String {
    pointers
        .iter()
        .map(|p| val(v, p))
        .find(|t| !t.trim().is_empty())
        .unwrap_or_default()
}
// Cache a bounded set of message-local CID collections. Never mark ordinary
// attachments downloaded when Graph only returned related parts.
#[derive(Default)]
pub struct InlineCache(std::collections::VecDeque<((String, String, String), Value)>);
impl InlineCache {
    pub(crate) fn forget(&mut self, account: &str) {
        self.0.retain(|(k, _)| k.0 != account);
    }
    #[cfg(test)]
    pub(crate) fn insert_for_test(&mut self, account: &str, id: &str, remote: &str, files: Value) {
        self.0.push_back((
            (account.to_owned(), id.to_owned(), remote.to_owned()),
            files,
        ));
    }
    #[cfg(test)]
    pub(crate) fn has_account(&self, account: &str) -> bool {
        self.0.iter().any(|(k, _)| k.0 == account)
    }
}
type Selection<'a> = (&'a std::sync::Arc<std::sync::atomic::AtomicU64>, u64);
fn outdated(selection: Option<Selection<'_>>) -> bool {
    selection.is_some_and(|(epoch, generation)| {
        epoch.load(std::sync::atomic::Ordering::Acquire) != generation
    })
}

// Stop only this job on navigation. Dropping the sender disarms the watcher on
// normal return.
fn watch_selection(
    (epoch, generation): Selection<'_>,
    cancel: impl FnOnce() + Send + 'static,
) -> Result<std::sync::mpsc::Sender<()>> {
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel();
    let epoch = epoch.clone();
    std::thread::Builder::new().spawn(move || {
        while let Err(mpsc::RecvTimeoutError::Timeout) =
            rx.recv_timeout(std::time::Duration::from_millis(30))
        {
            if outdated(Some((&epoch, generation))) {
                cancel();
                break;
            }
        }
    })?;
    Ok(tx)
}

#[cfg(test)]
#[test]
fn selection_cancels_only_its_own_pending_download() {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    };
    let epoch = Arc::new(AtomicU64::new(1));
    let (tx, rx) = mpsc::channel();
    let _watch = watch_selection((&epoch, 1), move || tx.send(()).unwrap()).unwrap();
    let (done, other) = mpsc::channel();
    drop(watch_selection((&epoch, 1), move || done.send(()).unwrap()).unwrap());
    epoch.store(2, Ordering::Release);
    rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
    assert_eq!(
        other.recv_timeout(std::time::Duration::from_secs(3)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}
pub fn inline_pictures(
    s: &Store,
    account: &str,
    id: &str,
    selection: Selection<'_>,
) -> Result<Value> {
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    inline_locked(s, account, id, Some(selection))
}
/// Fetches bounded picture-policy headers (`String 0x007D` transport headers,
/// `Integer 0x4076` SCL, `internetMessageHeaders`) on demand for an Outlook/Graph
/// message whose cached record lacks current policy evidence, and persists only
/// the bounded evidence back to RocksDB.
pub fn policy_headers(
    s: &Store,
    account: &str,
    id: &str,
    selection: Selection<'_>,
) -> Result<Value> {
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    policy_headers_locked(s, account, id, Some(selection), None, false)
}
fn policy_headers_locked(
    s: &Store,
    account: &str,
    id: &str,
    selection: Option<Selection<'_>>,
    fetched_headers: Option<(&str, &str)>,
    require_loop_headers: bool,
) -> Result<Value> {
    let config = s.config(account)?;
    let provider = val(&config, "/provider");
    if !matches!(provider.as_str(), "outlook" | "proton-native") {
        return Ok(Value::Null);
    }
    let msg = s.record(account, "Mail", id)?;
    let has_policy =
        msg["policyEvidenceVersion"].as_u64() == Some(crate::pictures::POLICY_EVIDENCE_VERSION);
    let has_loop = msg["loopHeaders"].as_u64() == Some(crate::rules::LOOP_HEADERS_VERSION);
    if has_policy && (!require_loop_headers || has_loop) {
        return Ok(msg);
    }
    let remote = required(&msg, "/remote")?;
    if outdated(selection) {
        return Err(crate::i18n::tr("Selection changed.").into());
    }
    // Details already fetched the outer Header. Cache the same evidence without
    // retrieving the encrypted body a second time, or unlocking any keys.
    if let Some((expected, raw)) = fetched_headers {
        if expected != remote {
            return Err(crate::i18n::tr("The message moved while reading headers.").into());
        }
        let mut patch = json!({});
        let parsed = mail_parser::MessageParser::default()
            .parse_headers(crate::provider::mime::within(raw.as_bytes()));
        let pairs: Vec<(&str, &str)> = parsed.iter().flat_map(|m| m.headers_raw()).collect();
        crate::pictures::apply_policy_headers(&mut patch, pairs.iter().copied());
        if !pairs.is_empty() {
            crate::rules::apply_loop_headers(&mut patch, pairs);
        }
        return s.cache_policy_headers(account, id, &remote, &patch);
    }
    // Outlook Graph has an explicit `policy-headers` operation (`0x007D` + `0x4076`).
    // Native Proton has no header-only endpoint, so cached messages with obsolete
    // evidence display immediately and lazily fetch `op: "body"` in the background
    // to cache only the bounded policy headers without touching the displayed body.
    let op = if provider == "proton-native" {
        "body"
    } else {
        "policy-headers"
    };
    let mut transport = Transport::open(s, &config, json!({"op": op, "remote": remote}))?;
    let found = transport.read_selected(selection)?;
    let policy = if provider == "proton-native" {
        &found
    } else {
        &found["policy"]
    };
    if !policy.is_object() {
        return Err(
            crate::i18n::tr("The mail provider did not return message policy headers.").into(),
        );
    }
    s.cache_policy_headers(account, id, &remote, policy)
}
fn inline_locked(
    s: &Store,
    account: &str,
    id: &str,
    selection: Option<Selection<'_>>,
) -> Result<Value> {
    let config = s.config(account)?;
    if config["provider"] != "outlook" {
        return Ok(Value::Null);
    }
    let remote = required(&s.record(account, "Mail", id)?, "/remote")?;
    let key = (account.to_owned(), id.to_owned(), remote.clone());
    if let Some((_, files)) = s
        .inline_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .iter()
        .find(|(k, _)| k == &key)
    {
        return Ok(files.clone());
    }
    if selection.is_some() && !crate::connectivity::POLICY.optional_downloads() {
        return Ok(Value::Null);
    }
    if outdated(selection) {
        return Err(crate::i18n::tr("Selection changed.").into());
    }
    let mut transport = Transport::open(
        s,
        &config,
        json!({"op":"attachments","remote":remote,"inline":true}),
    )?;
    let mut found = transport.read_selected(selection)?;
    let files = found["attachments"].take();
    let mut cache = s.inline_cache.lock().unwrap_or_else(|e| e.into_inner());
    cache.0.retain(|(k, _)| k != &key);
    cache.0.push_back((key, files.clone()));
    while cache.0.len() > 16
        || cache
            .0
            .iter()
            .map(|(_, f)| {
                crate::attachments::total(f.as_array().map(Vec::as_slice).unwrap_or_default())
            })
            .sum::<u64>()
            > 32 << 20
    {
        cache.0.pop_front();
    }
    Ok(files)
}

// Execute already holds the lifecycle lock. Preview acquires it independently.
pub fn preview_source(s: &Store, account: &str, draft: &mut Value) -> Result<Vec<Value>> {
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    prepare_source(s, account, draft)
}
pub(crate) fn pick_message(
    s: &Store,
    account: &str,
    source: &str,
) -> Result<std::sync::Arc<crate::attachments::Picked>> {
    let lock = account_lock(&s.root, account);
    let _guard = lock.read().unwrap_or_else(|e| e.into_inner());
    let (bytes, subject) = build_attached_eml(s, account, source)?;
    let name = safe_eml_filename(&subject, 0, &mut Default::default());
    Ok(crate::attachments::stage(&name, bytes))
}

fn build_attached_eml(s: &Store, account: &str, source: &str) -> Result<(Vec<u8>, String)> {
    let mut original = s.record(account, "Mail", source)?;
    crate::provider::rights::check(&original, crate::provider::rights::Act::Forward)?;
    if original["protonRefused"].is_string() || original["protonRefused"] == true {
        return Err(crate::i18n::tr("This message was refused because its encryption could not be verified and cannot be forwarded.").into());
    }
    proton_body_locked(s, account, &mut original, None)?;
    if original["protonRefused"].is_string() || original["protonRefused"] == true {
        return Err(crate::i18n::tr("This message was refused because its encryption could not be verified and cannot be forwarded.").into());
    }
    if original["hasAttachments"] == true && !original["attachments"].is_array() {
        return Err(NOT_DOWNLOADED.into());
    }
    if original["attachmentsSkipped"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        return Err(crate::i18n::tr(
            "Some original files are unavailable. Cannot attach the full message.",
        )
        .into());
    }
    let addresses = |key: &str| {
        original[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| val(r, "/emailAddress/address"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let sender = required(&original, "/from/emailAddress/address")?;
    if sender.contains(['\r', '\n']) {
        return Err(crate::i18n::tr("Invalid original sender.").into());
    }
    let bytes = crate::provider::mime::build(
        &sender,
        &json!({
            "to":addresses("toRecipients"), "cc":addresses("ccRecipients"),
            "subject":original["subject"], "body":original["body"]["content"],
            "html":original["html"], "attachments":original["attachments"],
            "originalDate":original["receivedDateTime"], "originalId":original["internetMessageId"]
        }),
    )?;
    Ok((bytes, val(&original, "/subject")))
}
fn safe_eml_filename(
    subject: &str,
    fallback_idx: usize,
    used: &mut std::collections::HashSet<String>,
) -> String {
    let cleaned: String = subject
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(64)
        .collect();
    let base = if cleaned.is_empty() {
        format!("Message {}", fallback_idx + 1)
    } else {
        cleaned
    };
    let mut candidate = format!("{base}.eml");
    let mut n = 2usize;
    while !used.insert(candidate.to_lowercase()) {
        candidate = format!("{base} ({n}).eml");
        n += 1;
    }
    candidate
}
fn prepare_source(s: &Store, account: &str, draft: &mut Value) -> Result<Vec<Value>> {
    if let Some(Value::Array(sources)) = draft
        .as_object_mut()
        .and_then(|obj| obj.remove("attachedMessages"))
    {
        use base64::Engine;
        let mut out = Vec::new();
        let mut total_bytes: u64 = 0;
        let mut used = std::collections::HashSet::new();
        for (idx, item) in sources.into_iter().enumerate() {
            let Some(source) = item.as_str() else {
                continue;
            };
            let file_id = format!("original-eml-{idx}");
            if !draft["attachmentPlan"]
                .as_array()
                .is_some_and(|plan| plan.iter().any(|e| e["keep"] == file_id))
            {
                continue;
            }
            let (bytes, subject) = build_attached_eml(s, account, source)?;
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
            if total_bytes > crate::attachments::SEND_LIMIT {
                return Err(crate::i18n::tr("Attached message exceeds the size limit.").into());
            }
            let name = safe_eml_filename(&subject, idx, &mut used);
            out.push(json!({
                "name": name,
                "fileId": file_id,
                "contentType": "message/rfc822",
                "contentBytes": base64::engine::general_purpose::STANDARD.encode(bytes),
            }));
        }
        return Ok(out);
    }
    if let Some(Value::String(source)) = draft
        .as_object_mut()
        .and_then(|obj| obj.remove("attachedMessage"))
    {
        use base64::Engine;
        if !draft["attachmentPlan"]
            .as_array()
            .is_some_and(|plan| plan.iter().any(|e| e["keep"] == "original-eml"))
        {
            return Ok(vec![]);
        }
        let (bytes, _) = build_attached_eml(s, account, &source)?;
        if bytes.len() as u64 > crate::attachments::SEND_LIMIT {
            return Err(crate::i18n::tr("Attached message exceeds the size limit.").into());
        }
        return Ok(vec![
            json!({"name":"Original message.eml", "fileId":"original-eml",
            "contentType":"message/rfc822","contentBytes":base64::engine::general_purpose::STANDARD.encode(bytes)}),
        ]);
    }
    let forward = draft["forwardSource"].is_string();
    let quoted = draft["quoted"] == true;
    let mut fetched = vec![];
    if forward || quoted && !draft["quoteHtml"].is_string() {
        if let Some(source) = draft["forwardSource"]
            .as_str()
            .or_else(|| draft["quoteSource"].as_str())
            .map(str::to_owned)
            .as_deref()
        {
            let mut original = s.record(account, "Mail", source)?;
            if forward {
                crate::provider::rights::check(&original, crate::provider::rights::Act::Forward)?;
            }
            proton_body_locked(s, account, &mut original, None)?;
            if original["protonBody"] == true {
                draft["protonParent"] = original["remote"].clone();
                draft["protonAction"] = json!(if forward {
                    2
                } else if draft["replyMethod"] == "replyAll" {
                    1
                } else {
                    0
                });
            }
            if forward && original["hasAttachments"] == true && !original["attachments"].is_array()
            {
                return Err(NOT_DOWNLOADED.into());
            }
            if forward && quoted {
                let mut missing = crate::pictures::outgoing_references(
                    original["pictureHtml"].as_str().unwrap_or(""),
                );
                if let Some(files) = original["attachments"].as_array() {
                    for cid in files.iter().filter_map(crate::pictures::inline_id) {
                        missing.remove(&cid.to_ascii_lowercase());
                    }
                }
                if !missing.is_empty() {
                    if let Value::Array(recovered) = inline_locked(s, account, source, None)? {
                        let mut files = match original["attachments"].take() {
                            Value::Array(files) => files,
                            _ => vec![],
                        };
                        crate::attachments::ensure_ids(&mut files);
                        for mut image in recovered {
                            let Some(cid) = crate::pictures::inline_id(&image) else {
                                continue;
                            };
                            if !missing.remove(&cid.to_ascii_lowercase()) {
                                continue;
                            }
                            // Legacy Graph records have no remote attachment ID. Match
                            // the payload as well as the name to preserve the form's ID.
                            if let Some(old) = files.iter_mut().find(|f| {
                                crate::pictures::inline_id(f).is_none()
                                    && f["name"] == image["name"]
                                    && f["contentBytes"] == image["contentBytes"]
                            }) {
                                // Already in the form's plan: the user's choice to keep
                                // or remove it stands.
                                old["contentId"] = image["contentId"].take();
                                old["isInline"] = json!(true);
                            } else {
                                image["fileId"] =
                                    json!(crate::attachments::file_id(&image, files.len()));
                                image["fetchedInline"] = json!(true);
                                fetched.push(json!({"keep":image["fileId"]}));
                                files.push(image);
                            }
                        }
                        original["attachments"] = Value::Array(files);
                    }
                }
            }
            if quoted {
                crate::compose::quote(draft, &original);
            }
            if forward {
                if draft["includeOriginal"] == true {
                    draft["body"] = json!(format!(
                        "{}\n\n{}",
                        val(draft, "/body"),
                        val(&original, "/body/content")
                    ));
                }
                if let Some(plan) = draft
                    .get_mut("attachmentPlan")
                    .and_then(Value::as_array_mut)
                {
                    for entry in fetched {
                        if !plan.iter().any(|item| item["keep"] == entry["keep"]) {
                            plan.push(entry);
                        }
                    }
                }
                if let Value::Array(files) = original["attachments"].take() {
                    return Ok(files);
                }
            }
        }
    }
    Ok(vec![])
}

const NOT_DOWNLOADED: &str = "Download this message's attachments before forwarding it.";

/// Fetches Graph or native Proton files on demand. IMAP mail
/// already arrives with its files.
fn download_attachments(s: &Store, account: &str, id: &str) -> Result<Value> {
    let message = s.record(account, "Mail", id)?;
    if message["attachments"].is_array() {
        return Ok(
            json!({"message": crate::i18n::tr("Attachments are already on this computer.")}),
        );
    }
    let config = s.config(account)?;
    if !matches!(
        config["provider"].as_str(),
        Some("outlook" | "proton-native")
    ) {
        return Err(crate::i18n::tr("This message has no attachments to download.").into());
    }
    let remote = required(&message, "/remote")?;
    let mut found = call(s, &config, json!({"op":"attachments","remote":remote}))?;
    // Taken out of the answer, not copied: the files may total 100 MB.
    let Some(Value::Array(mut files)) = found.get_mut("attachments").map(Value::take) else {
        return Err(crate::i18n::tr("The provider returned an incomplete attachment list.").into());
    };
    crate::attachments::ensure_ids(&mut files);
    let searched = Store::has_readable_files(&files);
    let count = files.len();
    let skipped = match found.get_mut("skipped").map(Value::take) {
        Some(Value::Array(s)) => s,
        _ => vec![],
    };
    s.set_attachments(account, id, &remote, Value::Array(files), json!(skipped))?;
    // Files are read for the search only once it is known whether their
    // message is suspicious. Asked for now, whether contact photos are shown
    // or not, and after the files are kept, as the answer may never come:
    // then the search says so, and it is asked for again after a sync.
    if searched && policy_headers_locked(s, account, id, None, None, false).is_err() {
        tracing::info!("the headers of a message were not fetched with its files");
    }
    let mut note = crate::i18n::tr_n(
        "Downloaded {} attachment.",
        "Downloaded {} attachments.",
        count as i64,
    );
    for status in found["verification"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        note.push(' ');
        note.push_str(status);
    }
    for skip in &skipped {
        note.push(' ');
        note.push_str(&crate::bidi::strip_bidi_controls(
            skip.as_str().unwrap_or(""),
        ));
    }
    Ok(json!({"message":note}))
}
pub(crate) fn reply_step_result(
    id: &str,
    revision: &Value,
    notice: &Value,
    step: &Value,
    filed: Result<bool>,
) -> Value {
    let mut outcome =
        json!({"ok":true,"id":id,"revision":revision,"notice":notice,"undoable":false});
    match filed {
        Ok(true) => {
            outcome["undoable"] = json!(true);
            outcome["movedTo"] = step["destination"].clone();
            outcome["note"] = json!(crate::i18n::tr("Reply sent and original filed."));
        }
        Ok(false) => {
            outcome["note"] = json!(crate::i18n::tr(
                "Reply sent. The original was already in the destination folder."
            ))
        }
        Err(e) => {
            outcome["note"] = json!(crate::i18n::tr1(
                "Reply sent. Could not file the original: {}",
                &e
            ))
        }
    }
    outcome
}

/// Labels and virtual folders are views of a Gmail message. Resolve each
/// picked message independently and queue only its Inbox UID for MOVE.
fn archive_inbox(s: &Store, account: &str, req: &Value) -> Result<Value> {
    let config = s.config(account)?;
    if config["provider"] != "imap" {
        return Err(crate::i18n::tr("This mailbox does not use IMAP.").into());
    }
    let inbox = crate::timed::folder(&config, "role", "inbox")
        .ok_or(crate::i18n::tr("No Inbox for this account."))?;
    let all = crate::timed::folder(&config, "role", "all")
        .ok_or(crate::i18n::tr("No All Mail folder for this account."))?;
    let action = json!({"type":"move","value":all,"archiveAll":true,"inbox":inbox});
    let mut transport = None;
    let mut covered = 0;
    let mut lookup_failed = false;
    // Rows picked together say where they were: one moved since stays there.
    let picked = req["folder"]
        .is_string()
        .then(|| crate::store::PickedIn::of(req));
    for id in req["messages"]
        .as_array()
        .ok_or(crate::i18n::tr("Select a message first."))?
    {
        let id = id.as_str().ok_or(crate::i18n::tr("Invalid selection"))?;
        let Some(msg) = s.record_if_present(account, "Mail", id)? else {
            continue;
        };
        if msg["pendingPurge"].is_string()
            || picked.as_ref().is_some_and(|p| !p.still_holds(id, &msg))
        {
            continue;
        }
        if msg["folder"] == inbox {
            covered += usize::from(s.archive_inbox_id(account, id, &action)?);
            continue;
        }
        // A disconnected label lookup must not discard the result of local
        // Inbox picks or prevent later Inbox picks from being queued.
        if lookup_failed {
            continue;
        }
        let lookup = (|| -> Result<Value> {
            if transport.is_none() {
                let mut t = Transport::open(s, &config, json!({"op":"queue"}))?;
                checked(t.read()?)?;
                transport = Some(t);
            }
            let t = transport.as_mut().unwrap();
            t.write(&json!({"remote":msg["remote"],"action":{"type":"find inbox","messageId":msg["internetMessageId"]}}))?;
            checked(t.read()?)
        })();
        let Ok(found) = lookup else {
            lookup_failed = true;
            continue;
        };
        if found["gone"] == true {
            continue;
        }
        let remote = required(&found, "/remote")?;
        if s.archive_inbox_copy(account, &remote, &msg, &action)? {
            covered += 1;
        }
    }
    if lookup_failed {
        let note = crate::i18n::tr("Could not check the Inbox for messages selected outside it. Check your connection and try again.");
        if covered == 0 {
            return Err(note.into());
        }
        let mut summary = crate::i18n::tr_n(
            "Queued for archive: {}.",
            "Queued for archive: {}.",
            covered as i64,
        );
        summary.push(' ');
        summary.push_str(note);
        return Ok(json!({"messages":covered,"note":summary}));
    }
    if let Some(mut t) = transport {
        t.write(&Value::Null)?;
        checked(t.read()?)?;
    }
    if covered == 0 {
        return Ok(json!({"messages":0,"note":crate::i18n::tr("Not in the Inbox.")}));
    }
    Ok(json!({"messages":covered}))
}

pub fn execute(s: &Store, account: &str, req: Value) -> Result<Value> {
    let op = val(&req, "/op");
    let syncs = matches!(op.as_str(), "sync" | "refresh-organizer");
    // One that came through the queue can be cancelled since it was put there.
    let _scope = (syncs && JOB.with_borrow(Option::is_none))
        .then(|| JobScope::enter(Some(sync_token(&s.root, account))));
    match checkpoint().and_then(|()| execute_now(s, account, req)) {
        Err(e) if e.is::<SyncCancelled>() || (job_cancelled() && !e.is::<Offline>()) => {
            if syncs {
                let config = s.try_config(account).ok().flatten().unwrap_or_default();
                tracing::info!(
                    event = "sync.cancelled",
                    provider = %val(&config, "/provider"),
                    organizer = op != "sync",
                    "Mailbox sync canceled"
                );
            }
            Err(Box::new(SyncCancelled))
        }
        done => done,
    }
}
fn execute_now(s: &Store, account: &str, req: Value) -> Result<Value> {
    // Durable requests belong to the displayed account until claimed.
    // Route local calendar IDs only after claiming, including during recovery.
    let (account, req) = if req["_durableId"].is_string() {
        (account, req)
    } else {
        crate::store::local::route(account, req)
    };
    if account == crate::calendar::LOCAL && req["_durableId"].is_string() {
        return run_durable(s, account, req, &Utc::now);
    }
    let op = val(&req, "/op");
    if matches!(
        op.as_str(),
        "theme" | "account" | "autoconfig" | "detect-bridge" | "inspect-backup" | "restore-backup"
    ) || account == crate::calendar::LOCAL
    {
        return run(s, account, req);
    }
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    if matches!(op.as_str(), "remove-account" | "backup-and-remove-account") {
        // Its sync has nothing left to do, and ends in a moment.
        let stopped = cancel_sync(&s.root, account) > 0 || sync_ends(&s.root, account);
        let until = Instant::now()
            + if stopped {
                SYNC_ENDS_WITHIN
            } else {
                Duration::ZERO
            };
        // The lock guards no data, so a panic that poisoned it leaves nothing to repair.
        let _only = loop {
            match lock.try_write() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(e)) => {
                    lock.clear_poison();
                    break e.into_inner();
                }
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err(crate::i18n::tr(
                        "Wait for this mailbox to finish its current work, then try again.",
                    )
                    .into());
                }
            }
        };
        s.inline_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .forget(account);
        return run(s, account, req);
    }
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    // Queued work for a mailbox removed while it waited must not recreate its data.
    if s.try_config(account)?.is_none() {
        if op == "due" {
            return Ok(json!({}));
        }
        return Err(crate::store::terminal_err(crate::i18n::tr(
            "Account not found",
        )));
    }
    let result = run_durable(s, account, req, &Utc::now)?;
    if matches!(op.as_str(), "run-rule-now" | "run" | "rule" | "sync") {
        // Each is taken off its list before it runs.
        let _effects = JobScope::enter(None);
        rule_effects::drain(s, account)?;
    }
    Ok(result)
}
fn run_durable(
    s: &Store,
    account: &str,
    mut req: Value,
    clock: &(impl Fn() -> DateTime<Utc> + ?Sized),
) -> Result<Value> {
    let durable_id = req
        .as_object_mut()
        .and_then(|obj| obj.remove("_durableId"))
        .and_then(|v| v.as_str().map(str::to_owned));
    if let Some(did) = durable_id {
        let op = val(&req, "/op");
        // Work offline came first: it stays on the list until there is a connection.
        let connected = || -> Result<()> {
            if let Err(offline) = require_connection() {
                if needs_connection(s, account, &req)? {
                    tracing::info!(event = "pending_action.waits_for_connection", op = %op);
                    return Err(offline);
                }
            }
            Ok(())
        };
        let already_ran = || {
            tracing::info!(event = "pending_action.skipped_already_claimed", op = %op);
            json!({"ok": true, "alreadyRan": true})
        };
        connected()?;
        let busy = match op.as_str() {
            "schedule-change" => Some(crate::i18n::tr(
                "Scheduled mail is still being processed. Try the change again shortly.",
            )),
            "outbox-retry" => Some(crate::i18n::tr(
                "The Outbox is busy sending. Try again shortly.",
            )),
            _ => None,
        };
        // Taken off the list only with the timed mail in hand. A timer pass that has it would
        // no longer see a cancellation, and send the message.
        let _timed = match busy {
            Some(busy) if !TimedClaim::is_held(s, account) => {
                let waiting = TimedWaiter::enter(s, account, &did);
                match TimedClaim::wait(s, account, busy) {
                    Ok(entered) => {
                        drop(waiting);
                        Some(entered)
                    }
                    Err(gave_up) => {
                        // The user hears that it failed, so it must not run later.
                        if s.claim_pending_action(account, &did)?.is_none() {
                            return Ok(already_ran());
                        }
                        let _ = s.finish_pending_action(account, &did);
                        tracing::info!(event = "pending_action.gave_up", op = %op);
                        return Err(gave_up);
                    }
                }
            }
            _ => None,
        };
        // Off its list it never runs again: nothing cuts it off from here on.
        let _unstopped = Unstopped::enter();
        // The user may work offline since it began to wait.
        connected()?;
        if s.claim_pending_action(account, &did)?.is_none() {
            return Ok(already_ran());
        }
        let (owner, req) = crate::store::local::route(account, req);
        let res = run_with_clock(s, owner, req, clock);
        let _ = s.finish_pending_action(account, &did);
        tracing::info!(
            event = "pending_action.completed",
            op = %op,
            ok = res.is_ok()
        );
        return res;
    }
    run_with_clock(s, account, req, clock)
}
pub(crate) fn recover_local_actions(s: &Store) -> Result<usize> {
    Ok(drain_pending_actions(s, crate::calendar::LOCAL, &Utc::now, false)?.0)
}

/// Whether only the server can do what this durable action asks for. While the user works
/// offline it fails, so it must not be taken off its list then. All others keep what they
/// change on this computer, and send it later.
pub(crate) fn needs_connection(s: &Store, account: &str, req: &Value) -> Result<bool> {
    if account == crate::calendar::LOCAL {
        return Ok(false);
    }
    let provider = || s.config(account).map(|c| val(&c, "/provider"));
    Ok(match req["op"].as_str() {
        Some("folder" | "folder-rename" | "folder-move" | "folder-delete" | "copy-message") => {
            !matches!(provider()?.as_str(), "local" | "sample")
        }
        Some("rule-effect") => {
            matches!(
                req["body"]["type"].as_str(),
                Some("copy" | "purge" | "send")
            ) && !matches!(provider()?.as_str(), "local" | "sample")
        }
        // Other mailboxes answer by mail, which waits in the Outbox.
        Some("rsvp") => provider()? == "outlook",
        // Only what Microsoft holds until its time.
        Some("schedule-change") => s
            .record_if_present(account, "drafts", &val(req, "/id"))?
            .is_some_and(|draft| draft["serverSchedule"].is_string()),
        _ => false,
    })
}
/// Runs what is listed, or `only_timed` the changes of timed mail. Returns how many ran, and
/// whether a change of timed mail may be left that could run now.
fn drain_pending_actions(
    s: &Store,
    account: &str,
    clock: &(impl Fn() -> DateTime<Utc> + ?Sized),
    only_timed: bool,
) -> Result<(usize, bool)> {
    let queued = s.list_queued_pending_actions(account)?;
    let mut ran = 0usize;
    let mut waits = false;
    let mut timed_busy = false;
    for (id, mut req) in queued {
        let timed = matches!(req["op"].as_str(), Some("schedule-change" | "outbox-retry"));
        if only_timed && !timed {
            continue;
        }
        let effect = req["op"] == "rule-effect";
        if effect && !rule_effects::ready(s, account, &req)? {
            continue;
        }
        // The rest stays on the list for the next start.
        if takes_no_more() {
            timed_busy = true;
            break;
        }
        let _claimed = effect.then(Claimed::enter);
        let _unstopped = Unstopped::enter();
        // Once one waits for a connection, those after it that need one wait too: they may
        // build on it.
        if (waits || require_connection().is_err()) && needs_connection(s, account, &req)? {
            waits = true;
            continue;
        }
        // Entered before it is taken off the list: while another worker sends, it would give
        // up and be lost. Those after it keep their order.
        let _timed = if timed {
            // Its own worker waits for the timed mail, and answers the window.
            if timed_busy || TimedWaiter::is_waiting(s, account, &id) {
                timed_busy = true;
                continue;
            }
            let Some(entered) = TimedClaim::try_enter(s, account) else {
                tracing::info!(event = "pending_action.waits_for_timed_mail", op = %val(&req, "/op"));
                timed_busy = true;
                continue;
            };
            Some(entered)
        } else {
            None
        };
        if let Some(obj) = req.as_object_mut() {
            obj.insert("_durableId".into(), json!(id));
        }
        let failed = run_durable(s, account, req, clock).is_err();
        ran += 1;
        // It failed before it was taken off the list, so it is still to run.
        if timed && failed {
            timed_busy |= s
                .list_queued_pending_actions(account)?
                .iter()
                .any(|(left, _)| *left == id);
        }
    }
    Ok((ran, timed_busy))
}
fn run(s: &Store, account: &str, req: Value) -> Result<Value> {
    run_with_clock(s, account, req, &Utc::now)
}
pub(crate) fn run_at(s: &Store, account: &str, req: Value, now: DateTime<Utc>) -> Result<Value> {
    run_with_clock(s, account, req, &|| now)
}
pub(crate) fn run_with_clock(
    s: &Store,
    account: &str,
    req: Value,
    clock: &(impl Fn() -> DateTime<Utc> + ?Sized),
) -> Result<Value> {
    let now = clock();
    let op = val(&req, "/op");
    let b = &req["body"];
    let id = val(&req, "/id");
    let kind = val(&req, "/kind");
    match op.as_str() {
        "move-draft" => {
            let target = required(&req, "/target")?;
            let revision = req["revision"]
                .as_u64()
                .ok_or_else(|| crate::i18n::tr(crate::store::STALE_DRAFT))?;
            let next = s.move_local_draft(account, &target, &id, revision)?;
            return Ok(json!({"id":id,"revision":next}));
        }
        "read-receipt" => {
            use crate::provider::delivery::{decision, Decision};
            let config = s.config(account)?;
            let message = s.record(account, "Mail", &id)?;
            let original = val(&message, "/internetMessageId");
            let automatic = req["automatic"] == true;
            let to = match decision(
                &val(&config, "/receiptPolicy"),
                &message,
                &val(&config, "/email"),
            ) {
                Decision::Send(to) => to,
                Decision::Ask(to) if !automatic => to,
                _ => return Ok(json!({"ok":true,"note":crate::i18n::tr("No read receipt sent.")})),
            };
            if req["target"] != to
                || !s.claim_receipt(account, if original.is_empty() { &id } else { &original })?
            {
                return Ok(json!({"ok":true,"note":crate::i18n::tr("No read receipt sent.")}));
            }
            tracing::info!(automatic, "Submitting read receipt");
            return run_at(
                s,
                account,
                json!({"op":"send","bypassUndo":true,"body":{
                    "to":to,"subject":crate::i18n::tr("Read receipt"),
                    "body":crate::i18n::tr("Your message was displayed."),
                    "receiptOriginal":original,"inReplyTo":original,"automaticReceipt":automatic,
                    "autoSubmitted":"auto-replied","bareedAuto":"receipt"
                }}),
                now,
            );
        }
        "rule-effect" => return rule_effects::perform(s, account, &id, b, now),
        "archive-inbox" => return archive_inbox(s, account, &req),
        "folder-layout" => return s.edit_layout(account, b),
        "folder-check" | "folder-mark-read" => {
            let sample = s.config(account)?["provider"] == "sample";
            return s.start_folder(account, b, op == "folder-mark-read", || {
                !sample && (b["offline"] == true || sync_mail(s, account, now, true).is_err())
            });
        }
        "folder-confirm" | "folder-control" | "folder-step" => {
            let mut event = s.folder_command(account, b, &op)?;
            if op != "folder-step"
                && (event["phase"] == "queued"
                    || matches!(
                        val(b, "/action").as_str(),
                        "retry" | "resume" | "keep-server"
                    ))
            {
                let _ = flush_tracking(s, account, now.timestamp(), &mut event);
            }
            return s.latest_folder(&event);
        }
        "continue-rename" => {
            let _edit = s.begin_category_change(account);
            let Some(mut migration) = s.category_rename_migration(account)? else {
                return Ok(Value::Null);
            };
            if !migration.master_updated {
                let config = if account == crate::calendar::LOCAL {
                    None
                } else {
                    Some(s.config(account)?)
                };
                if config
                    .as_ref()
                    .is_some_and(|c| c["categoryConsentMissing"] == true)
                {
                    return Err(crate::store::terminal_err(crate::i18n::tr(
                        crate::categories::NEEDS_CONSENT,
                    )));
                }
                let (_, affected) = resume_category_rename(s, account, config.as_ref())?;
                return Ok(
                    json!({"done":s.category_rename_migration(account)?.is_none(),"affected":affected}),
                );
            }
            let done = s.apply_rename_batches(
                account,
                &mut migration,
                crate::store::CATEGORY_RENAME_BATCH,
                2,
            )?;
            return Ok(json!({"done":done,"affected":migration.affected_messages}));
        }
        "theme" => s.set_theme(&required(b, "/value")?)?,
        "account" => {
            let mut c = b.clone();
            if c["provider"] == "outlook" || c["google"] == true {
                return browser_connect(s, c, &SignIn::default(), |_| {});
            }
            // Reconnecting updates that mailbox in place: never a duplicate,
            // and never a different mailbox that happens to sign in.
            let expected_account = take_expected_account(&mut c);
            if c["provider"] == "proton" {
                let saved = match &expected_account {
                    Some(id) => s
                        .try_config(id)?
                        .filter(|old| old["provider"] == "proton")
                        .map(|old| val(&old, "/certificate"))
                        .filter(|pem| !pem.is_empty()),
                    None => None,
                };
                let look = |server: &Value| call(s, server, json!({"op":"inspect-bridge"}));
                if let Some(question) = bridge::settle(
                    &mut c,
                    saved.as_deref(),
                    || bridge::Computer::this(true),
                    look,
                )? {
                    return Ok(question);
                }
            }
            let connected = call(s, &c, json!({"op":"connect"}))?;
            // The form may be closed by now.
            checkpoint()?;
            let c = connected["account"].clone();
            required(&c, "/email")?;
            let aid = s.connect_account_matching(c, expected_account.as_deref())?;
            return Ok(json!({"account":aid}));
        }
        "backup-account" => {
            let _claims = ["", "/calendar", "/people", "/tasks"]
                .iter()
                .map(|k| AccountSync::claim(s, &format!("{account}{k}")))
                .collect::<Result<Vec<_>>>()
                .map_err(|_| {
                    crate::i18n::tr("Wait for this mailbox to finish syncing, then try again.")
                })?;
            let path = required(b, "/path")?;
            let passphrase = required(b, "/passphrase")?;
            let summary = crate::backup::export_account_to_path(
                s,
                account,
                std::path::Path::new(&path),
                &passphrase,
            )?;
            return Ok(serde_json::to_value(summary)?);
        }
        "backup-and-remove-account" => {
            let _claims = ["", "/calendar", "/people", "/tasks"]
                .iter()
                .map(|k| AccountSync::claim(s, &format!("{account}{k}")))
                .collect::<Result<Vec<_>>>()
                .map_err(|_| {
                    crate::i18n::tr("Wait for this mailbox to finish syncing, then try again.")
                })?;
            let _outbox = claim_outbox(s, account)?;
            let unsent = s.unsent_count(account) as u64;
            if req["outbox"].as_u64().is_some_and(|shown| shown != unsent) {
                return Ok(json!({"outboxChanged":true,"outbox":unsent}));
            }
            let path = required(b, "/path")?;
            let passphrase = required(b, "/passphrase")?;
            let summary = crate::backup::export_account_to_path(
                s,
                account,
                std::path::Path::new(&path),
                &passphrase,
            )?;
            let config = s.config(account)?;
            let kept = s.remove_account(account)?;
            if config["provider"] == "proton-native"
                && call(s, &config, json!({"op":"revoke"})).is_err()
            {
                return Ok(
                    json!({"kept": kept, "backup": summary, "notice": crate::i18n::tr("Backup verified and mailbox removed. Revoke Bareed’s session in Proton account settings.")}),
                );
            }
            if config["google"] == true {
                let _ = std::thread::Builder::new()
                    .name("google-revoke".into())
                    .spawn(move || crate::provider::google::revoke(&config));
            }
            return Ok(json!({"kept": kept, "backup": summary}));
        }
        "inspect-backup" => {
            let path = required(b, "/path")?;
            let passphrase = required(b, "/passphrase")?;
            let summary = crate::backup::inspect_backup(std::path::Path::new(&path), &passphrase)?;
            return Ok(serde_json::to_value(summary)?);
        }
        "restore-backup" => {
            let path = required(b, "/path")?;
            let passphrase = required(b, "/passphrase")?;
            let target = b["targetAccount"].as_str().filter(|t| !t.is_empty());
            let summary =
                crate::backup::restore_backup(s, std::path::Path::new(&path), &passphrase, target)?;
            return Ok(serde_json::to_value(summary)?);
        }
        "remove-account" => {
            // Hold every sync claim for the mailbox so nothing writes behind the delete.
            let _claims = ["", "/calendar", "/people", "/tasks"]
                .iter()
                .map(|k| AccountSync::claim(s, &format!("{account}{k}")))
                .collect::<Result<Vec<_>>>()
                .map_err(|_| {
                    crate::i18n::tr("Wait for this mailbox to finish syncing, then try again.")
                })?;
            // No timer send starts meanwhile, and the warning said what goes.
            let _outbox = claim_outbox(s, account)?;
            let unsent = s.unsent_count(account) as u64;
            if req["outbox"].as_u64().is_some_and(|shown| shown != unsent) {
                return Ok(json!({"outboxChanged":true,"outbox":unsent}));
            }
            let config = s.config(account)?;
            let kept = s.remove_account(account)?;
            if config["provider"] == "proton-native"
                && call(s, &config, json!({"op":"revoke"})).is_err()
            {
                return Ok(
                    json!({"kept": kept, "notice": crate::i18n::tr("Mailbox removed. Revoke Bareed’s session in Proton account settings.")}),
                );
            }
            // Revocation is best effort and must not delay the removal response.
            if config["google"] == true {
                let _ = std::thread::Builder::new()
                    .name("google-revoke".into())
                    .spawn(move || crate::provider::google::revoke(&config));
            }
            return Ok(json!({"kept": kept}));
        }
        "autoconfig" => {
            let email = required(b, "/email")?;
            let mut found = call(
                s,
                &json!({"provider":"lookup"}),
                json!({"op":"autoconfig","email":email}),
            )?;
            if found["proton"] == true {
                found["bridge"] = bridge::detect(&bridge::Computer::this(false));
            }
            return Ok(found);
        }
        "detect-bridge" => {
            let mut found = bridge::detect(&bridge::Computer::this(false));
            found["then"] = b["then"].clone();
            return Ok(found);
        }
        "organizer-tools" => return organizer::action(s, account, b, now.timestamp()),
        "organizer-periodic" => return organizer::periodic(s, account, now.timestamp()),
        "calendar-source" => {
            let config = s.config(account)?;
            let action = val(&req, "/action");
            let graph = config["provider"] == "outlook";
            if action == "connect" && !graph {
                let _guard = AccountSync::claim(s, &format!("{account}/calendar"))?;
                caldav::refresh(s, account, b)?;
                s.save_dav_settings(account, b)?;
                let _ = caldav::vtodo::refresh(s, account, b);
            } else if crate::calendar::shared::is_shared(&id) {
                if req["confirmed"] != true {
                    return Err(crate::i18n::tr("Confirm the calendar change.").into());
                }
                return shared_calendars::change(s, account, &id, &action, &req["properties"]);
            } else {
                let list = s.calendars(account)?;
                let existing = list.iter().find(|c| c["id"] == id);
                if action != "create"
                    && existing.is_none_or(|c| {
                        c["canEdit"] != true
                            || (action == "remove" && c["isDefaultCalendar"] == true)
                    })
                {
                    return Err(crate::i18n::tr("This calendar cannot be changed.").into());
                }
                let props = &req["properties"];
                if req["confirmed"] != true
                    || !matches!(action.as_str(), "create" | "update" | "remove")
                    || (action != "remove"
                        && val(props, "/name").trim().is_empty()
                        && crate::calendar::color(&val(props, "/color"), "").is_none())
                {
                    return Err(crate::i18n::tr("Confirm the calendar change.").into());
                }
                if graph {
                    call(
                        s,
                        &config,
                        json!({"op":"calendar-source","id":id,"action":action,"properties":props}),
                    )?;
                } else {
                    let settings = s
                        .dav_settings(account)?
                        .ok_or(crate::i18n::tr("Connect CalDAV first."))?;
                    caldav::change(&settings, &id, &action, props)?;
                }
                tracing::info!(graph, "Calendar source changed");
                if refresh_organizer(s, account, "calendar").is_err() {
                    return Ok(
                        json!({"note":crate::i18n::tr("Calendar changed. Refresh to reload your calendars.")}),
                    );
                }
            }
            return Ok(json!({"note":crate::i18n::tr("Calendars refreshed.")}));
        }
        "calendar-range" => refresh_organizer_range(s, account, "calendar", Some(&req))?,
        "calendar-master" => return calendar_master(s, account, &id, &req["calendar"]),
        "series-remove" => return series::remove(s, account, b),
        "series-split" => return series::split(s, account, b),
        "import-contacts" | "export-csv" | "export-vcf" => {
            return crate::contacts::transfer(s, account, &op)
        }
        "people-directory" => {
            return crate::contacts::show_directory(s, account, &val(&req, "/query"))
        }
        "directory-members" => {
            let config = s.config(account)?;
            return call(
                s,
                &config,
                json!({"op":"directory-members","group":required(b, "/group")?}),
            );
        }
        "refresh-organizer" => refresh_organizer(s, account, &kind)?,
        "sync" => return sync(s, account, now),
        "save-step" => {
            let name = required(b, "/name")?;
            if name.trim().is_empty() {
                return Err(crate::i18n::tr("Name the quick step.").into());
            }
            s.validate_step(account, b)?;
            if s.quick_steps(account)?
                .iter()
                .any(|step| step["id"] != b["id"] && val(step, "/name").eq_ignore_ascii_case(&name))
            {
                return Err(crate::i18n::tr("A quick step with this name already exists.").into());
            }
            s.save_item(account, "QuickSteps", b.clone())?;
        }
        "remove-step" => s.remove(account, "QuickSteps", &id)?,
        "run-step" => {
            let recorded = match b["messages"].as_array() {
                Some(list) => {
                    let ids: Vec<String> = list
                        .iter()
                        .filter_map(|m| m.as_str().map(str::to_owned))
                        .collect();
                    let picked = crate::store::PickedIn::of(b);
                    let (count, recorded) =
                        s.run_step_on(account, &ids, Some(&picked), b, crate::store::undo_order())?;
                    return Ok(json!({"ok":true,"messages":count,"undoable":recorded,
                        "note":crate::i18n::tr_n("Changed {} message.", "Changed {} messages.", count as i64)}));
                }
                None => s.run_quick_step(account, &id, b)?,
            };
            return Ok(json!({"ok":true,"undoable":recorded}));
        }
        // Clean up folder: first what would go, then the picked ones to
        // Deleted Items, as one change Undo puts back.
        "cleanup-preview" => {
            let folder = required(b, "/folder")?;
            let items = s.redundant_messages(account, &folder)?;
            let note = if items.is_empty() {
                crate::i18n::tr(
                    "Nothing to clean up: every message here has text no later reply quotes.",
                )
                .to_owned()
            } else {
                crate::i18n::tr_n(
                    "{} message is quoted whole in a later reply. It goes to Deleted Items, not away.",
                    "{} messages are quoted whole in later replies. They go to Deleted Items, not away.",
                    items.len() as i64,
                )
            };
            return Ok(json!({"ok":true,"folder":folder,"items":items,"note":note}));
        }
        "cleanup-folder" => {
            let ids: Vec<String> = b["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let count = s.clean_up(account, &required(b, "/folder")?, &ids)?;
            return Ok(
                json!({"ok":true,"undoable":count > 0,"note":crate::i18n::tr_n(
                    "Moved {} redundant message to Deleted Items.",
                    "Moved {} redundant messages to Deleted Items.",
                    count as i64,
                )}),
            );
        }
        "sweep" => {
            let count = s.sweep(account, b, now.timestamp_micros())?;
            let action = b["action"].as_str().unwrap_or("move");
            let note = match action {
                "delete" => crate::i18n::tr_n(
                    "Sweep deleted {} message.",
                    "Sweep deleted {} messages.",
                    count as i64,
                ),
                "archive" => crate::i18n::tr_n(
                    "Sweep archived {} message.",
                    "Sweep archived {} messages.",
                    count as i64,
                ),
                _ => crate::i18n::tr_n(
                    "Sweep moved {} message.",
                    "Sweep moved {} messages.",
                    count as i64,
                ),
            };
            return Ok(json!({
                "ok": true,
                "undoable": count > 0 || b["always"] == true,
                "count": count,
                "note": note,
            }));
        }
        "sweep-preview" => {
            let mut out = s.preview_sweep(account, b, now.timestamp_micros())?;
            if req["revision"].is_u64() {
                out["revision"] = req["revision"].clone();
            }
            return Ok(out);
        }
        "sweep-tab" => {
            let tab = val(b, "/tab");
            s.set_sweep_tab(account, &tab)?;
            return Ok(json!({"ok": true}));
        }
        "sweep-server" => return sweep_on_server(s, account, &req, now),
        "undo-server-rule" => return undo_server_rule(s, account, &req["change"]),
        "local-rule-preview" => {
            let folder_ov = req["folder"].as_str().filter(|s| !s.is_empty());
            let sub_ov = req["includeSubfolders"].as_bool();
            let read_filter = req["readFilter"].as_str().filter(|s| !s.is_empty());
            let rule_val = if let Some(rid) = req["ruleId"].as_str().filter(|s| !s.is_empty()) {
                s.record(account, "Rules", rid)?
            } else {
                b.clone()
            };
            if crate::rules::has_malformed_folder_spec(&rule_val) {
                return Err(crate::i18n::tr(
                    "This rule has an invalid folder setting. Edit it to choose a valid folder first.",
                )
                .into());
            }
            let mut out = s.preview_local_rule_details(
                account,
                &rule_val,
                folder_ov,
                sub_ov,
                read_filter,
                now.timestamp_micros(),
            )?;
            out["effects"] = json!(rule_val["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(crate::rules::format_action_summary)
                .collect::<Vec<_>>()
                .join(" · "));
            if req["revision"].is_u64() {
                out["revision"] = req["revision"].clone();
            }
            return Ok(out);
        }
        "run-rule-now" => return run_one_rule(s, account, b, now),
        "reorder-rule" => {
            let delta = req["delta"].as_i64().unwrap_or(0) as isize;
            let changed = s.reorder_rule(account, &id, delta)?;
            return Ok(json!({"ok": true, "changed": changed}));
        }
        "ignore-conversation" => {
            let count = s.ignore_conversation(
                account,
                &required(b, "/folder")?,
                &id,
                &required(b, "/trash")?,
            )?;
            return Ok(json!({"ok":true,"undoable":true,"note":crate::i18n::tr_n(
                "Moved {} message. Manage future replies in Rules.",
                "Moved {} messages. Manage future replies in Rules.",
                count as i64,
            )}));
        }
        "ribbon-delete" => {
            if b["empty"] == false && b["purge"] == true && b["trash"].is_string() {
                // Stage the purge atomically with the move. The durable effect
                // waits for the new remote identity and rechecks Trash membership.
                let trash = required(b, "/trash")?;
                if crate::timed::folder(&s.config(account)?, "role", "trash").as_deref()
                    != Some(trash.as_str())
                {
                    return Err(crate::i18n::tr("Folder is no longer available.").into());
                }
                s.mail_action(
                    account,
                    &required(&req, "/id")?,
                    json!({
                        "type":"move", "value":trash, "purgeAfterMove":true,
                        "originalFolder":required(b, "/folder")?
                    }),
                )?;
                return Ok(json!({"ok":true}));
            }
            // The prompt explicitly covers the current cached folder. Do
            // not pull in additional mail or change the confirmed operation.
            let snapshot = s.folder_snapshot(account)?;
            let mut check = json!({"folder":format!("provider:{}", required(b,"/folder")?),
                "incarnation":snapshot["incarnation"],"revision":snapshot["revision"],"offline":true,
                "expectedMode":if b["purge"] == true {"purge"} else {"move"}});
            if b["empty"] != true {
                check["onlyMessage"] = json!(required(&req, "/id")?);
            }
            let mut event = s.start_folder(account, &check, false, || true)?;
            if event["phase"] == "confirm" {
                event = s.folder_command(account, &event, "folder-confirm")?;
                while event["more"] == true {
                    event = s.folder_command(account, &event, "folder-step")?;
                }
                if event["phase"] == "queued" {
                    flush_tracking(s, account, now.timestamp(), &mut event)?;
                    event = s.latest_folder(&event)?;
                }
            }
            return Ok(json!({"ok":true,"note":crate::i18n::tr_fmt(
                "Folder action {}. {} processed, {} skipped.",
                &[&val(&event,"/phase"), &event["committed"], &event["skipped"]],
            )}));
        }
        "proton-purge" => {
            let config = s.config(account)?;
            if config["provider"] != "proton-native" {
                return Err(crate::i18n::tr("Not a native Proton mailbox.").into());
            }
            let folder = required(b, "/folder")?;
            let remote = if b["empty"] == true {
                None
            } else {
                Some(required(
                    &s.record(account, "Mail", &required(&req, "/id")?)?,
                    "/remote",
                )?)
            };
            call(
                s,
                &config,
                json!({"op":"purge","remote":remote,"folder":folder}),
            )?;
            return sync(s, account, now);
        }
        "exchange" => {
            let config = s.config(account)?;
            if config["provider"] != "outlook" || b["account"] != account {
                return Err(crate::i18n::tr("Select a Microsoft resource.").into());
            }
            let mut body = b.clone();
            if matches!(b["action"].as_str(), Some("message" | "votes" | "recall")) {
                let message = s.record(account, "Mail", &required(b, "/id")?)?;
                body["remote"] = json!(required(&message, "/remote")?);
                body["messageId"] = message["internetMessageId"].clone();
            }
            match val(b, "/action").as_str() {
                "mount" => return shared_mailboxes::open(s, account, &config, b),
                "unmount" => return shared_mailboxes::close(s, account, b),
                "mountCalendar" => return shared_calendars::open(s, account, &config, b),
                _ => {}
            }
            return call(s, &config, json!({"op":"exchange","body":body}));
        }
        "resolve-conflict" => return organizer_queue::resolve(s, account, b),
        "message-details" => {
            let mut message = s.record(account, "Mail", &id)?;
            let config = s.config(account)?;
            if val(&message, "/remote").trim().is_empty() || config["provider"] == "sample" {
                return reconstructed_details(&message, &config);
            }
            let remote = required(&message, "/remote")?;
            let response = call(s, &config, json!({"op":"message-headers", "remote":remote}))?;
            let headers = response["headers"]
                .as_str()
                .ok_or(crate::i18n::tr("Missing message headers."))?;
            if response["size"].is_u64() {
                message["size"] = response["size"].clone();
            }
            if headers.trim().is_empty() {
                return reconstructed_details(&message, &config);
            }
            if config["provider"] == "proton-native"
                && (message["policyEvidenceVersion"].as_u64()
                    != Some(crate::pictures::POLICY_EVIDENCE_VERSION)
                    || message["loopHeaders"].as_u64() != Some(crate::rules::LOOP_HEADERS_VERSION))
            {
                message =
                    policy_headers_locked(s, account, &id, None, Some((&remote, headers)), true)?;
            }
            return crate::message_view::details_with_host(
                headers.as_bytes(),
                &message,
                &config,
                s.trusted_auth_host(account)?.as_deref(),
            );
        }
        "download-attachments" => return download_attachments(s, account, &id),
        "open-attachment" | "save-attachment" => {
            if !matches!(kind.as_str(), "Mail" | "drafts") {
                return Err(crate::i18n::tr("Only messages have attachments.").into());
            }
            let record = s.record(account, &kind, &id)?;
            // By id: the file the reading pane listed, never whatever is in its place now.
            let file_id =
                required(&req, "/file").map_err(|_| crate::i18n::tr("Select an attachment."))?;
            let file = crate::attachments::find(&record["attachments"], &file_id).ok_or(
                if record["attachments"].is_array() {
                    crate::i18n::tr(
                        "This attachment is no longer in the message. Select the message again.",
                    )
                } else {
                    crate::i18n::tr(
                        "This attachment isn't on this computer. Download the attachments first.",
                    )
                },
            )?;
            if op == "open-attachment" {
                let path = crate::attachments::open(file, &s.root, account)?;
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let safe_name = crate::bidi::isolate_auto(&crate::bidi::strip_bidi_controls(&name));
                return Ok(json!({"message": crate::i18n::tr1("Opened {}.", &safe_name)}));
            }
            let path = std::path::PathBuf::from(required(&req, "/path")?);
            let (name, bytes) = crate::attachments::decode(file)?;
            if let Some(why) = crate::attachments::unsafe_to_save(&name) {
                return Err(why.into());
            }
            let marked = crate::attachments::write(&path, &bytes)?;
            let shown_path = crate::bidi::isolate_ltr(&path.display().to_string());
            let mut saved = crate::i18n::tr1("Saved {}.", &shown_path);
            if !marked {
                saved = format!("{saved} {}", crate::attachments::unmarked_note());
            }
            return Ok(json!({"message": saved}));
        }
        "due" => {
            // Another pass that runs what is listed sends what is due after it.
            let Ok(_draining) = AccountSync::claim(s, &format!("pending/{account}")) else {
                return Ok(json!({}));
            };
            // Not under the claim below, which a slow folder change must not hold.
            let _ = drain_pending_actions(s, account, clock, false);
            let Some(_guard) = TimedClaim::try_enter(s, account) else {
                return Ok(json!({}));
            };
            // A cancellation that a worker kept waiting, or that was listed meanwhile, comes
            // before the message it cancels, which can be due. Unless none is left for sure,
            // nothing is sent.
            if !matches!(
                drain_pending_actions(s, account, clock, true),
                Ok((_, false))
            ) {
                return Ok(json!({}));
            }
            return crate::reminders::Clock::mail_due_with_clock(s, account, clock);
        }
        "snooze" | "wake" => {
            let config = s.config(account)?;
            let inbox = crate::timed::folder(&config, "role", "inbox")
                .ok_or(crate::i18n::tr("No Inbox for this account."))?;
            let action = if op == "snooze" {
                crate::timed::future(&req["at"], now)?;
                if config["provider"] == "sample"
                    && crate::timed::folder(&config, "name", "Snoozed").is_none()
                {
                    s.change_folders(account, None, Some("Snoozed"))?;
                }
                let target = crate::timed::folder(&s.config(account)?, "name", "Snoozed")
                    .unwrap_or_else(|| "@snoozed".into());
                json!({"type":"snooze","value":target,"at":req["at"],"inbox":inbox})
            } else {
                json!({"type":"wake","at":req["at"],"inbox":inbox,"now":now.timestamp_micros()})
            };
            if b["messages"].is_array() {
                let mut body = b.clone();
                body["action"] = action;
                let target_op = if b["selection"] == true || val(b, "/conversation").is_empty() {
                    "selection"
                } else {
                    "conversation"
                };
                return run_at(s, account, json!({"op":target_op,"body":body}), now);
            }
            s.mail_action(account, &id, action)?;
        }
        "flush-moves" => {
            // The user just asked for this move: skip any offline backoff.
            s.mail_retries.reset(account, "");
            flush_moves(s, account)?
        }
        "schedule-change" => {
            // Only the provider worker waits. Re-read the revision and time
            // after a concurrent timer pass has had a chance to finish.
            let started = std::time::Instant::now();
            let busy = crate::i18n::tr(
                "Scheduled mail is still being processed. Try the change again shortly.",
            );
            let _guard = TimedClaim::wait(s, account, busy)?;
            let mut draft = s.record(account, "drafts", &id)?;
            let now = now + started.elapsed();
            if !draft["sendAt"].is_number() || draft["revision"] != req["revision"] {
                return Err(crate::i18n::tr(crate::store::STALE_DRAFT).into());
            }
            if req["at"].is_number() {
                crate::timed::future(&req["at"], now)?;
            }
            let mut missing = false;
            if let Some(remote) = draft["serverSchedule"].as_str().map(str::to_owned) {
                let at = draft["sendAt"]
                    .as_i64()
                    .ok_or(crate::i18n::tr("Invalid scheduled time"))?;
                let remaining = at.saturating_sub(now.timestamp());
                if remaining <= 60 {
                    return Err(crate::timed::TOO_CLOSE.into());
                }
                let deadline = Utc::now().timestamp().saturating_add(remaining - 60);
                draft["cancelling"] = json!(true);
                draft = s.store_item(account, "drafts", draft, false)?;
                let result = call(
                    s,
                    &s.config(account)?,
                    json!({"op":"cancel-schedule","remote":remote,"deadline":deadline}),
                )?;
                match result["state"].as_str() {
                    Some("sent") => {
                        s.expire_schedule(account, &id, &draft["revision"])?;
                        return Ok(json!({"sent":true}));
                    }
                    Some("missing") => {
                        missing = true;
                    }
                    Some("cancelled") => (),
                    _ => {
                        return Err(crate::i18n::tr(
                            "Could not verify cancellation. Check Outlook.",
                        )
                        .into())
                    }
                }
            }
            crate::timed::clear_schedule(&mut draft);
            if missing {
                draft["deliveryNote"] =
                    json!("Outlook schedule missing. Check Sent before resending.");
            }
            s.mail_retries.reset(account, &id);
            if req["cancel"] == true || s.config(account)?["provider"] == "outlook" {
                draft = s.store_item(account, "drafts", draft, false)?;
            }
            if missing {
                return Ok(
                    json!({"cancelled":true,"notice":draft["deliveryNote"],"id":id,"revision":draft["revision"]}),
                );
            }
            if req["cancel"] == true {
                return Ok(
                    json!({"cancelled":true,"edit":req["edit"],"id":id,"revision":draft["revision"]}),
                );
            }
            if req["at"].is_number() {
                draft["sendAt"] = req["at"].clone();
            }
            return run_with_clock(
                s,
                account,
                json!({"op":"send","body":draft,"replacement":true}),
                clock,
            );
        }
        "copy-message" => {
            let (ids, picked) = match b["messages"].as_array() {
                Some(list) => (
                    list.iter()
                        .filter_map(|m| m.as_str().map(str::to_owned))
                        .collect(),
                    Some(crate::store::PickedIn::of(b)),
                ),
                None => (vec![id.clone()], None),
            };
            return copy::copy_messages(
                s,
                account,
                &ids,
                picked.as_ref(),
                &required(b, "/value")?,
                now,
            );
        }
        "report-phishing" => {
            let config = s.config(account)?;
            if config["provider"] != "outlook" {
                return Err(crate::i18n::tr(
                    "This provider does not support Microsoft phishing reports.",
                )
                .into());
            }
            let mail = s.record(account, "Mail", &id)?;
            let result = call(
                s,
                &config,
                json!({"op":"report-phishing","message":required(&mail, "/remote")?}),
            )?;
            if result["reported"] != true {
                return Err(crate::i18n::tr("Microsoft did not confirm the report.").into());
            }
            return Ok(result);
        }
        "undo-mail" => {
            // The last change was a folder's: its own folder job puts it back.
            if let Some(inverse) = s.take_folder_undo(account) {
                let mut body = inverse["body"].clone();
                body["undoing"] = json!(true);
                let mut out = folder_change(s, account, &val(&inverse, "/op"), &body)?;
                out["folderUndone"] = json!(true);
                if !out["note"].is_string() {
                    out["note"] = json!(crate::i18n::tr("Folder change undone."));
                }
                return Ok(out);
            }
            let (messages, server) = s.undo_mail_and_server(account)?;
            return Ok(json!({"ok":true, "messages":messages, "serverUndo":server}));
        }
        "mail" => {
            // Use the same transactional provider queue, without replacing the
            // last user-initiated action in Undo.
            if req["automatic"] == true && b["type"] == "mark read" {
                let _span = tracing::debug_span!("mail.auto_read").entered();
                s.mail_action(account, &id, json!({"type":"mark read"}))?;
                return Ok(json!({"ok":true}));
            }
            let recorded = s.user_mail_action(account, &id, b)?;
            if val(b, "/type") == "categorize" && account != crate::calendar::LOCAL {
                let name = crate::categories::clean_name(&val(b, "/value"))?;
                if s.config(account)
                    .ok()
                    .is_some_and(|c| c["provider"] == "imap")
                    && crate::provider::mime::category_flag_checked(&name).is_none()
                {
                    return Ok(json!({
                        "ok":true,
                        "note": crate::i18n::tr("Saved locally only: category name is too long to sync as an IMAP keyword.")
                    }));
                }
            }
            let mut result = json!({"ok":true,"undoable":recorded});
            if recorded && b["type"] == "move" {
                result["movedTo"] = b["value"].clone();
            }
            return Ok(result);
        }
        "classification-override" => {
            let address = required(b, "/address")?;
            let name = val(b, "/name");
            let tab = crate::focused::normalize(&val(b, "/classifyAs"))
                .ok_or(crate::i18n::tr("Unknown inbox tab."))?;
            let config = s.config(account)?;
            let is_outlook = config["provider"] == "outlook";
            s.begin_override_change(account);
            let mut remote_id = String::new();
            if is_outlook {
                let ans = call(
                    s,
                    &config,
                    json!({"op":"classification-override","address":address,"name":name,"classifyAs":tab}),
                )?;
                remote_id = val(&ans, "/override/id");
            }
            let raw_sender = crate::junk::RawSender::new(&address);
            s.set_sender_override_raw(
                account,
                raw_sender,
                &name,
                tab,
                (!remote_id.is_empty()).then_some(remote_id.as_str()),
            )?;
            let inbox = {
                let explicit = val(b, "/folder");
                if !explicit.is_empty() {
                    explicit
                } else {
                    config["folders"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|f| val(f, "/role") == "inbox")
                        .map(|f| val(f, "/id"))
                        .unwrap_or_else(|| "Inbox".into())
                }
            };
            let moved =
                s.reclassify_sender_in_inbox_raw(account, &inbox, raw_sender, tab, is_outlook)?;
            return Ok(json!({"ok":true,"address":address,"classifyAs":tab,"moved":moved}));
        }
        "print-message" => {
            if !matches!(kind.as_str(), "Mail" | "drafts") {
                return Err(crate::i18n::tr("Only messages can be printed here.").into());
            }
            let mut record = s.record(account, &kind, &id)?;
            crate::provider::rights::check(&record, crate::provider::rights::Act::Print)?;
            proton_body_locked(s, account, &mut record, None)?;
            let html = crate::print::render_message(&record, kind == "drafts");
            let path = crate::print::write_document(&s.root, account, &html)?;
            let note = crate::print::launch(&path)?;
            return Ok(json!({"message":note,"path":path.to_string_lossy()}));
        }
        "print-conversation" => {
            let ids = req["messages"]
                .as_array()
                .or_else(|| b["messages"].as_array())
                .ok_or(crate::i18n::tr("Missing the conversation's messages."))?;
            if ids.len() > crate::print::MAX_CONVERSATION_MESSAGES {
                return Err(crate::i18n::tr(
                    "Conversation too large to print. Select at most 500 messages.",
                )
                .into());
            }
            let mut seen = HashSet::new();
            let mut members = Vec::new();
            for item in ids {
                let mid = item
                    .as_str()
                    .ok_or(crate::i18n::tr("Invalid conversation message ID."))?;
                if seen.insert(mid) {
                    members.push(mid);
                }
            }
            let count = members.len();
            let html = crate::print::render_conversation_in(
                &chrono::Local,
                members.into_iter().map(|mid| {
                    let mut m = s.record(account, "Mail", mid)?;
                    crate::provider::rights::check(&m, crate::provider::rights::Act::Print)?;
                    proton_body_locked(s, account, &mut m, None)?;
                    Ok(m)
                }),
                crate::print::MAX_CONVERSATION_BYTES,
            )?;
            let path = crate::print::write_document(&s.root, account, &html)?;
            let note = crate::print::launch(&path)?;
            return Ok(json!({"message":note,"path":path.to_string_lossy(),"count":count}));
        }
        "export-markdown" => {
            let markdown = if let Some(ids) = req["messages"]
                .as_array()
                .or_else(|| b["messages"].as_array())
            {
                if ids.len() > crate::print::MAX_CONVERSATION_MESSAGES {
                    return Err(crate::i18n::tr("Conversation too large to export.").into());
                }
                let mut seen = HashSet::new();
                let mut records = Vec::new();
                for item in ids {
                    let mid = item
                        .as_str()
                        .ok_or(crate::i18n::tr("Invalid conversation message ID."))?;
                    if seen.insert(mid) {
                        let mut m = s.record(account, "Mail", mid)?;
                        crate::provider::rights::check(&m, crate::provider::rights::Act::Export)?;
                        proton_body_locked(s, account, &mut m, None)?;
                        records.push(m);
                    }
                }
                crate::mail_files::export_thread_markdown(&records)?
            } else {
                let mut record = s.record(account, &kind, &id)?;
                crate::provider::rights::check(&record, crate::provider::rights::Act::Export)?;
                proton_body_locked(s, account, &mut record, None)?;
                let raw = if let Some(src) = record["importedSource"].as_str() {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD.decode(src)?
                } else {
                    crate::message_view::local(&record, true)?
                };
                crate::mail_files::export_markdown(&raw)?
            };
            let dest = if let Some(p) = b["path"].as_str().filter(|p| !p.is_empty()) {
                std::path::PathBuf::from(p)
            } else {
                let Some(p) = rfd::FileDialog::new()
                    .set_file_name("message.md")
                    .add_filter("Markdown", &["md"])
                    .save_file()
                else {
                    return Ok(json!({}));
                };
                p
            };
            crate::message_view::atomic_save(
                &dest,
                &crate::message_view::Cancellation::default(),
                |file| {
                    use std::io::Write as _;
                    file.write_all(markdown.as_bytes())?;
                    Ok(())
                },
            )?;
            return Ok(json!({"note": crate::i18n::tr("Exported as Markdown.")}));
        }
        "print-calendar" => {
            let day = NaiveDate::parse_from_str(&required(b, "/day")?, "%Y-%m-%d")?;
            let week = b["week"] == true;
            let (start, end) = if week {
                let monday = crate::print::week_start(day);
                (monday, monday + chrono::Duration::days(7))
            } else {
                (day, day + chrono::Duration::days(1))
            };
            let range = s.calendar_range(account, start, end, day, "", &|| false)?;
            let mut seen = HashSet::new();
            let mut events: Vec<crate::calendar::Event> = vec![];
            for d in range.days {
                for e in d.events {
                    if seen.insert((e.id.clone(), e.start, e.end, e.subject.clone())) {
                        events.push(e);
                    }
                }
            }
            let label = if account == crate::calendar::LOCAL {
                "On this computer".to_owned()
            } else {
                s.config(account)
                    .map(|c| val(&c, "/email"))
                    .unwrap_or_default()
            };
            let html = crate::print::render_calendar(day, week, &label, &events);
            let path = crate::print::write_document(&s.root, account, &html)?;
            let note = crate::print::launch(&path)?;
            return Ok(json!({"ok":true,"status":note,"path":path.to_string_lossy()}));
        }
        // One change to the messages of picked rows (single-folder or across
        // physical folders in All folders search / virtual views).
        "selection" => {
            let ids: Vec<String> = b["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m.as_str().map(str::to_owned))
                .collect();
            let picked = crate::store::PickedIn::of(b);
            let (covered, recorded) = s.selection_action(
                account,
                &picked.folder,
                picked.folders.as_ref(),
                &ids,
                &b["action"],
            )?;
            let mut result = json!({"messages":covered, "undoable":recorded,
                "note":crate::i18n::tr_n("Changed {} message.", "Changed {} messages.", covered as i64)});
            if recorded && b["action"]["type"] == "move" {
                result["movedTo"] = b["action"]["value"].clone();
            }
            return Ok(result);
        }
        "conversation" => {
            let ids: Vec<String> = b["messages"]
                .as_array()
                .ok_or(crate::i18n::tr("Missing the conversation's messages"))?
                .iter()
                .filter_map(|m| m.as_str().map(str::to_owned))
                .collect();
            let (covered, recorded) = s.conversation_action(
                account,
                &required(b, "/folder")?,
                &required(b, "/conversation")?,
                &ids,
                &b["action"],
            )?;
            let mut result = json!({"messages":covered, "undoable":recorded});
            if recorded && b["action"]["type"] == "move" {
                result["movedTo"] = b["action"]["value"].clone();
            }
            return Ok(result);
        }
        "run" => {
            let folder = required(b, "/folder")?;
            let confirm_sends = b["confirmSends"] == true;
            let skip_sends = b["skipSends"] == true;
            let resend = b["resend"] == true;
            if !confirm_sends && !skip_sends {
                let preview = s.count_rule_sends_detail(account, &folder)?;
                if preview.new_sends > 0 || preview.already_sent > 0 {
                    return Ok(json!({
                        "needsConfirm": true,
                        "folder": folder,
                        "sendCount": preview.new_sends,
                        "alreadySent": preview.already_sent,
                        "matched": 0,
                        "sent": 0,
                    }));
                }
            }
            let ids = if confirm_sends && !skip_sends {
                s.folder_message_ids(account, &folder)?
            } else {
                vec![]
            };
            let matched = s.run_rules(account, &folder)?;
            let report = if confirm_sends && !skip_sends {
                send_for_rules(
                    s,
                    account,
                    &ids,
                    SendFor::Folder(Some(&folder)),
                    now,
                    true,
                    resend,
                )?
            } else {
                RuleSendReport::default()
            };
            return Ok(json!({
                "matched": matched.max(report.matched),
                "sent": report.sent,
                "queued": report.queued,
                "paused": report.paused,
                "skipped": report.skipped,
                "retrying": report.retrying,
            }));
        }
        "folder" if !val(b, "/parent").is_empty() => {
            return folder_change(s, account, &op, b);
        }
        "folder" => {
            let _sync_guard = claim_folder_sync(s, account)?;
            s.resume_folder_relocation(account)?;
            let name = required(b, "/name")?;
            let config = s.config(account)?;
            let provider = val(&config, "/provider");
            if config["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|f| val(f, "/name").eq_ignore_ascii_case(&name))
            {
                return Err(crate::i18n::tr("Folder already exists.").into());
            }
            let created_id = if provider == "sample" {
                s.change_folders(account, None, Some(&name))?;
                Some(name.clone())
            } else {
                let result = call(s, &config, json!({"op":"folder","name":name}))?;
                s.change_folders(account, Some(&result["folders"]), None)?;
                (result["created"] == true)
                    .then(|| val(&result, "/createdId"))
                    .filter(|cid| !cid.is_empty())
            };
            if b["undo"].is_object() {
                let before: Vec<String> = config["folders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|f| val(f, "/id"))
                    .collect();
                let after: std::collections::HashSet<String> = s.config(account)?["folders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|f| val(f, "/id"))
                    .collect();
                if let Some(mut inverse) = folder_inverse(
                    &provider,
                    "folder",
                    b,
                    &before,
                    &after,
                    &Default::default(),
                    created_id.as_deref(),
                ) {
                    stamp_folder_undo_identity(s, account, &mut inverse)?;
                    s.record_folder_undo(account, inverse);
                    return Ok(json!({"ok":true,"undoable":true}));
                }
            }
        }
        "folder-rename" | "folder-delete" | "folder-move" | "folder-copy" => {
            return folder_change(s, account, &op, b);
        }
        "mark-folder-read" => return mark_folders_read(s, account, b, now),
        // Outlook's folder Properties: how many items the folder holds,
        // how many are unread and, when the messages say, their size.
        "folder-properties" => {
            let folder = required(b, "/folder")?;
            let config = s.config(account)?;
            let meta = config["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|f| f["id"] == folder.as_str());
            let is_view = folder.starts_with('@')
                || meta.is_some_and(|f| {
                    let role = val(f, "/role");
                    matches!(role.as_str(), "all" | "starred" | "search")
                        || (f["virtual"] == true && role != "label")
                });
            if is_view {
                return Err(crate::i18n::tr("This is a view, not a folder of its own.").into());
            }
            let name = meta
                .map(|f| {
                    crate::i18n::format_folder_name(&folder, &val(f, "/name"), &val(f, "/role"))
                })
                .unwrap_or_else(|| crate::i18n::format_folder_name(&folder, &folder, ""));
            // The counts the store keeps: no message is opened.
            let (total, unread) = s.folder_totals(account, &folder)?;
            let note = crate::i18n::tr_fmt(
                "{}: {} items, {} unread.",
                &[&crate::bidi::safe_identity(&name), &total, &unread],
            );
            return Ok(json!({"ok":true,"note":note,"total":total,"unread":unread}));
        }
        "recover-list" | "recover-deleted" => {
            let config = s.config(account)?;
            if config["provider"] != "outlook" {
                return Err(
                    crate::i18n::tr("Recovering deleted items needs a Microsoft account.").into(),
                );
            }
            if op == "recover-list" {
                let listed = call(s, &config, json!({"op":"recover-list"}))?;
                let count = listed["items"].as_array().map_or(0, Vec::len);
                let note = match count {
                    0 => crate::i18n::tr("Nothing to recover: no items were deleted from Deleted Items recently.").to_owned(),
                    n if n > crate::workspace::folders::RECOVER_SHOWN => crate::i18n::tr_fmt(
                        "The newest {} of {} recoverable items. Pick the ones to put back in Deleted Items.",
                        &[&crate::workspace::folders::RECOVER_SHOWN, &n],
                    ),
                    n => crate::i18n::tr_n(
                        "{} item can be recovered. Pick it to put it back in Deleted Items.",
                        "{} items can be recovered. Pick the ones to put back in Deleted Items.",
                        n as i64,
                    ),
                };
                return Ok(json!({"ok":true,"items":listed["items"],"note":note}));
            }
            let ids = b["ids"].as_array().cloned().unwrap_or_default();
            if ids.is_empty() {
                return Err(crate::i18n::tr("Pick at least one item to restore.").into());
            }
            let result = call(s, &config, json!({"op":"recover-deleted","ids":ids}))?;
            let count = result["recovered"].as_i64().unwrap_or(0);
            let recovered_ids = result["recoveredIds"].clone();
            let failed = result["failed"].as_array().cloned().unwrap_or_default();
            let failed_ids = result["failedIds"].clone();
            let retryable: Vec<Value> = failed
                .iter()
                .filter(|item| item["missing"] != true)
                .cloned()
                .collect();
            if count > 0 {
                let _ = sync(s, account, now);
            }
            if !failed.is_empty() {
                let note = if count > 0 && !retryable.is_empty() {
                    let total = count + failed.len() as i64;
                    crate::i18n::tr_fmt(
                        "Recovered {} of {} items to Deleted Items. {} could not be recovered; retry the remaining items.",
                        &[&count, &total, &(failed.len() as i64)],
                    )
                } else if count > 0 {
                    let total = count + failed.len() as i64;
                    crate::i18n::tr_fmt(
                        "Recovered {} of {} items to Deleted Items. {} could not be recovered.",
                        &[&count, &total, &(failed.len() as i64)],
                    )
                } else if !retryable.is_empty() {
                    crate::i18n::tr_n(
                        "Could not recover {} item. Try restoring it again.",
                        "Could not recover {} items. Try restoring them again.",
                        failed.len() as i64,
                    )
                } else {
                    crate::i18n::tr_n(
                        "Could not recover {} item.",
                        "Could not recover {} items.",
                        failed.len() as i64,
                    )
                };
                return Ok(json!({
                    "ok": count > 0,
                    "partial": count > 0,
                    "recovered": count,
                    "recoveredIds": recovered_ids,
                    "failed": failed,
                    "failedIds": failed_ids,
                    "items": retryable,
                    "note": note,
                }));
            }
            return Ok(json!({
                "ok": true,
                "recovered": count,
                "recoveredIds": recovered_ids,
                "failed": [],
                "failedIds": [],
                "note": crate::i18n::tr_n(
                    "Recovered {} item to Deleted Items.",
                    "Recovered {} items to Deleted Items.",
                    count,
                ),
            }));
        }
        "rule" => {
            if crate::rules::has_malformed_folder_spec(b)
                && (b["enabled"] != false || req["runNow"] == true)
            {
                return Err(crate::i18n::tr(
                    "This rule has an invalid folder setting. Edit it to choose a valid folder first.",
                )
                .into());
            }
            if req["runNow"] == true {
                // Found out now, not once the rule is saved and the run fails.
                s.check_destination(account, b)?;
            }
            required(b, "/name")?;
            let conditions = b["conditions"]
                .as_array()
                .ok_or(crate::i18n::tr("Missing condition"))?;
            // A rule that can't run as written can still be turned off.
            if b["enabled"] != false {
                if crate::rules::aims_at_deleted(
                    &s.config(account)?,
                    &crate::rules::migrate_sweep_rule(b),
                ) {
                    return Err(crate::i18n::tr(crate::rules::IN_DELETED).into());
                }
                for c in conditions {
                    required(c, "/value")?;
                }
                for c in conditions
                    .iter()
                    .chain(b["exceptions"].as_array().into_iter().flatten())
                {
                    if c["op"] == "regex" {
                        crate::rules::validate_regex(c["value"].as_str().unwrap_or(""))?;
                    }
                }
            }
            // Validate send actions, stamp activeSince, and keep version history + link.
            // A change to what the rule matches or does keeps the rule as
            // it was as a version. The versions and the link are the stored
            // rule's own: a form opened before they changed can't take them
            // back.
            // The stored rule is held from the read to the write, so
            // what a listing or another save wrote meanwhile is kept.
            let mut rule = crate::rules::migrate_sweep_rule(b);
            validate_and_prepare_rule(s, account, &mut rule, now)?;
            let at = now.timestamp();
            let saved_id = match rule["id"].as_str().map(str::to_owned) {
                Some(id) => {
                    let changed = s.change_rule(account, &id, |old| {
                        let mut new = rule.clone();
                        if old["order"].is_u64() && !new["order"].is_u64() {
                            new["order"] = old["order"].clone();
                        }
                        if old["source"].is_object() {
                            new["source"] = old["source"].clone();
                        }
                        crate::server_rules::linked::record(old, &mut new, "edit", at);
                        *old = new;
                        Ok(true)
                    })?;
                    if changed.is_some() {
                        id
                    } else {
                        if !rule["order"].is_u64() {
                            let existing = s.rules(account)?;
                            let next = existing
                                .iter()
                                .filter_map(|r| r["order"].as_u64())
                                .max()
                                .unwrap_or(existing.len() as u64)
                                + 1;
                            rule["order"] = json!(next);
                        }
                        crate::server_rules::linked::made(&mut rule, "new", at);
                        save_rule_with_versions(s, account, rule.clone())?
                    }
                }
                None => {
                    if !rule["order"].is_u64() {
                        let existing = s.rules(account)?;
                        let next = existing
                            .iter()
                            .filter_map(|r| r["order"].as_u64())
                            .max()
                            .unwrap_or(existing.len() as u64)
                            + 1;
                        rule["order"] = json!(next);
                    }
                    crate::server_rules::linked::made(&mut rule, "new", at);
                    save_rule_with_versions(s, account, rule.clone())?
                }
            };
            if req["runNow"] == true {
                let mut done =
                    run_one_rule(s, account, &json!({"ruleId": saved_id, "saved": true}), now)?;
                done["ok"] = json!(true);
                return Ok(done);
            }
        }
        "resume-rule" => {
            s.resume_rule(account, &id, now.timestamp())?;
        }
        "template" => {
            let tmpl = validate_template(b)?;
            let tid = s.save_item(account, "Templates", tmpl)?;
            return Ok(json!({"id": tid}));
        }
        "remove-template" => s.remove(account, "Templates", &id)?,
        "remove-rule" => remove_rule(s, account, &id)?,
        // Several Bareed rules changed together: each on its own, so one
        // that fails leaves the others changed, and is reported.
        "rules-batch" => {
            let on = req["enabled"] == true;
            let action = val(&req, "/action");
            let mut done = 0;
            let mut failed = vec![];
            for id in req["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let changed = (|| -> Result<()> {
                    match action.as_str() {
                        "toggle" => change_stored_rule(s, account, id, |rule| {
                            if on && crate::rules::has_malformed_folder_spec(rule) {
                                return Err(crate::i18n::tr(
                                    "This rule has an invalid folder setting. Edit it to choose a valid folder first.",
                                )
                                .into());
                            }
                            rule["enabled"] = json!(on);
                            clear_rule_pause(rule);
                            if on {
                                rule["activeSince"] = json!(now.timestamp());
                            }
                            Ok(true)
                        })?,
                        "delete" => remove_rule(s, account, id)?,
                        "duplicate" => {
                            let mut rule = s.record(account, "Rules", id)?;
                            if crate::rules::has_malformed_folder_spec(&rule) {
                                return Err(crate::i18n::tr(
                                    "This rule has an invalid folder setting. Edit it to choose a valid folder first.",
                                )
                                .into());
                            }
                            if let Some(o) = rule.as_object_mut() {
                                o.remove("id");
                            }
                            clear_rule_pause(&mut rule);
                            rule["activeSince"] = json!(now.timestamp());
                            // A duplicate of a copy is a rule of its own:
                            // one server rule has one linked copy.
                            crate::server_rules::linked::unlink(&mut rule);
                            crate::server_rules::linked::made(&mut rule, "new", now.timestamp());
                            rule["name"] = json!(format!(
                                "{} ({})",
                                val(&rule, "/name"),
                                crate::i18n::tr("Copy")
                            ));
                            s.save_item(account, "Rules", rule)?;
                        }
                        _ => return Err(crate::i18n::tr("Unknown rule change").into()),
                    }
                    Ok(())
                })();
                match changed {
                    Ok(()) => done += 1,
                    Err(e) => failed.push(json!({"label": crate::store::display_rule_name(&s.record(account, "Rules", id).unwrap_or_default()), "error": e.to_string()})),
                }
            }
            return Ok(json!({"batch":{"done":done,"failed":failed}}));
        }
        // Several server rules changed together, one after another as each
        // would be on its own (the server checks each against the rule as
        // Bareed last listed it); then the rules as they are now.
        "server-rules-batch" => {
            let config = s.config(account)?;
            let labels = req["labels"].as_array().cloned().unwrap_or_default();
            let mut done = 0;
            let mut failed = vec![];
            for (k, change) in req["changes"].as_array().into_iter().flatten().enumerate() {
                match call(s, &config, json!({"op":"server-rules","change":change})) {
                    Ok(_) => done += 1,
                    Err(e) => failed.push(json!({"label": labels.get(k).cloned().unwrap_or_default(), "error": e.to_string()})),
                }
            }
            let mut result = call(
                s,
                &config,
                json!({"op":"server-rules","change":{"kind":"list"}}),
            )
            .unwrap_or_else(|e| json!({"listError": e.to_string()}));
            result["batch"] = json!({"done":done,"failed":failed});
            let _ = link_server_rules(s, account, &mut result, None);
            return Ok(result);
        }
        // Server rules copied to the same account's Bareed rules, in the
        // order they run on the server and after the rules already there;
        // then, when asked, the ones copied whole are turned off there.
        "import-server-rules" => {
            use crate::server_rules::to_local;
            // When the copies are made, for the versions they keep.
            let at = now.timestamp();
            let config = s.config(account)?;
            let folders = to_local::folders(&config);
            let cx = to_local::Context {
                account,
                imap: config["provider"] == "imap",
                outlook: config["provider"] == "outlook",
                folders: &folders,
                labels: &req["labels"],
            };
            let picked = req["rules"].as_array().cloned().unwrap_or_default();
            let picked_names: Vec<String> = req["names"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| n.as_str().unwrap_or_default().to_owned())
                .collect();
            // The rules are copied as the server has them now, not as they
            // were when the question was asked: one may have changed since,
            // or one that stops the others may have been added or turned on.
            let fresh = fresh_server_rules(s, &config, &req)?;
            let Some(fresh_now) = fresh["rules"].as_array() else {
                let detail = val(&fresh, "/detail");
                return Err(match detail.trim() {
                    "" => crate::i18n::tr("Couldn't read the rules on the server.").into(),
                    said => said.to_owned().into(),
                });
            };
            let active_since = now.timestamp();
            let (rules, names, gone) = to_local::refreshed(&picked, &picked_names, fresh_now);
            let mut existing = s.rules(account)?;
            // Each copy is stored after the one before it, so they list in the server's order.
            let mut last = String::new();
            let mut save = |rule: &Value| -> Result<String> {
                let mut stamped = rule.clone();
                stamped["activeSince"] = json!(active_since);
                // A copy made before, brought up to date under its own ID:
                // what it was is kept as a version.
                if let Some(id) = stamped["id"].as_str().map(str::to_owned) {
                    change_stored_rule(s, account, &id, |old| {
                        let mut new = stamped.clone();
                        clear_rule_pause(&mut new);
                        crate::server_rules::linked::record(old, &mut new, "server", at);
                        *old = new;
                        Ok(true)
                    })?;
                    return Ok(id);
                }
                crate::server_rules::linked::made(&mut stamped, "copy", at);
                // The name it is given, so a name the reader gives it
                // later is told apart and kept.
                if stamped["source"].is_object() {
                    stamped["source"]["name"] = stamped["name"].clone();
                }
                // Keep newly copied forward/redirect/reply rules disabled until
                // we verify the server rule itself has been turned off.
                if crate::rules::rule_has_send_action(&stamped) {
                    stamped["enabled"] = json!(false);
                }
                for _ in 0..50 {
                    let id = s.save_item(account, "Rules", stamped.clone())?;
                    if id > last {
                        last = id.clone();
                        return Ok(id);
                    }
                    s.remove(account, "Rules", &id)?;
                }
                Err(crate::i18n::tr("Couldn't save the rule in order.").into())
            };
            let mut outcome =
                to_local::copy_all(&rules, &names, fresh_now, &cx, &mut existing, &mut save);
            // The copies that are as their server rules are, before any
            // rule is turned off there.
            let settled: Vec<String> = {
                use crate::server_rules::linked;
                let stored = s.rules(account)?;
                let flags = linked::flags(account, &stored, &linked::listed(fresh_now));
                stored
                    .iter()
                    .filter(|r| linked::linked(r))
                    .map(|r| val(r, "/id"))
                    .filter(|id| !flags.iter().any(|f| &f.id == id))
                    .collect()
            };
            if let Some(failed) = outcome.report["failed"].as_array_mut() {
                for label in gone {
                    failed.push(json!({"label": label, "problem": crate::i18n::tr("The rule is no longer on the server.")}));
                }
            }
            let mut result = json!({});
            let mut turned_off = 0;
            let mut turned_off_indices: HashSet<usize> = HashSet::new();
            let mut still_on = vec![];
            let label = |k: usize| names.get(k).cloned().unwrap_or_default();
            // Only rules the question counted are turned off: the server's
            // rules were read again since it was asked.
            let asked: Vec<String> = req["turnOffIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect();
            let whole = if req["turnOff"] == true {
                to_local::counted(&rules, fresh_now, &outcome.whole, &asked)
            } else {
                vec![]
            };
            if req["turnOff"] == true {
                for &k in &outcome.shadowed {
                    if asked
                        .iter()
                        .any(|id| id.as_str() == to_local::rule_id(&rules[k]))
                    {
                        still_on.push(json!({"label": label(k), "problem": crate::i18n::tr("A Bareed rule before its copy stops the rules after it, so the server rule stays on.")}));
                    }
                }
            }
            if !whole.is_empty() {
                // What the server can do is what it said just now, not what
                // the question took it to be: where a rule can't be turned
                // off alone, none is.
                if to_local::can_turn_off(&fresh["capabilities"]) {
                    // A reply that the change was not made, or that the
                    // server didn't say, is not a rule turned off.
                    let mut toggle = |k: usize| -> std::result::Result<(), String> {
                        let change = json!({"kind":"toggle","enabled":false,"before":rules[k]});
                        call(s, &config, json!({"op":"server-rules","change":change}))
                            .map_err(|e| e.to_string())
                            .and_then(|v| to_local::toggle_problem(&v).map_or(Ok(()), Err))
                    };
                    let (off, still) = to_local::turn_off(&rules, &whole, &mut toggle);
                    turned_off = off;
                    let failed_set: HashSet<usize> = still.iter().map(|(k, _)| *k).collect();
                    for &k in &whole {
                        if !failed_set.contains(&k) {
                            turned_off_indices.insert(k);
                        }
                    }
                    for (k, problem) in still {
                        still_on.push(json!({"label": label(k), "problem": problem}));
                    }
                } else {
                    let problem = crate::i18n::tr(
                        "This server can't turn off one rule and leave the others on.",
                    );
                    for &k in &whole {
                        still_on.push(json!({"label": label(k), "problem": problem}));
                    }
                }
                result = call(
                    s,
                    &config,
                    json!({"op":"server-rules","change":{"kind":"list"}}),
                )
                .unwrap_or_else(|e| json!({"listError": e.to_string()}));
            }
            // Prevent double-forwarding: a copied rule with a send action is
            // only enabled if its active server rule was actually turned off;
            // otherwise it stays disabled with a note explaining why.
            let mut report = outcome.report;
            let server_gap = to_local::server_forwards_gap();
            for (k, saved_id, was_full_fit) in &outcome.saved {
                let Some(mut saved_rule) = s.record_if_present(account, "Rules", saved_id)? else {
                    continue;
                };
                if !crate::rules::rule_has_send_action(&saved_rule) {
                    continue;
                }
                let server_active = rules.get(*k).is_some_and(to_local::is_on);
                let has_gaps = saved_rule["source"]["gaps"]
                    .as_array()
                    .is_some_and(|g| !g.is_empty());
                if server_active && turned_off_indices.contains(k) && !has_gaps {
                    saved_rule["enabled"] = json!(true);
                    saved_rule["id"] = json!(saved_id);
                    s.save_item(account, "Rules", saved_rule)?;
                } else if server_active {
                    saved_rule["enabled"] = json!(false);
                    saved_rule["id"] = json!(saved_id);
                    if !saved_rule["source"].is_object() {
                        saved_rule["source"] = json!({});
                    }
                    let gaps = saved_rule["source"]
                        .as_object_mut()
                        .unwrap()
                        .entry("gaps")
                        .or_insert_with(|| json!([]));
                    if let Some(arr) = gaps.as_array_mut() {
                        if !arr.contains(&server_gap) {
                            arr.push(server_gap.clone());
                        }
                    }
                    s.save_item(account, "Rules", saved_rule)?;
                    if *was_full_fit {
                        let copied_n = report["copied"].as_u64().unwrap_or(0);
                        let partial_n = report["partial"].as_u64().unwrap_or(0);
                        report["copied"] = json!(copied_n.saturating_sub(1));
                        report["partial"] = json!(partial_n + 1);
                    }
                }
            }
            if req["turnOff"] == true {
                // Every rule the question counted is turned off or told.
                for (k, r) in rules.iter().enumerate() {
                    let counted = asked.iter().any(|id| id.as_str() == to_local::rule_id(r));
                    if !counted
                        || !to_local::is_on(r)
                        || whole.contains(&k)
                        || outcome.shadowed.contains(&k)
                    {
                        continue;
                    }
                    let problem = if outcome.edited.contains(&k) {
                        crate::i18n::tr(
                            "Its copy was changed in Bareed, so the server rule stays on.",
                        )
                    } else if outcome.fit.contains(&k) {
                        crate::i18n::tr("It stops the rules after it, and one of them is still on.")
                    } else {
                        crate::i18n::tr(
                            "Its copy doesn't stand in for it, so the server rule stays on.",
                        )
                    };
                    still_on.push(json!({"label": label(k), "problem": problem}));
                }
            }
            report["turnedOff"] = json!(turned_off);
            report["stillOn"] = json!(still_on);
            // The copies are told how they stand with the server's rules
            // as listed last: after the turning off, or for the copy.
            if result["rules"].is_array() {
                let _ = link_server_rules(
                    s,
                    account,
                    &mut result,
                    (turned_off > 0).then_some(settled.as_slice()),
                );
            } else {
                let _ = link_server_rules(s, account, &mut json!({"rules": fresh_now}), None);
            }
            result["import"] = report;
            return Ok(result);
        }
        // A linked copy brought up to date with its server rule, as the
        // server has it now and mapped as copying maps it: in place, with
        // what the copy was kept as a version. It is never turned on by
        // this, and is turned off when the rule no longer copies in full.
        "update-rule-copy" => {
            use crate::server_rules::{linked, to_local};
            let before = s.record(account, "Rules", &id)?;
            if !linked::linked(&before) {
                return Err(crate::i18n::tr("This rule isn't linked to a server rule.").into());
            }
            let config = s.config(account)?;
            let folders = to_local::folders(&config);
            let mut fresh = fresh_server_rules(s, &config, &req)?;
            let Some(now_rules) = fresh["rules"].as_array().cloned() else {
                let detail = val(&fresh, "/detail");
                return Err(match detail.trim() {
                    "" => crate::i18n::tr("Couldn't read the rules on the server.").into(),
                    said => said.to_owned().into(),
                });
            };
            // Gmail's labels as the server just listed them, as every
            // listing maps them.
            let labels = fresh["capabilities"]["labels"].clone();
            let cx = to_local::Context {
                account,
                imap: config["provider"] == "imap",
                outlook: config["provider"] == "outlook",
                folders: &folders,
                labels: &labels,
            };
            // Every copy is told how it stands with the rules just listed,
            // whatever becomes of this one.
            let _ = link_server_rules(s, account, &mut fresh, None);
            // The copy as it is now, not as it was before the server was
            // asked: the reader may have changed it or turned it off since.
            let rule = s.record(account, "Rules", &id)?;
            if !linked::linked(&rule) {
                return Err(crate::i18n::tr("This rule isn't linked to a server rule.").into());
            }
            let flags = linked::flags(account, &s.rules(account)?, &linked::listed(&now_rules));
            let to = flags.iter().find(|f| f.id == id).and_then(|f| f.to.clone());
            let server_rule = now_rules
                .iter()
                .find(|r| to_local::rule_id(r) == linked::server_id(&rule));
            // The listing itself brought the copy up to date: the rule
            // changed only in what the copy leaves out.
            let followed = linked::server_id(&rule) == linked::server_id(&before)
                && rule["source"]["fingerprint"] != before["source"]["fingerprint"];
            let note = match (server_rule, to) {
                (None, _) => return Err(crate::i18n::tr("The server rule is no longer on the server.").into()),
                (Some(_), None) if followed => crate::i18n::tr("The copy already does what the server rule does now. It was brought up to date."),
                (Some(_), None) => return Err(crate::i18n::tr("This copy is already as the server rule is now.").into()),
                (Some(r), Some(to)) => {
                    let names = vec![val(&req, "/name")];
                    let (planned, _) = to_local::plan_all(std::slice::from_ref(r), &names, &now_rules, &cx);
                    let copy = planned
                        .into_iter()
                        .flatten()
                        .find(|c| c.fingerprint == to && c.fit != to_local::Fit::None);
                    let Some(c) = copy else {
                        return Err(crate::i18n::tr("The server rule can't be copied to Bareed rules as it is now.").into());
                    };
                    // The update is made of the copy as it is stored at
                    // the moment it is written, and its version with it, in
                    // one step: a change saved meanwhile is in it, and a
                    // copy that is no longer the one looked at is left.
                    let at = now.timestamp();
                    let mut disabled_for_server_forward = false;
                    let done = s.change_rule(account, &id, |stored| {
                        if linked::server_id(stored) != linked::server_id(&rule)
                            || stored["source"]["fingerprint"] != rule["source"]["fingerprint"]
                        {
                            return Ok(false);
                        }
                        let mut new = linked::updated(stored, &c);
                        new["activeSince"] = json!(at);
                        clear_rule_pause(&mut new);
                        disabled_for_server_forward = false;
                        if crate::rules::rule_has_send_action(&new) && to_local::is_on(r) {
                            // Never double-forward while the linked server rule is still active.
                            if new["enabled"] == true {
                                disabled_for_server_forward = true;
                            }
                            new["enabled"] = json!(false);
                            let sf = to_local::server_forwards_gap();
                            if !new["source"].is_object() {
                                new["source"] = json!({});
                            }
                            let gaps = new["source"]
                                .as_object_mut()
                                .unwrap()
                                .entry("gaps")
                                .or_insert_with(|| json!([]));
                            if let Some(arr) = gaps.as_array_mut() {
                                if !arr.contains(&sf) {
                                    arr.push(sf);
                                }
                            }
                        }
                        linked::record(stored, &mut new, "server", at);
                        *stored = new;
                        Ok(true)
                    })?;
                    if done.is_none() {
                        return Err(crate::i18n::tr("The copy changed while Bareed was checking the server. Check it and try again.").into());
                    }
                    if c.fit == to_local::Fit::Partial || disabled_for_server_forward {
                        crate::i18n::tr("Updated the copy. It leaves part of the server rule out, so it was turned off. Check it before you turn it on.")
                    } else {
                        crate::i18n::tr("Updated the copy. The version before is under Versions.")
                    }
                }
            };
            fresh["copies"] = linked_copies(s, account)?;
            return Ok(json!({"note": note, "list": fresh}));
        }
        // A choice about a linked copy, or about a rule's versions; none
        // of them asks the server anything.
        "rule-link" => {
            use crate::server_rules::linked;
            // Each choice is made of the rule as it is stored at the
            // moment it is written, with its versions, in one step.
            let at = now.timestamp();
            let note = match val(&req, "/action").as_str() {
                // The rule stays; it no longer follows a server rule.
                "unlink" => {
                    change_stored_rule(s, account, &id, |rule| {
                        linked::unlink(rule);
                        Ok(true)
                    })?;
                    crate::i18n::tr("Unlinked. The rule stays in Bareed rules.")
                }
                // Kept as it is until the server rule changes again.
                "keep" => {
                    change_stored_rule(s, account, &id, |rule| {
                        linked::keep(rule);
                        Ok(true)
                    })?;
                    crate::i18n::tr("Kept your copy as it is.")
                }
                // One of two copies of a part of a server rule stays: the
                // one other copy the listing paired it with goes, and no
                // other rule.
                "keep-copy" => {
                    // The copy that goes is the one the reader was shown.
                    let asked = val(&req, "/twin");
                    if asked.is_empty() || asked == id {
                        return Err(
                            crate::i18n::tr("This rule is no longer one of two copies.").into()
                        );
                    }
                    // The check, the delete and the keep are one step, on
                    // both rules as they are stored at that moment.
                    s.keep_one_rule(account, &id, &asked, |rule, other, rules| {
                        let twin = val(rule, "/source/twin");
                        if rule["source"]["drift"] != "duplicate" || twin.is_empty() {
                            return Err(crate::i18n::tr("This rule is no longer one of two copies.").into());
                        }
                        if asked != twin {
                            return Err(crate::i18n::tr("The other copy is no longer the one shown. Check the rules and choose again.").into());
                        }
                        // Nothing is said to be kept when there was
                        // nothing left to choose from: the flag stays
                        // until the rules are listed again.
                        let Some(other) = other else {
                            return Err(crate::i18n::tr("The other copy is already gone; the rules are being checked again.").into());
                        };
                        // Proof the two are copies of one part, which no
                        // listing wrote: the same fingerprint, or one made
                        // beside the other under the same name. That a
                        // listing paired them is not proof. The parts of
                        // one script share its ID, and the only copy of
                        // another part must never go.
                        // And a listing that could tell must have paired
                        // them: one that knows the parts of a script move.
                        let same_part = other["source"]["fingerprint"] == rule["source"]["fingerprint"]
                            || (linked::made_beside(rule, other)
                                && rule["source"]["paired"] == linked::PAIRING);
                        if linked::server_id(other) != linked::server_id(rule)
                            || other["source"]["account"] != rule["source"]["account"]
                            || !same_part
                        {
                            return Err(crate::i18n::tr("The other copy is no longer the one shown. Check the rules and choose again.").into());
                        }
                        // Whatever paired them, the one copy that is as
                        // a part of the server rule is now never goes:
                        // by the parts last listed, and not at all when
                        // none are.
                        if linked::only_copy_of_a_part(rule, other, rules) {
                            return Err(crate::i18n::tr("This copy is the only one of a server rule part, so Bareed kept both.").into());
                        }
                        linked::keep_copy(rule);
                        Ok(true)
                    })?;
                    crate::i18n::tr("Kept this copy and deleted its duplicate.")
                }
                // An earlier version brought back, as one more version.
                "restore" => {
                    let n = req["version"].as_u64().unwrap_or(0);
                    change_stored_rule(s, account, &id, |rule| {
                        match linked::restored(rule, n, at) {
                            Some(mut new) => {
                                new["activeSince"] = json!(at);
                                clear_rule_pause(&mut new);
                                *rule = new;
                                Ok(true)
                            }
                            None => Err(crate::i18n::tr("That version is no longer kept.").into()),
                        }
                    })?;
                    crate::i18n::tr(
                        "Restored the version. The rule as it was is kept under Versions.",
                    )
                }
                _ => return Err(crate::i18n::tr("Unknown rule change").into()),
            };
            // A version brought back, or the one copy left, is told again
            // how it stands with its server rule.
            let reload = matches!(val(&req, "/action").as_str(), "restore" | "keep-copy")
                && linked::linked(&s.record(account, "Rules", &id)?);
            // The copies there are now: a rule unlinked or deleted is no
            // longer one a server rule can name.
            return Ok(
                json!({"note": note, "reload": reload, "copies": linked_copies(s, account)?}),
            );
        }
        // A rule's row turns it on or off as Toggle does, whether or not
        // the rule has been read into the reading pane yet.
        "toggle-rule" => change_stored_rule(s, account, &id, |rule| {
            let next_on = rule["enabled"] != true;
            if next_on && crate::rules::has_malformed_folder_spec(rule) {
                return Err(crate::i18n::tr(
                    "This rule has an invalid folder setting. Edit it to choose a valid folder first.",
                )
                .into());
            }
            rule["enabled"] = json!(next_on);
            clear_rule_pause(rule);
            if next_on {
                rule["activeSince"] = json!(now.timestamp());
            }
            Ok(true)
        })?,
        "calendar-visibility" => {
            s.show_calendar(account, &required(b, "/id")?, b["shown"] != false)?
        }
        "calendar-reminders" => {
            s.remind_of_calendar(account, &required(b, "/id")?, b["on"] != false)?
        }
        "rsvp" => return respond(s, account, b),
        "categories-sync" => {
            if account != crate::calendar::LOCAL {
                let config = s.config(account)?;
                if config["provider"] == "outlook" {
                    if s.category_rename_migration(account)?.is_some() {
                        if let Some(_edit) = s.try_begin_category_change(account) {
                            resume_category_rename(s, account, Some(&config))?;
                        }
                    }
                    let version = s.category_version(account);
                    let answer = call(s, &config, json!({"op":"categories"}))?;
                    let list = answer["categories"].as_array().ok_or(crate::i18n::tr(
                        "Microsoft didn't return the category list.",
                    ))?;
                    let cats: Vec<crate::categories::Category> = list
                        .iter()
                        .filter_map(crate::categories::from_graph)
                        .collect();
                    s.store_synced_categories(account, &cats, version)?;
                }
            }
            return Ok(json!({"ok":true,"categories":s.categories(account)?}));
        }
        "categories-create" => {
            let name = crate::categories::clean_name(&val(b, "/name"))?;
            let color = crate::categories::normalize_color(&val(b, "/color"))?;
            let _edit = s.begin_category_change(account);
            let config = if account != crate::calendar::LOCAL {
                Some(s.config(account)?)
            } else {
                None
            };
            if s.category_rename_migration(account)?.is_some() {
                resume_category_rename(s, account, config.as_ref())?;
                if s.category_rename_migration(account)?.is_some() {
                    return Err(crate::i18n::tr("A category rename is still in progress.").into());
                }
            }
            if s.categories(account)?
                .iter()
                .any(|c| crate::categories::same_name(&c.name, &name))
            {
                return Err(crate::i18n::tr("A category with that name already exists.").into());
            }
            let mut remote_id: Option<String> = None;
            if let Some(cfg) = config.as_ref().filter(|c| c["provider"] == "outlook") {
                let answer = call(
                    s,
                    cfg,
                    json!({"op":"category-create","name":name,"color":color}),
                )?;
                let cid = val(&answer, "/category/id");
                if !cid.is_empty() {
                    remote_id = Some(cid);
                }
            }
            let created = s.create_category(account, &name, &color, remote_id.as_deref())?;
            let mut out = json!({"ok":true,"category":created,"categories":s.categories(account)?});
            if config.as_ref().is_some_and(|c| c["provider"] == "imap")
                && crate::provider::mime::category_flag_checked(&name).is_none()
            {
                out["note"] = json!(crate::i18n::tr(
                    "Category created locally only: name is too long to sync as an IMAP keyword."
                ));
            }
            return Ok(out);
        }
        "categories-recolor" => {
            let cid = required(b, "/id")?;
            let color = crate::categories::normalize_color(&val(b, "/color"))?;
            let _edit = s.begin_category_change(account);
            let config = if account != crate::calendar::LOCAL {
                Some(s.config(account)?)
            } else {
                None
            };
            if s.category_rename_migration(account)?.is_some() {
                resume_category_rename(s, account, config.as_ref())?;
                if s.category_rename_migration(account)?.is_some() {
                    return Err(crate::i18n::tr("A category rename is still in progress.").into());
                }
            }
            if !s.categories(account)?.iter().any(|c| c.id == cid) {
                return Err(crate::store::terminal_err(crate::i18n::tr(
                    "Category not found.",
                )));
            }
            if let Some(cfg) = config.as_ref().filter(|c| c["provider"] == "outlook") {
                call(
                    s,
                    cfg,
                    json!({"op":"category-recolor","id":cid,"color":color}),
                )?;
            }
            let updated = s.recolor_category(account, &cid, &color)?;
            return Ok(json!({"ok":true,"category":updated,"categories":s.categories(account)?}));
        }
        "categories-rename" => {
            let cid = required(b, "/id")?;
            let new_name = crate::categories::clean_name(&val(b, "/name"))?;
            let _edit = s.begin_category_change(account);
            let config = if account != crate::calendar::LOCAL {
                Some(s.config(account)?)
            } else {
                None
            };
            if let Some(existing) = s.category_rename_migration(account)? {
                let same_target = (existing.old_id == cid
                    || existing.new_id.as_deref() == Some(cid.as_str()))
                    && existing.new_name == new_name
                    && match b["color"].as_str().filter(|c| !c.trim().is_empty()) {
                        Some(color) => crate::categories::normalize_color(color)? == existing.color,
                        None => true,
                    };
                if same_target {
                    let (updated, affected) = resume_category_rename(s, account, config.as_ref())?;
                    let mut out = json!({"ok":true,"category":updated,"continuing":s.category_rename_migration(account)?.is_some(),"affected":affected,"categories":s.categories(account)?});
                    if config.as_ref().is_some_and(|c| c["provider"] == "imap")
                        && crate::provider::mime::category_flag_checked(&new_name).is_none()
                    {
                        out["note"] = json!(crate::i18n::tr("Category saved locally only: name is too long to sync as an IMAP keyword."));
                    }
                    return Ok(out);
                }
                if !existing.master_updated {
                    resume_category_rename(s, account, config.as_ref())?;
                }
                if s.category_rename_migration(account)?.is_some() {
                    return Err(crate::i18n::tr("A category rename is still in progress.").into());
                }
            }
            let list = s.categories(account)?;
            let Some(old) = list.iter().find(|c| c.id == cid).cloned() else {
                return Err(crate::store::terminal_err(crate::i18n::tr(
                    "Category not found.",
                )));
            };
            if list
                .iter()
                .any(|c| c.id != cid && crate::categories::same_name(&c.name, &new_name))
            {
                return Err(crate::i18n::tr("A category with that name already exists.").into());
            }
            let color = if b["color"].as_str().is_some_and(|c| !c.trim().is_empty()) {
                crate::categories::normalize_color(&val(b, "/color"))?
            } else {
                old.color.clone()
            };
            if old.name == new_name {
                if color != old.color {
                    if let Some(cfg) = config.as_ref().filter(|c| c["provider"] == "outlook") {
                        call(
                            s,
                            cfg,
                            json!({"op":"category-recolor","id":cid,"color":color}),
                        )?;
                    }
                    let updated = s.recolor_category(account, &cid, &color)?;
                    return Ok(
                        json!({"ok":true,"category":updated,"affected":0,"categories":s.categories(account)?}),
                    );
                }
                return Ok(json!({"ok":true,"category":old,"affected":0,"categories":list}));
            }
            let migration = crate::store::CategoryRenameMigration {
                old_id: cid.clone(),
                old_name: old.name.clone(),
                new_name: new_name.clone(),
                color: color.clone(),
                new_id: None,
                delete_attempted: false,
                restoring: false,
                remote_attempted: false,
                remote_created: false,
                remote_deleted: false,
                master_updated: false,
                messages_done: false,
                events_done: false,
                affected_messages: 0,
                cursor: None,
            };
            s.save_category_rename_migration(account, &migration)?;
            let (updated, affected) = resume_category_rename(s, account, config.as_ref())?;
            let mut out = json!({"ok":true,"category":updated,"continuing":s.category_rename_migration(account)?.is_some(),"affected":affected,"categories":s.categories(account)?});
            if config.as_ref().is_some_and(|c| c["provider"] == "imap")
                && crate::provider::mime::category_flag_checked(&new_name).is_none()
            {
                out["note"] = json!(crate::i18n::tr(
                    "Category saved locally only: name is too long to sync as an IMAP keyword."
                ));
            }
            return Ok(out);
        }
        "categories-delete" => {
            let cid = required(b, "/id")?;
            let _edit = s.begin_category_change(account);
            let config = if account != crate::calendar::LOCAL {
                Some(s.config(account)?)
            } else {
                None
            };
            if s.category_rename_migration(account)?.is_some() {
                resume_category_rename(s, account, config.as_ref())?;
                if s.category_rename_migration(account)?.is_some() {
                    return Err(crate::i18n::tr("A category rename is still in progress.").into());
                }
            }
            if !s.categories(account)?.iter().any(|c| c.id == cid) {
                return Err(crate::store::terminal_err(crate::i18n::tr(
                    "Category not found.",
                )));
            }
            if let Some(cfg) = config.as_ref().filter(|c| c["provider"] == "outlook") {
                call(s, cfg, json!({"op":"category-delete","id":cid}))?;
            }
            s.delete_category(account, &cid)?;
            return Ok(json!({"ok":true,"categories":s.categories(account)?}));
        }
        "event-categories" => {
            let eid = required(b, "/id")?;
            let change = val(b, "/type");
            let name = crate::categories::clean_name(&val(b, "/value"))?;
            let _ev_lock = s.lock_event(account, &eid);
            let eid = s.organizer_id(account, "calendar", &eid)?;
            let ev = s.record(account, "calendar", &eid)?;
            let mut cats = crate::categories::names_of(&ev);
            match change.as_str() {
                "categorize" => {
                    if !cats.iter().any(|c| crate::categories::same_name(c, &name)) {
                        cats.push(name);
                    }
                }
                "uncategorize" => {
                    cats.retain(|c| !crate::categories::same_name(c, &name));
                }
                _ => return Err(crate::i18n::tr("Unknown category change.").into()),
            }
            let mut reconciled = cats.clone();
            if account != crate::calendar::LOCAL {
                let config = s.config(account)?;
                if config["provider"] == "outlook" {
                    let mut request = json!({
                        "op":"organizer",
                        "kind":"calendar",
                        "id":eid,
                        "remove":false,
                        "body":{"categories":cats}
                    });
                    let cal = val(&ev, "/calendarId");
                    if !cal.is_empty() {
                        request["calendar"] = json!(cal);
                    }
                    let queued = s.organizer_pending(account, "calendar", &eid)?;
                    let mut sent = !queued && !crate::connectivity::POLICY.paused();
                    let answer = if queued {
                        None
                    } else {
                        match organizer_queue::ask_now(s, account, &config, request.clone()) {
                            Ok(answer) => Some(answer),
                            Err(e)
                                if organizer_queue::deferrable(b, &ev)
                                    && organizer_queue::may_wait(e.as_ref()) =>
                            {
                                sent = sent && organizer_queue::unsettles(e.as_ref());
                                None
                            }
                            Err(e) => return Err(e),
                        }
                    };
                    let Some(patched) = answer else {
                        let change =
                            organizer_queue::waiting(account, "calendar", &request, &ev, sent)?;
                        let mut shown = ev.clone();
                        shown["categories"] = json!(cats);
                        s.queue_organizer(change, Some(shown))?;
                        return Ok(json!({"ok":true,"queued":true,"categories":cats}));
                    };
                    if patched["categories"].is_array() {
                        reconciled = crate::categories::names_of(&patched);
                    }
                }
            }
            let saved = s.update_event_categories(account, &eid, &reconciled)?;
            return Ok(json!({"ok":true,"categories":saved}));
        }
        "signature" => {
            // One at a time: two windows may save a signature each.
            static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            let mut signature = s.signature(account)?;
            let id = signature.change(b)?;
            s.set_signature(account, &signature)?;
            return Ok(
                json!({"ok":true,"id":id,"removed":b["remove"].is_string(),"signature":signature}),
            );
        }
        "mailbox-preferences" => {
            let prefs = s.change_mailbox(account, b)?;
            return Ok(json!({"ok":true,"mailboxes":prefs}));
        }
        "sender-identity" => {
            let saved = s.save_identity(
                account,
                &val(b, "/name"),
                &val(b, "/replyTo"),
                &val(b, "/receiptPolicy"),
            )?;
            return Ok(json!({"ok":true,"identity":saved}));
        }
        "outbox-edit" => {
            // Out of the Outbox while it is being edited, as in Outlook: the
            // timer must not send the old text behind the open form.
            let _guard = claim_outbox(s, account)?;
            let mut draft = s.record(account, "drafts", &id)?;
            if draft["revision"] != req["revision"] || !crate::timed::outbox_waiting(&draft) {
                return Err(crate::i18n::tr(crate::store::STALE_DRAFT).into());
            }
            crate::timed::clear_schedule(&mut draft);
            let draft = s.store_item(account, "drafts", draft, false)?;
            s.mail_retries.reset(account, &id);
            return Ok(json!({"cancelled":true,"edit":true,"id":id,"revision":draft["revision"]}));
        }
        "undo-send-cancel" => {
            // Serialized against `Clock::mail_due` and `undo-send-commit` via the
            // same `timed/{account}` lock so a cancelled message can never race
            // into delivery.
            let _guard = claim_outbox(s, account)?;
            let Some((draft, scheduled_at)) =
                s.cancel_undo_send(account, &id, req["revision"].as_u64())?
            else {
                return Ok(json!({
                    "tooLate": true,
                    "id": id,
                    "error": crate::i18n::tr("Too late to undo — this message is already being sent."),
                }));
            };
            s.mail_retries.reset(account, &id);
            let revision = draft["revision"].clone();
            let editor_record = crate::reader::prepare_draft_for_editor(draft)?;
            return Ok(json!({
                "undone": true,
                "account": account,
                "id": id,
                "revision": revision,
                "draft": editor_record,
                "scheduledAt": scheduled_at,
            }));
        }
        "undo-send-commit" => {
            let _guard = claim_outbox(s, account)?;
            let Some(d) = s.record_if_present(account, "drafts", &id)? else {
                return Ok(json!({"alreadyHandled": true, "id": id}));
            };
            if d["undoSend"] != true
                || !d["delivery"].is_null()
                || (req["revision"].is_u64() && d["revision"] != req["revision"])
            {
                return Ok(json!({"alreadyHandled": true, "id": id}));
            }
            let until = d["undoSendUntil"]
                .as_i64()
                .or_else(|| d["sendAt"].as_i64())
                .unwrap_or(0);
            if until > clock().timestamp() {
                return Ok(json!({"notDue": true, "id": id, "until": until}));
            }
            return crate::timed::deliver_undo_send(s, account, d, clock);
        }
        "outbox-retry" => {
            let _guard = claim_outbox(s, account)?;
            let mut draft = s.record(account, "drafts", &id)?;
            if draft["revision"] != req["revision"] {
                return Err(crate::i18n::tr(crate::store::STALE_DRAFT).into());
            }
            let confirmed = req["confirmed"] == true;
            let again = if confirmed && send_again_needs_confirmation(&draft) {
                true
            } else {
                outbox_retry_ready(&draft, now.timestamp())?;
                send_again_offered(&draft, now.timestamp())
            };
            if let Some(fields) = draft.as_object_mut() {
                for field in [
                    "deliveryNote",
                    "deliveryNeverSent",
                    "retryAt",
                    "attempt",
                    "outboxReason",
                    "uncertainAt",
                    "matchUntil",
                    "serverSent",
                    "sendStartedAt",
                    "sentAs",
                    "protonKeyChanges",
                ] {
                    fields.remove(field);
                }
            }
            s.mail_retries.reset(account, &id);
            let mut next = json!({"op":"send","body":draft,"due":true,"sendAgain":again,"confirmed":confirmed});
            if req["acceptKeyChanges"].is_object() {
                next["acceptKeyChanges"] = req["acceptKeyChanges"].clone();
            }
            return run_with_clock(s, account, next, clock);
        }
        "aliases" => {
            let aliases: Vec<String> = b["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let (saved, version) = s.set_aliases_versioned(account, &aliases)?;
            return Ok(json!({"ok":true,"aliases":saved,"version":version}));
        }
        // The blocked and safe senders lists, from the account's settings.
        "unsubscribe" => {
            let msg = s.record(account, "Mail", &id)?;
            let target = crate::junk::newsletter::destination(&msg)
                .filter(|d| req["review"] == d.fingerprint())
                .ok_or(crate::i18n::tr(crate::junk::newsletter::CHANGED))?;
            return Ok(json!({"ok":true,"status":target.execute()?}));
        }
        "junk-senders" => {
            let mut senders = if b["blocked"].is_array() || b["safe"].is_array() {
                let text = |v: &Value| {
                    v.as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_else(|| v.as_str().unwrap_or("").to_owned())
                };
                crate::junk::Senders::from_text(&text(&b["blocked"]), &text(&b["safe"]))
            } else {
                crate::junk::Senders::from_text(&val(b, "/blocked"), &val(b, "/safe"))
            };
            let expected = b["version"].as_u64();
            if let Some(policy) = b.get("policy") {
                senders.policy = serde_json::from_value(policy.clone())?;
                senders.policy.lists =
                    crate::junk::Policy::parse_lists(&senders.policy.lists.join("\n"))
                        .map_err(crate::i18n::tr)?;
            } else {
                senders.policy = s.junk_senders(account)?.policy;
            }
            let version = s.set_junk_senders_checked(account, &senders, expected)?;
            return Ok(
                json!({"ok":true,"junk":senders,"version":version,"status":crate::i18n::tr("Junk email settings saved.")}),
            );
        }
        "sender" => return junk_sender(s, account, b),
        "placement" => return placement(s, account, b),
        // Automatic replies: read or changed on the server first; the local
        // copy (for the banner) changes only once Microsoft confirms. Reads
        // and changes may run at once on different workers: a read that a
        // change overtook is not stored, and its answer says so ("stale"),
        // with the version the window uses to keep the newest answer.
        "rule-check" => {
            return call(
                s,
                &s.config(account)?,
                json!({"op":"server-rules","change":req["change"]}),
            )
        }
        "server-rules" => {
            let mut result = call(
                s,
                &s.config(account)?,
                json!({"op":op,"change":req["change"]}),
            )?;
            if result["rules"].is_array() {
                let people = s.items(account, "people", "", 0, &|| false)?;
                result["contacts"] = json!(people
                    .iter()
                    .map(|e| &e.subtitle)
                    .filter(|v| !v.is_empty())
                    .collect::<Vec<_>>());
                // A fresh list tells the linked copies how they stand.
                let _ = link_server_rules(s, account, &mut result, None);
            }
            if req["token"].is_u64() {
                result["token"] = req["token"].clone();
            }
            if req["change"]["kind"].is_string() {
                result["opKind"] = req["change"]["kind"].clone();
            }
            return Ok(result);
        }
        "rule-preview" => {
            let config = s.config(account)?;
            let inbox = config["folders"]
                .as_array()
                .and_then(|fs| fs.iter().find(|f| f["role"] == "inbox"))
                .map(|f| val(f, "/id"))
                .ok_or(crate::i18n::tr("Inbox missing"))?;
            let recent =
                s.mail_from(account, &inbox, "", 0.into(), false, false, None, &|| false)?;
            let mut matches = vec![];
            let mut needs_body = 0;
            let mut server_only = 0;
            let mut unsupported = 0;
            let total = recent.len().min(50);
            match crate::server_rules::Evaluator::prepare(b) {
                Ok(mut evaluator) => {
                    for row in recent.iter().take(50) {
                        let mut mail = s.record(account, "Mail", &row.id)?;
                        mail["ruleMailbox"] = config["email"].clone();
                        mail["ruleFolders"] = config["folders"].clone();
                        match evaluator.outcome(&mail) {
                            Ok(true) => matches.push(row.title.clone()),
                            Err(reason) if reason == "body" => needs_body += 1,
                            Err(reason) if reason == "unsupported" => unsupported += 1,
                            Err(_) => server_only += 1,
                            Ok(false) => {}
                        }
                    }
                }
                Err(reason) if reason == "unsupported" => unsupported = total,
                Err(_) => server_only = total,
            }
            let mut out = json!({
                "preview": matches,
                "needsBody": needs_body,
                "serverOnly": server_only,
                "unsupported": unsupported,
                "total": total,
                "sampleLimit": 50
            });
            if req["revision"].is_u64() {
                out["revision"] = req["revision"].clone();
            }
            return Ok(out);
        }
        "auto-replies-read" | "auto-replies" => {
            let config = s.config(account)?;
            if !matches!(config["provider"].as_str(), Some("outlook" | "imap")) {
                return Err(crate::i18n::tr(crate::autoreply::NOT_AVAILABLE).into());
            }
            if op == "auto-replies" && b["calendar"].is_object() && !b["preview"].is_array() {
                let result = call(s, &config, json!({"op":"set-auto-replies","setting":b}))?;
                if !result["preview"].is_array() {
                    return Err(crate::i18n::tr("Could not preview calendar changes.").into());
                }
                return Ok(json!({"ok":true,"preview":result["preview"],"change":b}));
            }
            let (request, read_at) = if op == "auto-replies" {
                if config["provider"] == "imap" {
                    // Gmail and JMAP need only one of the two times. A server
                    // with Sieve needs both, and says so itself.
                    crate::autoreply::check_gmail(b)?;
                } else {
                    crate::autoreply::to_graph(b)?;
                }
                s.begin_auto_reply_change(account);
                (json!({"op":"set-auto-replies","setting":b}), None)
            } else {
                (
                    json!({"op":"auto-replies"}),
                    Some(s.auto_reply_version(account)),
                )
            };
            // The provider process has no log of its own.
            let google = config["google"] == true;
            let answer = call(s, &config, request);
            let consent = answer.as_ref().err().is_some_and(|e| {
                let text = e.to_string();
                text == crate::i18n::tr(crate::autoreply::NEEDS_CONSENT)
                    || text == crate::i18n::tr(crate::autoreply::GMAIL_NEEDS_CONSENT)
            });
            if answer.is_err() {
                tracing::warn!(
                    event = "auto_replies.failed",
                    save = op == "auto-replies",
                    google,
                    consent
                );
            }
            let setting = answer?["autoReplies"].clone();
            if !setting.is_object() {
                return Err(crate::i18n::tr(
                    "Microsoft didn't return the automatic replies setting.",
                )
                .into());
            }
            let (stored, version) = s.store_auto_replies(account, &setting, read_at)?;
            tracing::info!(
                event = if op == "auto-replies" {
                    "auto_replies.saved"
                } else {
                    "auto_replies.read"
                },
                google,
                enabled = setting["status"] != "disabled",
                stale = !stored
            );
            return Ok(json!({"ok":true,"autoReplies":setting,"version":version,"stale":!stored}));
        }
        "check-invitation" => {
            // Asks Microsoft whether an opened message is a meeting request
            // and keeps the answer on the message; only then do answers show.
            let config = s.config(account)?;
            let message = required(b, "/message")?;
            if config["provider"] != "outlook" {
                return meetings::check(s, account, &message);
            }
            let remote = required(&s.record(account, "Mail", &message)?, "/remote")?;
            let answer = call(s, &config, json!({"op":"meeting","message":remote}))?;
            let mut meeting =
                json!({"invitation":answer["invitation"] == true,"event":val(&answer, "/event")});
            // When, where and who, for the reading pane.
            for (field, value) in answer["details"].as_object().into_iter().flatten() {
                meeting[field] = value.clone();
            }
            s.note_meeting(account, &message, &meeting)?;
            return Ok(meeting);
        }
        "item" | "remove-item" => {
            // An open form may still name an item by the ID it had offline.
            let (mut followed, id) = organizer_queue::follow(s, account, &kind, b, &id)?;
            if op == "item" && kind == "calendar" {
                series::name_occurrence(s, account, &mut followed)?;
            }
            let b = &followed;
            let task_id = if op == "item" {
                val(b, "/id")
            } else {
                id.clone()
            };
            let source = task_id
                .strip_prefix(crate::store::tasks::FLAG)
                .filter(|_| kind == "tasks");
            let previous_task = if kind != "tasks" || task_id.is_empty() {
                Value::Null
            } else if source.is_some() {
                s.flag_task(account, &task_id)?
            } else {
                s.record_if_present(account, "tasks", &task_id)?
                    .unwrap_or_default()
            };
            let mut v = b.clone();
            let existing_event_id = if kind == "calendar" {
                if op == "item" {
                    val(b, "/id")
                } else {
                    id.clone()
                }
            } else {
                String::new()
            };
            // A merge changes both contacts, so neither may be on its way.
            let merge_source_id =
                if kind == "people" && op == "item" && b["mergeSource"].is_object() {
                    s.organizer_id(account, "people", &val(b, "/mergeSource/id"))?
                } else {
                    String::new()
                };
            let (_ev_lock, _source_lock) = if !existing_event_id.is_empty() {
                (Some(s.lock_event(account, &existing_event_id)), None)
            } else if matches!(kind.as_str(), "people" | "tasks") && !task_id.is_empty() {
                // The queue sends under the same lock.
                if merge_source_id.is_empty() || merge_source_id == task_id {
                    (Some(s.lock_event(account, &task_id)), None)
                } else {
                    // Always in the same order, so two merges can't wait for each other.
                    let first = task_id.as_str().min(merge_source_id.as_str());
                    let second = task_id.as_str().max(merge_source_id.as_str());
                    let first = s.lock_event(account, first);
                    (Some(first), Some(s.lock_event(account, second)))
                }
            } else {
                (None, None)
            };
            // Check after taking the event lock. A second cancellation must
            // not send another notice after the first removed the record.
            let previous_event = if !existing_event_id.is_empty() {
                // A first local exception and a Graph master have no calendarView row.
                // Check their owning series under the same read-only rules.
                let old = if op == "item"
                    && b["seriesMasterId"].is_string()
                    && existing_event_id.starts_with(&format!("{}@", val(b, "/seriesMasterId")))
                {
                    match s.record_if_present(account, "calendar", &existing_event_id)? {
                        Some(item) => item,
                        None => {
                            calendar_master(s, account, &val(b, "/seriesMasterId"), &b["calendar"])?
                        }
                    }
                } else if op == "item"
                    && b["previousStart"].is_object()
                    && b["recurrence"].is_object()
                {
                    calendar_master(s, account, &existing_event_id, &b["calendar"])?
                } else {
                    s.record(account, "calendar", &existing_event_id)?
                };
                if b.get("etag").is_some() && b["etag"] != crate::calendar::revision(&old) {
                    return Err(crate::i18n::tr(
                        "This event changed remotely. Refresh and reopen it before editing.",
                    )
                    .into());
                }
                if old["davReadOnly"] == true
                    || s.calendars(account)?
                        .iter()
                        .any(|c| c["id"] == old["calendarId"] && c["canEdit"] == false)
                    || (op == "item" || b["cancelNote"].is_string())
                        && (old["isOrganizer"] == false || old["isCancelled"] == true)
                {
                    return Err(crate::i18n::tr("This event is read-only.").into());
                }
                if b["cancelNote"].is_string()
                    && (old["isOrganizer"] != true || crate::invitation::people(&old).is_empty())
                {
                    return Err(crate::i18n::tr("Only the meeting organizer can cancel.").into());
                }
                old
            } else {
                Value::Null
            };
            // Items kept on this computer without a mailbox have no provider copy.
            let provider = if account != crate::calendar::LOCAL && kind != "drafts" {
                Some(s.config(account)?)
            } else {
                None
            };
            let outlook = provider
                .as_ref()
                .is_some_and(|c| c["provider"] == "outlook");
            // An event is edited and deleted in the calendar that holds it; a
            // new one goes to the calendar the form picked.
            let calendar = if kind == "calendar" {
                let existing = if op == "item" {
                    val(b, "/id")
                } else {
                    id.clone()
                };
                if existing.is_empty() {
                    // Without a choice (one writable calendar, no picker) the
                    // event goes to the default calendar, and is stored with its
                    // ID so switching that calendar off hides it and its reminder.
                    let mut picked = val(b, "/calendar");
                    if picked.is_empty() {
                        let list = s.calendars(account)?;
                        picked = default_calendar(&list);
                        if !list.is_empty() && list.iter().all(|c| c["canEdit"] == false) {
                            return Err(
                                crate::i18n::tr("You can't add events to that calendar.").into()
                            );
                        }
                    } else {
                        let list = s.calendars(account)?;
                        let c = list
                            .iter()
                            .find(|c| val(c, "/id") == picked)
                            .ok_or(crate::i18n::tr("That calendar is no longer available."))?;
                        if c["canEdit"] == false {
                            return Err(
                                crate::i18n::tr("You can't add events to that calendar.").into()
                            );
                        }
                    }
                    picked
                } else {
                    val(&previous_event, "/calendarId")
                }
            } else {
                String::new()
            };
            // Google or a CalDAV server may keep the task instead of Microsoft.
            let keeper = if kind == "tasks" && source.is_none() {
                let list = val(b, "/details/listName");
                task_sync::keeper(s, account, provider.as_ref(), &task_id, &list)?
            } else {
                None
            };
            if op == "item" {
                v = match kind.as_str() {
                    "tasks" => {
                        let title = required(b, "/title")?;
                        let due = val(b, "/due");
                        let mut value = json!({"title":title,"status":if b["done"]==true{"completed"}else{"notStarted"}});
                        if b["keepDue"] == true {
                            // Completing a task keeps its due date exactly as stored,
                            // time and time zone included.
                            let old = &previous_task;
                            if old["dueDateTime"].is_object() {
                                value["dueDateTime"] = old["dueDateTime"].clone();
                            }
                        } else if !due.is_empty() {
                            NaiveDate::parse_from_str(&due, "%Y-%m-%d")?;
                            value["dueDateTime"] =
                                json!({"dateTime":format!("{due}T00:00:00"),"timeZone":"UTC"});
                        } else if b["id"].is_string() {
                            // An edit is a PATCH: leaving the field out would keep the old date.
                            value["dueDateTime"] = Value::Null;
                        }
                        if b["details"].is_object() {
                            for k in [
                                "body",
                                "categories",
                                "importance",
                                "reminderDateTime",
                                "isReminderOn",
                                "steps",
                                "myDay",
                                "repeat",
                                "listName",
                            ] {
                                if let Some(field) = b["details"].get(k) {
                                    value[k] = field.clone();
                                }
                            }
                            if crate::store::tasks::date(&previous_task) == due
                                && previous_task["dueDateTime"].is_object()
                            {
                                value["dueDateTime"] = previous_task["dueDateTime"].clone();
                            }
                        }
                        if b["snooze"] == true {
                            value["isReminderOn"] = json!(true);
                            value["reminderDateTime"] = json!({"dateTime":(now+chrono::Duration::minutes(10)).format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":"UTC"});
                        }
                        if !outlook || source.is_some() {
                            if let Some(fields) = previous_task.as_object() {
                                for (key, x) in fields {
                                    if value.get(key).is_none() {
                                        value[key] = x.clone();
                                    }
                                }
                            }
                            if value["status"] == "completed"
                                && previous_task["status"] != "completed"
                            {
                                crate::store::tasks::advance(&mut value)?;
                            }
                            if keeper.is_some()
                                && b["details"].is_object()
                                && !task_id.is_empty()
                                && val(b, "/details/listName") != val(&previous_task, "/listName")
                            {
                                return Err(crate::i18n::tr(
                                    "Choose the list when you create a task. It can't be moved later.",
                                )
                                .into());
                            }
                        } else {
                            if b["details"].is_object() {
                                if !task_id.is_empty()
                                    && val(b, "/details/listName")
                                        != val(&previous_task, "/listName")
                                {
                                    return Err(crate::i18n::tr(
                                        "Choose a Microsoft list when creating a task.",
                                    )
                                    .into());
                                }
                                let repeat = val(b, "/details/repeat");
                                if repeat == "Daily" || repeat == "Weekly" {
                                    let day = NaiveDate::parse_from_str(&due, "%Y-%m-%d")?;
                                    let mut pattern =
                                        json!({"type":repeat.to_lowercase(),"interval":1});
                                    if repeat == "Weekly" {
                                        pattern["daysOfWeek"] =
                                            json!([day.format("%A").to_string().to_lowercase()]);
                                        pattern["firstDayOfWeek"] = json!("sunday");
                                    }
                                    value["recurrence"] = json!({"pattern":pattern,"range":{"type":"noEnd","startDate":due}});
                                } else if previous_task["repeat"] == "Weekly"
                                    || previous_task["repeat"] == "Daily"
                                {
                                    value["recurrence"] = Value::Null;
                                }
                            }
                            crate::store::tasks::restore_local(
                                &mut value,
                                if b["details"].is_object() {
                                    &b["details"]
                                } else {
                                    &previous_task
                                },
                            );
                        }
                        if b["details"]["steps"].is_array()
                            && (outlook && source.is_none() || keeper.is_some())
                        {
                            use crate::store::tasks::{identified, rebased, recognized, REFUSED};
                            let now = &previous_task["steps"];
                            // The form knows the steps by their text alone, and may have
                            // been open for a while: what it did to the steps it showed is
                            // done to those there are now.
                            let shown = match &b["details"]["baseSteps"] {
                                Value::Null => now.clone(),
                                shown => recognized(shown, now),
                            };
                            value["steps"] =
                                rebased(&identified(&value["steps"], &shown), &shown, now);
                            if previous_task[REFUSED].is_array() {
                                value[REFUSED] = previous_task[REFUSED].clone();
                            }
                        }
                        value
                    }
                    "people" if b["contact"].is_object() => {
                        required(&b["contact"], "/displayName")?;
                        b["contact"].clone()
                    }
                    "people" => {
                        let item = json!({"displayName":required(b,"/name")?,"emailAddresses":[{"address":required(b,"/email")?}],"companyName":b["company"]});
                        let id = val(b, "/id");
                        match s
                            .record_if_present(account, "people", &id)?
                            .filter(|_| id.starts_with("dav:"))
                        {
                            Some(saved) => crate::contacts::short_edit(item, &saved),
                            None => item,
                        }
                    }
                    "calendar" => {
                        for path in ["/title", "/start", "/end"] {
                            required(b, path)?;
                        }
                        let mut value =
                            crate::calendar::editor::patch(b, &previous_event, outlook)?;
                        if b["teams"] == true {
                            if !outlook
                                || !s.calendars(account)?.iter().any(|c| {
                                    val(c, "/id") == calendar && crate::calendar::supports_teams(c)
                                })
                            {
                                return Err(crate::i18n::tr(
                                    "Teams meetings are unavailable on this calendar.",
                                )
                                .into());
                            }
                            value["isOnlineMeeting"] = json!(true);
                            value["onlineMeetingProvider"] = json!("teamsForBusiness");
                        }
                        if b["attendees"].is_string()
                            && value["attendees"].as_array().is_some_and(|a| !a.is_empty())
                            && provider.is_none()
                        {
                            return Err(crate::i18n::tr("Inviting people needs a connected mailbox to send the invitations from.").into());
                        }
                        value
                    }
                    _ => return Err(crate::i18n::tr("Unsupported collection.").into()),
                };
                if b["id"].is_string() {
                    v["id"] = b["id"].clone();
                }
            }
            if let Some(mail) = source {
                let date = crate::store::tasks::date(&v);
                let command = if op == "remove-item" {
                    "Clear flag"
                } else if v["status"] == "completed" {
                    "Mark complete"
                } else if date.is_empty() {
                    crate::i18n::tr("Flag no date")
                } else {
                    "Flag custom"
                };
                let change = crate::workspace::follow_up(
                    command,
                    chrono::Local::now().date_naive(),
                    NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok(),
                )?;
                if op == "item" && v["status"] != "completed" {
                    s.save_item(account, "flag-details", v)?;
                } else if s
                    .record_if_present(account, "flag-details", &task_id)?
                    .is_some()
                {
                    s.remove(account, "flag-details", &task_id)?;
                }
                if command != "Flag custom" || date != crate::store::tasks::date(&previous_task) {
                    s.user_mail_action(account, mail, &change)?;
                }
                tracing::debug!("flag task updated");
                return Ok(json!({"ok":true}));
            }
            let caldav_event = kind == "calendar" && !outlook && calendar.starts_with("dav:");
            if caldav_event {
                s.dav_settings(account)?
                    .ok_or(crate::i18n::tr("Connect CalDAV first."))?;
                s.calendars(account)?
                    .iter()
                    .find(|c| c["id"] == calendar && c["canEdit"] == true)
                    .ok_or(crate::i18n::tr("This calendar cannot be changed."))?;
            }
            let contact_id = if op == "item" {
                val(&v, "/id")
            } else {
                id.clone()
            };
            let carddav_contact = kind == "people"
                && provider.as_ref().is_some_and(crate::contacts::dav)
                && (contact_id.is_empty()
                    || contact_id.starts_with("dav:")
                    || s.organizer_pending(account, "people", &contact_id)?);
            if kind == "people" && contact_id.starts_with("dav:") && !carddav_contact {
                return Err(crate::i18n::tr(
                    "Configure a CardDAV address book or use a Microsoft account.",
                )
                .into());
            }
            let merging = kind == "people" && op == "item" && b["mergeSource"].is_object();
            // What the merged contact must hold, from both contacts in full.
            let mut expected = crate::contacts::Contact::default();
            if merging {
                use crate::contacts::{hydrated, merge_records, Contact};
                // Refuse a stale merge before anything reaches a server.
                let (primary, source) = (&b["mergePrimary"], &b["mergeSource"]);
                let source_id = required(source, "/id")?;
                let stored = |id: &str| s.record_if_present(account, "people", id);
                let fresh = primary.is_object()
                    && source_id != contact_id
                    && stored(&contact_id)?.as_ref() == Some(primary)
                    && stored(&source_id)?.as_ref() == Some(source);
                let whole = merge_records(&hydrated(primary), &hydrated(source));
                expected = Contact::from_item(&whole);
                let whole = [primary, source].iter().all(|r| !r["davCard"].is_string())
                    || expected.kept_in(&Contact::from_item(&v));
                if !fresh || !whole {
                    tracing::warn!(
                        event = "contacts.merge_refused",
                        reason = if fresh { "unhydrated" } else { "stale" }
                    );
                    return Err(crate::i18n::tr("Contact changed. Review duplicates again.").into());
                }
            }
            // Reminders, repeats and My Day are kept here: nobody else is told.
            let keeper = match keeper {
                Some(keeper)
                    if op == "item"
                        && !task_id.is_empty()
                        && !task_sync::sends(keeper, &v, &previous_task)
                        && !s.organizer_pending(account, "tasks", &task_id)? =>
                {
                    None
                }
                keeper => keeper,
            };
            // Kept to be sent later, instead of an answer from the server.
            let mut deferred = None;
            let mut steps_note = None;
            if let Some(c) = provider
                .as_ref()
                .filter(|_| outlook || carddav_contact || caldav_event || keeper.is_some())
            {
                let target = if op == "item" {
                    val(&v, "/id")
                } else {
                    id.clone()
                };
                let queued = s.organizer_pending(account, &kind, &target)?
                    || merging
                        && s.organizer_pending(account, &kind, &val(b, "/mergeSource/id"))?;
                let mut request = json!({"op":"organizer","kind":kind,"id":if op=="item"{val(&v,"/id")}else{id.clone()},"remove":op=="remove-item","body":v});
                if outlook && kind == "people" && op == "item" {
                    crate::contacts::fold_for_microsoft(&mut request["body"]);
                }
                if caldav_event {
                    request["provider"] = json!("caldav");
                    request["body"] = caldav::edited(&v);
                    if op == "item" && b["seriesMasterId"].is_string() {
                        let master = s.record(account, "calendar", &val(b, "/seriesMasterId"))?;
                        request["occurrence"] = series::part(&master, b, "this")?;
                        if !crate::calendar::is_series_master(&previous_event) {
                            request["occurrence"]["shown"] = caldav::edited(&previous_event);
                        }
                    }
                } else if carddav_contact {
                    request["provider"] = json!("carddav");
                }
                if !calendar.is_empty() {
                    request["calendar"] = json!(calendar);
                }
                if kind == "calendar" && b["room"].is_object() && op == "item" {
                    request["roomCheck"] = json!({"address":b["room"]["address"],"start":b["start"],"end":b["end"],
                            "occurrences":crate::calendar::horizon::occurrences(b)});
                }
                if kind == "calendar" && !previous_event.is_null() {
                    if !queued
                        && b.get("etag").is_some()
                        && crate::calendar::revision(&previous_event).is_null()
                    {
                        return Err(crate::i18n::tr(
                            "This event changed remotely. Refresh and reopen it before editing.",
                        )
                        .into());
                    }
                    request["etag"] = crate::calendar::revision(&previous_event);
                }
                if carddav_contact && !contact_id.is_empty() {
                    // A merge changes the very version it was checked against.
                    let saved = if merging {
                        b["mergePrimary"].clone()
                    } else {
                        s.record(account, "people", &contact_id)?
                    };
                    request["davCard"] = saved["davCard"].clone();
                    request["davEtag"] = saved["davEtag"].clone();
                    request["verify"] = json!(merging);
                    // Where the record differs from its card, neither is lost.
                    let mut seen = crate::contacts::hydrated(&saved);
                    if let Some(fields) = seen.as_object_mut() {
                        for key in ["davCard", "davEtag", "photoPng", "vcard"] {
                            fields.remove(key);
                        }
                    }
                    request["davSeen"] = seen;
                }
                // Patching the schedule or start unnecessarily can reset exceptions.
                if kind == "calendar" && b["keepSchedule"] == true {
                    for (key, previous) in [("start", "previousStart"), ("end", "previousEnd")] {
                        let instant =
                            |time: &Value| crate::calendar::instants(&Utc, &json!({"start":time}));
                        if instant(&b[previous]).is_some_and(|old| Some(old) == instant(&v[key])) {
                            if let Some(body) = request["body"].as_object_mut() {
                                body.remove(key);
                            }
                        }
                    }
                }
                if kind == "tasks" {
                    request["listId"] = previous_task["listId"].clone();
                    request["listName"] = previous_task["listName"].clone();
                    if task_id.is_empty() {
                        request["listName"] = v["listName"].clone();
                    }
                    if let Some(body) = request["body"].as_object_mut() {
                        for k in crate::store::tasks::EXTRA.into_iter().chain(["listName"]) {
                            body.remove(k);
                        }
                    }
                    if let Some(keeper) = keeper {
                        task_sync::request(&mut request, keeper, &v, &previous_task);
                    }
                    if op == "item"
                        && b["details"]["steps"].is_array()
                        && crate::store::tasks::steps_to_send(
                            &v["steps"],
                            crate::store::tasks::on_server(&previous_task),
                        )
                    {
                        request["body"]["steps"] = v["steps"].clone();
                        request["base"] =
                            json!({"steps":crate::store::tasks::on_server(&previous_task)});
                    }
                }
                let previous = if target.is_empty() {
                    Value::Null
                } else {
                    s.record_if_present(account, &kind, &target)?
                        .unwrap_or_default()
                };
                // CalDAV takes no invitations from here: told now, not once it is sent.
                let invites =
                    caldav_event && v["attendees"].as_array().is_some_and(|a| !a.is_empty());
                let deferrable = !invites && organizer_queue::deferrable(b, &previous);
                if queued && !deferrable {
                    return Err(crate::i18n::tr(
                        "This item still waits to sync. Try again when it has synced.",
                    )
                    .into());
                }
                if (deferrable || caldav_event || keeper.is_some())
                    && val(&request, "/id").is_empty()
                {
                    request["operation"] = json!(uuid::Uuid::new_v4().to_string());
                }
                // A change to an item that waits joins it, in order.
                let mut sent = !queued && !crate::connectivity::POLICY.paused();
                let answer = if queued {
                    None
                } else {
                    match organizer_queue::ask_now(s, account, c, request.clone()) {
                        Ok(answer) => Some(answer),
                        Err(e) if deferrable && organizer_queue::may_wait(e.as_ref()) => {
                            sent = sent && organizer_queue::unsettles(e.as_ref());
                            steps_note = organizer_queue::waits_for(e.as_ref());
                            None
                        }
                        Err(e) => return Err(e),
                    }
                };
                let mut result = match answer {
                    Some(answer) => answer,
                    None => {
                        if merging {
                            // The duplicate goes only once the server is seen to have all of this.
                            request["verify"] = json!(true);
                            request["mergeExpected"] = request["body"].clone();
                        }
                        deferred = Some(organizer_queue::waiting(
                            account, &kind, &request, &previous, sent,
                        )?);
                        // Shown as it will be once sent.
                        let mut shown = if previous.is_object() {
                            previous
                        } else {
                            json!({})
                        };
                        if let (Some(shown), Some(changes)) = (shown.as_object_mut(), v.as_object())
                        {
                            shown.extend(changes.clone());
                            // The card doesn't have the change yet, and would bring back what it took away.
                            shown.remove("davCard");
                            shown.remove("davEtag");
                        }
                        shown
                    }
                };
                if kind == "tasks" && op == "item" {
                    use crate::store::tasks::{on_server, restore_local, same_steps, REFUSED};
                    let sent = deferred.is_none() && request["body"]["steps"].is_array();
                    let mut steps = v["steps"].clone();
                    let mut known = on_server(&previous_task).clone();
                    let left =
                        organizer_queue::take_steps_left(&mut result, &mut steps, &mut known, sent);
                    // As the server has them now, with those added elsewhere.
                    let theirs = result.get("steps").filter(|_| deferred.is_none()).cloned();
                    restore_local(&mut result, &v);
                    if let Some(theirs) = theirs {
                        result["steps"] = theirs;
                    }
                    if sent {
                        // Taken now, or on their way: no longer only here.
                        if let Some(fields) = result.as_object_mut() {
                            fields.remove(REFUSED);
                        }
                    }
                    if left.is_some() && steps.is_array() {
                        result["steps"] = steps.clone();
                    }
                    match left {
                        Some(organizer_queue::StepsLeft::Wait) => {
                            let now = Utc::now().timestamp();
                            deferred = Some(organizer_queue::steps_later(
                                account, &result, &steps, &known, now,
                            )?);
                        }
                        Some(organizer_queue::StepsLeft::Refused) => {
                            // Kept as the user left them, however often the list is refreshed.
                            result[REFUSED] = json!(known.as_array().cloned().unwrap_or_default());
                            if !same_steps(&steps, &previous_task["steps"]) {
                                steps_note = Some(organizer_queue::steps_refused());
                            }
                        }
                        None => {}
                    }
                }
                v = result;
                if kind == "calendar" && op == "item" && b["recurrence"].is_object() {
                    // Graph owns the expansion. Caching its master alongside calendarView
                    // would resurrect cancellations and synthesize uneditable IDs.
                    // One that is here already must not go on as it was.
                    if outlook && !target.is_empty() {
                        // A new rule alone goes without the times, and
                        // resets the single dates as new times do.
                        let same_dates = ["start", "end", "recurrence"]
                            .iter()
                            .all(|field| request["body"][*field].is_null());
                        series::saved_here(s, account, &target, &v, same_dates)?;
                    }
                    drop(_ev_lock);
                    if refresh_organizer_range(s, account, "calendar", b.get("visible")).is_err() {
                        return Ok(
                            json!({"ok":true,"note":crate::i18n::tr("Series saved. Refresh to load the updated occurrences.")}),
                        );
                    }
                    // Said where the room is not known to be free on every date.
                    let room = b["room"].is_object();
                    let last = crate::calendar::horizon::checked_until(b).filter(|_| room);
                    let note = match last {
                        Some(last) => crate::i18n::tr1(
                            "Recurring series saved. The room was checked for dates up to {}, not for later ones.",
                            &crate::calendar::editor::preferences().date_label(last),
                        ),
                        None => crate::i18n::tr("Recurring series saved.").to_owned(),
                    };
                    return Ok(json!({"ok":true,"note":note}));
                }
                if kind == "calendar" && b["seriesMasterId"].is_string() {
                    v["seriesMasterId"] = b["seriesMasterId"].clone();
                    if v["originalStart"].is_null() {
                        v["originalStart"] = b["originalStart"].clone();
                    }
                }
            }
            // A partial PATCH response (including an empty 204) must not
            // discard fields we deliberately left off the wire.
            if outlook && kind == "calendar" && op == "item" && !existing_event_id.is_empty() {
                let mut old = previous_event;
                if let (Some(record), Some(changes)) = (old.as_object_mut(), v.as_object()) {
                    record.extend(changes.clone());
                    v = old;
                }
            }
            // Every other mailbox tells the people invited by mail.
            let mut warning = steps_note;
            if let Some(c) = provider
                .as_ref()
                .filter(|_| !outlook && !caldav_event && kind == "calendar")
            {
                warning = meetings::organize(
                    s,
                    account,
                    c,
                    &if op == "item" {
                        val(&v, "/id")
                    } else {
                        id.clone()
                    },
                    op == "remove-item",
                    &mut v,
                )?;
            }
            // Microsoft names the calendar it chose when Bareed had none to name.
            let calendar = if calendar.is_empty() {
                val(&v, "/calendarId")
            } else {
                calendar
            };
            if op == "item" && !calendar.is_empty() {
                v["calendarId"] = json!(calendar);
                if let Some(c) = s
                    .calendars(account)?
                    .iter()
                    .find(|c| val(c, "/id") == calendar)
                {
                    v["calendarName"] = c["name"].clone();
                    let color = crate::calendar::color(&val(c, "/color"), &val(c, "/hexColor"));
                    v["calendarColor"] = json!(color.map(crate::calendar::hex).unwrap_or_default());
                }
            }
            if op == "remove-item" {
                // An occurrence Microsoft named may have its series here too.
                let on_graph = if outlook && kind == "calendar" {
                    s.record_if_present(account, "calendar", &id)?
                } else {
                    None
                };
                let gap = on_graph
                    .as_ref()
                    .map(|one| series::gap(s, account, one))
                    .transpose()?
                    .flatten();
                let own = kind == "calendar" && !outlook && !caldav_event;
                if own || on_graph.is_some_and(|one| crate::calendar::is_series_master(&one)) {
                    meetings::drop_occurrences(s, account, &id)?;
                }
                if let Some(change) = deferred.take() {
                    s.queue_organizer(change, None)?;
                    if let Some(gap) = gap {
                        s.save_item(account, "calendar", gap)?;
                    }
                    let note = warning.unwrap_or_else(|| {
                        crate::i18n::tr(
                            "Saved on this computer. It will sync when you're back online.",
                        )
                        .to_owned()
                    });
                    return Ok(json!({"ok":true,"queued":true,"note":note}));
                }
                if !(own && meetings::leave_empty(s, account, &id)?) {
                    s.remove(account, &kind, &id)?;
                }
                if let Some(gap) = gap {
                    s.save_item(account, "calendar", gap)?;
                }
            } else {
                if kind == "people" {
                    // Preserve or apply local contact photo without altering Graph payloads.
                    if let Some(photo) = b.get("photoPng") {
                        if let Some(s_val) = photo.as_str().filter(|p| !p.is_empty()) {
                            v["photoPng"] = json!(s_val);
                        } else if let Some(obj) = v.as_object_mut() {
                            obj.remove("photoPng");
                        }
                    } else if let Some(cid) = b["id"].as_str().filter(|s| !s.is_empty()) {
                        if let Ok(existing) = s.record(account, "people", cid) {
                            if let Some(p) = existing["photoPng"].as_str().filter(|p| !p.is_empty())
                            {
                                v["photoPng"] = json!(p);
                            }
                            if let Some(vc) = existing["vcard"].as_str().filter(|p| !p.is_empty()) {
                                v["vcard"] = json!(vc);
                            }
                        }
                    }
                }
                if let Some(change) = deferred.take_if(|_| merging) {
                    let source = &b["mergeSource"];
                    let mut delete =
                        json!({"id":required(source, "/id")?,"remove":true,"merged":true});
                    for field in ["davCard", "davEtag"] {
                        if !source[field].is_null() {
                            delete[field] = source[field].clone();
                        }
                    }
                    delete["provider"] = json!(change.provider);
                    let delete = organizer_queue::waiting(account, &kind, &delete, source, false)?;
                    s.queue_contact_merge(change, v, delete, source)?;
                    return Ok(
                        json!({"ok":true,"queued":true,"note":crate::i18n::tr("Saved on this computer. It will sync when you're back online.")}),
                    );
                }
                if merging {
                    // Never remove a source if the provider dropped any email.
                    // A CardDAV answer is the card read back from the server:
                    // it must hold what was previewed and all of both cards.
                    let source = &b["mergeSource"];
                    let source_id = required(source, "/id")?;
                    let saved = v["emailAddresses"].as_array().cloned().unwrap_or_default();
                    let complete =
                        b["contact"]["emailAddresses"]
                            .as_array()
                            .is_some_and(|emails| {
                                emails.iter().all(|e| {
                                    saved.iter().any(|a| {
                                        val(a, "/address").eq_ignore_ascii_case(&val(e, "/address"))
                                    })
                                })
                            })
                            && (!carddav_contact || {
                                let stored = crate::contacts::Contact::from_item(&v);
                                expected.kept_in(&stored)
                                    && crate::contacts::Contact::from_item(&b["contact"])
                                        .kept_in(&stored)
                            });
                    s.save_item(account, &kind, v)?;
                    if !complete || s.record(account, "people", &source_id)? != *source {
                        tracing::warn!(
                            event = "contacts.merge_refused",
                            reason = if complete { "stale" } else { "incomplete" }
                        );
                        return Err(
                            crate::i18n::tr("Contact changed. Review duplicates again.").into()
                        );
                    }
                    // Left on the server, the next sync would bring it back.
                    let dav = source_id.starts_with("dav:");
                    let owner = provider
                        .as_ref()
                        .filter(|c| outlook || dav && crate::contacts::dav(c));
                    if let Some(c) = owner {
                        let mut request =
                            json!({"op":"organizer","kind":"people","id":source_id,"remove":true});
                        if dav {
                            request["merged"] = json!(true);
                            request["davCard"] = source["davCard"].clone();
                            request["davEtag"] = source["davEtag"].clone();
                        }
                        let answer = call(s, c, request);
                        // The provider process has no log of its own.
                        let refused = answer.as_ref().ok().and_then(|v| v["refused"].as_str());
                        if let Some(reason) = refused {
                            tracing::warn!(
                                event = "carddav.delete_refused",
                                reason = match reason {
                                    "changed" => "changed",
                                    "weak_etag" => "weak_etag",
                                    "missing_etag" => "missing_etag",
                                    _ => "rejected",
                                },
                                status = answer.as_ref().ok().and_then(|v| v["status"].as_u64()),
                                merged = true
                            );
                        }
                        if answer.is_err() || refused.is_some() {
                            // The survivor is saved. The duplicate stays here
                            // too, or the next sync would bring it back.
                            tracing::warn!(event = "contacts.merge_duplicate_retained", dav);
                            return Err(crate::i18n::tr("The merged contact was saved, but the duplicate could not be removed safely. Refresh and review duplicates again.").into());
                        }
                    }
                    s.remove(account, "people", &source_id)?;
                    tracing::info!(event = "contacts.merged", remote = owner.is_some(), dav);
                } else if let Some(change) = deferred.take() {
                    s.queue_organizer(change, Some(v))?;
                    let note = warning.unwrap_or_else(|| {
                        crate::i18n::tr(
                            "Saved on this computer. It will sync when you're back online.",
                        )
                        .to_owned()
                    });
                    return Ok(json!({"ok":true,"queued":true,"note":note}));
                } else {
                    s.save_item(account, &kind, v)?;
                }
            }
            if let Some(warning) = warning {
                return Ok(json!({"ok":true,"note":warning}));
            }
            if kind == "calendar" && op == "item" {
                if b["seriesMasterId"].is_string() {
                    return Ok(json!({"ok":true,"note":crate::i18n::tr("Occurrence saved.")}));
                }
                if b["recurrence"].is_object() {
                    return Ok(
                        json!({"ok":true,"note":crate::i18n::tr("Recurring series saved.")}),
                    );
                }
            }
        }
        // "keep" writes a copy of the changes beside Drafts, see `store::unsaved_copy`.
        "send" | "draft" | "keep" => {
            let mut draft = if op == "send" && req["fromSavedDraft"] == true {
                let saved = s.record(account, "drafts", &id)?;
                if saved["revision"] != req["revision"] {
                    return Err(crate::i18n::tr(crate::store::STALE_DRAFT).into());
                }
                saved
            } else {
                b.clone()
            };
            if op == "send" {
                let to = required(&draft, "/to")?;
                for field in ["to", "cc", "bcc"] {
                    let addresses =
                        crate::provider::mime::recipients(draft[field].as_str().unwrap_or(""))?;
                    if field == "to" && addresses.is_empty() {
                        return Err(crate::i18n::tr("Enter a recipient.").into());
                    }
                }
                if !to.contains('@')
                    || ["to", "cc", "bcc", "subject"]
                        .iter()
                        .any(|k| draft[*k].as_str().unwrap_or("").contains(['\r', '\n']))
                {
                    return Err(crate::i18n::tr("Check the recipients and subject.").into());
                }
            }
            let forward = draft["forwardSource"].is_string();
            // The session supplies this separately from saved draft data. Read the
            // original from its mailbox, but never reuse provider IDs across accounts.
            let source_account = req["sourceAccount"].as_str().unwrap_or(account);
            let mut base = prepare_source(s, source_account, &mut draft)?;
            let fields = draft
                .as_object_mut()
                .ok_or(crate::i18n::tr("Malformed draft."))?;
            if source_account != account {
                for key in ["protonParent", "protonAction", "replyRemote", "afterReply"] {
                    fields.remove(key);
                }
            }
            for key in ["quoteSource", "forwardSource", "includeOriginal"] {
                fields.remove(key);
            }
            let retry = fields.remove("retrySaved") == Some(Value::Bool(true));
            let mut plan = fields.remove("attachmentPlan");
            if forward && plan.is_none() {
                draft["attachments"] = Value::Array(std::mem::take(&mut base));
            }
            // A draft saved before (or a send that failed and kept it) holds the
            // files in the order the form lists them.
            // A save of an existing draft names the revision its form started
            // from (none for drafts stored before revisions: 0). The store
            // checks it again inside the write.
            let needs_edit = op == "send" && req["edited"] != true;
            // Retry, a day after a message may have been sent and still isn't in Sent
            // on a server that keeps its own Sent copy, or explicitly confirmed otherwise.
            let again = req["sendAgain"] == true;
            let confirmed = req["confirmed"] == true;
            const CHECK_SENT: &str =
                "Check Sent, then explicitly edit the draft before sending again.";
            let note_requires_edit =
                |d: &Value| d["deliveryNote"].is_string() && d["deliveryNeverSent"] != true;
            if needs_edit && !again && note_requires_edit(&draft) {
                return Err(CHECK_SENT.into());
            }
            if draft["id"].is_string() {
                let expected = draft["revision"].as_u64().unwrap_or(0);
                draft["revision"] = json!(expected);
                if let Some(saved) = draft["id"]
                    .as_str()
                    .and_then(|id| s.record(account, "drafts", id).ok())
                {
                    let allowed = again
                        && (send_again_offered(&saved, now.timestamp())
                            || (confirmed && send_again_needs_confirmation(&saved)));
                    if needs_edit && note_requires_edit(&saved) && !allowed {
                        return Err(CHECK_SENT.into());
                    }
                    if saved["serverSchedule"].is_string() {
                        return Err(crate::i18n::tr(
                            "Check delivery in Scheduled before editing or resending.",
                        )
                        .into());
                    }
                    if saved["undoSend"] == true && req["bypassUndo"] != true {
                        return Err(crate::i18n::tr(
                            "This message is waiting to send. Choose Undo to edit it.",
                        )
                        .into());
                    }
                    if op == "draft"
                        && req["autosave"] == true
                        && (saved["delivery"].is_string()
                            || saved["outbox"] == true
                            || saved["sendAt"].is_number())
                    {
                        return Err(crate::i18n::tr(
                            "This draft is already being sent or scheduled.",
                        )
                        .into());
                    }
                    if op != "keep" && saved["revision"].as_u64().unwrap_or(0) != expected {
                        return Err(crate::i18n::tr(crate::store::STALE_DRAFT).into());
                    }
                    if !draft["editorText"].is_string()
                        && !saved["editorText"].is_string()
                        && draft["body"] == saved["body"]
                        && saved["html"].is_string()
                    {
                        draft["html"] = saved["html"].clone();
                    }
                    if draft["quoted"] == true && !draft["quoteHtml"].is_string() {
                        draft["quoteHtml"] = saved["quoteHtml"].clone();
                        draft["quoteText"] = saved["quoteText"].clone();
                    }
                    draft["protonDraft"] = saved["protonDraft"].clone();
                    if !saved["serverDrafts"].is_null() {
                        draft["serverDrafts"] = saved["serverDrafts"].clone();
                    }
                    if !saved["serverDraftTags"].is_null() {
                        draft["serverDraftTags"] = saved["serverDraftTags"].clone();
                    }
                    base = saved["attachments"].as_array().cloned().unwrap_or_default();
                    // Graph-only related files were fetched when the forwarded draft was
                    // first saved or autosaved (removing `forwardSource`). Preserve those
                    // hidden inline parts on every subsequent save or send while the quote
                    // remains included, even if the original source message is gone.
                    if draft["quoted"] == true {
                        let _ = retry;
                        let ids =
                            crate::pictures::references(draft["quoteHtml"].as_str().unwrap_or(""));
                        if let Some(entries) = plan.as_mut().and_then(Value::as_array_mut) {
                            for file in &base {
                                if file["fetchedInline"] == true
                                    && crate::pictures::inline_id(file)
                                        .is_some_and(|id| ids.contains(&id.to_ascii_lowercase()))
                                    && !entries.iter().any(|e| e["keep"] == file["fileId"])
                                {
                                    entries.push(json!({"keep":file["fileId"]}));
                                }
                            }
                        }
                    }
                }
            } else if let Some(fields) = draft.as_object_mut() {
                fields.remove("revision");
            }
            if let Some(plan) = plan {
                let plan = plan
                    .as_array()
                    .ok_or(crate::i18n::tr("Malformed attachment list."))?;
                draft["attachments"] = json!(crate::attachments::resolve(plan, base)?);
            } else if let Some(files) = draft.get_mut("attachments").and_then(Value::as_array_mut) {
                crate::attachments::check_send_size(files)?;
                crate::attachments::ensure_ids(files);
            }
            crate::compose::finish(&mut draft)?;
            for field in [
                "moreText",
                "textPart",
                "attachmentsCached",
                "attachmentList",
            ] {
                crate::store::remove_field(&mut draft, field);
            }
            let config = s.config(account)?;
            if op == "send" {
                crate::provider::delivery::validate(&config, &draft)?;
            }
            let due = req["due"] == true;
            if let Some(source) = draft["replySource"].as_str().filter(|_| !due) {
                if let Ok(m) = s.record(source_account, "Mail", source) {
                    if source_account == account {
                        draft["replyRemote"] = m["remote"].clone();
                    }
                    draft["inReplyTo"] = m["internetMessageId"].clone();
                    let refs = format!(
                        "{} {}",
                        val(&m, "/references"),
                        val(&m, "/internetMessageId")
                    );
                    draft["references"] = json!(refs.trim());
                }
            }
            if source_account != account {
                if let Some(fields) = draft.as_object_mut() {
                    fields.remove("replySource");
                    fields.remove("replyMethod");
                }
            }
            // A message from the Outbox stays there until it goes or is edited.
            let outbox_item = op == "send" && (draft["outbox"] == true || req["outbox"] == true);
            // Every automatic attempt and Retry keeps the Message-ID. A message
            // the user submits again, perhaps edited, is a new one: with the old
            // ID some servers would drop it unseen.
            if !due {
                if let Some(fields) = draft.as_object_mut() {
                    fields.remove("messageId");
                }
            }
            if op == "send" && !draft["messageId"].is_string() && !draft["rawMime"].is_string() {
                let domain = val(&config, "/email")
                    .rsplit_once('@')
                    .map(|(_, d)| d.to_owned())
                    .unwrap_or_default();
                let domain = if domain.is_empty() || domain.contains(['<', '>', '\r', '\n', ' ']) {
                    "bareed.localhost".to_owned()
                } else {
                    domain
                };
                draft["messageId"] = json!(format!("<{}@{}>", crate::store::uid(), domain));
            }
            if !due {
                let at = draft["sendAt"].take();
                crate::timed::clear_schedule(&mut draft);
                if op == "send" && at.is_number() {
                    draft["sendAt"] = at;
                }
            }
            let scheduled = !due && op == "send" && draft["sendAt"].is_number();
            // Recheck the final recipient set on every retry, including undo-send.
            // Nothing protected enters Graph's JSON draft/upload/scheduling path.
            let mut config = config;
            if op == "send" && crate::provider::protection::requested(&draft) {
                use base64::Engine;
                if config["provider"] == "outlook" && (scheduled || req["replacement"] == true) {
                    return Err(crate::i18n::tr(
                        "Send protected Microsoft mail now. Server scheduling is unavailable.",
                    )
                    .into());
                }
                let wire = crate::provider::protection::protect(
                    &config,
                    &draft,
                    &s.protection_keys(account)?.0,
                )?;
                let encoded = base64::engine::general_purpose::STANDARD.encode(wire);
                if config["provider"] == "outlook" {
                    crate::provider::graph::check_protected_size(&encoded)?;
                }
                config["protectedWire"] = json!(encoded);
            }
            // Set until the provider says the message leaves next: cut off
            // before that, it certainly wasn't sent. Server-side scheduling
            // keeps its own checkpoint, while Outlook still checkpoints draft
            // tags and leftover server drafts on every send/schedule path.
            let track_handover = op == "send"
                && !scheduled
                && config["provider"] != "sample"
                && !(req["replacement"] == true && config["provider"] == "outlook");
            let steps = track_handover || (op == "send" && config["provider"] == "outlook");
            if let Some(fields) = draft.as_object_mut() {
                fields.remove("handover");
                if track_handover {
                    fields.insert("handover".into(), json!(false));
                }
            }
            let reply_order = req["replyOrder"]
                .as_u64()
                .unwrap_or_else(crate::store::undo_order);
            if scheduled && draft["afterReply"].is_object() {
                return Err(crate::i18n::tr("Quick step replies must be sent immediately.").into());
            }
            if scheduled {
                crate::timed::future(&draft["sendAt"], now)?;
            }
            let undo_delay = if op == "send"
                && !due
                && !outbox_item
                && req["replacement"] != true
                && req["bypassUndo"] != true
                && !req["acceptKeyChanges"].is_object()
                && draft["ruleSend"] != true
            {
                s.undo_send_seconds()
            } else {
                0
            };
            if undo_delay > 0 {
                let until = now.timestamp().saturating_add(i64::from(undo_delay));
                if scheduled {
                    draft["undoScheduledAt"] = draft["sendAt"].clone();
                }
                if draft["afterReply"].is_object() {
                    draft["undoReplyOrder"] = json!(reply_order);
                }
                draft["undoSend"] = json!(true);
                draft["undoSendUntil"] = json!(until);
                draft["sendAt"] = json!(until);
                draft = s.store_item(account, "drafts", draft, false)?;
                return Ok(json!({
                    "undoSend": true,
                    "id": draft["id"],
                    "revision": draft["revision"],
                    "until": until,
                    "delaySeconds": undo_delay,
                    "account": account,
                    "subject": val(&draft, "/subject"),
                    "scheduledAt": draft["undoScheduledAt"],
                }));
            }
            let local_schedule = scheduled && config["provider"] != "outlook";
            let started_at = clock();
            if op == "send" && !local_schedule {
                draft["sendStartedAt"] = json!(started_at.timestamp());
            }
            let copies: Vec<String> = req["copies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if op == "keep" {
                s.keep_copy(account, &required(&req, "/copy")?, &copies, &draft)?;
                return Ok(json!({"kept":true}));
            }
            let claim = op == "send" && !local_schedule;
            draft = match s.store_draft(account, draft, claim, &copies, req["byItself"].as_str()) {
                Err(e) if e.to_string() == crate::store::unsaved_copy::HELD => {
                    return Ok(json!({"held":true}))
                }
                stored => stored?,
            };
            if local_schedule {
                return Ok(json!({"scheduled":true,"id":draft["id"],"revision":draft["revision"]}));
            }
            let id = required(&draft, "/id")?;
            let revision = draft["revision"].clone();
            // The message is stored as being sent, and the next start looks after it. An error
            // alone would leave a form open that knows of no stored draft: its next save
            // would be a second one that says nothing about this.
            let not_recorded = || {
                // As `Store::open` decides it: what never left goes again by itself.
                let never_left = !scheduled
                    && s.record(account, "drafts", &id).is_ok_and(|d| {
                        d["delivery"] == "sending"
                            && d["handover"] == false
                            && d["ruleSend"] != true
                    });
                let error = if scheduled {
                    crate::i18n::tr("This message may have been scheduled, but Bareed could not store the result. Check Drafts and Sent in Outlook before sending it again.")
                } else if never_left {
                    crate::i18n::tr("This message was not sent, and Bareed could not store that. It sends the message by itself after you start Bareed again, so do not write it again.")
                } else {
                    crate::i18n::tr("This message may have been sent, but Bareed could not store the result. Check Sent before sending it again.")
                };
                json!({
                    "error": error,
                    "draftId": id,
                    "revision": revision,
                    "uncertain": true,
                    "neverLeft": never_left,
                })
            };
            if op == "draft" {
                if config["provider"] == "proton-native" && req["autosave"] != true {
                    let mut outbound = draft.clone();
                    if let Some(obj) = outbound.as_object_mut() {
                        obj.remove("avatarProvenance");
                    }
                    let saved = match call(s, &config, json!({"op":"draft","body":outbound})) {
                        Ok(v) => v,
                        Err(e) => {
                            return Ok(
                                json!({"draftId":id,"revision":revision,"error":crate::i18n::tr1("Draft saved locally. Proton sync failed. {}", &e)}),
                            )
                        }
                    };
                    draft["protonDraft"] = saved["protonDraft"].clone();
                    if !saved["serverDrafts"].is_null() {
                        draft["serverDrafts"] = saved["serverDrafts"].clone();
                    }
                    if !saved["serverDraftTags"].is_null() {
                        draft["serverDraftTags"] = saved["serverDraftTags"].clone();
                    }
                    let saved = s.store_item(account, "drafts", draft, false)?;
                    return Ok(json!({"id":id,"revision":saved["revision"],"protonSaved":true}));
                }
                return Ok(json!({"id":id,"revision":revision}));
            }

            let local = config["provider"] == "sample";
            let accepted_proton_keys =
                crate::proton_keys::parse_accept_map(&req["acceptKeyChanges"]);
            let mut proton_key_changes: Option<Vec<crate::proton_keys::KeyChange>> = None;
            let result = if local {
                json!({"ok":true})
            } else {
                let mut outbound = draft.clone();
                if let Some(obj) = outbound.as_object_mut() {
                    obj.remove("avatarProvenance");
                }
                if outbound["plainTextOnly"] == true {
                    if let Some(files) = outbound["attachments"].as_array_mut() {
                        files.retain(|f| crate::pictures::inline_id(f).is_none());
                    }
                }
                match Transport::open(
                    s,
                    &config,
                    json!({"op":"send","body":outbound,"checkpoint":scheduled || req["replacement"] == true,"due":due,"replacement":req["replacement"] == true,"steps":steps}),
                ) {
                    Ok(mut t) => {
                        let mut accepted = false;
                        let mut _saving_sent = None;
                        let mut follow = || -> Result<Value> {
                            loop {
                                let event = t.read()?;
                                if let Some(observed_val) = event.get("checkProtonKeys") {
                                    let observed =
                                        crate::proton_keys::parse_observed_map(observed_val);
                                    match s.check_and_save_proton_key_pins(
                                        account,
                                        &observed,
                                        &accepted_proton_keys,
                                    )? {
                                        crate::proton_keys::PinDecision::Proceed { .. } => {
                                            t.write(&json!({"continue":true}))?;
                                        }
                                        crate::proton_keys::PinDecision::Changed(changes) => {
                                            let note = crate::proton_keys::delivery_note(&changes);
                                            proton_key_changes = Some(changes);
                                            t.write(&json!({"continue":false,"error":note}))?;
                                        }
                                    }
                                    continue;
                                }
                                if let Some(remote) = event["prepared"].as_str() {
                                    if config["provider"] == "proton-native" {
                                        s.checkpoint_proton(account, &id, remote)?;
                                    } else {
                                        s.checkpoint_send(account, &id, remote)?;
                                    }
                                } else if event["handover"] == true
                                    || event["serverDraft"].is_string()
                                    || event["serverDraftRemoved"].is_string()
                                    || event["serverDraftTag"].is_string()
                                    || event["serverDraftTagRemoved"].is_string()
                                {
                                    s.checkpoint_step(account, &id, &event)?;
                                } else if event["accepted"] == true {
                                    // Sent, whatever becomes of its Sent copy.
                                    // Hold the in-memory Sent-copy guard before settling so
                                    // closing right after acceptance still warns the user.
                                    accepted = true;
                                    _saving_sent = Some(s.begin_saving_sent());
                                    let _ = s.finish_send(account, &id, "ok", json!({}));
                                    continue;
                                } else {
                                    return Ok(event);
                                }
                                t.write(&json!({"continue":true}))?;
                            }
                        };
                        let answer = follow();
                        match answer {
                            Ok(event) if accepted && event["ok"] != true => {
                                json!({"ok":true,"notice":crate::i18n::tr1(crate::provider::NO_SENT_COPY, &val(&event, "/error"))})
                            }
                            Err(e) if accepted => {
                                json!({"ok":true,"notice":crate::i18n::tr1(crate::provider::NO_SENT_COPY, &e)})
                            }
                            Ok(event) => event,
                            Err(e) => json!({"error":e.to_string(),"uncertain":true}),
                        }
                    }
                    Err(e) => json!({"error":e.to_string()}),
                }
            };
            if scheduled && result["ok"] == true {
                if s.finish_send(account, &id, "scheduled", result).is_err() {
                    return Ok(not_recorded());
                }
                return Ok(json!({"scheduled":true,"id":id,"revision":revision}));
            }
            // Outlook's Outbox: a message that could not reach the server
            // waits there and goes when the connection returns. Rule sends
            // and server-scheduled sends keep their own retry paths.
            let transient = result["transient"] == true && result["permanent"] != true;
            let outbox_on_transient = req["outboxOnTransient"] == true;
            let queue = (!due || outbox_on_transient)
                && !scheduled
                && !local
                && transient
                && draft["ruleSend"] != true;
            let status = if result["ok"] == true {
                "ok"
            } else if result["uncertain"] == true {
                "uncertain"
            } else if (due || outbox_item) && result["permanent"] == true {
                "permanent"
            } else if outbox_item && !transient {
                // Retrying can't fix this: stop, say why, and let the user edit it.
                "permanent"
            } else if due || queue {
                "retry"
            } else {
                "failed"
            };
            let has_key_changes = proton_key_changes.is_some();
            let in_outbox = queue
                || outbox_item
                || (due && (has_key_changes || (outbox_on_transient && status != "ok")));
            let error_text = if result["certificate"] == true {
                let server = {
                    let smtp = val(&config, "/smtpHost");
                    if !smtp.trim().is_empty() {
                        smtp
                    } else if config["provider"] == "outlook" {
                        "graph.microsoft.com".to_owned()
                    } else if config["provider"] == "proton-native" {
                        "mail.proton.me".to_owned()
                    } else {
                        val(&config, "/imapHost")
                    }
                };
                let detail = val(&result, "/error");
                if !server.trim().is_empty() {
                    crate::i18n::tr2("Check the server certificate for {}. {}", &server, &detail)
                } else {
                    crate::i18n::tr1("Check the server certificate. {}", &detail)
                }
            } else {
                val(&result, "/error")
            };
            let finished_at = clock().max(started_at);
            let settlement = if local {
                let to_list = crate::provider::mime::graph_recipients(&val(&draft, "/to"))
                    .unwrap_or_else(|_| json!([]));
                let mut sent = json!({
                    "folder": "Sent",
                    "subject": draft["subject"],
                    "body": {"content": draft["body"]},
                    "html": draft["html"],
                    "pictureHtml": draft["html"],
                    "attachments": draft["attachments"],
                    "toRecipients": to_list,
                    "isRead": true,
                    "receivedDateTime": finished_at.to_rfc3339(),
                    "from": {"emailAddress": {"name": config["email"], "address": config["email"]}}
                });
                for key in [
                    "inReplyTo",
                    "references",
                    "autoSubmitted",
                    "bareedAuto",
                    "ruleSend",
                    "ruleId",
                    "ruleAction",
                    "ruleSource",
                ] {
                    if !draft[key].is_null() {
                        sent[key] = draft[key].clone();
                    }
                }
                sent
            } else {
                // In the Outbox, a final refusal sent nothing: Retry may send it as it is.
                let mut entry = json!({"now":finished_at.timestamp(),"error":error_text,"outbox":in_outbox,
                    "neverSent":result["certificate"]==true || has_key_changes || (in_outbox && status == "permanent")});
                if let Some(changes) = &proton_key_changes {
                    entry["protonKeyChanges"] = json!(changes);
                }
                entry
            };
            if s.finish_send(account, &id, status, settlement).is_err() {
                return Ok(not_recorded());
            }
            if status == "ok" && result["ownSentCopy"].is_object() {
                let _ =
                    s.remember_sent_copy(account, &result["ownSentCopy"], finished_at.timestamp());
            }
            if status == "ok" {
                let mut sent_to = vec![];
                for field in ["to", "cc", "bcc"] {
                    if let Ok(list) =
                        crate::provider::mime::recipients(&val(&draft, &format!("/{field}")))
                    {
                        sent_to.extend(list.into_iter().map(|(_, addr)| addr));
                    }
                }
                let raw_sent: Vec<crate::junk::RawSender<'_>> = sent_to
                    .iter()
                    .map(|a| crate::junk::RawSender::new(a))
                    .collect();
                let _ = s.note_correspondents_raw(account, &raw_sent);
                if draft["afterReply"].is_object() {
                    let step = &draft["afterReply"];
                    let filed = s.run_ordered_step(
                        account,
                        &val(&draft, "/replySource"),
                        step,
                        reply_order,
                    );
                    return Ok(reply_step_result(
                        &id,
                        &revision,
                        &result["notice"],
                        step,
                        filed,
                    ));
                }
            }
            if queue && status == "retry" {
                return Ok(json!({"queued":true,"id":id,"revision":revision,"reason":error_text}));
            }
            if status != "ok" {
                let mut reply = json!({
                    "error": error_text,
                    "draftId": id,
                    "revision": revision,
                    "retry": status == "retry",
                    "permanent": status == "permanent" || has_key_changes,
                    "certificate": result["certificate"] == true,
                    "uncertain": status == "uncertain",
                });
                if let Some(changes) = &proton_key_changes {
                    reply["protonKeyChanged"] = json!(true);
                    reply["keyChanges"] = json!(changes);
                }
                return Ok(reply);
            }
            return Ok(json!({"ok":true,"id":id,"revision":revision,"notice":result["notice"]}));
        }
        _ => return Err(crate::i18n::tr("Unknown operation.").into()),
    }
    Ok(json!({"ok":true}))
}

/// Holds the lock the timer pass sends under, so a message is never sent by
/// the timer and by the user's own action at once.
fn claim_outbox(s: &Store, account: &str) -> Result<TimedClaim> {
    TimedClaim::wait(
        s,
        account,
        crate::i18n::tr("The Outbox is busy sending. Try again shortly."),
    )
}

/// A message that may have been sent and still isn't in Sent a day later
/// on a server that keeps its own Sent copy (Gmail, Outlook, Proton) probably
/// never went: Retry sends it again without extra confirmation, with the same
/// Message-ID.
pub(crate) fn send_again_offered(draft: &Value, now: i64) -> bool {
    draft["serverSent"] == true
        && draft["uncertainAt"]
            .as_i64()
            .is_some_and(|at| now - at >= 86400)
}
/// Plain IMAP servers don't reliably keep their own Sent copy, so resending an
/// uncertain Outbox message requires an explicit confirmation saying it may
/// already have gone.
pub(crate) fn send_again_needs_confirmation(draft: &Value) -> bool {
    draft["outbox"] == true
        && !draft["delivery"].is_string()
        && draft["deliveryNote"].is_string()
        && draft["deliveryNeverSent"] != true
        && draft["serverSent"] != true
}
/// Whether Retry may send an Outbox message now. A message that may already
/// have gone is not sent again until a day has shown it isn't in Sent,
/// unless the user edits it first.
pub(crate) fn outbox_retry_ready(draft: &Value, now: i64) -> Result<()> {
    if draft["outbox"] != true {
        return Err(crate::i18n::tr("This message is no longer in the Outbox.").into());
    }
    if draft["delivery"].is_string() {
        return Err(crate::i18n::tr("Submission is in progress").into());
    }
    if draft["deliveryNote"].is_string()
        && draft["deliveryNeverSent"] != true
        && !send_again_offered(draft, now)
    {
        return Err(crate::i18n::tr(
            "This message may have been sent. Check Sent, then choose Edit to send it again.",
        )
        .into());
    }
    Ok(())
}

#[derive(Default, Debug, Clone, Copy)]
pub(crate) struct RuleSendReport {
    pub matched: usize,
    pub queued: usize,
    pub sent: usize,
    pub paused: usize,
    pub failed: usize,
    pub skipped: usize,
    pub retrying: usize,
}

pub(crate) enum RedirectFallbackOutcome {
    Sent,
    Paused,
    Failed(Value),
}

fn clear_rule_pause(rule: &mut Value) {
    if let Some(obj) = rule.as_object_mut() {
        obj.remove("paused");
        obj.remove("pausedAt");
        obj.remove("pausedReason");
    }
}

fn validate_template(b: &Value) -> Result<Value> {
    let name = val(b, "/name").trim().to_owned();
    if name.is_empty() {
        return Err(crate::i18n::tr("Enter a template name.").into());
    }
    let body = val(b, "/body");
    if body.trim().is_empty() {
        return Err(crate::i18n::tr("Enter a template message.").into());
    }
    let subject = val(b, "/subject").trim().to_owned();
    if subject.contains(['\r', '\n']) {
        return Err(crate::i18n::tr("Template subject can't contain line breaks.").into());
    }
    let mut tmpl = json!({
        "name": name,
        "subject": subject,
        "body": body,
    });
    if let Some(id) = b["id"].as_str().filter(|s| !s.is_empty()) {
        tmpl["id"] = json!(id);
    }
    Ok(tmpl)
}

fn validate_and_prepare_rule(
    s: &Store,
    account: &str,
    rule: &mut Value,
    now: DateTime<Utc>,
) -> Result<()> {
    let own = s.own_addresses(account)?;
    if let Some(actions) = rule.get_mut("actions").and_then(Value::as_array_mut) {
        for action in actions.iter_mut() {
            match action["type"].as_str() {
                Some("forward" | "forward as file" | "redirect") => {
                    let targets =
                        crate::rules::parse_target_addresses(&val(action, "/value"), &own)?;
                    action["value"] = json!(targets.join(", "));
                }
                Some("reply") => {
                    if let Some(inline) = action
                        .as_object_mut()
                        .and_then(|o| o.remove("inlineTemplate"))
                    {
                        let tmpl = validate_template(&inline)?;
                        let name = val(&tmpl, "/name");
                        let tid = s.save_item(account, "Templates", tmpl)?;
                        action["value"] = json!(tid);
                        action["templateName"] = json!(name);
                    } else {
                        let tid = val(action, "/value").trim().to_owned();
                        if tid.is_empty() {
                            return Err(crate::i18n::tr("Choose a saved reply template.").into());
                        }
                        let tmpl = s.record(account, "Templates", &tid).map_err(|_| {
                            crate::i18n::tr("The selected reply template no longer exists.")
                        })?;
                        action["value"] = json!(tid);
                        action["templateName"] = json!(val(&tmpl, "/name"));
                    }
                }
                _ => {}
            }
        }
    }
    clear_rule_pause(rule);
    rule["activeSince"] = json!(now.timestamp());
    Ok(())
}

fn reconstruct_eml(s: &Store, account: &str, msg: &mut Value) -> Result<Vec<u8>> {
    let id = val(msg, "/id");
    proton_body_locked(s, account, msg, None)?;
    if msg["hasAttachments"] == true && !msg["attachments"].is_array() {
        let _ = download_attachments(s, account, &id)?;
        *msg = s.record(account, "Mail", &id)?;
    }
    if msg["attachmentsSkipped"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        return Err(crate::i18n::tr(
            "Some original files are unavailable. Cannot attach the full message.",
        )
        .into());
    }
    let addresses = |key: &str| {
        msg[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| val(r, "/emailAddress/address"))
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let sender = required(msg, "/from/emailAddress/address")?;
    if sender.contains(['\r', '\n']) {
        return Err(crate::i18n::tr("Invalid original sender.").into());
    }
    let bytes = crate::provider::mime::build(
        &sender,
        &json!({
            "to": addresses("toRecipients"),
            "cc": addresses("ccRecipients"),
            "subject": msg["subject"],
            "body": msg["body"]["content"],
            "html": msg["html"],
            "attachments": msg["attachments"],
            "originalDate": msg["receivedDateTime"],
            "originalId": msg["internetMessageId"],
        }),
    )?;
    if bytes.len() as u64 > crate::attachments::SEND_LIMIT {
        return Err(crate::i18n::tr("Attached message exceeds the size limit.").into());
    }
    Ok(bytes)
}

fn fetch_raw_message(
    s: &Store,
    account: &str,
    config: &Value,
    msg: &mut Value,
) -> Result<(Vec<u8>, bool)> {
    let remote = val(msg, "/remote");
    if !remote.trim().is_empty() && config["provider"] != "sample" {
        let mut raw = Vec::new();
        match read_source(s, config, &remote, None, &mut raw) {
            Ok(true) if !raw.is_empty() && raw.len() as u64 <= crate::attachments::SEND_LIMIT => {
                return Ok((crate::rules::strip_bcc_headers(&raw), true));
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(account, remote, error = %e, "could not read raw source for redirect; reconstructing .eml");
            }
        }
    }
    let eml = reconstruct_eml(s, account, msg)?;
    Ok((crate::rules::strip_bcc_headers(&eml), false))
}

/// Strips the `Resent-*` / `Auto-Submitted` / `X-Bareed-Auto` lines prepended
/// by `rules::build_resent_raw` when recovering original message bytes from a
/// queued redirect draft whose source record is no longer cached.
fn strip_prepended_resent_headers(raw: &[u8]) -> Vec<u8> {
    let mut rest = raw;
    loop {
        let Some(nl) = rest.iter().position(|&b| b == b'\n') else {
            break;
        };
        let line = &rest[..=nl];
        if line == b"\r\n" || line == b"\n" {
            break;
        }
        let matches = line.iter().position(|&b| b == b':').is_some_and(|colon| {
            let name = line[..colon].trim_ascii().to_ascii_lowercase();
            name.starts_with(b"resent-")
                || matches!(name.as_slice(), b"auto-submitted" | b"x-bareed-auto")
        });
        if matches {
            rest = &rest[nl + 1..];
        } else {
            break;
        }
    }
    crate::rules::strip_bcc_headers(rest)
}

/// Runs one rule now: only its own actions, on exactly the messages it picks
/// in `b["folder"]` (or its own folder), or on those of them in `b["ids"]`,
/// the ones a preview counted. Says how many it would send before sending any.
fn run_one_rule(s: &Store, account: &str, b: &Value, now: DateTime<Utc>) -> Result<Value> {
    let rule_id = required(b, "/ruleId")?;
    let rule = s.record(account, "Rules", &rule_id)?;
    if crate::rules::has_malformed_folder_spec(&rule) {
        return Err(crate::i18n::tr(
            "This rule has an invalid folder setting. Edit it to choose a valid folder first.",
        )
        .into());
    }
    s.check_destination(account, &rule)?;
    let at = now.timestamp_micros();
    let folder = b["folder"].as_str().filter(|f| !f.is_empty());
    let subfolders = b["includeSubfolders"].as_bool();
    let read = b["readFilter"].as_str().filter(|r| !r.is_empty());
    let only = b["ids"].as_array().map(|ids| {
        ids.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    });
    let found = s.rule_matches(account, &rule, folder, subfolders, read, only, at)?;
    let ids: Vec<String> = found.iter().map(|f| f.id.clone()).collect();
    let source_folders: HashMap<String, String> =
        found.into_iter().map(|f| (f.id, f.folder)).collect();
    let sends = b["skipSends"] != true && !crate::rules::sends_of(&rule).is_empty();
    let confirm_sends = b["confirmSends"] == true;
    if sends && !confirm_sends {
        let preview = s.count_one_rule_sends(account, &rule, &ids)?;
        if preview.new_sends > 0 || preview.already_sent > 0 {
            let scope = crate::rules::rule_folder_scope(&rule);
            let shown = match folder {
                Some(f) => f.to_owned(),
                None if !scope.is_empty() => scope,
                None => s.config(account)?["folders"]
                    .as_array()
                    .and_then(|fs| fs.iter().find(|f| f["role"] == "inbox"))
                    .map(|f| val(f, "/id"))
                    .unwrap_or_default(),
            };
            return Ok(json!({
                "confirmSends": true,
                "ruleId": rule_id,
                "folder": shown,
                "includeSubfolders": subfolders.unwrap_or(rule["includeSubfolders"] == true),
                "readFilter": read.unwrap_or("all"),
                "ids": ids,
                "sendCount": preview.new_sends,
                "alreadySent": preview.already_sent,
            }));
        }
    }
    // Everything else first: mail is sent only for the messages the rest of
    // the rule went through. What is sent is still read from the server,
    // which moves them only after this. Never send without confirmation or for
    // a message whose pre-move folder (e.g. Junk) blocked sending.
    let (changed, acted) = s.run_rule_on(
        account,
        &rule,
        folder,
        subfolders,
        read,
        Some(ids.iter().cloned().collect()),
        at,
    )?;
    let only_sends = rule["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .all(crate::rules::is_send_action);
    let report = if sends && confirm_sends {
        let sent_for = if only_sends { &ids } else { &acted };
        send_for_rules(
            s,
            account,
            sent_for,
            SendFor::Only(&rule_id, Some(&source_folders)),
            now,
            true,
            b["resend"] == true,
        )?
    } else {
        RuleSendReport::default()
    };
    let matched = changed.max(report.matched);
    let mut note = if b["saved"] == true {
        crate::i18n::tr_n(
            "Rule saved and ran on {} message.",
            "Rule saved and ran on {} messages.",
            matched as i64,
        )
    } else {
        crate::i18n::tr_n(
            "Rule ran on {} message.",
            "Rule ran on {} messages.",
            matched as i64,
        )
    };
    let mut add = |line: &str| {
        note.push(' ');
        note.push_str(line);
    };
    if report.sent > 0 {
        add(&crate::i18n::tr_n(
            "Sent {} message.",
            "Sent {} messages.",
            report.sent as i64,
        ));
    }
    if report.paused > 0 {
        add(crate::i18n::tr(
            "A rule was paused after reaching the hourly send limit.",
        ));
    }
    if report.skipped > 0 {
        add(&crate::i18n::tr_n(
            "{} rule send was skipped.",
            "{} rule sends were skipped.",
            report.skipped as i64,
        ));
    }
    if report.retrying > 0 {
        add(&crate::i18n::tr_n(
            "{} rule send is waiting to retry.",
            "{} rule sends are waiting to retry.",
            report.retrying as i64,
        ));
    }
    Ok(json!({
        "ok": true,
        "undoable": changed > 0,
        "matched": matched,
        "sent": report.sent,
        "note": note,
    }))
}

fn server_rule_id(rule: &Value) -> &str {
    rule["id"]
        .as_str()
        .or_else(|| rule["ID"].as_str())
        .unwrap_or("")
}

/// Whether the server runs `rule`. Gmail has no switch: a filter there is on.
fn server_rule_on(config: &Value, rule: &Value) -> bool {
    config["google"] == true
        || rule["isEnabled"] == true
        || rule["enabled"] == true
        || rule["Status"] == 1
}

/// Why a change to the server's rules wasn't made, or wasn't seen to be.
fn server_refused(res: &Value) -> bool {
    [
        "needsConsent",
        "notApplied",
        "outcomeUnknown",
        "conflict",
        "unsupported",
    ]
    .iter()
    .any(|k| res[*k] == true)
}

/// Saves a Sweep as a rule on the server, checks that the server runs it, and
/// only then moves the mail already here. Anything less is reported as it is,
/// in the dialog, with no mail moved.
fn sweep_on_server(s: &Store, account: &str, req: &Value, now: DateTime<Utc>) -> Result<Value> {
    let b = &req["body"];
    let config = s.config(account)?;
    let ask = |change: &Value| call(s, &config, json!({"op": "server-rules", "change": change}));
    let failed = |detail: &str, res: Value| -> Result<Value> {
        let mut res = res;
        if res["rules"].is_array() {
            let _ = link_server_rules(s, account, &mut res, None);
        }
        Ok(json!({
            "ok": false,
            "needsConsent": res["needsConsent"] == true,
            "detail": detail,
            "serverRules": res,
        }))
    };
    let error = |e: Box<dyn std::error::Error>| -> Result<Value> {
        if crate::provider::oauth::is_consent_required(e.as_ref()) {
            return Ok(json!({"ok": false, "needsConsent": true, "detail": e.to_string()}));
        }
        Err(e)
    };
    let mut change = req["change"].clone();
    let mut activate = req["activateAfterCreate"] == true;
    if activate {
        // A server like this runs one script. The dialog saw none running,
        // maybe because it had no list yet: turning on a new one would turn
        // off a script that is, so look now and add to that one instead.
        let list = match ask(&json!({"kind": "list"})) {
            Ok(list) if !server_refused(&list) && list["rules"].is_array() => list,
            Ok(list) => return failed(&val(&list, "/detail"), list),
            Err(e) => return error(e),
        };
        (change, activate) = crate::workspace::sweep::sieve_sweep_change(
            &val(b, "/sender"),
            &val(b, "/destination"),
            Some(&list),
        )?;
    }
    let mut res = match ask(&change) {
        Ok(res) if server_refused(&res) => return failed(&val(&res, "/detail"), res),
        Ok(res) => res,
        Err(e) => return error(e),
    };
    let created = change["kind"] == "create";
    let mut id = if created {
        val(&res, "/createdId")
    } else {
        server_rule_id(&change["before"]).to_owned()
    };
    let sender = val(b, "/sender").trim().to_lowercase();
    let find = |res: &Value, id: &str| -> Option<Value> {
        res["rules"]
            .as_array()?
            .iter()
            .filter(|r| id.is_empty() || server_rule_id(r) == id)
            .filter(|r| r.to_string().to_lowercase().contains(&sender))
            .next_back()
            .cloned()
    };
    // The answer can come without the rule: the list after the change failed,
    // or the server hasn't listed it yet.
    let look = |res: &mut Value, id: &str| -> Option<Value> {
        if let Some(found) = find(res, id) {
            return Some(found);
        }
        let fresh = ask(&json!({"kind": "list"}))
            .ok()
            .filter(|l| !server_refused(l) && l["rules"].is_array())?;
        *res = fresh;
        find(res, id)
    };
    let mut rule = look(&mut res, &id);
    if let Some(made) = &rule {
        id = server_rule_id(made).to_owned();
    }
    if let Some(made) = rule.clone().filter(|_| activate) {
        let on =
            ask(&json!({"kind": "toggle", "enabled": true, "before": made, "expectedActive": ""}));
        match on {
            Ok(on) if on["rules"].is_array() => res = on,
            // What happened isn't known from this answer: the list tells.
            _ => res["rules"] = Value::Null,
        }
        rule = look(&mut res, &id);
    }
    let Some(rule) = rule else {
        return failed(
            crate::i18n::tr("Couldn't confirm that the server rule is on, so no messages were moved. Check it in Rules."),
            res,
        );
    };
    if !server_rule_on(&config, &rule) {
        return failed(
            crate::i18n::tr("The rule was saved on the server, but it isn't on, so no messages were moved. Turn it on in Rules."),
            res,
        );
    }
    let undo = if !created {
        json!({"kind": "update", "before": rule, "patch": {"script": change["before"]["script"]}})
    } else if activate {
        json!({"kind": "deactivate-and-delete", "before": rule})
    } else {
        json!({"kind": "delete", "before": rule})
    };
    let people = s.items(account, "people", "", 0, &|| false)?;
    res["contacts"] = json!(people
        .iter()
        .map(|e| &e.subtitle)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>());
    let _ = link_server_rules(s, account, &mut res, None);
    let mut spec = b.clone();
    spec["always"] = json!(false);
    spec["serverUndo"] = undo.clone();
    let (count, note) = match s.sweep(account, &spec, now.timestamp_micros()) {
        Ok(count) => (
            count,
            crate::i18n::tr_n(
                "Sweep moved {} message and saved the server rule.",
                "Sweep moved {} messages and saved the server rule.",
                count as i64,
            ),
        ),
        Err(e) => {
            s.record_server_undo(account, undo);
            (
                0,
                crate::i18n::tr1(
                    "The server rule is on, but the messages here weren't moved: {}",
                    &e,
                ),
            )
        }
    };
    Ok(json!({
        "ok": true,
        "undoable": true,
        "count": count,
        "serverRules": res,
        "note": note,
    }))
}

/// Takes back the server rule of an undone Sweep. The mail is back by now, so
/// a rule that stays on is said, never left for the reader to find out.
fn undo_server_rule(s: &Store, account: &str, change: &Value) -> Result<Value> {
    let config = s.config(account)?;
    let ask = |change: &Value| call(s, &config, json!({"op": "server-rules", "change": change}));
    let id = server_rule_id(&change["before"]).to_owned();
    let script = change["patch"]["script"].as_str();
    let gone = |res: &Value| {
        res["rules"].as_array().is_some_and(|rules| {
            let left = rules.iter().find(|r| server_rule_id(r) == id);
            match script {
                // The script stays, without what the Sweep added to it.
                Some(script) => left.is_some_and(|r| {
                    r["script"].as_str().is_some_and(|now| {
                        now.replace('\r', "").trim() == script.replace('\r', "").trim()
                    })
                }),
                None => left.is_none(),
            }
        })
    };
    let mut res = ask(change).unwrap_or_else(|e| json!({"detail": e.to_string()}));
    if !res["rules"].is_array() {
        if let Ok(list) = ask(&json!({"kind": "list"})) {
            res = list;
        }
    }
    let ok = gone(&res);
    if res["rules"].is_array() {
        let _ = link_server_rules(s, account, &mut res, None);
    }
    Ok(json!({
        "ok": ok,
        "serverRules": res,
        "note": crate::i18n::tr(if ok {
            "Action undone. The rule on the server was removed too."
        } else {
            "The messages are back, but the rule on the server stays on. Delete it in Rules."
        }),
    }))
}

/// Replaces a permanently-rejected `Resent-*` redirect draft with a
/// forward-as-attachment (`.eml`) fallback draft, counting the fallback send
/// against the per-rule and global hourly limits. Used both on immediate send
/// rejection (`execute_rule_sends`) and on deferred outbox retries
/// (`timed::deliver`).
pub(crate) fn send_redirect_attachment_fallback(
    s: &Store,
    account: &str,
    draft: &Value,
    result: &Value,
    raw_override: Option<(&[u8], &Value, &[String])>,
    now: DateTime<Utc>,
) -> Result<RedirectFallbackOutcome> {
    use base64::Engine;
    let failed_id = val(result, "/draftId");
    let drop_id = if !failed_id.is_empty() {
        failed_id
    } else {
        val(draft, "/id")
    };
    if !drop_id.is_empty() {
        let _ = s.remove(account, "drafts", &drop_id);
    }
    let rule_id = val(draft, "/ruleId");
    let rule_name = val(draft, "/ruleName");
    if !rule_id.is_empty() {
        match s.check_and_record_rule_send(account, &rule_id, now.timestamp())? {
            crate::rules::RateDecision::Allow => {}
            decision => {
                tracing::warn!(
                    account,
                    rule_id,
                    ?decision,
                    "rule paused before redirect fallback send"
                );
                return Ok(RedirectFallbackOutcome::Paused);
            }
        }
    }
    let (raw_bytes, original, targets) = if let Some((raw, msg, targets)) = raw_override {
        (
            crate::rules::strip_bcc_headers(raw),
            msg.clone(),
            targets.to_vec(),
        )
    } else {
        let own = s.own_addresses(account)?;
        let targets = crate::rules::parse_target_addresses(&val(draft, "/to"), &own)?;
        let source_id = val(draft, "/ruleSource");
        let config = s.config(account)?;
        let mut recovered: Option<(Vec<u8>, Value)> = None;
        if !source_id.is_empty() {
            if let Some(mut src) = s.record_if_present(account, "Mail", &source_id)? {
                if let Ok((bytes, _)) = fetch_raw_message(s, account, &config, &mut src) {
                    recovered = Some((bytes, src));
                }
            }
        }
        let (bytes, orig) = match recovered {
            Some(pair) => pair,
            None => {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(val(draft, "/rawMime").as_bytes())?;
                (
                    strip_prepended_resent_headers(&decoded),
                    json!({
                        "id": source_id,
                        "subject": draft["subject"],
                    }),
                )
            }
        };
        (bytes, orig, targets)
    };
    let fb = crate::rules::build_redirect_attachment_draft(
        &raw_bytes,
        &original,
        &targets,
        &rule_id,
        &rule_name,
        now.timestamp(),
    );
    let fb_stored = s.store_item(account, "drafts", fb, false)?;
    let fb_res = run_at(
        s,
        account,
        json!({"op": "send", "body": fb_stored, "due": true}),
        now,
    )?;
    if fb_res["error"].is_null() {
        Ok(RedirectFallbackOutcome::Sent)
    } else {
        Ok(RedirectFallbackOutcome::Failed(fb_res))
    }
}

/// Builds a redirect draft from `raw_bytes`. Uses RFC 5322 `Resent-*` only when
/// verbatim `wire` bytes are available (so DMARC can pass via intact DKIM) and
/// the account's provider supports `RedirectMode::Resent`; otherwise attaches
/// the `.eml` message cleanly.
fn prepare_redirect_draft(
    config: &Value,
    msg: &Value,
    raw_bytes: &[u8],
    wire: bool,
    targets: &[String],
    rule_id: &str,
    rule_name: &str,
    now: DateTime<Utc>,
) -> Result<(Value, bool)> {
    if wire
        && crate::rules::redirect_mode(config) == crate::rules::RedirectMode::Resent
        && raw_bytes.len() as u64 <= crate::attachments::SEND_LIMIT
    {
        let resent =
            crate::rules::build_resent_raw(raw_bytes, &val(config, "/email"), targets, now)?;
        Ok((
            crate::rules::build_redirect_resent_draft(
                &resent,
                msg,
                targets,
                rule_id,
                rule_name,
                now.timestamp(),
            ),
            true,
        ))
    } else {
        Ok((
            crate::rules::build_redirect_attachment_draft(
                raw_bytes,
                msg,
                targets,
                rule_id,
                rule_name,
                now.timestamp(),
            ),
            false,
        ))
    }
}

/// Evaluates and executes outbound rule actions (`forward`, `redirect`, `reply`)
/// for `message_ids`, enforcing safety/junk/phishing/loop checks, per-rule and
/// global hourly rate limits, once-per-conversation replies, and routing every
/// send through Bareed's normal outbox/sent-items pipeline.
#[cfg(test)]
pub(crate) fn execute_rule_sends(
    s: &Store,
    account: &str,
    message_ids: &[String],
    now: DateTime<Utc>,
    confirmed_manual_run: bool,
    resend: bool,
) -> Result<RuleSendReport> {
    send_for_rules(
        s,
        account,
        message_ids,
        SendFor::Folder(None),
        now,
        confirmed_manual_run,
        resend,
    )
}

/// Which rules send, in [`send_for_rules`].
#[derive(Clone, Copy)]
enum SendFor<'a> {
    /// Every rule that matches, as the mail was in this folder (`None`: where
    /// it is now), before any rule moved it.
    Folder(Option<&'a str>),
    /// One rule, on exactly these messages: its matches are already picked,
    /// along with each message's pre-move folder when known.
    Only(&'a str, Option<&'a HashMap<String, String>>),
}

/// Whether a rule sends mail for what arrives, without being asked.
fn sends_by_itself(rule: &Value) -> bool {
    rule["enabled"] == true
        && rule["paused"] != true
        && !rule["sweep"].is_object()
        && crate::rules::rule_has_send_action(rule)
}

/// Leaves the automatic mail for these messages, which arrived in `folder`, on the durable
/// list. What a rule sent for one of them already is not sent again.
fn put_off_rule_sends(s: &Store, account: &str, ids: &[String], folder: Option<&str>) {
    if s.rules(account)
        .is_ok_and(|rules| !rules.iter().any(sends_by_itself))
    {
        return;
    }
    // Bareed does not end before they are saved.
    let _hold = ExitHold::enter();
    let sends: Vec<Value> = ids
        .iter()
        .map(|id| json!({"op":"rule-effect","id":id,"body":{"type":"send","folder":folder}}))
        .collect();
    match s.enqueue_pending_actions(account, &sends) {
        Ok(()) => tracing::info!(event = "rule_sends.put_off", messages = ids.len()),
        Err(_) => tracing::warn!(event = "rule_sends.put_off_failed", messages = ids.len()),
    }
}

fn send_for_rules(
    s: &Store,
    account: &str,
    message_ids: &[String],
    send_for: SendFor,
    now: DateTime<Utc>,
    confirmed_manual_run: bool,
    resend: bool,
) -> Result<RuleSendReport> {
    let current = || match send_for {
        SendFor::Only(id, _) => Ok(s
            .record_if_present(account, "Rules", id)?
            .into_iter()
            .collect()),
        SendFor::Folder(_) => s.rules(account),
    };
    let mut rules: Vec<Value> = current()?;
    let has_active_send_rule = |list: &[Value]| {
        list.iter().any(|r| match send_for {
            SendFor::Only(_, _) => !crate::rules::sends_of(r).is_empty(),
            SendFor::Folder(_) => sends_by_itself(r),
        })
    };
    if !has_active_send_rule(&rules) {
        return Ok(RuleSendReport::default());
    }
    let config = s.config(account)?;
    let senders = s.junk_senders(account)?;
    let own = s.own_addresses(account)?;
    let templates = s.templates(account)?;
    let mut report = RuleSendReport::default();
    let mut rules_dirty = false;
    // While Bareed closes nothing more is claimed. What rules send by themselves also waits
    // when their sync is cancelled, and for a connection; what the user asked for goes to the
    // Outbox without one.
    let stops = || {
        takes_no_more()
            || (!confirmed_manual_run && (job_cancelled() || require_connection().is_err()))
    };
    let put_off = |ids: &[String]| match send_for {
        SendFor::Folder(folder) if !confirmed_manual_run => {
            put_off_rule_sends(s, account, ids, folder)
        }
        _ => {}
    };

    for (at, msg_id) in message_ids.iter().enumerate() {
        if stops() {
            put_off(&message_ids[at..]);
            break;
        }
        if rules_dirty {
            rules = current()?;
            rules_dirty = false;
            if !has_active_send_rule(&rules) {
                break;
            }
        }
        let Some(mut msg) = s.record_if_present(account, "Mail", msg_id)? else {
            continue;
        };
        if msg["pendingPurge"].is_string() {
            continue;
        }
        let send_pairs: Vec<(Value, Value)> = match send_for {
            SendFor::Only(_, _) => rules
                .iter()
                .flat_map(|r| {
                    crate::rules::sends_of(r)
                        .into_iter()
                        .map(|a| (r.clone(), a))
                })
                .collect(),
            SendFor::Folder(folder) => {
                let here = msg["folder"].take();
                msg["folder"] = folder.map_or_else(|| here.clone(), |f| json!(f));
                let pairs = crate::rules::matched_rules_in(&config, &rules, &msg)
                    .into_iter()
                    .flat_map(|m| {
                        let rule = m.rule.clone();
                        m.actions
                            .into_iter()
                            .filter(crate::rules::is_send_action)
                            .map(move |a| (rule.clone(), a))
                    })
                    .collect();
                msg["folder"] = here;
                pairs
            }
        };
        if send_pairs.is_empty() {
            continue;
        }
        report.matched += 1;

        // On Graph / native Proton, fetch full policy + loop headers before
        // deciding whether automatic send actions are safe to execute.
        if matches!(
            config["provider"].as_str(),
            Some("outlook" | "proton-native")
        ) && (msg["policyEvidenceVersion"].as_u64()
            != Some(crate::pictures::POLICY_EVIDENCE_VERSION)
            || msg["loopHeaders"].as_u64() != Some(crate::rules::LOOP_HEADERS_VERSION))
            && !val(&msg, "/remote").is_empty()
        {
            match policy_headers_locked(s, account, msg_id, None, None, true) {
                Ok(updated) if updated.is_object() => msg = updated,
                Ok(_) => {}
                Err(_) if stops() => {
                    put_off(&message_ids[at..]);
                    return Ok(report);
                }
                Err(e) => {
                    tracing::warn!(
                        account,
                        msg_id,
                        error = %e,
                        "skipping rule send because policy headers could not be verified"
                    );
                    report.skipped += send_pairs.len();
                    continue;
                }
            }
        }
        if msg["protonBody"] == true && !msg["body"].is_object() {
            if let Err(e) = proton_body_locked(s, account, &mut msg, None) {
                if stops() {
                    put_off(&message_ids[at..]);
                    return Ok(report);
                }
                tracing::warn!(account, msg_id, error = %e, "could not fetch Proton body for rule send");
                report.skipped += send_pairs.len();
                continue;
            }
        }
        if msg["protonRefused"].is_string() {
            report.skipped += send_pairs.len();
            continue;
        }

        let mut paused_in_msg = HashSet::new();
        let mut claimed_in_msg = HashSet::new();
        let msg_dedupe = crate::rules::message_dedupe_key(&msg);
        let mut claimed: Option<(String, Claimed)> = None;
        for (rule, action) in send_pairs {
            let rule_id = val(&rule, "/id");
            if claimed.as_ref().is_some_and(|(rule, _)| *rule != rule_id) {
                claimed = None;
            }
            let rule_name = crate::store::display_rule_name(&rule);
            if paused_in_msg.contains(&rule_id) {
                report.skipped += 1;
                continue;
            }
            if !resend
                && !claimed_in_msg.contains(&rule_id)
                && s.rule_has_sent(account, &rule_id, &msg_dedupe)?
            {
                tracing::debug!(
                    account,
                    msg_id,
                    rule_id,
                    "skipping already-sent rule action for message"
                );
                continue;
            }
            let pre_move_folder = match send_for {
                SendFor::Folder(folder) => folder,
                SendFor::Only(_, folders) => {
                    folders.and_then(|m| m.get(msg_id).map(String::as_str))
                }
            };
            let safety = crate::rules::check_send_safety(
                &action,
                &rule,
                &msg,
                &config,
                &senders,
                &own,
                confirmed_manual_run,
            )
            .and_then(|()| match pre_move_folder {
                Some(pre) if msg["folder"].as_str() != Some(pre) => {
                    let current_folder = msg["folder"].take();
                    msg["folder"] = json!(pre);
                    let res = crate::rules::check_send_safety(
                        &action,
                        &rule,
                        &msg,
                        &config,
                        &senders,
                        &own,
                        confirmed_manual_run,
                    );
                    msg["folder"] = current_folder;
                    res
                }
                _ => Ok(()),
            });
            if let Err(reason) = safety {
                tracing::debug!(
                    account,
                    msg_id,
                    rule_id,
                    action = %val(&action, "/type"),
                    ?reason,
                    "rule send blocked by safety check"
                );
                if reason == crate::rules::SkipReason::MissingLoopHeaders {
                    report.skipped += 1;
                }
                continue;
            }

            let kind = val(&action, "/type");
            let reply_keys = if kind == "reply" {
                let conv = crate::rules::conversation_key(&msg);
                let sender = crate::rules::reply_recipient(&msg).unwrap_or_default();
                if s.rule_has_replied(account, &rule_id, &conv)?
                    || s.rule_has_replied_sender(account, &rule_id, &sender, now.timestamp())?
                {
                    tracing::debug!(
                        account,
                        msg_id,
                        rule_id,
                        "skipping duplicate reply for conversation or sender"
                    );
                    continue;
                }
                Some((conv, sender))
            } else {
                None
            };

            let tmpl = if kind == "reply" {
                let tid = val(&action, "/value");
                let Some(found) = templates.iter().find(|t| val(t, "/id") == tid) else {
                    tracing::warn!(account, rule_id, tid, "reply template missing");
                    report.skipped += 1;
                    continue;
                };
                Some(found)
            } else {
                None
            };

            // Claimed once, a rule does not send for this message again: from here on nothing
            // cuts it off, until all that this rule sends is done.
            if claimed.is_none() {
                let mut stopped = stops();
                if !stopped {
                    claimed = Some((rule_id.clone(), Claimed::enter()));
                    stopped = stops();
                }
                if stopped {
                    put_off(&message_ids[at..]);
                    return Ok(report);
                }
            }
            if !claimed_in_msg.contains(&rule_id) {
                if resend {
                    s.record_rule_send(account, &rule_id, &msg_dedupe, now.timestamp())?;
                } else if !s.try_claim_rule_send(account, &rule_id, &msg_dedupe, now.timestamp())? {
                    tracing::debug!(
                        account,
                        msg_id,
                        rule_id,
                        "concurrent duplicate rule send skipped"
                    );
                    continue;
                }
                claimed_in_msg.insert(rule_id.clone());
            }

            match s.check_and_record_rule_send(account, &rule_id, now.timestamp())? {
                crate::rules::RateDecision::Allow => {}
                decision => {
                    tracing::warn!(
                        account,
                        rule_id,
                        ?decision,
                        "rule paused due to hourly send limit"
                    );
                    report.paused += 1;
                    report.skipped += 1;
                    paused_in_msg.insert(rule_id);
                    rules_dirty = true;
                    continue;
                }
            }

            let mut fallback_raw: Option<(Vec<u8>, Vec<String>)> = None;
            let draft_result: Result<Value> = match kind.as_str() {
                "forward" => (|| {
                    if msg["hasAttachments"] == true
                        && !msg["attachments"].is_array()
                        && matches!(
                            config["provider"].as_str(),
                            Some("outlook" | "proton-native")
                        )
                    {
                        download_attachments(s, account, msg_id)?;
                        msg = s.record(account, "Mail", msg_id)?;
                    }
                    let targets =
                        crate::rules::parse_target_addresses(&val(&action, "/value"), &own)?;
                    Ok(crate::rules::build_forward_draft(
                        &msg,
                        &targets,
                        &rule_id,
                        &rule_name,
                        now.timestamp(),
                    ))
                })(),
                "forward as file" => (|| {
                    let targets =
                        crate::rules::parse_target_addresses(&val(&action, "/value"), &own)?;
                    let (raw, _) = fetch_raw_message(s, account, &config, &mut msg)?;
                    let mut draft = crate::rules::build_redirect_attachment_draft(
                        &raw,
                        &msg,
                        &targets,
                        &rule_id,
                        &rule_name,
                        now.timestamp(),
                    );
                    draft["ruleAction"] = json!("forward as file");
                    Ok(draft)
                })(),
                "redirect" => (|| {
                    let targets =
                        crate::rules::parse_target_addresses(&val(&action, "/value"), &own)?;
                    let (raw_bytes, wire) = fetch_raw_message(s, account, &config, &mut msg)?;
                    let (draft, used_resent) = prepare_redirect_draft(
                        &config, &msg, &raw_bytes, wire, &targets, &rule_id, &rule_name, now,
                    )?;
                    if used_resent {
                        fallback_raw = Some((raw_bytes, targets));
                    }
                    Ok(draft)
                })(),
                "reply" => (|| {
                    let (conv, sender) = reply_keys
                        .as_ref()
                        .map(|(c, s)| (c.as_str(), s.as_str()))
                        .unwrap_or(("", ""));
                    if !s.try_claim_rule_reply(account, &rule_id, conv, sender, now.timestamp())? {
                        return Err(crate::i18n::tr("Already replied to this conversation.").into());
                    }
                    crate::rules::build_reply_draft(
                        &msg,
                        tmpl.unwrap(),
                        &rule_id,
                        &rule_name,
                        now.timestamp(),
                    )
                })(),
                _ => continue,
            };

            let draft = match draft_result {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(account, msg_id, rule_id, action = %kind, error = %e, "could not prepare rule send");
                    report.failed += 1;
                    report.skipped += 1;
                    continue;
                }
            };

            let stored = match s.store_item(account, "drafts", draft, false) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(account, msg_id, rule_id, error = %e, "could not queue rule send in outbox");
                    report.failed += 1;
                    report.skipped += 1;
                    continue;
                }
            };
            report.queued += 1;
            tracing::info!(
                account,
                msg_id,
                rule_id,
                action = %kind,
                draft_id = %val(&stored, "/id"),
                "queued automatic rule send in outbox"
            );

            match run_at(
                s,
                account,
                json!({"op": "send", "body": stored, "due": true}),
                now,
            ) {
                Ok(res) if res["error"].is_null() => {
                    report.sent += 1;
                }
                Ok(res)
                    if res["permanent"] == true
                        && res["certificate"] != true
                        && fallback_raw.is_some() =>
                {
                    // SMTP rejected Resent-* with foreign From:; fall back cleanly to forward-as-attachment,
                    // counting the fallback send against the per-rule and global rate limits.
                    let (raw_bytes, targets) = fallback_raw.take().unwrap();
                    match send_redirect_attachment_fallback(
                        s,
                        account,
                        &stored,
                        &res,
                        Some((&raw_bytes, &msg, &targets)),
                        now,
                    ) {
                        Ok(RedirectFallbackOutcome::Sent) => report.sent += 1,
                        Ok(RedirectFallbackOutcome::Paused) => {
                            report.paused += 1;
                            report.skipped += 1;
                            paused_in_msg.insert(rule_id);
                            rules_dirty = true;
                        }
                        Ok(RedirectFallbackOutcome::Failed(fb)) => {
                            report.failed += 1;
                            if fb["retry"] == true {
                                report.retrying += 1;
                            } else {
                                report.skipped += 1;
                            }
                        }
                        Err(_) => {
                            report.failed += 1;
                            report.skipped += 1;
                        }
                    }
                }
                Ok(res) => {
                    tracing::warn!(
                        account,
                        msg_id,
                        rule_id,
                        error = %val(&res, "/error"),
                        "rule send did not complete immediately; left in outbox/drafts"
                    );
                    report.failed += 1;
                    if res["retry"] == true {
                        report.retrying += 1;
                    } else if res["permanent"] == true {
                        report.skipped += 1;
                    }
                }
                Err(e) => {
                    tracing::warn!(account, msg_id, rule_id, error = %e, "rule send errored");
                    report.failed += 1;
                    report.skipped += 1;
                }
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod rule_send_tests {
    use super::*;
    use crate::store::Store;
    use base64::Engine;
    use serde_json::json;

    fn sample_store() -> (tempfile::TempDir, Store) {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        s.seed().unwrap();
        let mut cfg = s.config("sample").unwrap();
        cfg["email"] = json!("me@bareed.example");
        s.save_config("sample", &cfg).unwrap();
        (tmp, s)
    }

    fn add_inbox_msg(s: &Store, id: &str, from: &str, subject: &str, ts: &str, extra: Value) {
        let mut msg = json!({
            "folder": "Inbox",
            "subject": subject,
            "receivedDateTime": ts,
            "internetMessageId": format!("<{id}@sender.test>"),
            "conversationId": format!("conv-{id}"),
            "from": {"emailAddress": {"name": "Sender", "address": from}},
            "toRecipients": [{"emailAddress": {"address": "user@bareed.example"}}],
            "body": {"content": format!("Body of {subject}")},
            "html": format!("<p>Body of {subject}<img src=\"https://tracker.evil/px.gif\"></p>"),
            "loopHeaders": crate::rules::LOOP_HEADERS_VERSION,
            "hasAttachments": false,
            "attachments": []
        });
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                msg[k] = v.clone();
            }
        }
        s.ingest("sample", id, msg, &[]).unwrap();
    }

    fn sent_messages(s: &Store) -> Vec<Value> {
        s.folder_message_ids("sample", "Sent")
            .unwrap()
            .into_iter()
            .filter_map(|id| s.record_if_present("sample", "Mail", &id).ok().flatten())
            .collect()
    }

    #[test]
    fn review_run_rule_now_sends_for_that_rule_only() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let ts = DateTime::from_timestamp(1_760_000_000 - 300, 0)
            .unwrap()
            .to_rfc3339();
        for (id, word, to) in [
            ("r-bill", "bill", "acct@work.test"),
            ("r-party", "party", "pal@else.test"),
        ] {
            run_at(&s, "sample", json!({"op":"rule","body":{"id":id,"name":id,"enabled":true,"mode":"all","stop":false,
                "conditions":[{"field":"subject","op":"contains","value":word}],"exceptions":[],
                "actions":[{"type":"forward","value":to}]}}), t0).unwrap();
        }
        add_inbox_msg(
            &s,
            "b1",
            "vendor@shop.test",
            "Old bill",
            &ts,
            json!({"isRead": false}),
        );
        add_inbox_msg(
            &s,
            "b2",
            "vendor@shop.test",
            "Read bill",
            &ts,
            json!({"isRead": true}),
        );
        add_inbox_msg(
            &s,
            "p1",
            "friend@shop.test",
            "Old party",
            &ts,
            json!({"isRead": false}),
        );
        let ids: Vec<String> = s
            .rules("sample")
            .unwrap()
            .iter()
            .map(|r| format!("{}={}", val(r, "/name"), val(r, "/id")))
            .collect();
        let bill = ids
            .iter()
            .find_map(|x| x.strip_prefix("r-bill="))
            .unwrap()
            .to_owned();
        let body = json!({"ruleId":bill,"folder":"Inbox","includeSubfolders":false,"readFilter":"unread","confirmSends":true});
        run_at(
            &s,
            "sample",
            json!({"op":"run-rule-now","body":body}),
            t0 + chrono::Duration::seconds(200),
        )
        .unwrap();
        let mut out: Vec<String> = sent_messages(&s)
            .iter()
            .map(|m| val(m, "/subject"))
            .filter(|x| x.starts_with("Fwd:"))
            .collect();
        out.sort();
        assert_eq!(out, ["Fwd: Old bill"]);
    }

    /// "Run rule now" moves first and sends only for the messages it moved:
    /// one the rule no longer acts on (here, moved away by hand since it was
    /// counted) gets nothing sent either.
    #[test]
    fn running_a_rule_sends_only_for_what_it_moved() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let ts = DateTime::from_timestamp(1_760_000_000 - 300, 0)
            .unwrap()
            .to_rfc3339();
        add_inbox_msg(&s, "b1", "vendor@shop.test", "One bill", &ts, json!({}));
        add_inbox_msg(&s, "b2", "vendor@shop.test", "Two bill", &ts, json!({}));
        s.save_item("sample", "Rules", json!({"id":"r","name":"bills","enabled":true,"mode":"all","stop":false,"exceptions":[],
            "conditions":[{"field":"subject","op":"contains","value":"bill"}],
            "actions":[{"type":"move","value":"Archive"},{"type":"forward","value":"acct@work.test"}]})).unwrap();
        let asked = run_at(
            &s,
            "sample",
            json!({"op":"run-rule-now","body":{"ruleId":"r","folder":"Inbox"}}),
            t0,
        )
        .unwrap();
        assert_eq!(
            (&asked["sendCount"], &asked["ids"]),
            (&json!(2), &json!(["b2", "b1"]))
        );
        s.user_mail_action("sample", "b2", &json!({"type":"move","value":"Archive"}))
            .unwrap();
        let mut body = asked.clone();
        body["confirmSends"] = json!(true);
        let ran = run_at(
            &s,
            "sample",
            json!({"op":"run-rule-now","body":body}),
            t0 + chrono::Duration::seconds(60),
        )
        .unwrap();
        let forwarded: Vec<String> = sent_messages(&s)
            .iter()
            .map(|m| val(m, "/subject"))
            .filter(|x| x.starts_with("Fwd:"))
            .collect();
        assert_eq!(
            (forwarded, &ran["sent"]),
            (vec!["Fwd: One bill".to_owned()], &json!(1))
        );
        assert_eq!(
            s.record("sample", "Mail", "b1").unwrap()["folder"],
            "Archive"
        );
    }

    /// A move-from-Junk + forward/reply rule run on Junk must never send
    /// without confirmation — and even when confirmed, pre-move Junk
    /// eligibility is preserved so Junk mail is never forwarded or replied to.
    #[test]
    fn move_from_junk_and_send_rule_never_sends_without_confirmation_or_from_junk() {
        let (_tmp, s) = sample_store();
        let mut cfg = s.config("sample").unwrap();
        if !cfg["folders"]
            .as_array()
            .is_some_and(|fs| fs.iter().any(|f| f["id"] == "Junk"))
        {
            cfg["folders"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":"Junk","name":"Junk","role":"junk"}));
            s.save_config("sample", &cfg).unwrap();
        }
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let ts = DateTime::from_timestamp(1_760_000_000 - 300, 0)
            .unwrap()
            .to_rfc3339();
        s.save_item(
            "sample",
            "Templates",
            json!({"id":"t1","name":"Auto","subject":"Thanks","body":"Got it."}),
        )
        .unwrap();
        s.save_item("sample", "Rules", json!({"id":"r-junk-fwd","name":"Rescue and forward","enabled":true,"mode":"all","stop":false,"exceptions":[],
            "conditions":[{"field":"subject","op":"contains","value":"bill"}],
            "actions":[{"type":"move","value":"Inbox"},{"type":"forward","value":"acct@work.test"},{"type":"reply","value":"t1"}]})).unwrap();

        // Unconfirmed manual run on Junk: preview sees 0 sends (source is Junk),
        // execution moves the message out of Junk, and must NOT send anything.
        add_inbox_msg(
            &s,
            "j1",
            "vendor@shop.test",
            "Junk bill 1",
            &ts,
            json!({"folder":"Junk"}),
        );
        let ran = run_at(
            &s,
            "sample",
            json!({"op":"run-rule-now","body":{"ruleId":"r-junk-fwd","folder":"Junk"}}),
            t0,
        )
        .unwrap();
        assert_ne!(
            ran["confirmSends"], true,
            "preview must report 0 sends for Junk"
        );
        assert_eq!(
            ran["sent"], 0,
            "must not forward or reply without confirmation"
        );
        assert_eq!(s.record("sample", "Mail", "j1").unwrap()["folder"], "Inbox");
        assert!(sent_messages(&s)
            .iter()
            .all(|m| !val(m, "/subject").starts_with("Fwd:")
                && val(m, "/subject") != "Re: Junk bill 1"));

        // Even with confirmSends=true, pre-move Junk eligibility blocks sends.
        add_inbox_msg(
            &s,
            "j2",
            "vendor@shop.test",
            "Junk bill 2",
            &ts,
            json!({"folder":"Junk"}),
        );
        let ran2 = run_at(&s, "sample", json!({"op":"run-rule-now","body":{"ruleId":"r-junk-fwd","folder":"Junk","confirmSends":true}}), t0 + chrono::Duration::seconds(30)).unwrap();
        assert_eq!(
            ran2["sent"], 0,
            "confirmed run on Junk must still block sends for Junk source mail"
        );
        assert_eq!(s.record("sample", "Mail", "j2").unwrap()["folder"], "Inbox");
        assert!(sent_messages(&s)
            .iter()
            .all(|m| !val(m, "/subject").starts_with("Fwd:")
                && val(m, "/subject") != "Re: Junk bill 2"));

        // Running all rules on Junk with confirmSends=true also preserves pre-move Junk protection.
        add_inbox_msg(
            &s,
            "j3",
            "vendor@shop.test",
            "Junk bill 3",
            &ts,
            json!({"folder":"Junk"}),
        );
        let ran3 = run_at(
            &s,
            "sample",
            json!({"op":"run","body":{"folder":"Junk","confirmSends":true}}),
            t0 + chrono::Duration::seconds(60),
        )
        .unwrap();
        assert_eq!(ran3["sent"], 0);
        assert!(sent_messages(&s)
            .iter()
            .all(|m| !val(m, "/subject").starts_with("Fwd:")
                && val(m, "/subject") != "Re: Junk bill 3"));
    }

    /// Nothing is saved or sent for a rule whose destination is gone: the mail
    /// would go out and the rest of the rule would then fail.
    #[test]
    fn running_a_rule_whose_destination_is_gone_sends_nothing() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let ts = DateTime::from_timestamp(1_760_000_000 - 300, 0)
            .unwrap()
            .to_rfc3339();
        add_inbox_msg(&s, "b1", "vendor@shop.test", "One bill", &ts, json!({}));
        let rule = json!({"id":"r","name":"bills","enabled":true,"mode":"all","stop":false,"exceptions":[],
            "conditions":[{"field":"subject","op":"contains","value":"bill"}],
            "actions":[{"type":"move","value":"gone"},{"type":"forward","value":"acct@work.test"}]});
        let before = s.rules("sample").unwrap().len();
        let mut new = rule.clone();
        new.as_object_mut().unwrap().remove("id");
        assert!(run_at(
            &s,
            "sample",
            json!({"op":"rule","runNow":true,"body":new}),
            t0
        )
        .is_err());
        assert_eq!(s.rules("sample").unwrap().len(), before);
        s.save_item("sample", "Rules", rule).unwrap();
        for confirm in [false, true] {
            assert!(run_at(&s, "sample", json!({"op":"run-rule-now","body":{"ruleId":"r","ids":["b1"],"confirmSends":confirm}}), t0).is_err());
        }
        assert!(sent_messages(&s)
            .iter()
            .all(|m| !val(m, "/subject").starts_with("Fwd:")));
        assert_eq!(s.record("sample", "Mail", "b1").unwrap()["folder"], "Inbox");
    }

    /// Save and run now on every folder says what that rule sends, and sends
    /// for the counted messages alone, before moving them.
    #[test]
    fn saving_and_running_a_rule_everywhere_counts_its_sends_first() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let ts = DateTime::from_timestamp(1_760_000_000 - 300, 0)
            .unwrap()
            .to_rfc3339();
        run_at(&s, "sample", json!({"op":"rule","body":{"name":"other","enabled":true,"mode":"all","stop":false,"exceptions":[],
            "conditions":[{"field":"subject","op":"contains","value":"bill"}],"actions":[{"type":"forward","value":"pal@else.test"}]}}), t0).unwrap();
        add_inbox_msg(&s, "b1", "vendor@shop.test", "One bill", &ts, json!({}));
        let asked = run_at(&s, "sample", json!({"op":"rule","runNow":true,"body":{"name":"bills","enabled":true,"folder":"*","mode":"all","stop":false,
            "exceptions":[],"conditions":[{"field":"subject","op":"contains","value":"bill"}],
            "actions":[{"type":"move","value":"Archive"},{"type":"forward","value":"acct@work.test"}]}}), t0).unwrap();
        let forwards = |s: &Store| {
            sent_messages(s)
                .iter()
                .filter(|m| val(m, "/subject").starts_with("Fwd:"))
                .map(|m| val(m, "/to"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            (&asked["confirmSends"], &asked["sendCount"], &asked["ids"]),
            (&json!(true), &json!(1), &json!(["b1"]))
        );
        assert!(forwards(&s).is_empty());
        assert_eq!(
            s.record("sample", "Mail", "b1").unwrap()["folder"],
            "Inbox",
            "nothing moves before the answer"
        );
        add_inbox_msg(&s, "b2", "vendor@shop.test", "Two bill", &ts, json!({}));
        let mut body = asked.clone();
        body["confirmSends"] = json!(true);
        let ran = run_at(
            &s,
            "sample",
            json!({"op":"run-rule-now","body":body}),
            t0 + chrono::Duration::seconds(60),
        )
        .unwrap();
        assert_eq!((&ran["sent"], &ran["matched"]), (&json!(1), &json!(1)));
        assert_eq!(forwards(&s).len(), 1);
        assert_eq!(
            s.record("sample", "Mail", "b1").unwrap()["folder"],
            "Archive"
        );
        assert_eq!(s.record("sample", "Mail", "b2").unwrap()["folder"], "Inbox");
    }

    /// A rule for the inbox that files and forwards still forwards, once its
    /// first action has taken the mail out of the inbox.
    #[test]
    fn an_inbox_rule_that_moves_mail_still_sends_it() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let ts = DateTime::from_timestamp(1_760_000_000 + 60, 0)
            .unwrap()
            .to_rfc3339();
        run_at(&s, "sample", json!({"op":"rule","body":{"name":"bills","enabled":true,"folder":"Inbox","mode":"all","stop":false,"exceptions":[],
            "conditions":[{"field":"subject","op":"contains","value":"bill"}],
            "actions":[{"type":"move","value":"Archive"},{"type":"forward","value":"acct@work.test"}]}}), t0).unwrap();
        add_inbox_msg(
            &s,
            "b",
            "vendor@shop.test",
            "One bill",
            &ts,
            json!({"folder":"Archive"}),
        );
        let ids = ["b".to_owned()];
        let now = t0 + chrono::Duration::seconds(90);
        assert_eq!(
            send_for_rules(
                &s,
                "sample",
                &ids,
                SendFor::Folder(Some("Inbox")),
                now,
                false,
                false
            )
            .unwrap()
            .sent,
            1
        );
    }

    #[test]
    fn forward_rule_sends_new_mail_only_strips_trackers_and_preserves_attachments() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let old_ts = DateTime::from_timestamp(1_760_000_000 - 300, 0)
            .unwrap()
            .to_rfc3339();
        let new_ts = DateTime::from_timestamp(1_760_000_000 + 60, 0)
            .unwrap()
            .to_rfc3339();

        run_at(
            &s,
            "sample",
            json!({
                "op": "rule",
                "body": {
                    "name": "Forward bills",
                    "enabled": true,
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "bill"}],
                    "exceptions": [],
                    "actions": [{"type": "forward", "value": "acct@work.test, finance@work.test"}]
                }
            }),
            t0,
        )
        .unwrap();

        add_inbox_msg(
            &s,
            "old-bill",
            "vendor@shop.test",
            "Old bill",
            &old_ts,
            json!({}),
        );
        add_inbox_msg(
            &s,
            "new-bill",
            "vendor@shop.test",
            "Monthly bill",
            &new_ts,
            json!({
                "hasAttachments": true,
                "attachments": [{
                    "name": "bill.pdf",
                    "contentType": "application/pdf",
                    "contentBytes": "JVBERi0="
                }]
            }),
        );

        let before_sent = sent_messages(&s).len();
        let rep = execute_rule_sends(
            &s,
            "sample",
            &["old-bill".into(), "new-bill".into()],
            t0 + chrono::Duration::seconds(120),
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            rep.sent, 1,
            "must forward only mail arriving after activeSince"
        );

        let sent = sent_messages(&s);
        assert_eq!(sent.len(), before_sent + 1);
        let fwd = sent
            .iter()
            .find(|m| val(m, "/subject") == "Fwd: Monthly bill")
            .unwrap();
        assert_eq!(fwd["autoSubmitted"], "auto-forwarded");
        assert_eq!(fwd["bareedAuto"], "rule-forward");
        assert_eq!(fwd["ruleAction"], "forward");
        assert_eq!(fwd["ruleSource"], "new-bill");
        assert!(
            fwd.get("rawMime").is_none(),
            "Sent copy must not duplicate rawMime"
        );
        assert_eq!(fwd["attachments"][0]["name"], "bill.pdf");
        assert!(
            val(fwd, "/html").contains("Body of Monthly bill"),
            "forwarded html must include original body: {}",
            val(fwd, "/html")
        );
        assert!(
            !val(fwd, "/html").contains("tracker.evil"),
            "remote tracker must be stripped"
        );

        // Unconfirmed manual folder run must NOT send; excludes already-sent new-bill from sendCount
        // and reports it under alreadySent.
        let unconfirmed = run_at(
            &s,
            "sample",
            json!({"op": "run", "body": {"folder": "Inbox", "apply": true}}),
            t0 + chrono::Duration::seconds(180),
        )
        .unwrap();
        assert_eq!(unconfirmed["needsConfirm"], true);
        assert_eq!(
            unconfirmed["sendCount"], 1,
            "already-sent new-bill must be excluded from sendCount"
        );
        assert_eq!(unconfirmed["alreadySent"], 1);
        assert_eq!(unconfirmed["sent"], 0);

        // "Run without sending" (skipSends: true) skips send actions without prompting.
        let no_send = run_at(
            &s,
            "sample",
            json!({"op": "run", "body": {"folder": "Inbox", "apply": true, "skipSends": true}}),
            t0 + chrono::Duration::seconds(190),
        )
        .unwrap();
        assert_ne!(no_send["needsConfirm"], true);
        assert_eq!(no_send["sent"], 0);
        assert_eq!(sent_messages(&s).len(), before_sent + 1);

        // Count preview reports only unsent old-bill; confirmed manual run sends only old-bill and claims it.
        assert_eq!(s.count_rule_sends("sample", "Inbox").unwrap(), 1);
        let confirmed = run_at(
            &s,
            "sample",
            json!({"op": "run", "body": {"folder": "Inbox", "apply": true, "confirmSends": true}}),
            t0 + chrono::Duration::seconds(200),
        )
        .unwrap();
        assert_eq!(
            confirmed["sent"], 1,
            "manual run must skip already-claimed new-bill"
        );

        // Running again sees 0 new sends and 2 already-sent; normal confirmed run sends 0.
        let second_preview = s.count_rule_sends_detail("sample", "Inbox").unwrap();
        assert_eq!(second_preview.new_sends, 0);
        assert_eq!(second_preview.already_sent, 2);
        let second_run = run_at(
            &s,
            "sample",
            json!({"op": "run", "body": {"folder": "Inbox", "apply": true, "confirmSends": true}}),
            t0 + chrono::Duration::seconds(210),
        )
        .unwrap();
        assert_eq!(
            second_run["sent"], 0,
            "second manual run must not forward duplicates"
        );

        // Explicit "Send again" (resend: true) re-sends both claimed messages.
        let resent = run_at(
            &s,
            "sample",
            json!({"op": "run", "body": {"folder": "Inbox", "apply": true, "confirmSends": true, "resend": true}}),
            t0 + chrono::Duration::seconds(220),
        )
        .unwrap();
        assert_eq!(
            resent["sent"], 2,
            "explicit resend must send both messages again"
        );
    }

    #[test]
    fn reply_template_enforces_per_conversation_and_per_sender_four_day_cooldown() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let new_ts = DateTime::from_timestamp(1_760_000_000 + 60, 0)
            .unwrap()
            .to_rfc3339();

        let tmpl = run_at(
            &s,
            "sample",
            json!({"op": "template", "body": {"name": "Ack", "subject": "", "body": "We got your message."}}),
            t0,
        )
        .unwrap();
        let tid = val(&tmpl, "/id");

        run_at(
            &s,
            "sample",
            json!({
                "op": "rule",
                "body": {
                    "name": "Auto ack",
                    "enabled": true,
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "help"}],
                    "exceptions": [],
                    "actions": [{"type": "reply", "value": tid}]
                }
            }),
            t0,
        )
        .unwrap();

        // Two distinct conversations from the same sender within 4 days -> only ONE reply.
        add_inbox_msg(
            &s,
            "c-a",
            "repeat@client.test",
            "Need help A",
            &new_ts,
            json!({"conversationId": "conv-a"}),
        );
        add_inbox_msg(
            &s,
            "c-b",
            "repeat@client.test",
            "Need help B",
            &new_ts,
            json!({"conversationId": "conv-b"}),
        );

        let rep1 = execute_rule_sends(
            &s,
            "sample",
            &["c-a".into(), "c-b".into()],
            t0 + chrono::Duration::seconds(120),
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            rep1.sent, 1,
            "two conversations from one sender within 4 days must send only one reply"
        );

        // After the 4-day cooldown expires, a third conversation from the same sender gets a reply.
        let later = t0 + chrono::Duration::seconds(crate::rules::REPLY_SENDER_COOLDOWN_SECS + 300);
        add_inbox_msg(
            &s,
            "c-c",
            "repeat@client.test",
            "Need help C",
            &later.to_rfc3339(),
            json!({"conversationId": "conv-c"}),
        );
        let rep2 = execute_rule_sends(&s, "sample", &["c-c".into()], later, false, false).unwrap();
        assert_eq!(
            rep2.sent, 1,
            "new conversation after 4-day sender cooldown must be allowed"
        );
    }

    #[test]
    fn automatic_send_dedupes_across_uidvalidity_reset_and_cache_rebuild() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let new_ts = DateTime::from_timestamp(1_760_000_000 + 60, 0)
            .unwrap()
            .to_rfc3339();

        run_at(
            &s,
            "sample",
            json!({
                "op": "rule",
                "body": {
                    "name": "Forward invoices",
                    "enabled": true,
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "invoice"}],
                    "exceptions": [],
                    "actions": [{"type": "forward", "value": "acct@work.test"}]
                }
            }),
            t0,
        )
        .unwrap();

        add_inbox_msg(
            &s,
            "m-orig",
            "vendor@shop.test",
            "Invoice 100",
            &new_ts,
            json!({"internetMessageId": "<inv-100@vendor.test>"}),
        );
        let first = execute_rule_sends(
            &s,
            "sample",
            &["m-orig".into()],
            t0 + chrono::Duration::seconds(120),
            false,
            false,
        )
        .unwrap();
        assert_eq!(first.sent, 1);

        // Simulate UIDVALIDITY reset / cache rebuild: delete old local record and re-ingest
        // with a brand-new local ID but the same RFC 5322 Message-ID.
        s.remove("sample", "Mail", "m-orig").unwrap();
        add_inbox_msg(
            &s,
            "m-resynced",
            "vendor@shop.test",
            "Invoice 100",
            &new_ts,
            json!({"internetMessageId": "<inv-100@vendor.test>"}),
        );
        let second = execute_rule_sends(
            &s,
            "sample",
            &["m-resynced".into()],
            t0 + chrono::Duration::seconds(180),
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            second.sent, 0,
            "re-synced message with same internetMessageId must not re-send"
        );
    }

    #[test]
    fn rate_limit_stamps_survive_store_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let t0 = 1_760_000_000_i64;
        let rule_id = {
            let s = Store::open(tmp.path()).unwrap();
            s.seed().unwrap();
            let r = s
                .save_item(
                    "sample",
                    "Rules",
                    json!({
                        "name": "Persist limit",
                        "enabled": true,
                        "activeSince": t0,
                        "mode": "all",
                        "stop": false,
                        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                        "exceptions": [],
                        "actions": [{"type": "forward", "value": "dest@work.test"}]
                    }),
                )
                .unwrap();
            for i in 0..(crate::rules::RULE_HOURLY_LIMIT - 1) {
                assert_eq!(
                    s.check_and_record_rule_send("sample", &r, t0 + i as i64)
                        .unwrap(),
                    crate::rules::RateDecision::Allow
                );
            }
            r
        };

        // Reopen the Store on the exact same directory: the recorded stamps must persist.
        let s2 = Store::open(tmp.path()).unwrap();
        assert_eq!(
            s2.check_and_record_rule_send("sample", &rule_id, t0 + 100)
                .unwrap(),
            crate::rules::RateDecision::Allow
        );
        assert_eq!(
            s2.check_and_record_rule_send("sample", &rule_id, t0 + 101)
                .unwrap(),
            crate::rules::RateDecision::RuleLimitReached
        );
        let rule = s2.record("sample", "Rules", &rule_id).unwrap();
        assert_eq!(rule["paused"], true);
    }

    #[test]
    fn reply_template_sends_once_per_conversation_and_blocks_lists_and_loops() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let new_ts = DateTime::from_timestamp(1_760_000_000 + 60, 0)
            .unwrap()
            .to_rfc3339();

        let tmpl = run_at(
            &s,
            "sample",
            json!({"op": "template", "body": {"name": "Ack", "subject": "", "body": "We got your message."}}),
            t0,
        )
        .unwrap();
        let tid = val(&tmpl, "/id");

        run_at(
            &s,
            "sample",
            json!({
                "op": "rule",
                "body": {
                    "name": "Auto ack",
                    "enabled": true,
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "help"}],
                    "exceptions": [],
                    "actions": [{"type": "reply", "value": tid}]
                }
            }),
            t0,
        )
        .unwrap();

        add_inbox_msg(
            &s,
            "h1",
            "cust@client.test",
            "Need help",
            &new_ts,
            json!({"conversationId": "c-same"}),
        );
        add_inbox_msg(
            &s,
            "h2",
            "cust@client.test",
            "Re: Need help",
            &new_ts,
            json!({"conversationId": "c-same"}),
        );
        add_inbox_msg(
            &s,
            "h-list",
            "list@lists.test",
            "Need help list",
            &new_ts,
            json!({"listId": true}),
        );
        add_inbox_msg(
            &s,
            "h-auto",
            "bot@svc.test",
            "Need help auto",
            &new_ts,
            json!({"autoSubmitted": "auto-generated"}),
        );

        let rep = execute_rule_sends(
            &s,
            "sample",
            &["h1".into(), "h2".into(), "h-list".into(), "h-auto".into()],
            t0 + chrono::Duration::seconds(120),
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            rep.sent, 1,
            "must reply once per conversation and skip list/auto mail"
        );

        let sent = sent_messages(&s);
        let reply = sent
            .iter()
            .find(|m| val(m, "/subject") == "Re: Need help")
            .unwrap();
        assert_eq!(reply["autoSubmitted"], "auto-replied");
        assert_eq!(reply["bareedAuto"], "rule-reply");
        assert_eq!(reply["inReplyTo"], "<h1@sender.test>");
    }

    #[test]
    fn rate_limit_pauses_rule_and_resume_restores_it() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let new_ts = DateTime::from_timestamp(1_760_000_000 + 60, 0)
            .unwrap()
            .to_rfc3339();

        run_at(
            &s,
            "sample",
            json!({
                "op": "rule",
                "body": {
                    "name": "Burst forward",
                    "enabled": true,
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "ping"}],
                    "exceptions": [],
                    "actions": [{"type": "forward", "value": "dest@work.test"}]
                }
            }),
            t0,
        )
        .unwrap();

        let mut ids = Vec::new();
        for i in 0..(crate::rules::RULE_HOURLY_LIMIT + 3) {
            let id = format!("p-{i}");
            add_inbox_msg(
                &s,
                &id,
                "alice@sender.test",
                &format!("ping {i}"),
                &new_ts,
                json!({}),
            );
            ids.push(id);
        }

        let rep = execute_rule_sends(
            &s,
            "sample",
            &ids,
            t0 + chrono::Duration::seconds(120),
            false,
            false,
        )
        .unwrap();
        assert_eq!(rep.sent, crate::rules::RULE_HOURLY_LIMIT);
        assert_eq!(rep.paused, 1);
        assert_eq!(
            rep.skipped, 1,
            "rate-limited drop must be reported as skipped"
        );

        let rules = s.rules("sample").unwrap();
        let r = rules
            .iter()
            .find(|r| val(r, "/name") == "Burst forward")
            .unwrap();
        assert_eq!(r["paused"], true);
        assert_eq!(r["pausedReason"], "rule-limit");

        let rid = val(r, "/id");
        run_at(
            &s,
            "sample",
            json!({"op": "resume-rule", "id": rid}),
            t0 + chrono::Duration::seconds(200),
        )
        .unwrap();
        let resumed = s.record("sample", "Rules", &rid).unwrap();
        assert!(resumed["paused"].is_null());
        assert_eq!(resumed["enabled"], true);
        assert_eq!(resumed["activeSince"], t0.timestamp() + 200);
    }

    #[test]
    fn local_file_forward_is_an_attachment_and_copy_keeps_original() {
        let (_tmp, s) = sample_store();
        let now = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let rule = json!({"id":"files","name":"Files","enabled":true,"mode":"all","folder":"Inbox","stop":true,
            "conditions":[{"field":"subject","op":"equals","value":"agreement"}],
            "exceptions":[],"actions":[{"type":"copy","value":"Archive"},{"type":"forward as file","value":"legal@work.test"}]});
        s.save_item("sample", "Rules", rule.clone()).unwrap();
        add_inbox_msg(
            &s,
            "f1",
            "partner@firm.test",
            "Agreement",
            &now.to_rfc3339(),
            json!({}),
        );
        let found = s
            .preview_local_rule_details("sample", &rule, None, None, None, now.timestamp_micros())
            .unwrap();
        assert_eq!(found["ids"], json!(["f1"]));
        let n = s.mail_ids("sample").unwrap().len();
        let result=run_at(&s,"sample",json!({"op":"run-rule-now","body":{"ruleId":"files","ids":found["ids"],"confirmSends":true}}),now+chrono::Duration::seconds(60)).unwrap();
        assert_eq!(result["sent"], 1);
        assert_eq!(s.record("sample", "Mail", "f1").unwrap()["folder"], "Inbox");
        let ids = s.mail_ids("sample").unwrap();
        assert!(ids.len() > n);
        assert!(ids.iter().any(|id| s
            .record("sample", "Mail", id)
            .is_ok_and(|m| m["folder"] == "Archive" && m["subject"] == "Agreement")));
        assert!(sent_messages(&s)
            .iter()
            .any(|m| m["ruleAction"] == "forward as file"
                && m["attachments"][0]["name"] == "Original message.eml"));
    }

    #[test]
    fn redirect_rule_uses_attachment_fallback_on_sample_and_resent_only_with_wire_bytes() {
        let (_tmp, s) = sample_store();
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let new_ts = DateTime::from_timestamp(1_760_000_000 + 60, 0)
            .unwrap()
            .to_rfc3339();

        run_at(
            &s,
            "sample",
            json!({
                "op": "rule",
                "body": {
                    "name": "Redirect contracts",
                    "enabled": true,
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "contract"}],
                    "exceptions": [],
                    "actions": [{"type": "redirect", "value": "legal@work.test"}]
                }
            }),
            t0,
        )
        .unwrap();

        add_inbox_msg(
            &s,
            "c1",
            "partner@firm.test",
            "New contract",
            &new_ts,
            json!({}),
        );
        let rep = execute_rule_sends(
            &s,
            "sample",
            &["c1".into()],
            t0 + chrono::Duration::seconds(120),
            false,
            false,
        )
        .unwrap();
        assert_eq!(rep.sent, 1);

        // On sample (wire == false), redirect must use the .eml attachment fallback,
        // and the Sent copy must keep ruleAction + ruleSource without copying rawMime.
        let sent = sent_messages(&s);
        let redir = sent
            .iter()
            .find(|m| val(m, "/ruleAction") == "redirect")
            .expect("redirect must appear in Sent");
        assert_eq!(redir["autoSubmitted"], "auto-forwarded");
        assert_eq!(redir["bareedAuto"], "rule-redirect");
        assert_eq!(redir["ruleSource"], "c1");
        assert!(
            redir.get("rawMime").is_none(),
            "Sent copy must not store rawMime"
        );
        let att = &redir["attachments"][0];
        assert_eq!(att["name"], "Original message.eml");
        assert_eq!(att["contentType"], "message/rfc822");
        let eml_bytes = base64::engine::general_purpose::STANDARD
            .decode(att["contentBytes"].as_str().unwrap())
            .unwrap();
        let parsed = crate::provider::mime::read(&eml_bytes, t0.fixed_offset());
        assert_eq!(
            parsed["from"]["emailAddress"]["address"],
            "partner@firm.test"
        );
        assert_eq!(parsed["subject"], "New contract");

        // With genuine verbatim wire bytes on a non-Gmail IMAP account, prepare_redirect_draft
        // produces a Resent-* rawMime draft leaving DKIM-Signature, ARC-Seal, and body untouched.
        let wire_msg = b"ARC-Seal: i=1; a=rsa-sha256; d=relay.test; b=arc==\r\n\
DKIM-Signature: v=1; a=rsa-sha256; d=firm.test; s=k1; h=from:to:subject; bh=abc=; b=sig==\r\n\
From: partner@firm.test\r\n\
To: me@imap.example\r\n\
Subject: New contract\r\n\
\r\n\
Signed contract body.\r\n";
        let imap_cfg = json!({"provider": "imap", "email": "me@imap.example", "smtpHost": "smtp.imap.example"});
        let orig_rec = s.record("sample", "Mail", "c1").unwrap();
        let targets = vec!["legal@work.test".to_owned()];

        let (resent_draft, used_resent) = prepare_redirect_draft(
            &imap_cfg,
            &orig_rec,
            wire_msg,
            true,
            &targets,
            "r1",
            "Redirect contracts",
            t0,
        )
        .unwrap();
        assert!(
            used_resent,
            "verbatim wire bytes on non-Gmail IMAP must use Resent-*"
        );
        assert_eq!(resent_draft["ruleSource"], "c1");
        let raw_b64 = resent_draft["rawMime"].as_str().unwrap();
        let raw = base64::engine::general_purpose::STANDARD
            .decode(raw_b64)
            .unwrap();
        assert!(
            raw.ends_with(wire_msg),
            "original wire bytes including DKIM/ARC must be untouched"
        );
        let raw_text = String::from_utf8_lossy(&raw);
        assert!(raw_text.contains("Resent-From: me@imap.example\r\n"));
        assert!(raw_text.contains("Resent-To: legal@work.test\r\n"));

        // When wire == false on IMAP (e.g. raw fetch error -> reconstructed .eml), fall back to attachment.
        let (fallback_draft, used_resent_no_wire) = prepare_redirect_draft(
            &imap_cfg,
            &orig_rec,
            wire_msg,
            false,
            &targets,
            "r1",
            "Redirect contracts",
            t0,
        )
        .unwrap();
        assert!(
            !used_resent_no_wire,
            "reconstructed .eml (wire == false) must never send Resent-*"
        );
        assert!(fallback_draft.get("rawMime").is_none());
        assert_eq!(
            fallback_draft["attachments"][0]["name"],
            "Original message.eml"
        );

        // Proton Bridge also uses the attachment fallback even when wire == true.
        let proton_cfg = json!({"provider": "proton", "email": "me@proton.me"});
        let (proton_draft, used_resent_proton) = prepare_redirect_draft(
            &proton_cfg,
            &orig_rec,
            wire_msg,
            true,
            &targets,
            "r1",
            "Redirect contracts",
            t0,
        )
        .unwrap();
        assert!(
            !used_resent_proton,
            "Proton Bridge must use attachment fallback"
        );
        assert_eq!(
            proton_draft["attachments"][0]["name"],
            "Original message.eml"
        );
    }

    #[test]
    fn sync_mail_first_sync_never_triggers_rule_sends() {
        use crate::provider::fixtures::http;
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let msg_ts = DateTime::from_timestamp(1_760_000_000 + 60, 0)
            .unwrap()
            .to_rfc3339();
        let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
        let base_for_http = base.clone();
        let msg_ts_http = msg_ts.clone();
        let (url, log) = http(move |r| {
            let path = r.path.split('?').next().unwrap_or(&r.path);
            match (r.method.as_str(), path) {
                ("GET", "/v1.0/me/mailFolders/inbox") => {
                    (200, json!({"id": "inbox-id", "displayName": "Inbox"}).to_string())
                }
                ("GET", "/v1.0/me/mailFolders") => (
                    200,
                    json!({"value": [{"id": "inbox-id", "displayName": "Inbox", "childFolderCount": 0}]}).to_string(),
                ),
                ("GET", p) if p.ends_with("/messages/delta") => {
                    let u = base_for_http.get().unwrap();
                    (
                        200,
                        json!({
                            "value": [{
                                "id": "gm-1",
                                "subject": "Monthly bill",
                                "receivedDateTime": msg_ts_http,
                                "internetMessageId": "<gm-1@vendor.test>",
                                "conversationId": "conv-gm-1",
                                "from": {"emailAddress": {"name": "Vendor", "address": "vendor@shop.test"}},
                                "toRecipients": [{"emailAddress": {"address": "me@outlook.com"}}],
                                "body": {"contentType": "text", "content": "Bill body"},
                                "isRead": false,
                                "hasAttachments": false
                            }],
                            "@odata.deltaLink": format!("{u}/v1.0/delta-done")
                        })
                        .to_string(),
                    )
                }
                ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") => {
                    (404, json!({"error": {"code": "ErrorFolderNotFound"}}).to_string())
                }
                _ => (200, json!({}).to_string()),
            }
        });
        base.set(url.clone()).unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        let acct = s
            .connect_account(json!({
                "provider": "outlook",
                "email": "me@outlook.com",
                "homeId": "u.9188040d-6c67-4c5b-b112-36a304b66dad",
                "oauth": {"accessToken": "live", "expiresAt": Utc::now().timestamp() + 3600, "refreshToken": "r"},
                "folders": [{"id": "inbox-id", "name": "Inbox", "role": "inbox"}],
                "testEnv": {"graph": format!("{url}/v1.0"), "authority": url}
            }))
            .unwrap();
        // Create an enabled forward rule BEFORE the account's first sync (no saved cursor yet).
        run_at(
            &s,
            &acct,
            json!({
                "op": "rule",
                "body": {
                    "name": "Forward bills",
                    "enabled": true,
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "bill"}],
                    "exceptions": [],
                    "actions": [{"type": "forward", "value": "acct@work.test"}]
                }
            }),
            t0,
        )
        .unwrap();

        sync_mail(&s, &acct, t0 + chrono::Duration::seconds(120), false).unwrap();

        let calls = log.lock().unwrap();
        assert!(
            !calls.iter().any(|c| c.path.contains("sendMail")
                || (c.method == "POST" && c.path.contains("/messages"))),
            "first sync with no prior cursor must never send rule mail: {:?}",
            calls
                .iter()
                .map(|c| format!("{} {}", c.method, c.path))
                .collect::<Vec<_>>()
        );
        assert!(s.folder_message_ids(&acct, "inbox-id").unwrap().len() == 1);
    }

    #[test]
    fn import_server_rules_disables_send_copy_unless_server_rule_turned_off() {
        use crate::provider::fixtures::http;
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let allow_patch = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let allow_patch_http = allow_patch.clone();
        let disabled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let disabled_http = disabled.clone();
        let server_rule = json!({
            "id": "srv-fwd-1",
            "displayName": "Forward bills",
            "sequence": 1,
            "isEnabled": true,
            "conditions": {"subjectContains": ["bill"]},
            "actions": {"forwardTo": [{"emailAddress": {"address": "acct@work.test"}}]}
        });
        let srv_for_http = server_rule.clone();
        let (url, _log) = http(move |r| {
            let path = r.path.split('?').next().unwrap_or(&r.path);
            let mut cur = srv_for_http.clone();
            cur["isEnabled"] = json!(!disabled_http.load(std::sync::atomic::Ordering::SeqCst));
            match (r.method.as_str(), path) {
                ("POST", p) if p.contains("/token") => (
                    200,
                    json!({
                        "access_token": "live-settings",
                        "expires_in": 3600,
                        "refresh_token": "r",
                        "token_type": "Bearer"
                    })
                    .to_string(),
                ),
                ("GET", "/v1.0/me/mailFolders/inbox/messageRules") => {
                    (200, json!({"value": [cur]}).to_string())
                }
                ("GET", "/v1.0/me/mailFolders/inbox/messageRules/srv-fwd-1") => {
                    (200, cur.to_string())
                }
                ("PATCH", "/v1.0/me/mailFolders/inbox/messageRules/srv-fwd-1") => {
                    if allow_patch_http.load(std::sync::atomic::Ordering::SeqCst) {
                        disabled_http.store(true, std::sync::atomic::Ordering::SeqCst);
                        cur["isEnabled"] = json!(false);
                        (200, cur.to_string())
                    } else {
                        (
                            403,
                            json!({"error": {"code": "ErrorAccessDenied"}}).to_string(),
                        )
                    }
                }
                _ => (200, json!({}).to_string()),
            }
        });

        let make_acct = |s: &Store| {
            s.connect_account(json!({
                "provider": "outlook",
                "email": "me@outlook.com",
                "homeId": "u.t",
                "clientId": "11111111-1111-1111-1111-111111111111",
                "oauth": {"accessToken": "live", "expiresAt": Utc::now().timestamp() + 3600, "refreshToken": "r"},
                "folders": [{"id": "inbox-id", "name": "Inbox", "role": "inbox"}],
                "testEnv": {"graph": format!("{url}/v1.0"), "authority": url}
            }))
            .unwrap()
        };

        // 1. turnOff == false -> copy MUST be saved disabled with "The server already forwards this mail".
        {
            let tmp = tempfile::tempdir().unwrap();
            let s = Store::open(tmp.path()).unwrap();
            let acct = make_acct(&s);
            let res = run_at(
                &s,
                &acct,
                json!({
                    "op": "import-server-rules",
                    "rules": [server_rule],
                    "names": ["Forward bills"],
                    "all": [],
                    "labels": {},
                    "turnOff": false,
                    "turnOffIds": []
                }),
                t0,
            )
            .unwrap();
            let saved = s.rules(&acct).unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(
                saved[0]["enabled"], false,
                "must stay off while server rule stays on"
            );
            let gaps = saved[0]["source"]["gaps"].as_array().unwrap();
            assert!(gaps.iter().any(|g| g["t"] == "server_forwards"));
            assert_eq!(
                crate::server_rules::to_local::gap_text(&gaps[0], &|k| k.to_owned()),
                "The server already forwards this mail"
            );
            assert_eq!(res["import"]["partial"], 1);
        }

        // 2. turnOff == true but server PATCH fails -> copy stays disabled with the same note.
        {
            let tmp = tempfile::tempdir().unwrap();
            let s = Store::open(tmp.path()).unwrap();
            let acct = make_acct(&s);
            run_at(
                &s,
                &acct,
                json!({
                    "op": "import-server-rules",
                    "rules": [server_rule],
                    "names": ["Forward bills"],
                    "all": [],
                    "labels": {},
                    "turnOff": true,
                    "turnOffIds": ["srv-fwd-1"]
                }),
                t0,
            )
            .unwrap();
            let saved = s.rules(&acct).unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(
                saved[0]["enabled"], false,
                "must stay off when turning off server rule fails"
            );
            assert!(saved[0]["source"]["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|g| g["t"] == "server_forwards"));
        }

        // 3. turnOff == true and server PATCH succeeds -> copy is enabled without the gap.
        {
            allow_patch.store(true, std::sync::atomic::Ordering::SeqCst);
            let tmp = tempfile::tempdir().unwrap();
            let s = Store::open(tmp.path()).unwrap();
            let acct = make_acct(&s);
            run_at(
                &s,
                &acct,
                json!({
                    "op": "import-server-rules",
                    "rules": [server_rule],
                    "names": ["Forward bills"],
                    "all": [],
                    "labels": {},
                    "turnOff": true,
                    "turnOffIds": ["srv-fwd-1"]
                }),
                t0,
            )
            .unwrap();
            let saved = s.rules(&acct).unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(
                saved[0]["enabled"], true,
                "enabled once server rule is confirmed off"
            );
            assert!(saved[0]["source"]["gaps"]
                .as_array()
                .is_none_or(|g| g.is_empty()));

            // Linked forward copy tracks fingerprint drift when the server rule's target changes.
            let mut changed_srv = server_rule.clone();
            changed_srv["actions"]["forwardTo"] =
                json!([{"emailAddress": {"address": "cfo@work.test"}}]);
            let flags = crate::server_rules::linked::flags(
                &acct,
                &saved,
                &crate::server_rules::linked::listed(&[changed_srv]),
            );
            assert_eq!(flags.len(), 1, "changing forwardTo target must flag drift");
            assert_eq!(flags[0].drift, crate::server_rules::linked::Drift::Changed);

            // Re-enabling the server rule on the server must automatically switch off
            // the enabled linked send copy and add the server_forwards gap to prevent
            // double-forwarding.
            let mut listed_res = json!({"rules": [server_rule], "capabilities": {"labels": null}});
            link_server_rules(&s, &acct, &mut listed_res, None).unwrap();
            let after_reenable = s.rules(&acct).unwrap();
            assert_eq!(after_reenable.len(), 1);
            assert_eq!(
                after_reenable[0]["enabled"], false,
                "linked send copy must be turned off when its server rule is re-enabled"
            );
            assert!(
                after_reenable[0]["source"]["gaps"]
                    .as_array()
                    .is_some_and(|g| g.iter().any(|x| x["t"] == "server_forwards")),
                "server_forwards gap must be recorded: {:?}",
                after_reenable[0]["source"]
            );
        }
    }

    #[test]
    fn remove_rule_clears_send_state_and_prune_drops_keys_older_than_90_days() {
        let (_tmp, s) = sample_store();
        let t0 = 1_760_000_000_i64;
        let r1 = s
            .save_item(
                "sample",
                "Rules",
                json!({
                    "name": "Rule 1",
                    "enabled": true,
                    "activeSince": t0,
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                    "exceptions": [],
                    "actions": [{"type": "forward", "value": "dest@work.test"}]
                }),
            )
            .unwrap();
        let r2 = s
            .save_item(
                "sample",
                "Rules",
                json!({
                    "name": "Rule 2",
                    "enabled": true,
                    "activeSince": t0,
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "y"}],
                    "exceptions": [],
                    "actions": [{"type": "forward", "value": "dest@work.test"}]
                }),
            )
            .unwrap();

        assert!(s
            .try_claim_rule_send("sample", &r1, "msgid:m1", t0)
            .unwrap());
        assert!(s
            .try_claim_rule_reply("sample", &r1, "conv:1", "a@b.test", t0)
            .unwrap());
        assert!(s
            .try_claim_rule_send(
                "sample",
                &r2,
                "msgid:old",
                t0 - crate::rules::RULE_SENT_RETENTION_SECS - 60
            )
            .unwrap());
        assert!(s
            .try_claim_rule_send("sample", &r2, "msgid:recent", t0 - 3600)
            .unwrap());
        assert!(s
            .try_claim_rule_reply(
                "sample",
                &r2,
                "conv:old",
                "old@b.test",
                t0 - crate::rules::RULE_SENT_RETENTION_SECS - 60
            )
            .unwrap());
        assert!(s
            .try_claim_rule_reply("sample", &r2, "conv:recent", "new@b.test", t0 - 3600)
            .unwrap());

        // Removing r1 deletes all r1 send/reply state without touching r2.
        remove_rule(&s, "sample", &r1).unwrap();
        assert!(!s.rule_has_sent("sample", &r1, "msgid:m1").unwrap());
        assert!(!s.rule_has_replied("sample", &r1, "conv:1").unwrap());
        assert!(s.rule_has_sent("sample", &r2, "msgid:recent").unwrap());

        // Pruning drops keys older than 90 days while keeping recent ones.
        let pruned = s
            .prune_rule_send_state("sample", t0 - crate::rules::RULE_SENT_RETENTION_SECS)
            .unwrap();
        assert!(
            pruned >= 2,
            "expected old sent + reply keys pruned, got {pruned}"
        );
        assert!(!s.rule_has_sent("sample", &r2, "msgid:old").unwrap());
        assert!(!s.rule_has_replied("sample", &r2, "conv:old").unwrap());
        assert!(s.rule_has_sent("sample", &r2, "msgid:recent").unwrap());
        assert!(s.rule_has_replied("sample", &r2, "conv:recent").unwrap());
    }

    #[test]
    fn timed_deliver_runs_redirect_attachment_fallback_on_permanent_smtp_rejection() {
        use crate::provider::fixtures::{cert, imap, smtp, SmtpState};
        use crate::reminders::Clock;
        use std::sync::{Arc, Mutex};

        let cert = cert();
        let smtp_state = Arc::new(Mutex::new(SmtpState {
            reject_resent_data: true,
            ..Default::default()
        }));
        let smtp_port = smtp(cert.server.clone(), smtp_state.clone());
        let imap_port = imap(cert.server.clone(), Default::default());
        let config = json!({
            "id": "imap-fb",
            "provider": "imap",
            "email": "me@imap.example",
            "username": "local",
            "password": "fixture",
            "imapHost": "127.0.0.1",
            "imapPort": imap_port,
            "imapTls": "STARTTLS",
            "smtpHost": "127.0.0.1",
            "smtpPort": smtp_port.to_string(),
            "smtpTls": "STARTTLS",
            "certificate": cert.pem,
            "testPinnedTls": true,
        });
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        s.save_config("imap-fb", &config).unwrap();

        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let rule_id = s
            .save_item(
                "imap-fb",
                "Rules",
                json!({
                    "name": "Redirect contracts",
                    "enabled": true,
                    "activeSince": t0.timestamp(),
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "contract"}],
                    "exceptions": [],
                    "actions": [{"type": "redirect", "value": "legal@work.test"}]
                }),
            )
            .unwrap();

        let wire_msg = b"From: partner@firm.test\r\n\
To: me@imap.example\r\n\
Bcc: secret@hidden.test\r\n\
Subject: New contract\r\n\
\r\n\
Contract terms.\r\n";
        let resent_raw = crate::rules::build_resent_raw(
            wire_msg,
            "me@imap.example",
            &["legal@work.test".to_owned()],
            t0,
        )
        .unwrap();
        let orig = json!({"id": "orig-1", "subject": "New contract", "body": {"content": "Contract terms."}});
        let mut draft = crate::rules::build_redirect_resent_draft(
            &resent_raw,
            &orig,
            &["legal@work.test".to_owned()],
            &rule_id,
            "Redirect contracts",
            t0.timestamp(),
        );
        draft["sendAt"] = json!(t0.timestamp() + 60);
        s.store_item("imap-fb", "drafts", draft, false).unwrap();

        let notice = Clock::mail_due(&s, "imap-fb", t0 + chrono::Duration::seconds(120)).unwrap();
        assert!(
            notice["notice"].is_null(),
            "fallback success must not emit a rejection notice: {notice}"
        );
        let st = smtp_state.lock().unwrap();
        assert_eq!(
            st.submissions, 2,
            "must try Resent-* first (554) and then .eml fallback (250)"
        );
        let last_sent = String::from_utf8_lossy(&st.message);
        assert!(
            last_sent.contains("Original message.eml") || last_sent.contains("message/rfc822"),
            "second submission must be the .eml attachment fallback: {last_sent}"
        );
        assert!(
            !last_sent.contains("secret@hidden.test"),
            "Bcc must never leak in the fallback attachment: {last_sent}"
        );
        assert!(s.due("imap-fb", "outbox", i64::MAX).unwrap().is_empty());
    }

    #[test]
    fn untrusted_smtp_certificate_stops_rule_send_without_retrying_or_fallback() {
        use crate::provider::fixtures::{cert, imap, smtp, SmtpState};
        use crate::reminders::Clock;
        use std::sync::{Arc, Mutex};

        let cert = cert();
        let smtp_state = Arc::new(Mutex::new(SmtpState::default()));
        let smtp_port = smtp(cert.server.clone(), smtp_state.clone());
        let imap_port = imap(cert.server.clone(), Default::default());
        // Production public-CA path (no testPinnedTls): the server's self-signed
        // certificate must be rejected and surfaced for user action, never retried silently.
        let config = json!({
            "id": "imap-bad-tls",
            "provider": "imap",
            "email": "me@imap.example",
            "username": "local",
            "password": "fixture",
            "imapHost": "127.0.0.1",
            "imapPort": imap_port,
            "imapTls": "STARTTLS",
            "smtpHost": "127.0.0.1",
            "smtpPort": smtp_port.to_string(),
            "smtpTls": "STARTTLS",
        });
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        s.save_config("imap-bad-tls", &config).unwrap();

        let t0 = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let wire_msg =
            b"From: partner@firm.test\r\nTo: me@imap.example\r\nSubject: Contract\r\n\r\nBody.\r\n";
        let resent_raw = crate::rules::build_resent_raw(
            wire_msg,
            "me@imap.example",
            &["legal@work.test".to_owned()],
            t0,
        )
        .unwrap();
        let orig = json!({"id": "orig-tls", "subject": "Contract", "body": {"content": "Body."}});
        let mut draft = crate::rules::build_redirect_resent_draft(
            &resent_raw,
            &orig,
            &["legal@work.test".to_owned()],
            "r-tls",
            "Redirect contracts",
            t0.timestamp(),
        );
        draft["sendAt"] = json!(t0.timestamp() + 60);
        let stored = s
            .store_item("imap-bad-tls", "drafts", draft, false)
            .unwrap();
        let draft_id = val(&stored, "/id");

        let notice =
            Clock::mail_due(&s, "imap-bad-tls", t0 + chrono::Duration::seconds(120)).unwrap();
        let text = val(&notice, "/notice");
        assert!(
            text.contains("Check the server certificate for 127.0.0.1"),
            "certificate failure must name the server in a visible notice: {text}"
        );
        assert!(
            !text.contains("will retry") && !text.contains("delayed"),
            "certificate failure must not be classified as a silent retry: {text}"
        );
        assert!(
            s.due("imap-bad-tls", "outbox", i64::MAX)
                .unwrap()
                .is_empty(),
            "draft must be removed from outbox instead of retrying forever"
        );
        let saved_draft = s.record("imap-bad-tls", "drafts", &draft_id).unwrap();
        assert!(
            val(&saved_draft, "/deliveryNote")
                .contains("Check the server certificate for 127.0.0.1"),
            "draft in Drafts must record the certificate error: {saved_draft}"
        );
        assert_eq!(
            smtp_state.lock().unwrap().submissions,
            0,
            "certificate error must not trigger attachment fallback or submit mail"
        );

        // Applies to ordinary (non-rule) scheduled outbox sends too, and the user can retry once fixed.
        let mut normal = json!({
            "to": "alice@work.test",
            "subject": "Quarterly update",
            "body": "Hello",
            "sendAt": t0.timestamp() + 180,
        });
        let stored_normal = s
            .store_item("imap-bad-tls", "drafts", normal.clone(), false)
            .unwrap();
        let normal_id = val(&stored_normal, "/id");
        let normal_notice =
            Clock::mail_due(&s, "imap-bad-tls", t0 + chrono::Duration::seconds(240)).unwrap();
        let normal_text = val(&normal_notice, "/notice");
        assert!(
            normal_text.contains("Check the server certificate for 127.0.0.1"),
            "ordinary outbox send must also stop with server certificate notice: {normal_text}"
        );
        assert!(
            !normal_text.contains("will retry") && !normal_text.contains("delayed"),
            "ordinary outbox send must not retry silently on bad cert: {normal_text}"
        );
        assert!(s
            .due("imap-bad-tls", "outbox", i64::MAX)
            .unwrap()
            .is_empty());
        let failed_normal = s.record("imap-bad-tls", "drafts", &normal_id).unwrap();
        assert!(val(&failed_normal, "/deliveryNote")
            .contains("Check the server certificate for 127.0.0.1"));

        // Once the certificate is trusted/fixed, retrying the draft succeeds.
        let mut fixed_cfg = s.config("imap-bad-tls").unwrap();
        fixed_cfg["certificate"] = json!(cert.pem);
        fixed_cfg["testPinnedTls"] = json!(true);
        s.save_config("imap-bad-tls", &fixed_cfg).unwrap();
        normal = s.record("imap-bad-tls", "drafts", &normal_id).unwrap();
        let retry_res = run_at(
            &s,
            "imap-bad-tls",
            json!({"op": "send", "body": normal}),
            t0 + chrono::Duration::seconds(300),
        )
        .unwrap();
        assert_eq!(
            retry_res["ok"], true,
            "retrying draft after fixing cert must succeed: {retry_res}"
        );
        assert_eq!(smtp_state.lock().unwrap().submissions, 1);
    }
}

#[cfg(test)]
mod reconnect_tests {
    use super::take_expected_account;
    use crate::store::Store;
    use serde_json::json;

    #[test]
    fn reconnect_updates_the_expected_mailbox_and_refuses_another() {
        let mut request = json!({"provider":"imap","email":"me@x.test","expectedAccount":"a"});
        assert_eq!(take_expected_account(&mut request).as_deref(), Some("a"));
        assert!(
            request.get("expectedAccount").is_none(),
            "the provider never sees it"
        );
        let mut plain = json!({"provider":"imap","expectedAccount":""});
        assert_eq!(take_expected_account(&mut plain), None);

        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        let imap = |email: &str, password: &str| {
            json!({"provider":"imap","email":email,"username":email,"password":password,
                "imapHost":"imap.x.test","imapPort":993,"smtpHost":"smtp.x.test","smtpPort":465})
        };
        let id = s.connect_account(imap("me@x.test", "old")).unwrap();
        let other = s.connect_account(imap("other@x.test", "pw")).unwrap();
        // The same mailbox signs in again: updated in place, never duplicated.
        let again = s
            .connect_account_matching(imap("me@x.test", "new"), Some(&id))
            .unwrap();
        assert_eq!(again, id);
        assert_eq!(s.config(&id).unwrap()["password"], "new");
        assert_eq!(s.accounts().unwrap().len(), 2);
        // A different mailbox is refused and nothing changes.
        assert!(s
            .connect_account_matching(imap("other@x.test", "x"), Some(&id))
            .is_err());
        assert!(s
            .connect_account_matching(imap("third@x.test", "x"), Some(&id))
            .is_err());
        assert_eq!(s.config(&other).unwrap()["password"], "pw");
        assert_eq!(s.accounts().unwrap().len(), 2);
    }
}

#[cfg(test)]
mod notify_tests {
    use super::worth_notifying;
    use serde_json::json;

    #[test]
    fn replay_after_reconnect_notifies_once_per_account() {
        let tmp = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(tmp.path()).unwrap();
        let now = chrono::Utc::now();
        let mail = json!({"folder":"Inbox","isRead":false,"receivedDateTime":now.to_rfc3339(),
            "subject":"Hello","body":{"content":"Hi"}});
        for account in ["first", "second"] {
            store
                .save_config(
                    account,
                    &json!({"id":account,"provider":"imap",
                "email":format!("{account}@example.test"),
                "folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]}),
                )
                .unwrap();
            let mut alerts = 0;
            for _ in 0..3 {
                let new = super::new_inbox_arrival(&store, account, "uid-1", true).unwrap();
                store.merge_remote(account, "uid-1", &mail, &[]).unwrap();
                let id = store.remote_id(account, "uid-1").unwrap().unwrap();
                let stored = store.record(account, "Mail", &id).unwrap();
                if new && worth_notifying(&stored, &mail, now) {
                    alerts += 1;
                }
            }
            assert_eq!(alerts, 1);
        }
    }

    #[test]
    fn only_recent_unread_mail_left_in_the_inbox_notifies() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-12T12:00:00Z")
            .unwrap()
            .to_utc();
        let synced = json!({"folder":"inbox"});
        let mail = |folder: &str, read: bool, at: &str| json!({"folder":folder,"isRead":read,"receivedDateTime":at});
        assert!(worth_notifying(
            &mail("inbox", false, "2026-12-12T11:30:00Z"),
            &synced,
            now
        ));
        assert!(
            !worth_notifying(&mail("inbox", true, "2026-12-12T11:30:00Z"), &synced, now),
            "a rule marked it read"
        );
        assert!(
            !worth_notifying(
                &mail("archive", false, "2026-12-12T11:30:00Z"),
                &synced,
                now
            ),
            "a rule moved it"
        );
        assert!(
            !worth_notifying(&mail("inbox", false, "2026-12-12T09:00:00Z"), &synced, now),
            "old mail from a first sync"
        );
        assert!(!worth_notifying(
            &mail("inbox", false, "not a date"),
            &synced,
            now
        ));
    }

    #[test]
    fn short_batch_ack_marks_missing_items_failed_and_sets_first_error_and_trips_503_throttle() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::store::Store::open(tmp.path()).unwrap();
        let acct = s
            .connect_account(
                json!({"provider":"outlook","homeId":"h-short","email":"o@x.test","folders":[]}),
            )
            .unwrap();
        let mut group = vec![];
        for i in 0..3u32 {
            let id = format!("m{i}");
            let remote = format!("rem-{i}");
            s.merge_remote(
                &acct,
                &remote,
                &json!({
                    "folder": "Inbox",
                    "subject": format!("S{i}"),
                    "isRead": false,
                    "inferenceClassification": "focused",
                    "from": {"emailAddress": {"address": "a@x.test"}},
                    "body": {"content": "Hi"},
                    "receivedDateTime": "2026-12-10T10:00:00Z"
                }),
                &[],
            )
            .unwrap();
            let mid = s.remote_id(&acct, &remote).unwrap().unwrap();
            s.mail_action(&acct, &mid, json!({"type":"classify","value":"other"}))
                .unwrap();
            let pending = s.pending(&acct).unwrap();
            let (k, job) = pending
                .into_iter()
                .find(|(_, j)| j["message"] == mid)
                .unwrap();
            let m = s.record(&acct, "Mail", &mid).unwrap();
            group.push((k, mid, job["action"].clone(), m));
            let _ = id;
        }
        let ids: Vec<String> = group.iter().map(|(_, gid, _, _)| gid.clone()).collect();
        let mut failed = std::collections::HashSet::new();
        let mut unplaced = std::collections::HashSet::new();
        let mut deferred_acks = vec![];
        let mut deferred_ids = std::collections::HashSet::new();
        let mut first_error = None;
        let mut throttled = false;
        // Short results array: only 1 of 3 items returned (item 0 succeeds, items 1 & 2 missing).
        let ack = json!({"results": [{"remote": "rem-0"}]});
        super::apply_batch_ack(
            &s,
            &acct,
            group,
            &ack,
            &mut failed,
            &mut unplaced,
            &mut deferred_acks,
            &mut deferred_ids,
            &mut first_error,
            &mut throttled,
        )
        .unwrap();
        assert!(!failed.contains(&ids[0]), "item 0 succeeded and was acked");
        assert!(
            failed.contains(&ids[1]),
            "missing item 1 must be marked failed"
        );
        assert!(
            failed.contains(&ids[2]),
            "missing item 2 must be marked failed"
        );
        assert_eq!(
            first_error.as_deref(),
            Some("Incomplete batch response from provider.")
        );
        assert_eq!(s.pending(&acct).unwrap().len(), 2, "only item 0 was acked");

        // HTTP 503 trips classify_throttled just like HTTP 429.
        assert!(super::is_throttle_error(
            "Microsoft Graph returned HTTP 429. TooManyRequests"
        ));
        assert!(super::is_throttle_error(
            "Microsoft Graph returned HTTP 503. ServiceUnavailable"
        ));
        assert!(!super::is_throttle_error(
            "Microsoft Graph returned HTTP 400. BadRequest"
        ));
    }
}

#[test]
fn only_definitive_category_refusals_can_abandon_restore() {
    for status in [401, 403, 408, 429, 500] {
        assert!(!refused(&json!({"status":status,"error":"try later"})));
    }
    assert!(!refused(
        &json!({"status":400,"error":crate::categories::NEEDS_CONSENT})
    ));
    assert!(refused(&json!({"status":409,"error":"conflict"})));
}

#[test]
fn schedule_change_waits_for_a_timer_pass() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.seed().unwrap();
    let d = s
        .store_item("sample", "drafts", json!({"sendAt":1800000100}), false)
        .unwrap();
    let guard = AccountSync::claim(&s, "timed/sample").unwrap();
    std::thread::scope(|scope| {
        let change = scope.spawn(|| {
            let req =
                json!({"op":"schedule-change","id":d["id"],"revision":d["revision"],"cancel":true});
            run_at(
                &s,
                "sample",
                req,
                DateTime::from_timestamp(1800000000, 0).unwrap(),
            )
            .unwrap()
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(guard);
        assert_eq!(change.join().unwrap()["cancelled"], true);
    });
}

#[test]
fn folder_inverse_never_records_undo_for_alreadyexists_unrelated_or_non_atomic_providers() {
    let before = vec!["Inbox".to_owned(), "Projects".to_owned()];
    let after: std::collections::HashSet<String> = ["Inbox", "Projects", "Unrelated"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let body = json!({"name":"Projects","undo":{}});
    // 1. ALREADYEXISTS (created_id = None) with an unrelated newly discovered folder: NO undo!
    assert!(
        folder_inverse(
            "sample",
            "folder",
            &body,
            &before,
            &after,
            &Default::default(),
            None
        )
        .is_none(),
        "ALREADYEXISTS + unrelated folder must never produce delete undo"
    );
    // 2. Preexisting folder passed as created_id: NO undo!
    assert!(
        folder_inverse(
            "sample",
            "folder",
            &body,
            &before,
            &after,
            &Default::default(),
            Some("Projects")
        )
        .is_none(),
        "preexisting folder must never produce delete undo"
    );
    // 3. Non-atomic providers (imap, outlook, proton-native) never get destructive creation undo.
    for provider in ["imap", "outlook", "proton-native"] {
        assert!(
            folder_inverse(
                provider,
                "folder",
                &body,
                &before,
                &after,
                &Default::default(),
                Some("Unrelated")
            )
            .is_none(),
            "{provider} must not offer non-atomic creation undo"
        );
    }
    // 4. Sample provider with confirmed new created_id gets undo with expectedId.
    let inv = folder_inverse(
        "sample",
        "folder",
        &body,
        &before,
        &after,
        &Default::default(),
        Some("Unrelated"),
    )
    .unwrap();
    assert_eq!(inv["op"], "folder-delete");
    assert_eq!(inv["body"]["id"], "Unrelated");
    assert_eq!(inv["body"]["expectedId"], "Unrelated");
    assert_eq!(inv["body"]["ifEmpty"], true);
}

#[test]
fn renamed_folders_checked_requires_hierarchy_delimiters_and_rejects_ambiguity() {
    let before = vec![
        "Inbox".to_owned(),
        "Projects".to_owned(),
        "Projects/2026".to_owned(),
        "Projects2".to_owned(),
    ];
    let after: std::collections::HashSet<String> = ["Inbox", "Work", "Work/2026", "Projects2"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    // Authoritative rename maps Projects and Projects/2026, leaving sibling Projects2 untouched.
    let mapped =
        renamed_folders_checked("Projects", &before, &after, Some(("Projects", "Work", "/")))
            .unwrap();
    assert_eq!(mapped.get("Projects").map(String::as_str), Some("Work"));
    assert_eq!(
        mapped.get("Projects/2026").map(String::as_str),
        Some("Work/2026")
    );
    assert!(!mapped.contains_key("Projects2"));

    // Ambiguous fallback with two fresh compatible roots must be rejected instead of picking shortest.
    let before_simple = vec!["Inbox".to_owned(), "Old".to_owned()];
    let after_ambig: std::collections::HashSet<String> = ["Inbox", "A", "Longer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert!(
        renamed_folders_checked("Old", &before_simple, &after_ambig, None).is_err(),
        "ambiguous fresh folders must be rejected rather than guessing shortest"
    );
}

#[test]
fn folder_change_serializes_with_account_sync_and_validates_undo_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "sample",
        &json!({"id":"sample","provider":"sample","folders":[
            {"id":"Inbox","name":"Inbox","role":"inbox"},
            {"id":"Projects","name":"Projects","role":""}
        ]}),
    )
    .unwrap();
    // While AccountSync is held, folder changes serialize and time out cleanly rather than racing sync.
    let guard = AccountSync::claim(&s, "sample").unwrap();
    let err = execute(
        &s,
        "sample",
        json!({"op":"folder-rename","body":{"id":"Projects","name":"Work"}}),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("syncing"), "{err}");
    drop(guard);

    // Undo rejects mismatched folder identity (expectedId != id or folder disappeared).
    s.record_folder_undo(
        "sample",
        json!({"op":"folder-delete","body":{"id":"Projects","permanent":true,"ifEmpty":true,"expectedId":"Other"}}),
    );
    let err = execute(&s, "sample", json!({"op":"undo-mail"}))
        .unwrap_err()
        .to_string();
    assert!(err.contains("changed"), "{err}");
    assert!(s.config("sample").unwrap()["folders"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == "Projects"));
}

#[test]
fn server_rule_folders_distinguishes_unsupported_from_failed_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    // Microsoft/Google/sample are unsupported for Sieve fileinto -> list_failed is false.
    let names = vec![("Projects".to_owned(), "Work".to_owned())];
    assert_eq!(
        server_rule_folders(&s, &json!({"id":"a","provider":"outlook"}), &names),
        ServerRuleSync {
            updated: 0,
            failed: 0,
            list_failed: false
        }
    );
    assert_eq!(
        server_rule_folders(
            &s,
            &json!({"id":"a","provider":"imap","google":true}),
            &names
        ),
        ServerRuleSync {
            updated: 0,
            failed: 0,
            list_failed: false
        }
    );
    // Unreachable IMAP server-rules list surfaces list_failed = true instead of silent (0, 0).
    let broken_imap = json!({"id":"a","provider":"imap","imapHost":"127.0.0.1","imapPort":1,"smtpHost":"127.0.0.1","smtpPort":1,"email":"a@x.test","password":"p"});
    let res = server_rule_folders(&s, &broken_imap, &names);
    assert!(
        res.list_failed,
        "failed server-rule lookup must be surfaced: {res:?}"
    );
}

#[test]
fn recover_deleted_partial_success_syncs_recovered_and_offers_only_failed_for_retry() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let attempt = Arc::new(AtomicUsize::new(0));
    let attempt_http = attempt.clone();
    let sync_hits = Arc::new(AtomicUsize::new(0));
    let sync_hits_http = sync_hits.clone();
    let (base, _log) = crate::provider::fixtures::http(move |r| {
        let path = r.path.split('?').next().unwrap_or_default();
        match (r.method.as_str(), path) {
            ("GET", "/v1.0/me/mailFolders/recoverableitemsdeletions/messages") => (
                200,
                json!({"value":[
                    {"id":"gone-1","subject":"First","receivedDateTime":"2026-11-01T09:00:00Z","from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}}},
                    {"id":"gone-2","subject":"Second","receivedDateTime":"2026-12-01T09:00:00Z","from":{"emailAddress":{"name":"Bob","address":"bob@x.test"}}}
                ]})
                .to_string(),
            ),
            ("POST", "/v1.0/me/messages/gone-1/move") => (200, json!({"id":"restored-1"}).to_string()),
            ("POST", "/v1.0/me/messages/gone-2/move") => {
                if attempt_http.fetch_add(1, Ordering::SeqCst) == 0 {
                    (500, json!({"error":{"code":"ErrorInternalServerError"}}).to_string())
                } else {
                    (200, json!({"id":"restored-2"}).to_string())
                }
            }
            ("GET", "/v1.0/me/mailFolders") => {
                sync_hits_http.fetch_add(1, Ordering::SeqCst);
                (
                    200,
                    json!({"value":[
                        {"id":"in","displayName":"Inbox","childFolderCount":0},
                        {"id":"del","displayName":"Deleted Items","childFolderCount":0}
                    ]})
                    .to_string(),
                )
            }
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"in","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/deleteditems") => (200, json!({"id":"del","displayName":"Deleted Items"}).to_string()),
            ("GET", p) if p.contains("/messages/delta") => (200, json!({"value":[],"@odata.deltaLink":"delta-1"}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
            _ => (200, json!({}).to_string()),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s
        .connect_account(json!({
            "provider": "outlook",
            "email": "me@outlook.com",
            "homeId": "u.9188040d-6c67-4c5b-b112-36a304b66dad",
            "oauth": {"accessToken": "live", "expiresAt": Utc::now().timestamp() + 3600, "refreshToken": "r"},
            "folders": [
                {"id": "in", "name": "Inbox", "role": "inbox"},
                {"id": "del", "name": "Deleted Items", "role": "trash"}
            ],
            "testEnv": {"graph": format!("{base}/v1.0"), "authority": base}
        }))
        .unwrap();

    // First attempt: gone-1 succeeds, gone-2 fails -> partial=true, sync ran, items=[gone-2].
    let partial = execute(
        &s,
        &acct,
        json!({"op":"recover-deleted","body":{"ids":["gone-1","gone-2"]}}),
    )
    .unwrap();
    assert_eq!(partial["partial"], true);
    assert_eq!(partial["recovered"], 1);
    assert_eq!(partial["recoveredIds"], json!(["gone-1"]));
    assert_eq!(partial["failedIds"], json!(["gone-2"]));
    assert_eq!(partial["items"].as_array().unwrap().len(), 1);
    assert_eq!(partial["items"][0]["id"], "gone-2");
    assert!(
        sync_hits.load(Ordering::SeqCst) > 0,
        "sync must run after partial recovery"
    );

    // Retry ONLY the failed item -> succeeds completely with no remaining failures.
    let retry_ids: Vec<String> = partial["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| val(i, "/id"))
        .collect();
    assert_eq!(retry_ids, ["gone-2"]);
    let done = execute(
        &s,
        &acct,
        json!({"op":"recover-deleted","body":{"ids":retry_ids}}),
    )
    .unwrap();
    assert_eq!(done["ok"], true);
    assert_eq!(done["recovered"], 1);
    assert_eq!(done["failed"], json!([]));
}

#[test]
fn folder_undo_refuses_to_act_on_deleted_and_recreated_folder_at_same_path() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "sample",
        &json!({"id":"sample","provider":"sample","folders":[
            {"id":"Inbox","name":"Inbox","role":"inbox"},
            {"id":"Projects","name":"Projects","role":""}
        ]}),
    )
    .unwrap();
    // 1. Create folder "Temp" with undo recorded (captures instance token T1).
    let made = execute(
        &s,
        "sample",
        json!({"op":"folder","body":{"name":"Temp","undo":{}}}),
    )
    .unwrap();
    assert_eq!(made["undoable"], true);
    let token1 = s.folder_instance_token("sample", "Temp").unwrap().unwrap();
    // 2. Delete "Temp" permanently (no undo recorded) and recreate "Temp" at the same path (token T2 > T1).
    execute(
        &s,
        "sample",
        json!({"op":"folder-delete","body":{"id":"Temp","permanent":true}}),
    )
    .unwrap();
    execute(&s, "sample", json!({"op":"folder","body":{"name":"Temp"}})).unwrap();
    let token2 = s.folder_instance_token("sample", "Temp").unwrap().unwrap();
    assert_ne!(
        token1, token2,
        "recreated folder at same path must get a new generation token"
    );
    // 3. Undo MUST refuse to delete the recreated "Temp" folder!
    let err = execute(&s, "sample", json!({"op":"undo-mail"}))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("changed"),
        "undo should refuse recreated folder: {err}"
    );
    assert!(
        s.config("sample").unwrap()["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["id"] == "Temp"),
        "recreated folder must remain intact"
    );

    // 4. Rename Projects -> Work (with undo), delete Work, recreate Work -> Undo must refuse to rename recreated Work!
    let ren = execute(
        &s,
        "sample",
        json!({"op":"folder-rename","body":{"id":"Projects","name":"Work","undo":{"name":"Projects"}}}),
    )
    .unwrap();
    assert_eq!(ren["undoable"], true);
    execute(
        &s,
        "sample",
        json!({"op":"folder-delete","body":{"id":"Work","permanent":true}}),
    )
    .unwrap();
    execute(&s, "sample", json!({"op":"folder","body":{"name":"Work"}})).unwrap();
    let err = execute(&s, "sample", json!({"op":"undo-mail"}))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("changed"),
        "undo rename should refuse recreated folder: {err}"
    );
    assert!(
        s.config("sample").unwrap()["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["id"] == "Work"),
        "recreated Work folder must remain intact"
    );
}

#[test]
fn imap_post_mutation_malformed_list_refuses_to_prune_cached_folders() {
    use crate::provider::fixtures::{cert, imap, ImapState};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        list_replies: VecDeque::from([
            // Pre-mutation LIST succeeds cleanly.
            vec![
                r#"(\HasNoChildren) "/" "INBOX""#.into(),
                r#"(\HasNoChildren) "/" "Projects""#.into(),
                r#"(\HasNoChildren) "/" "KeepMe""#.into(),
            ],
            // Post-mutation LIST has a malformed line so KeepMe vanishes if parsed permissively!
            vec![
                r#"(\HasNoChildren) "/" "INBOX""#.into(),
                r#"(\HasNoChildren) "/" "Work""#.into(),
                "MALFORMED_UNPARSABLE_KEEPME_LINE".into(),
            ],
        ]),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state);
    let cfg = json!({
        "provider": "imap",
        "email": "local@example.test",
        "username": "local",
        "password": "fixture",
        "imapHost": "127.0.0.1",
        "imapPort": port,
        "imapTls": "STARTTLS",
        "smtpHost": "127.0.0.1",
        "smtpPort": "1",
        "smtpTls": "STARTTLS",
        "certificate": cert.pem,
        "testPinnedTls": true,
        "folders": [
            {"id":"INBOX","name":"INBOX","role":"inbox"},
            {"id":"Projects","name":"Projects","role":""},
            {"id":"KeepMe","name":"KeepMe","role":""}
        ]
    });

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s.connect_account(cfg).unwrap();
    s.ingest(
        &acct,
        "m-keep",
        json!({
            "folder":"KeepMe","subject":"Important","isRead":true,
            "receivedDateTime":"2026-12-01T09:00:00Z",
            "from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}}
        }),
        &[],
    )
    .unwrap();

    // Post-mutation malformed LIST must fail closed and refuse to prune KeepMe or its cached mail!
    let err = execute(
        &s,
        &acct,
        json!({"op":"folder-rename","body":{"id":"Projects","name":"Work"}}),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("incomplete folder list"), "{err}");
    assert!(
        s.config(&acct).unwrap()["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["id"] == "KeepMe"),
        "unrelated cached folder KeepMe must not be pruned on malformed post-mutation LIST"
    );
    assert_eq!(
        s.record(&acct, "Mail", "m-keep").unwrap()["folder"],
        "KeepMe"
    );
}

#[test]
fn recover_deleted_reports_missing_requested_ids_as_failed() {
    let (base, _log) = crate::provider::fixtures::http(move |r| {
        let path = r.path.split('?').next().unwrap_or_default();
        match (r.method.as_str(), path) {
            ("GET", "/v1.0/me/mailFolders/recoverableitemsdeletions/messages") => (
                200,
                json!({"value":[
                    {"id":"gone-1","subject":"First","receivedDateTime":"2026-11-01T09:00:00Z","from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}}}
                ]})
                .to_string(),
            ),
            ("POST", "/v1.0/me/messages/gone-1/move") => (200, json!({"id":"restored-1"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({"value":[
                    {"id":"in","displayName":"Inbox","childFolderCount":0},
                    {"id":"del","displayName":"Deleted Items","childFolderCount":0}
                ]})
                .to_string(),
            ),
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"in","displayName":"Inbox"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/deleteditems") => (200, json!({"id":"del","displayName":"Deleted Items"}).to_string()),
            ("GET", p) if p.contains("/messages/delta") => (200, json!({"value":[],"@odata.deltaLink":"delta-1"}).to_string()),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
            _ => (200, json!({}).to_string()),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s
        .connect_account(json!({
            "provider": "outlook",
            "email": "me@outlook.com",
            "homeId": "u.9188040d-6c67-4c5b-b112-36a304b66dad",
            "oauth": {"accessToken": "live", "expiresAt": Utc::now().timestamp() + 3600, "refreshToken": "r"},
            "folders": [
                {"id": "in", "name": "Inbox", "role": "inbox"},
                {"id": "del", "name": "Deleted Items", "role": "trash"}
            ],
            "testEnv": {"graph": format!("{base}/v1.0"), "authority": base}
        }))
        .unwrap();

    // Request 2 IDs where 1 is absent from the fresh recoverable-items listing.
    let res = execute(
        &s,
        &acct,
        json!({"op":"recover-deleted","body":{"ids":["gone-1","gone-missing"]}}),
    )
    .unwrap();
    assert_eq!(res["partial"], true);
    assert_eq!(res["recovered"], 1);
    assert_eq!(res["recoveredIds"], json!(["gone-1"]));
    assert_eq!(res["failed"].as_array().unwrap().len(), 1);
    assert_eq!(res["failedIds"], json!(["gone-missing"]));
    assert_eq!(res["failed"][0]["missing"], true);
    assert_eq!(
        res["items"],
        json!([]),
        "missing items are not offered in retry dialog"
    );
}

#[test]
fn imap_folder_undo_stamps_cursor_validity_and_rejects_server_uidvalidity_change() {
    use crate::provider::fixtures::{cert, imap, ImapState};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        list_replies: VecDeque::from([
            // Pre-rename LIST
            vec![
                r#"(\HasNoChildren) "/" "INBOX""#.into(),
                r#"(\HasNoChildren) "/" "Projects""#.into(),
            ],
            // Post-rename LIST
            vec![
                r#"(\HasNoChildren) "/" "INBOX""#.into(),
                r#"(\HasNoChildren) "/" "Work""#.into(),
            ],
            // Pre-rename LIST (matching validity happy-path)
            vec![
                r#"(\HasNoChildren) "/" "INBOX""#.into(),
                r#"(\HasNoChildren) "/" "Work""#.into(),
            ],
            // Post-rename LIST (matching validity happy-path)
            vec![
                r#"(\HasNoChildren) "/" "INBOX""#.into(),
                r#"(\HasNoChildren) "/" "Done""#.into(),
            ],
            // Undo pre-rename LIST
            vec![
                r#"(\HasNoChildren) "/" "INBOX""#.into(),
                r#"(\HasNoChildren) "/" "Done""#.into(),
            ],
            // Undo post-rename LIST
            vec![
                r#"(\HasNoChildren) "/" "INBOX""#.into(),
                r#"(\HasNoChildren) "/" "Work""#.into(),
            ],
        ]),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let cfg = json!({
        "provider": "imap",
        "email": "local@example.test",
        "username": "local",
        "password": "fixture",
        "imapHost": "127.0.0.1",
        "imapPort": port,
        "imapTls": "STARTTLS",
        "smtpHost": "127.0.0.1",
        "smtpPort": "1",
        "smtpTls": "STARTTLS",
        "certificate": cert.pem,
        "testPinnedTls": true,
        "folders": [
            {"id":"INBOX","name":"INBOX","role":"inbox"},
            {"id":"Projects","name":"Projects","role":""}
        ]
    });

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = s.connect_account(cfg).unwrap();

    // Save IMAP cursor through the production Store::set_cursor API (nested under cursor["value"]["validity"]).
    s.set_cursor(
        &acct,
        "Projects",
        &json!({"validity": 42, "keywords": true}),
    )
    .unwrap();
    assert_eq!(
        s.folder_cursor_validity(&acct, "Projects").unwrap(),
        Some(42)
    );

    // Rename Projects -> Work with undo recorded; cursor migrates to Work and stamps expectedValidity=42.
    let ren = execute(
        &s,
        &acct,
        json!({"op":"folder-rename","body":{"id":"Projects","name":"Work","undo":{"name":"Projects"}}}),
    )
    .unwrap();
    assert_eq!(ren["undoable"], true);
    assert_eq!(s.folder_cursor_validity(&acct, "Work").unwrap(), Some(42));

    // Peek at recorded undo inverse to verify expectedValidity was stamped from the real nested cursor.
    let recorded = s
        .take_folder_undo(&acct)
        .expect("folder undo should be recorded");
    assert_eq!(recorded["body"]["expectedValidity"], 42);
    s.record_folder_undo(&acct, recorded);

    // Server returns UIDVALIDITY 99 on EXAMINE "Work" (simulating delete+recreate on another device
    // while local cursor still holds 42). Undo MUST reject server-side and send no second RENAME!
    let renames_before = state
        .lock()
        .unwrap()
        .commands
        .iter()
        .filter(|c| c.starts_with("RENAME "))
        .count();
    let err = execute(&s, &acct, json!({"op":"undo-mail"}))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("changed"),
        "undo must reject server UIDVALIDITY mismatch: {err}"
    );
    let renames_after = state
        .lock()
        .unwrap()
        .commands
        .iter()
        .filter(|c| c.starts_with("RENAME "))
        .count();
    assert_eq!(
        renames_before, renames_after,
        "server must not execute RENAME when UIDVALIDITY changed"
    );
    assert!(
        s.config(&acct).unwrap()["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["id"] == "Work"),
        "Work folder must remain untouched after rejected undo"
    );

    // When cursor UIDVALIDITY matches server (99), folder rename + undo succeeds cleanly.
    s.set_cursor(&acct, "Work", &json!({"validity": 99, "keywords": true}))
        .unwrap();
    execute(
        &s,
        &acct,
        json!({"op":"folder-rename","body":{"id":"Work","name":"Done","undo":{"name":"Work"}}}),
    )
    .unwrap();
    assert_eq!(s.folder_cursor_validity(&acct, "Done").unwrap(), Some(99));
    execute(&s, &acct, json!({"op":"undo-mail"})).unwrap();
    assert!(
        s.config(&acct).unwrap()["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["id"] == "Work"),
        "undo should restore Work when UIDVALIDITY matches"
    );
}

#[cfg(test)]
mod pending_action_215_tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn durable_action_set_covers_all_seven_issue_215_groups() {
        for op in [
            "rsvp",
            "copy-message",
            "folder",
            "folder-rename",
            "folder-move",
            "folder-delete",
            "mark-folder-read",
            "remove-item",
            "schedule-change",
            "outbox-retry",
        ] {
            assert!(
                crate::store::is_durable_action(op),
                "expected {op} to be persisted before queueing"
            );
        }
        assert!(!crate::store::is_durable_action("sync"));
        assert!(!crate::store::is_durable_action("due"));
    }

    fn connect_local_test_account(s: &Store) -> String {
        s.connect_account(json!({
            "email": "alice@example.com",
            "displayName": "Alice",
            "provider": "sample",
            "folders": [
                {"id": "Inbox", "name": "Inbox", "kind": "inbox"},
                {"id": "Sent", "name": "Sent", "kind": "sent"},
                {"id": "Drafts", "name": "Drafts", "kind": "drafts"},
                {"id": "Archive", "name": "Archive", "kind": "archive"},
                {"id": "Trash", "name": "Trash", "kind": "trash"}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn local_event_create_and_move_recover_once_across_restarts() {
        let dir = tempdir().unwrap();
        let account = crate::calendar::LOCAL;
        let mut request = json!({"op":"item","kind":"calendar","body":{"title":"Design",
            "start":"2027-01-11T09:00:00Z","end":"2027-01-11T10:00:00Z","showAs":"free","sensitivity":"private"}});
        {
            let s = Store::open(dir.path()).unwrap();
            s.enqueue_pending_action(account, &request).unwrap();
        }
        let id;
        {
            let s = Store::open(dir.path()).unwrap();
            assert_eq!(recover_local_actions(&s).unwrap(), 1);
            let events = s.events(account).unwrap();
            assert_eq!(events.len(), 1);
            id = val(&events[0], "/id");
            request["body"]["id"] = json!(id);
            request["body"]["start"] = json!("2027-01-12T09:00:00Z");
            request["body"]["end"] = json!("2027-01-12T11:00:00Z");
            s.enqueue_pending_action(account, &request).unwrap();
        }
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(recover_local_actions(&s).unwrap(), 1);
        assert_eq!(recover_local_actions(&s).unwrap(), 0);
        let saved = s.record(account, "calendar", &id).unwrap();
        assert_eq!(saved["end"]["dateTime"], "2027-01-12T11:00:00");
        assert_eq!(saved["showAs"], "free");
        assert_eq!(saved["sensitivity"], "private");
        assert_eq!(s.events(account).unwrap().len(), 1);
    }

    #[test]
    fn folder_create_rename_and_delete_survive_close_and_run_once_on_restart() {
        let dir = tempdir().unwrap();
        let acct;
        let create_id;
        {
            let s = Store::open(dir.path()).unwrap();
            acct = connect_local_test_account(&s);
            // Simulate actions queued behind a blocked sync before Bareed closes.
            create_id = s
                .enqueue_pending_action(
                    &acct,
                    &json!({"op": "folder", "body": {"name": "QueuedProjects"}}),
                )
                .unwrap();
            s.enqueue_pending_action(
                &acct,
                &json!({"op": "folder-rename", "body": {"id": "QueuedProjects", "name": "RenamedProjects"}}),
            )
            .unwrap();
            assert_eq!(s.list_queued_pending_actions(&acct).unwrap().len(), 2);
        }

        // Reopen store (simulating restart) and run "due".
        let s = Store::open(dir.path()).unwrap();
        execute(&s, &acct, json!({"op": "due"})).unwrap();
        assert!(
            s.list_queued_pending_actions(&acct).unwrap().is_empty(),
            "all queued folder actions should drain on restart"
        );
        let folders = s.config(&acct).unwrap()["folders"]
            .as_array()
            .unwrap()
            .clone();
        assert!(
            folders.iter().any(|f| f["id"] == "RenamedProjects"),
            "renamed folder must exist after restart replay"
        );

        // Re-submitting the already-completed durable ID is a no-op (never runs twice).
        let replay = execute(
            &s,
            &acct,
            json!({"op": "folder", "_durableId": create_id, "body": {"name": "QueuedProjects"}}),
        )
        .unwrap();
        assert_eq!(replay["alreadyRan"], true);
    }

    #[test]
    fn mark_folder_read_and_remove_item_survive_close_and_run_on_restart() {
        let dir = tempdir().unwrap();
        let acct;
        let task_id;
        {
            let s = Store::open(dir.path()).unwrap();
            acct = connect_local_test_account(&s);
            task_id = s
                .save_item(
                    &acct,
                    "tasks",
                    json!({"title": "Delete me after restart", "status": "notStarted"}),
                )
                .unwrap();
            s.enqueue_pending_action(
                &acct,
                &json!({"op": "mark-folder-read", "body": {"folder": "Inbox"}}),
            )
            .unwrap();
            s.enqueue_pending_action(
                &acct,
                &json!({"op": "remove-item", "kind": "tasks", "id": task_id}),
            )
            .unwrap();
        }

        let s = Store::open(dir.path()).unwrap();
        execute(&s, &acct, json!({"op": "due"})).unwrap();
        assert!(s.list_queued_pending_actions(&acct).unwrap().is_empty());
        assert!(
            s.record(&acct, "tasks", &task_id).is_err(),
            "queued remove-item must delete the task on restart"
        );
    }

    #[test]
    fn rsvp_schedule_change_and_outbox_retry_are_strictly_at_most_once() {
        let dir = tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.seed().unwrap();

        for op in ["rsvp", "schedule-change", "outbox-retry"] {
            let id = s
                .enqueue_pending_action("sample", &json!({"op": op, "body": {}}))
                .unwrap();
            // First claim transitions queued -> in_flight.
            assert!(
                s.claim_pending_action("sample", &id).unwrap().is_some(),
                "first claim of {op} must succeed"
            );
            // Second claim (concurrent worker or post-crash restart) must be refused!
            assert!(
                s.claim_pending_action("sample", &id).unwrap().is_none(),
                "second claim of {op} must never fire twice"
            );
            // Listing queued actions after a crash while in_flight skips it so it never double-sends.
            assert!(
                s.list_queued_pending_actions("sample")
                    .unwrap()
                    .iter()
                    .all(|(qid, _)| qid != &id),
                "in_flight {op} must not be re-listed as queued after crash"
            );
            s.finish_pending_action("sample", &id).unwrap();
        }
    }
}
