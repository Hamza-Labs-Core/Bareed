//! Live mail is a wakeup source only. Sync owns the cursors, message
//! identities and notifications, including after a reconnect.
use super::{account_lock, checked, Transport};
use crate::{message_view::Cancellation, store::Store, Result};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct Watchers(HashMap<String, Watch>);

struct Watch {
    cancel: Cancellation,
    pending: Arc<AtomicBool>,
    worker: thread::JoinHandle<()>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.worker.thread().unpark();
    }
}

fn drain(pending: &AtomicBool, enqueue: impl FnOnce() -> bool) {
    // Swap before enqueue so an arrival racing with dispatch survives.
    if pending.swap(false, Ordering::AcqRel) && !enqueue() {
        pending.store(true, Ordering::Release);
    }
}

impl Watchers {
    pub(crate) fn stop(&mut self) {
        if !self.0.is_empty() {
            tracing::info!(
                watchers = self.0.len(),
                "Stopping live mail watchers before update"
            );
            self.0.clear();
        }
    }

    pub(crate) fn tick(
        &mut self,
        store: &Arc<Store>,
        accounts: &[(String, String)],
        enabled: bool,
        mut enqueue: impl FnMut(&str) -> bool,
    ) {
        let eligible = |provider: &str| enabled && matches!(provider, "imap" | "proton");
        self.0.retain(|id, w| {
            !w.worker.is_finished() && accounts.iter().any(|(a, p)| a == id && eligible(p))
        });
        for (id, provider) in accounts {
            if !eligible(provider) {
                continue;
            }
            if let Some(watch) = self.0.get(id) {
                drain(&watch.pending, || enqueue(id));
                continue;
            }
            let cancel = Cancellation::default();
            let pending = Arc::new(AtomicBool::new(false));
            let token = cancel.clone();
            let signal = pending.clone();
            let db = Arc::downgrade(store);
            let account = id.clone();
            let worker = thread::Builder::new()
                .name("inbox-idle".into())
                .spawn(move || {
                    super::set_refresh_worker(true);
                    let mut retry = 4;
                    while token.check().is_ok() && !crate::updating() {
                        let started = Instant::now();
                        let Some(store) = db.upgrade() else { break };
                        let result = listen(&store, &account, &token, &signal);
                        drop(store);
                        if token.check().is_err() {
                            break;
                        }
                        if result.is_ok() {
                            tracing::debug!("IMAP IDLE unavailable; using polling");
                            break;
                        }
                        tracing::debug!("IMAP IDLE interrupted; polling remains active");
                        if started.elapsed() >= Duration::from_secs(60) {
                            retry = 4;
                        }
                        thread::park_timeout(Duration::from_secs(retry));
                        retry = (retry * 2).min(300);
                    }
                });
            if let Ok(worker) = worker {
                self.0.insert(
                    id.clone(),
                    Watch {
                        cancel,
                        pending,
                        worker,
                    },
                );
            }
        }
    }
}

fn listen(store: &Store, account: &str, cancel: &Cancellation, pending: &AtomicBool) -> Result<()> {
    let lock = account_lock(&store.root, account);
    // Protect sign-in and token rotation, but never hold up account removal
    // for the duration of an idle connection.
    let guard = lock.read().unwrap_or_else(|e| e.into_inner());
    cancel.check()?;
    let config = store.config(account)?;
    let mut transport = Transport::open(store, &config, json!({"op":"idle"}))?;
    drop(config);
    let first = checked(transport.read_cancelable(Some(cancel))?)?;
    drop(guard);
    if first["idle"] != true {
        return Ok(());
    }
    transport.read_timeout = Duration::from_secs(26 * 60);
    loop {
        pending.store(true, Ordering::Release);
        let event = checked(transport.read_cancelable(Some(cancel))?)?;
        if event["idle"] != true {
            return Ok(());
        }
    }
}

#[test]
fn duplicate_wakeups_coalesce_and_busy_sync_keeps_one_followup() {
    let pending = AtomicBool::new(true);
    drain(&pending, || false);
    assert!(pending.load(Ordering::Acquire));
    pending.store(true, Ordering::Release);
    let mut count = 0;
    for _ in 0..2 {
        drain(&pending, || {
            count += 1;
            true
        });
    }
    assert_eq!(count, 1);
    pending.store(true, Ordering::Release);
    drain(&pending, || {
        pending.store(true, Ordering::Release);
        true
    });
    assert!(pending.load(Ordering::Acquire));
}
