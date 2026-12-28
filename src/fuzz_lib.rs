//! Optional library surface used exclusively by `fuzz/` (`cargo fuzz`,
//! enabled via `--features fuzz-lib`). Empty under normal builds so default
//! compilation, tests, and `--bin bareed-desktop` pay zero cost.
#![cfg(feature = "fuzz-lib")]
#![allow(dead_code, unused_imports)]

mod alerts;
mod attachments;
mod autoreply;
mod avatar;
mod contacts;
mod backup;
mod bidi;
mod bimi;
mod body_index;
mod archive;
mod calendar;
mod categories;
mod compose;
mod compose_pane;
mod compose_recipients;
mod connectivity;
mod diagnostics;
mod drop_down;
mod file_search;
mod focused;
mod hijri;
mod holders;
mod i18n;
mod install_paths;
mod invitation;
mod jobs;
mod junk;
mod keyboard_layout;
mod list_sort;
mod login;
mod lookalike;
mod mail_files;
mod message_view;
mod message_window;
mod physical_key;
mod pictures;
mod print;
mod privacy;
mod proton_keys;
mod proton_prompt;
mod provider;
mod reader;
mod reading;
mod reminders;
mod rich;
mod rich_editor;
mod rules;
mod search;
mod security;
mod shared_look;
mod send_guard;
mod server_rules;
mod shortcuts;
mod signature;
#[cfg(windows)]
mod snap;
mod spellcheck;
mod spool;
mod store;
#[cfg(windows)]
mod system_libraries;
mod timed;
#[cfg(windows)]
mod tray;
#[cfg(unix)]
mod unix;
mod update;
mod vault;
#[cfg(windows)]
mod verified_file;
mod viewer_pane;
mod viewers;
mod window_theme;
mod workspace;
mod zones;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
slint::include_modules!();

pub const NOTICES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");
static SAVE_FAILURES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PENDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static UPDATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
thread_local! {
    static SYSTEM_DARK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DB: std::cell::RefCell<Option<std::sync::Arc<store::Store>>> = const { std::cell::RefCell::new(None) };
}
#[derive(Clone)]
struct WorkQueues;
#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn updating() -> bool {
    false
}
fn pending_writes() -> bool {
    false
}
fn stop_background() -> Option<std::sync::Arc<store::Store>> {
    None
}
fn stop_update_children() {}
fn with_state(_f: impl FnOnce(&mut workspace::Workspace)) {}
fn dispatch(
    _sender: &WorkQueues,
    _w: &mut workspace::Workspace,
    _ui: &Desktop,
    _req: Result<Option<serde_json::Value>>,
) {
}
pub(crate) fn background(_account: &str, _request: serde_json::Value) -> bool {
    false
}
pub(crate) fn update_sign_in_countdown(_ui: &Desktop, _seconds: u64) {}
mod leaving {
    pub fn user_closes() {}
    pub fn cut_off() -> bool {
        false
    }
    // The fuzz harness has no file dialogs, pending saves or discarded drafts.
    pub fn choosing_file() -> bool {
        false
    }
    pub fn writing_file() -> bool {
        false
    }
    pub fn question_open(_ui: &crate::Desktop) -> bool {
        false
    }
    pub fn copies_are_gone(_ui: &crate::Desktop) -> bool {
        true
    }
    pub fn for_update(_ui: &crate::Desktop) -> bool {
        true
    }
    pub fn stays() {}
    pub fn asks_now(_ui: &crate::Desktop) -> bool {
        false
    }
    pub struct FileSave;
    impl FileSave {
        pub fn begin() -> Self {
            FileSave
        }
        pub fn chosen(&mut self) {}
        pub fn failed(&self) {}
    }
    pub fn setup_still_waits() -> &'static str {
        ""
    }
}
fn format_submit_status(_op: &str, _provider: &str, _v: &serde_json::Value) -> String {
    String::new()
}

pub fn mime_read(data: &[u8]) {
    let when = chrono::DateTime::from_timestamp(1_700_000_000, 0)
        .unwrap()
        .fixed_offset();
    let _ = provider::mime::read(data, when);
}

pub fn picture_html(data: &[u8]) {
    let html = String::from_utf8_lossy(data);
    let _ = provider::mime::safe_html(&html);
    let _ = provider::mime::picture_html(&html);
}

pub fn pictures_decode(data: &[u8]) {
    let _ = pictures::decode(data);
}

pub fn bimi_svg(data: &[u8]) {
    let _ = bimi::sanitize_svg_tiny_ps(data);
}
