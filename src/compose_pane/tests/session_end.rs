//! The end of the session with the app's own store, and its queue of jobs that ended.

use super::empty_clicks::desktop;
use super::*;

/// The mailbox of this thread, for as long as the test runs.
struct OpenStore;
impl OpenStore {
    fn new(store: Arc<Store>) -> Self {
        crate::DB.with(|db| *db.borrow_mut() = Some(store));
        Self
    }
}
impl Drop for OpenStore {
    fn drop(&mut self) {
        crate::DB.with(|db| db.borrow_mut().take());
    }
}

fn sample_draft() -> DraftInit {
    DraftInit {
        to: "bob@example.test".into(),
        ..sample_init("sample", "sample")
    }
}

/// No event loop runs: the app has to hear of its jobs itself.
#[test]
fn open_drafts_are_in_the_store_when_the_session_ends() {
    // The queue and its counter belong to the whole program: one test at a time.
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    store.seed().unwrap();
    let _store = OpenStore::new(store.clone());
    let ui = desktop();
    install(&ui, ComposeHostCallbacks::simple(crate::compose_runner(&ui)));
    let _guard = HostGuard;

    let first = open_draft(sample_draft(), None);
    handle_field_edited(first, "subject", "Early");
    // Still being saved when the last words are written.
    handle_action(first, "save", "");
    handle_field_edited(first, "subject", "Late");
    let second = open_draft(DraftInit { body: "Hello".into(), ..sample_draft() }, None);
    with_session(second, |s| s.doc.move_doc_end(false));
    assert!(paste_plain_text_into_session(second, " and more"));

    // As on Linux. What Windows and macOS do is in `leaving::copies`.
    assert!(crate::keep_drafts_in(&ui, Keep::Drafts, Duration::from_secs(10)));
    let saved = |id: u64| {
        let stored = with_session(id, |s| s.draft_id.clone()).flatten().expect("it was saved");
        store.record("sample", "drafts", &stored).unwrap()
    };
    assert_eq!(saved(first)["subject"], "Late");
    assert_eq!(saved(second)["body"], "Hello and more");
    assert_eq!(store.items("sample", "drafts", "", 0, &|| false).unwrap().len(), 2);
}

/// Which file is being read for the search is noted on the disk. The end of
/// the session takes that back, also in the middle of a command.
#[test]
fn a_file_read_as_the_session_ends_is_not_blamed_for_it() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    let _store = OpenStore::new(store.clone());
    let ui = desktop();
    let read = || store.reading_begins(&("a".into(), "1".into()), &crate::file_search::making_way);
    // As if an earlier test had not ended the session a moment ago.
    assert!(store.reading_begins(&("a".into(), "1".into()), &|| false).unwrap());
    let in_a_command = crate::STATE.with(|state| {
        let _command = state.borrow_mut();
        crate::keep_drafts_now(&ui, Duration::from_secs(10))
    });
    assert!(!in_a_command && !store.is_reading_noted());
    // The reader comes a moment later: it begins nothing any more.
    assert!(!read().unwrap() && !store.is_reading_noted());
}

/// The whole app in a program of its own, ended by the signal of a shutdown.
/// Only the CI step that sets `BAREED_SESSION_END` runs it: it needs a display.
#[cfg(target_os = "linux")]
mod own_program {
    use super::*;
    use std::{env, ffi::OsString, fs, os::unix::process::ExitStatusExt, path::Path, process::Command, sync::mpsc};

    const LAST: &str = "Written just before the end";
    /// Not the built-in "sample": the app takes that one off the list of accounts whenever
    /// it opens a mailbox, and refuses to save a draft for an account that is gone.
    const ACCOUNT: &str = "mine";

    fn place(name: &str) -> PathBuf {
        env::var_os(name).expect(name).into()
    }

    #[test]
    fn a_signal_ends_bareed_with_an_open_draft() {
        match env::var("BAREED_SESSION_END").as_deref() {
            Ok("test") => end_it(),
            Ok("app") => app(&place("BAREED_SESSION_END_PROFILE")),
            Ok("look") => look(&place("BAREED_SESSION_END_PROFILE")),
            _ => {}
        }
    }

    fn end_it() {
        let (profile, signs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (key, written) = (fernet::Fernet::generate_key(), signs.path().join("written"));
        let program = |role: &str| {
            let mut program = Command::new(env::current_exe().unwrap());
            program
                .args(["a_signal_ends_bareed_with_an_open_draft", "--nocapture"])
                .env("BAREED_SESSION_END", role)
                .env("BAREED_SESSION_END_PROFILE", profile.path())
                .env("BAREED_SESSION_END_WRITTEN", &written)
                .env("BAREED_TEST_MAILBOX_KEY", &key)
                // The app runs in the thread of a test here. It gets the stack it has as a program.
                .env("RUST_MIN_STACK", (8 << 20).to_string())
                .env_remove("MAKTAB_SETTINGS_DIR");
            program
        };
        let mut app = program("app").spawn().unwrap();
        // How it ended, or nothing after `limit`: then it is stopped by force.
        let mut wait = |limit: u64, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            loop {
                if let Some(status) = app.try_wait().unwrap() {
                    return Some(status);
                }
                if done() {
                    return None;
                }
                if start.elapsed() > Duration::from_secs(limit) {
                    let _ = app.kill();
                    let _ = app.wait();
                    panic!("nothing happened in {limit} seconds");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let early = wait(60, &|| written.exists());
        assert!(early.is_none(), "Bareed ended early: {early:?}");
        let pid = fs::read_to_string(&written).unwrap().parse().unwrap();
        let start = Instant::now();
        // SAFETY: a plain call, for the program started above, which still runs.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        let ended = wait(20, &|| false).unwrap();
        assert_eq!(ended.signal(), Some(libc::SIGTERM), "{ended}");
        let took = start.elapsed().as_millis();
        assert!(program("look").status().unwrap().success(), "the draft is not in the mailbox");
        println!("the draft was in the mailbox after a shutdown of {took} ms");
    }

    fn app(profile: &Path) {
        let account = json!({"id": ACCOUNT, "email": "me@example.test", "provider": "sample",
            "folders": [{"id": "Inbox", "name": "Inbox", "role": "inbox"}]});
        Store::open_profile(profile, true).unwrap().save_config(ACCOUNT, &account).unwrap();
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_millis(100));
            let (tell, hear) = mpsc::channel();
            // Fails until there is an event loop.
            let asked = slint::invoke_from_event_loop(move || {
                let _ = tell.send(write_a_draft());
            });
            if asked.is_ok() && hear.recv() == Ok(true) {
                // Written whole before it has its name.
                let (new, written) = (place("BAREED_SESSION_END_WRITTEN").with_extension("new"), place("BAREED_SESSION_END_WRITTEN"));
                fs::write(&new, std::process::id().to_string()).unwrap();
                fs::rename(new, written).unwrap();
                return;
            }
        });
        let arguments: [OsString; 2] = ["--data-dir".into(), profile.into()];
        crate::start_with_args(arguments.into_iter()).unwrap();
    }

    /// False until the mailbox is open.
    fn write_a_draft() -> bool {
        let open = crate::DB.with(|db| db.borrow().is_some())
            && crate::STATE.with(|state| state.try_borrow().is_ok_and(|state| state.is_some()));
        if open {
            let account = crate::DB.with(|db| db.borrow().as_ref().unwrap().try_config(ACCOUNT).unwrap());
            assert!(account.is_some(), "the account is gone, as no account of a person is");
            let init = DraftInit { to: "bob@example.test".into(), ..sample_init(ACCOUNT, "sample") };
            let id = open_draft(init, None);
            handle_field_edited(id, "subject", LAST);
        }
        open
    }

    fn look(profile: &Path) {
        let store = Store::open_profile(profile, true).unwrap();
        let drafts = store.items(ACCOUNT, "drafts", "", 0, &|| false).unwrap();
        let subjects: Vec<_> = drafts
            .iter()
            .map(|d| store.record(ACCOUNT, "drafts", &d.id).unwrap()["subject"].clone())
            .collect();
        assert_eq!(subjects, [LAST]);
    }
}
