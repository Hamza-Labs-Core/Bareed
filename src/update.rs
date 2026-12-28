//! Bareed owns draft and mailbox shutdown. Kit owns checking, staging and setup.
use crate::{Desktop, Result};
pub use maktab_kit::update::StatusState;
use maktab_kit::update::{
    self as kit, peers::Answer, Connection, InstallMode, Lang, UpdateConfig, UpdateController,
    UpdateHost, UpdatePhase, UpdateView,
};
use slint::ComponentHandle;
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
    sync::atomic::Ordering,
    time::Duration,
};

thread_local! {
    // The Slint callback owns the controller and timer. Language changes and
    // delayed answers from the leave dialog only need weak access.
    static CONTROLLER: RefCell<Weak<UpdateController>> = const { RefCell::new(Weak::new()) };
    static NOTICE: RefCell<Option<StatusState>> = const { RefCell::new(None) };
}

pub fn format_status(state: &StatusState) -> String {
    match state {
        StatusState::Idle => String::new(),
        StatusState::Checking => crate::i18n::tr("Checking for updates...").to_owned(),
        StatusState::Downloading => {
            crate::i18n::tr("Downloading and verifying setup...").to_owned()
        }
        StatusState::Latest => crate::i18n::tr("You have the latest version.").to_owned(),
        StatusState::Available(v) => crate::i18n::tr1("Bareed {} is available.", v),
        StatusState::Waiting(n) => crate::i18n::tr1("Waiting for {} background tasks", n),
        StatusState::Paused => {
            crate::i18n::tr("An update is ready to download. Choose Check for updates to get it.")
                .to_owned()
        }
        StatusState::Blocked => crate::i18n::tr("Finish saving before updating.").to_owned(),
        StatusState::RelaunchFailed => {
            crate::i18n::tr("Setup failed. Check for updates to retry.").to_owned()
        }
        StatusState::Closing => {
            crate::i18n::tr("Closing Bareed to finish the update...").to_owned()
        }
        StatusState::Failed(e) => crate::i18n::tr1("Update failed. {}", &crate::i18n::tr_str(e)),
    }
}

fn notice(ui: &Desktop, state: StatusState) {
    ui.set_update_status(format_status(&state).into());
    NOTICE.set(Some(state));
}

pub fn refresh_status(ui: &Desktop) {
    if let Some(controller) = CONTROLLER.with_borrow(Weak::upgrade) {
        controller.refresh();
    } else if let Some(state) = NOTICE.with_borrow(Clone::clone) {
        ui.set_update_status(format_status(&state).into());
    }
}

/// Signed in CI with packaging/release.pub's key. Bareed 0.5.2 and earlier read
/// update.json instead, which points them at a release whose setup upgrades them.
const FEED: &str = "https://bareed.hamzalabs.dev/release.json";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
fn publication_floor() -> u64 {
    env!("BAREED_RELEASE_FLOOR")
        .parse()
        .expect("build timestamp")
}

fn config(install: PathBuf, profile: PathBuf) -> Result<UpdateConfig> {
    let key = kit::verifying_key_from_hex(include_str!("../packaging/release.pub").trim())?;
    let mut cfg = UpdateConfig::with_dirs(
        "Bareed",
        "بريد",
        CURRENT,
        FEED,
        key.to_bytes(),
        install,
        profile.join("updates"),
    );
    cfg.release_floor = publication_floor();
    cfg.download_base_url =
        Some("https://github.com/Hamza-Labs-Core/Bareed/releases/download".into());
    Ok(cfg)
}

struct Host {
    ui: slint::Weak<Desktop>,
    preparation: RefCell<Option<Rc<Preparation>>>,
    installing: Cell<bool>,
}

// Only the active peer round owns this object. A Release invalidates pending
// draft timers even if another round begins before they fire.
#[derive(Default)]
struct Preparation {
    answer: RefCell<Option<Answer>>,
    stopped: Cell<bool>,
    failure: RefCell<Option<String>>,
}

impl UpdateHost for Host {
    fn language(&self) -> Lang {
        if crate::i18n::is_rtl() {
            Lang::Ar
        } else {
            Lang::En
        }
    }

    fn dark(&self) -> bool {
        self.ui.upgrade().is_some_and(|ui| ui.get_dark())
    }

    fn connection(&self) -> Connection {
        // A failed setup requires a manual retry. Keep polling peer requests
        // while suppressing network work until the callback clears the notice.
        if NOTICE.with_borrow(|status| {
            matches!(
                status,
                Some(StatusState::Failed(_) | StatusState::RelaunchFailed)
            )
        }) {
            return Connection::Offline;
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                NetworkManagement::IpHelper::GetNetworkConnectivityHint, Networking::WinSock::*,
            };
            let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
            // SAFETY: the OS fills a caller-owned hint for this call only.
            if unsafe { GetNetworkConnectivityHint(&mut hint) } == 0
                && (hint.Roaming
                    || hint.OverDataLimit
                    || hint.ApproachingDataLimit
                    || hint.ConnectivityCost == NetworkConnectivityCostHintFixed
                    || hint.ConnectivityCost == NetworkConnectivityCostHintVariable)
            {
                return Connection::Metered;
            }
        }
        Connection::Online
    }

    fn render(&self, view: UpdateView) {
        let was_installing = self.installing.replace(view.installing);
        if was_installing && !view.installing && self.preparation.borrow().is_none() {
            tracing::info!(
                phase = ?view.phase,
                "Update install wait ended before restart; resuming background sync"
            );
            crate::UPDATING.store(false, Ordering::Release);
        }
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_update_installing(view.installing);
        ui.set_update_can_cancel(view.can_cancel);
        ui.set_update_busy(view.busy);
        ui.set_available(view.version.clone().into());
        let local = NOTICE.with_borrow(Clone::clone);
        ui.set_update_blocked(
            local.is_some()
                || matches!(
                    view.phase,
                    UpdatePhase::Blocked | UpdatePhase::RelaunchFailed
                )
                || (view.phase == UpdatePhase::Failed && !view.version.is_empty()),
        );
        // Keep Bareed's catalog strings for normal states and setup failures.
        // Kit supplies localized peer progress and detailed transfer errors.
        let message = match (local, view.phase) {
            (Some(status), _) => format_status(&status),
            (_, UpdatePhase::Checking) => format_status(&StatusState::Checking),
            (_, UpdatePhase::Downloading) => format_status(&StatusState::Downloading),
            (_, UpdatePhase::Latest) => format_status(&StatusState::Latest),
            (_, UpdatePhase::Available) => format_status(&StatusState::Available(view.version)),
            (_, UpdatePhase::Paused) => format_status(&StatusState::Paused),
            _ => view.message,
        };
        ui.set_update_status(message.into());
    }

    fn prepare(&self, answer: Answer) {
        let Some(ui) = self.ui.upgrade() else { return };
        NOTICE.set(None);
        let round = Rc::new(Preparation::default());
        round.answer.replace(Some(answer));
        self.preparation.replace(Some(round.clone()));
        crate::UPDATING.store(true, Ordering::Release);
        round.restart(
            &ui,
            false,
            crate::SAVE_FAILURES.load(Ordering::Acquire),
            std::time::Instant::now(),
        );
    }

    fn release(&self) {
        let Some(round) = self.preparation.take() else {
            return;
        };
        if round.stopped.get() {
            // A peer refused or setup failed after we closed RocksDB. Reopen
            // through the normal startup path, never edit a torn-down profile.
            if let Some(ui) = self.ui.upgrade() {
                reopen(&ui, round.failure.take().as_deref());
            }
        } else {
            crate::UPDATING.store(false, Ordering::Release);
        }
    }

    fn exit(&self) {
        let _ = slint::quit_event_loop();
    }
}

fn reopen(ui: &Desktop, reason: Option<&str>) {
    if let (Some(reason), Ok(dir)) = (reason, crate::install_paths::destination()) {
        let _ = crate::install_paths::write_failure(&dir, reason);
    }
    if std::env::current_exe()
        .and_then(|exe| {
            kit::command_without_console(exe)
                .arg(crate::install_paths::UPDATE_FAILED)
                .spawn()
        })
        .is_ok()
    {
        let _ = slint::quit_event_loop();
    } else {
        ui.set_profile_loaded(false);
        let status = reason
            .map(|r| StatusState::Failed(r.into()))
            .unwrap_or(StatusState::RelaunchFailed);
        ui.set_profile_error(format_status(&status).into());
        blocked(ui, status);
    }
}

#[derive(Debug, PartialEq)]
enum BeforeRestart {
    Wait,
    SaveDraft,
    Launch,
    Block,
}

fn before_restart(
    form: &str,
    busy: bool,
    pending: bool,
    saving: bool,
    compose: crate::compose_pane::CloseSafety,
) -> BeforeRestart {
    use crate::compose_pane::CloseSafety;
    if pending || compose == CloseSafety::ActiveWork || (busy && saving) {
        return BeforeRestart::Wait;
    }
    if busy {
        return BeforeRestart::Block;
    }
    match form {
        "" => match compose {
            CloseSafety::Safe => BeforeRestart::Launch,
            CloseSafety::UnsavedDrafts if !saving => BeforeRestart::SaveDraft,
            CloseSafety::UnsavedDrafts => BeforeRestart::Block,
            CloseSafety::ActiveWork => BeforeRestart::Wait,
        },
        "New message" if !saving => BeforeRestart::SaveDraft,
        _ => BeforeRestart::Block,
    }
}
fn blocked(ui: &Desktop, state: StatusState) {
    crate::UPDATING.store(false, std::sync::atomic::Ordering::Release);
    ui.set_update_can_cancel(false);
    ui.set_update_busy(false);
    ui.set_update_blocked(true);
    notice(ui, state);
}

/// How long the stopped background parts get to let go of the mailbox.
const RELEASE_WAIT: Duration = Duration::from_secs(30);

/// Waits, at most `wait`, until `store` is the last handle on the mailbox
/// and takes it. Otherwise names the parts still using it.
fn release(
    mut store: std::sync::Arc<crate::store::Store>,
    wait: Duration,
) -> std::result::Result<crate::store::Store, String> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        // Once this succeeds no background part can open the store again.
        store = match std::sync::Arc::try_unwrap(store) {
            Ok(store) => return Ok(store),
            Err(store) => store,
        };
        if std::time::Instant::now() >= deadline {
            let handles = std::sync::Arc::strong_count(&store) - 1;
            return Err(crate::holders::waiting_reason(
                &store.holders.live(),
                handles,
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Closes the mailbox once the background parts let go of it, makes its
/// writes durable before consenting to setup.
fn close_mailbox(
    store: std::sync::Arc<crate::store::Store>,
    wait: Duration,
) -> std::result::Result<(), String> {
    let store = release(store, wait)?;
    store.sync_for_update().map_err(|e| e.to_string())?;
    drop(store);
    Ok(())
}

/// Every background part stops and lets go of the mailbox, so it can close
/// before setup replaces Bareed. A file being read for the search is given up,
/// which is not the file's doing: the thread that reads it may find the mailbox
/// closed and not come to say so itself. As `UPDATING` is set, it begins no other.
fn let_go_of_mailbox() -> Option<std::sync::Arc<crate::store::Store>> {
    if let Some(store) = crate::DB.with(|d| d.borrow().clone()) {
        let _ = store.reading_ended();
    }
    crate::stop_background()
}

impl Preparation {
    fn finish(self: &Rc<Self>, store: std::sync::Arc<crate::store::Store>) {
        self.stopped.set(true);
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("close mailbox for update".into())
            .spawn(move || {
                let _ = tx.send(close_mailbox(store, RELEASE_WAIT));
            });
        self.wait_for_mailbox(rx);
    }

    fn wait_for_mailbox(
        self: &Rc<Self>,
        rx: std::sync::mpsc::Receiver<std::result::Result<(), String>>,
    ) {
        use std::sync::mpsc::TryRecvError;
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => {
                Err(crate::i18n::tr("Setup stopped unexpectedly.").into())
            }
            Err(TryRecvError::Empty) => {
                let weak = Rc::downgrade(self);
                slint::Timer::single_shot(Duration::from_millis(60), move || {
                    if let Some(round) = weak.upgrade() {
                        round.wait_for_mailbox(rx);
                    }
                });
                return;
            }
        };
        if let Some(answer) = self.answer.take() {
            match result {
                Ok(()) => answer.ready(None),
                Err(reason) => {
                    self.failure.replace(Some(reason));
                    answer.refuse();
                }
            }
        }
    }

    fn restart(
        self: &Rc<Self>,
        ui: &Desktop,
        saving: bool,
        failures: usize,
        started: std::time::Instant,
    ) {
        let pending = crate::pending_writes();
        let mut compose = crate::compose_pane::check_close_safety(None);
        let mut fits = true;
        if !pending && compose != crate::compose_pane::CloseSafety::ActiveWork {
            // A word that the input method has not finished is typed text too.
            fits = crate::compose_pane::finish_compositions(true);
            compose = crate::compose_pane::check_close_safety(None);
        }
        // Never strand the app behind a slow network job, or close over a
        // failed write or unsaved compose draft. A retry always requires a new click.
        let action = if crate::leaving::choosing_file()
            || crate::leaving::writing_file()
            || crate::leaving::question_open(ui)
            || !fits
            || crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire) != failures
            || started.elapsed() > Duration::from_secs(30)
        {
            BeforeRestart::Block
        } else {
            before_restart(
                &ui.get_form(),
                ui.get_busy() || ui.get_cat_manage_open(),
                pending,
                saving,
                compose,
            )
        };
        match action {
            BeforeRestart::Launch => {
                if crate::DB.with(|d| d.borrow().is_none()) || !crate::leaving::copies_are_gone(ui)
                {
                    self.answer.take();
                    blocked(ui, StatusState::Blocked);
                    return;
                }
                // All of them are saved. From here on nothing that is typed could be.
                crate::compose_pane::close_all();
                let Some(store) = let_go_of_mailbox() else {
                    self.answer.take();
                    blocked(ui, StatusState::Blocked);
                    return;
                };
                self.finish(store);
            }
            BeforeRestart::Block => {
                self.answer.take();
                let count = crate::PENDING.load(std::sync::atomic::Ordering::Acquire);
                blocked(
                    ui,
                    if count > 0 {
                        StatusState::Waiting(count)
                    } else {
                        StatusState::Blocked
                    },
                );
            }
            BeforeRestart::Wait | BeforeRestart::SaveDraft => {
                if action == BeforeRestart::SaveDraft {
                    if ui.get_form() == "New message" {
                        ui.invoke_submit("Save draft".into());
                    } else if compose == crate::compose_pane::CloseSafety::UnsavedDrafts {
                        crate::compose_pane::save_all_dirty_for_close(None, false);
                    }
                }
                let round = Rc::downgrade(self);
                let weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_millis(60), move || {
                    if let (Some(ui), Some(round)) = (weak.upgrade(), round.upgrade()) {
                        round.restart(
                            &ui,
                            saving || action == BeforeRestart::SaveDraft,
                            failures,
                            started,
                        );
                    }
                });
            }
        }
    }
}

pub fn install_now(ui: &Desktop) {
    if !ui.get_update_busy() && !ui.get_available().is_empty() {
        if let Some(controller) = CONTROLLER.with_borrow(Weak::upgrade) {
            tracing::info!("Starting supervised update; stopping helper subprocesses");
            crate::UPDATING.store(true, Ordering::Release);
            crate::stop_update_children();
            controller.install();
            if !ui.get_update_installing() {
                crate::UPDATING.store(false, Ordering::Release);
            }
        }
    }
}

pub fn cancel_install() -> bool {
    if let Some(controller) = CONTROLLER.with_borrow(Weak::upgrade) {
        if controller.view().can_cancel {
            tracing::info!("Cancelling pending update while waiting for other processes");
            controller.dismiss();
            return true;
        }
    }
    false
}

pub fn bind(ui: &Desktop, installed: bool, profile: PathBuf, failed: bool) {
    NOTICE.set(None);
    ui.set_release_version(CURRENT.into());
    ui.set_updates_enabled(installed);
    if !installed {
        return;
    }
    let create = || -> Result<_> {
        let cfg = config(crate::install_paths::destination()?, profile)?;
        let host = Host {
            ui: ui.as_weak(),
            preparation: RefCell::default(),
            installing: Cell::new(false),
        };
        Ok(UpdateController::new(
            cfg,
            installed,
            InstallMode::Supervised,
            host,
        )?)
    };
    let controller = match create() {
        Ok(controller) => controller,
        Err(_) => {
            tracing::warn!("Could not initialize Bareed updates");
            ui.set_updates_enabled(false);
            notice(ui, StatusState::RelaunchFailed);
            return;
        }
    };
    CONTROLLER.set(Rc::downgrade(&controller));
    if failed {
        let reason = crate::install_paths::destination()
            .ok()
            .and_then(|dir| crate::install_paths::take_failure(&dir));
        blocked(
            ui,
            reason
                .map(StatusState::Failed)
                .unwrap_or(StatusState::RelaunchFailed),
        );
    }
    // Keep startup quiet for five seconds. A click starts polling immediately.
    let timer = Rc::new(std::cell::OnceCell::<slint::Timer>::new());
    let start = {
        let controller = Rc::downgrade(&controller);
        let timer = Rc::downgrade(&timer);
        move || {
            if let (Some(timer), Some(controller)) = (timer.upgrade(), controller.upgrade()) {
                timer.get_or_init(|| controller.start_slint());
            }
        }
    };
    slint::Timer::single_shot(Duration::from_secs(5), start);
    ui.on_cancel_update(|| {
        cancel_install();
    });
    let weak = ui.as_weak();
    ui.on_update(move |install| {
        timer.get_or_init(|| controller.start_slint());
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_update_busy() {
            return;
        }
        NOTICE.set(None);
        ui.set_update_blocked(false);
        if install {
            if !ui.get_available().is_empty() && crate::leaving::for_update(&ui) {
                install_now(&ui);
            }
        } else {
            controller.check();
        }
    });
}

#[cfg(test)]
mod tests;
