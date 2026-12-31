//! The window that Slint generates from `src/ui`, compiled once here for all that
//! use it: the program, its unit tests and `tests/cashmere.rs`. It takes longer to
//! compile than the rest of Bareed together, so expand it nowhere else.
//!
//! With `--features fuzz-lib` the library also holds the modules of the program,
//! for `fuzz/` (`cargo fuzz`) alone. Everything but the window needs that feature.
#![allow(dead_code, unused_imports)]

slint::include_modules!();

#[cfg(feature = "fuzz-lib")]
mod alerts;
#[cfg(feature = "fuzz-lib")]
mod attachments;
#[cfg(feature = "fuzz-lib")]
mod autoreply;
#[cfg(feature = "fuzz-lib")]
mod avatar;
#[cfg(feature = "fuzz-lib")]
mod contacts;
#[cfg(feature = "fuzz-lib")]
mod backup;
#[cfg(feature = "fuzz-lib")]
mod bidi;
#[cfg(feature = "fuzz-lib")]
mod bimi;
#[cfg(feature = "fuzz-lib")]
mod body_index;
#[cfg(feature = "fuzz-lib")]
mod archive;
#[cfg(feature = "fuzz-lib")]
mod calendar;
#[cfg(feature = "fuzz-lib")]
mod categories;
#[cfg(feature = "fuzz-lib")]
mod compose;
#[cfg(feature = "fuzz-lib")]
mod compose_pane;
#[cfg(feature = "fuzz-lib")]
mod compose_recipients;
#[cfg(feature = "fuzz-lib")]
mod connectivity;
#[cfg(feature = "fuzz-lib")]
mod diagnostics;
#[cfg(feature = "fuzz-lib")]
mod drop_down;
#[cfg(feature = "fuzz-lib")]
mod file_search;
#[cfg(feature = "fuzz-lib")]
mod focused;
#[cfg(feature = "fuzz-lib")]
mod hijri;
#[cfg(feature = "fuzz-lib")]
mod holders;
#[cfg(feature = "fuzz-lib")]
mod i18n;
#[cfg(feature = "fuzz-lib")]
mod install_paths;
#[cfg(feature = "fuzz-lib")]
mod invitation;
#[cfg(feature = "fuzz-lib")]
mod jobs;
#[cfg(feature = "fuzz-lib")]
mod junk;
#[cfg(feature = "fuzz-lib")]
mod keyboard_layout;
#[cfg(feature = "fuzz-lib")]
mod list_sort;
#[cfg(feature = "fuzz-lib")]
mod login;
#[cfg(feature = "fuzz-lib")]
mod lookalike;
#[cfg(feature = "fuzz-lib")]
mod mail_files;
#[cfg(feature = "fuzz-lib")]
mod message_view;
#[cfg(feature = "fuzz-lib")]
mod message_window;
#[cfg(feature = "fuzz-lib")]
mod physical_key;
#[cfg(feature = "fuzz-lib")]
mod pictures;
#[cfg(feature = "fuzz-lib")]
mod print;
#[cfg(feature = "fuzz-lib")]
mod privacy;
#[cfg(feature = "fuzz-lib")]
mod proton_keys;
#[cfg(feature = "fuzz-lib")]
mod proton_prompt;
#[cfg(feature = "fuzz-lib")]
mod provider;
#[cfg(feature = "fuzz-lib")]
mod reader;
#[cfg(feature = "fuzz-lib")]
mod reading;
#[cfg(feature = "fuzz-lib")]
mod reminders;
#[cfg(feature = "fuzz-lib")]
mod rich;
#[cfg(feature = "fuzz-lib")]
mod rich_editor;
#[cfg(feature = "fuzz-lib")]
mod rules;
#[cfg(feature = "fuzz-lib")]
mod search;
#[cfg(feature = "fuzz-lib")]
mod security;
#[cfg(feature = "fuzz-lib")]
mod shared_look;
#[cfg(feature = "fuzz-lib")]
mod send_guard;
#[cfg(feature = "fuzz-lib")]
mod server_rules;
#[cfg(feature = "fuzz-lib")]
mod shortcuts;
#[cfg(feature = "fuzz-lib")]
mod signature;
#[cfg(all(windows, feature = "fuzz-lib"))]
mod snap;
#[cfg(feature = "fuzz-lib")]
mod spellcheck;
#[cfg(feature = "fuzz-lib")]
mod spool;
#[cfg(feature = "fuzz-lib")]
mod store;
#[cfg(all(windows, feature = "fuzz-lib"))]
mod system_libraries;
#[cfg(feature = "fuzz-lib")]
mod timed;
#[cfg(all(windows, feature = "fuzz-lib"))]
mod tray;
#[cfg(all(unix, feature = "fuzz-lib"))]
mod unix;
#[cfg(feature = "fuzz-lib")]
mod update;
#[cfg(feature = "fuzz-lib")]
mod vault;
#[cfg(all(windows, feature = "fuzz-lib"))]
mod verified_file;
#[cfg(feature = "fuzz-lib")]
mod viewer_pane;
#[cfg(feature = "fuzz-lib")]
mod viewers;
#[cfg(feature = "fuzz-lib")]
mod window_theme;
#[cfg(feature = "fuzz-lib")]
mod workspace;
#[cfg(feature = "fuzz-lib")]
mod zones;

#[cfg(feature = "fuzz-lib")]
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[cfg(feature = "fuzz-lib")]
pub const NOTICES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");
#[cfg(feature = "fuzz-lib")]
static SAVE_FAILURES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "fuzz-lib")]
static PENDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "fuzz-lib")]
static UPDATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "fuzz-lib")]
thread_local! {
    static SYSTEM_DARK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DB: std::cell::RefCell<Option<std::sync::Arc<store::Store>>> = const { std::cell::RefCell::new(None) };
}
#[cfg(feature = "fuzz-lib")]
#[derive(Clone)]
struct WorkQueues;
#[cfg(all(windows, feature = "fuzz-lib"))]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
#[cfg(feature = "fuzz-lib")]
fn updating() -> bool {
    false
}
#[cfg(feature = "fuzz-lib")]
fn stopping() -> bool {
    false
}
#[cfg(feature = "fuzz-lib")]
fn pending_writes() -> bool {
    false
}
#[cfg(feature = "fuzz-lib")]
fn stop_background() -> Option<std::sync::Arc<store::Store>> {
    None
}
#[cfg(feature = "fuzz-lib")]
fn stop_update_children() {}
#[cfg(feature = "fuzz-lib")]
fn with_state(_f: impl FnOnce(&mut workspace::Workspace)) {}
#[cfg(feature = "fuzz-lib")]
fn dispatch(
    _sender: &WorkQueues,
    _w: &mut workspace::Workspace,
    _ui: &Desktop,
    _req: Result<Option<serde_json::Value>>,
) {
}
#[cfg(feature = "fuzz-lib")]
pub(crate) fn background(_account: &str, _request: serde_json::Value) -> bool {
    false
}
#[cfg(feature = "fuzz-lib")]
pub(crate) fn update_sign_in_countdown(_ui: &Desktop, _seconds: u64) {}
#[cfg(feature = "fuzz-lib")]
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
#[cfg(feature = "fuzz-lib")]
fn format_submit_status(_op: &str, _provider: &str, _v: &serde_json::Value) -> String {
    String::new()
}

#[cfg(feature = "fuzz-lib")]
pub fn mime_read(data: &[u8]) {
    let when = chrono::DateTime::from_timestamp(1_700_000_000, 0)
        .unwrap()
        .fixed_offset();
    let _ = provider::mime::read(data, when);
}

#[cfg(feature = "fuzz-lib")]
pub fn picture_html(data: &[u8]) {
    let html = String::from_utf8_lossy(data);
    let _ = provider::mime::safe_html(&html);
    let _ = provider::mime::picture_html(&html);
}

#[cfg(feature = "fuzz-lib")]
pub fn pictures_decode(data: &[u8]) {
    let _ = pictures::decode(data);
}

#[cfg(feature = "fuzz-lib")]
pub fn bimi_svg(data: &[u8]) {
    let _ = bimi::sanitize_svg_tiny_ps(data);
}
