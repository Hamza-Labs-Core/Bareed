//! Privacy-redacted rolling diagnostic file logger (`<profile_root>/logs/bareed.log`).
//!
//! Captures structured `tracing` events (`INFO`, `WARN`, `ERROR`, or `DEBUG` when
//! `BAREED_LOG=debug`) into a bounded private two-file ring (`bareed.log` and
//! `bareed.log.1`, 512 KiB each) inside the unlocked profile directory.
//! Sensitive field names and token/address/URL/path patterns are scrubbed before
//! anything touches disk.
use std::{
    fmt::Write as _,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
};

const MAX_LOG_BYTES: u64 = 512 * 1024;
const MAX_VALUE_CHARS: usize = 200;

const OMITTED_FIELDS: &[&str] = &[
    "email",
    "address",
    "from",
    "to",
    "cc",
    "bcc",
    "subject",
    "body",
    "html",
    "text",
    "token",
    "access_token",
    "refresh_token",
    "secret",
    "password",
    "passphrase",
    "grant",
    "code",
    "verifier",
    "url",
    "uri",
    "path",
    "file",
    "dir",
    "root",
    "query",
    "filter",
    "header",
    "headers",
    "cookie",
];

fn is_sensitive_field(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    OMITTED_FIELDS.iter().any(|blocked| lower == *blocked)
}

/// Scrubs emails, URLs, filesystem paths, Bearer/JWT tokens, and secret query
/// parameters while preserving HTTP status codes, Graph/AADSTS error codes,
/// and human diagnostic messages.
pub(crate) fn redact_value(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || crate::bidi::is_bidi_control(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let mut out = String::new();
    let mut redact_next_token = false;
    for word in cleaned.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        if redact_next_token {
            out.push_str("[redacted-token]");
            redact_next_token = false;
            continue;
        }
        let trimmed = word.trim_matches(|c: char| {
            matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';')
        });
        let lower = trimmed.to_ascii_lowercase();
        if lower == "bearer" {
            out.push_str("Bearer");
            redact_next_token = true;
            continue;
        }
        let replacement = if lower.contains("://")
            || lower.starts_with("http:")
            || lower.starts_with("https:")
            || lower.starts_with("mailto:")
        {
            Some("[url]")
        } else if trimmed.contains('@') {
            Some("[redacted-addr]")
        } else if trimmed.contains('\\')
            || trimmed.starts_with('/')
            || (trimmed.len() >= 2
                && trimmed.as_bytes()[0].is_ascii_alphabetic()
                && trimmed.as_bytes()[1] == b':')
            || trimmed.matches('/').count() >= 2
        {
            Some("[path]")
        } else if lower.starts_with("eyj")
            || [
                "token=",
                "access_token=",
                "refresh_token=",
                "secret=",
                "password=",
                "passphrase=",
                "code=",
                "code_verifier=",
                "sig=",
                "key=",
            ]
            .iter()
            .any(|p| lower.contains(p))
            || (trimmed.len() > 48
                && !trimmed
                    .chars()
                    .all(|c| c.is_ascii_alphabetic() || matches!(c, '_' | '-' | '.')))
        {
            Some("[redacted-token]")
        } else {
            None
        };
        match replacement {
            Some(tag) => out.push_str(tag),
            None => out.push_str(word),
        }
        if out.chars().count() >= MAX_VALUE_CHARS {
            break;
        }
    }
    if out.chars().count() > MAX_VALUE_CHARS {
        let truncated: String = out.chars().take(MAX_VALUE_CHARS).collect();
        format!("{truncated}...")
    } else {
        out
    }
}

struct SinkState {
    log_dir: PathBuf,
    debug_enabled: bool,
}

impl SinkState {
    fn open_dir(profile_root: &Path) -> crate::Result<Self> {
        let log_dir = profile_root.join("logs");
        crate::security::directory(&log_dir)?;
        let debug_enabled = std::env::var("BAREED_LOG")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "debug" | "trace" | "1"));
        Ok(Self {
            log_dir,
            debug_enabled,
        })
    }

    fn write_line(&self, line: &str) {
        let current = self.log_dir.join("bareed.log");
        let backup = self.log_dir.join("bareed.log.1");
        if crate::security::existing_file(&current).is_err() {
            return;
        }
        if let Ok(meta) = fs::symlink_metadata(&current) {
            if meta.len() >= MAX_LOG_BYTES {
                let _ = fs::remove_file(&backup);
                let _ = fs::rename(&current, &backup);
            }
        }
        let mut options = fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        if crate::security::nofollow(&mut options, &current).is_err() {
            return;
        }
        let Ok(mut file) = options.open(&current) else {
            return;
        };
        if crate::security::private_file(&file).is_err() {
            return;
        }
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

#[derive(Clone)]
pub(crate) struct RedactedFileSubscriber {
    sink: Arc<Mutex<Option<SinkState>>>,
    next_span_id: Arc<AtomicU64>,
}

impl RedactedFileSubscriber {
    fn new(sink: Arc<Mutex<Option<SinkState>>>) -> Self {
        Self {
            sink,
            next_span_id: Arc::new(AtomicU64::new(1)),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_profile(profile_root: &Path) -> crate::Result<Self> {
        // Keep two live test Dispatches so tracing-core's callsite registry
        // always leaves `has_just_one = false` and never caches
        // `Interest::never()` from a concurrent test thread using `NoSubscriber`.
        static KEEP_DYNAMIC: OnceLock<[tracing::Dispatch; 2]> = OnceLock::new();
        let _ = KEEP_DYNAMIC.get_or_init(|| {
            [
                tracing::Dispatch::new(Self::new(Arc::new(Mutex::new(None)))),
                tracing::Dispatch::new(Self::new(Arc::new(Mutex::new(None)))),
            ]
        });
        let state = SinkState::open_dir(profile_root)?;
        Ok(Self::new(Arc::new(Mutex::new(Some(state)))))
    }
}

struct RedactingVisitor {
    event_name: Option<String>,
    message: Option<String>,
    fields: Vec<(String, String)>,
}

impl RedactingVisitor {
    fn new() -> Self {
        Self {
            event_name: None,
            message: None,
            fields: Vec::new(),
        }
    }

    fn record_pair(&mut self, field: &tracing::field::Field, raw: String) {
        let name = field.name();
        if is_sensitive_field(name) {
            return;
        }
        let clean = redact_value(&raw);
        if clean.is_empty() {
            return;
        }
        if name == "event" {
            self.event_name = Some(clean);
        } else if name == "message" {
            self.message = Some(clean);
        } else {
            self.fields.push((name.to_owned(), clean));
        }
    }
}

impl tracing::field::Visit for RedactingVisitor {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.record_pair(field, value.to_owned());
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        if !is_sensitive_field(field.name()) {
            self.fields.push((field.name().to_owned(), value.to_string()));
        }
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if !is_sensitive_field(field.name()) {
            self.fields.push((field.name().to_owned(), value.to_string()));
        }
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        if !is_sensitive_field(field.name()) {
            self.fields.push((field.name().to_owned(), value.to_string()));
        }
    }

    fn record_error(
        &mut self,
        field: &tracing::field::Field,
        value: &(dyn std::error::Error + 'static),
    ) {
        self.record_pair(field, value.to_string());
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.record_pair(field, format!("{value:?}").trim_matches('"').to_owned());
    }
}

impl tracing::Subscriber for RedactedFileSubscriber {
    fn register_callsite(
        &self,
        _metadata: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }

    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        let guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = guard.as_ref() else {
            return false;
        };
        if state.debug_enabled {
            *metadata.level() <= tracing::Level::DEBUG
        } else {
            *metadata.level() <= tracing::Level::INFO
        }
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(self.next_span_id.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        let mut visitor = RedactingVisitor::new();
        event.record(&mut visitor);
        let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let level = event.metadata().level();
        let target = event.metadata().target();
        let mut line = format!("{ts} {level:<5} {target}");
        if let Some(ev) = &visitor.event_name {
            let _ = write!(line, " event={ev}");
        }
        for (k, v) in &visitor.fields {
            let _ = write!(line, " {k}=\"{}\"", v.replace('"', "'"));
        }
        if let Some(msg) = &visitor.message {
            let _ = write!(line, " msg=\"{}\"", msg.replace('"', "'"));
        }
        let guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = guard.as_ref() {
            state.write_line(&line);
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

static GLOBAL_SINK: OnceLock<Arc<Mutex<Option<SinkState>>>> = OnceLock::new();

/// Enables rolling privacy-redacted diagnostic logging in `<profile_root>/logs/bareed.log`.
pub(crate) fn enable_profile_log(profile_root: &Path) {
    let Ok(state) = SinkState::open_dir(profile_root) else {
        return;
    };
    let sink = GLOBAL_SINK
        .get_or_init(|| {
            let shared = Arc::new(Mutex::new(None));
            let _ = tracing::subscriber::set_global_default(RedactedFileSubscriber::new(
                shared.clone(),
            ));
            shared
        })
        .clone();
    *sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
}

/// Detaches the rolling file logger during shutdown or before an in-app update.
pub(crate) fn close_profile_log() {
    if let Some(sink) = GLOBAL_SINK.get() {
        *sink.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(test)]
pub(crate) fn set_job_provider(_provider: &str) {}
#[cfg(test)]
pub(crate) fn set_job_stage(_stage: &'static str) {}

/// Runs `work` in a process of its own, where Bareed's panic hook does not
/// change what the other tests print, and returns what `work` logged there.
/// `None`: this is that process, and `work` is done.
#[cfg(test)]
pub(crate) fn logged_in_child(test: &str, work: impl FnOnce()) -> Option<String> {
    const CHILD: &str = "BAREED_PANIC_LOG_CHILD";
    if let Some(root) = std::env::var_os(CHILD) {
        crate::install_diagnostics();
        let sub = RedactedFileSubscriber::for_profile(Path::new(&root)).unwrap();
        tracing::subscriber::with_default(sub, work);
        return None;
    }
    let tmp = tempfile::tempdir().unwrap();
    let output = maktab_kit::update::command_without_console(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, tmp.path())
        .output()
        .unwrap();
    let log = fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap_or_default();
    assert!(
        output.status.success(),
        "{test} failed in its own process: {}{}{log}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some(log)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_panic_file_preserves_nested_and_crate_paths_without_host_leakage_in_log() {
        let sites = [
            (r"C:\Users\alice\Bareed\src\pictures\mail\engine.rs", "src/pictures/mail/engine.rs"),
            ("/home/alice/Bareed/src/store.rs", "src/store.rs"),
            (r"src\pictures\mail\engine.rs", "src/pictures/mail/engine.rs"),
            (
                r"C:\Users\alice\.cargo\registry\src\index.crates.io-abc\parley-0.12.0\src\layout\line\greedy.rs",
                "parley-0.12.0/src/layout/line/greedy.rs",
            ),
            // As the mail process sends it: already short.
            ("parley-0.12.0/src/layout/line/greedy.rs", "parley-0.12.0/src/layout/line/greedy.rs"),
            (
                "/home/alice/.cargo/git/checkouts/maktab-kit-ab1b2c3d4e5f6071/9f8e7d6/crates/kit/src/update.rs",
                "maktab-kit-ab1b2c3d4e5f6071/src/update.rs",
            ),
            ("/rustc/0123456789abcdef0123456789abcdef01234567/library/alloc/src/vec/mod.rs", "src/vec/mod.rs"),
            (r"C:\Users\alice\notes.rs", "notes.rs"),
            ("/Users/alice", "unknown"),
            (r"D:\build\alice@contoso.com\gen\out.rs", "gen/out.rs"),
            ("", "unknown"),
        ];
        let tmp = tempfile::tempdir().unwrap();
        let sub = RedactedFileSubscriber::for_profile(tmp.path()).unwrap();
        tracing::subscriber::with_default(sub, || {
            for (raw, _) in sites {
                // Only the site is let through: the same path elsewhere stays hidden.
                tracing::error!(event = "job.panic", panic_site = %raw, file = raw, error = %raw, "Panicked");
            }
            tracing::error!(event = "job.panic", panic_site = %"x".repeat(500), "Panicked");
        });
        let log = fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), sites.len() + 1, "{log}");
        for (line, (raw, site)) in lines.iter().zip(sites) {
            assert!(
                line.contains(&format!("panic_site=\"{site}\"")),
                "{raw}: {line}"
            );
        }
        assert!(
            lines[sites.len()].contains(&format!("panic_site=\"{}\"", "x".repeat(120))),
            "{log}"
        );
        assert!(lines[0].contains("error=\"[path]\""), "{log}");
        for leaked in [
            "alice",
            "Users",
            "C:",
            "D:",
            "contoso",
            ".cargo",
            "index.crates.io",
            " file=",
        ] {
            assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
        }
    }

    #[test]
    fn file_logger_records_sync_diagnostics_and_redacts_sensitive_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = RedactedFileSubscriber::for_profile(tmp.path()).unwrap();
        tracing::subscriber::with_default(sub, || {
            tracing::info!(
                event = "sync.started",
                provider = "outlook",
                email = "alice@contoso.com",
                subject = "Quarterly secret acquisition",
                token = "secret-oauth-token",
                "Starting mailbox sync"
            );
            tracing::warn!(
                event = "sync.failed",
                provider = "outlook",
                error = "Microsoft Graph returned HTTP 401. InvalidAuthenticationToken for alice@contoso.com at https://graph.microsoft.com/v1.0/me/messages?token=abc Bearer eyJhbGciOiJIUzI1NiJ9 C:\\Users\\Alice\\vault",
                "Sync ended with an error"
            );
        });
        let log_path = tmp.path().join("logs").join("bareed.log");
        let contents = fs::read_to_string(&log_path).unwrap();
        assert!(contents.contains("event=sync.started"), "{contents}");
        assert!(contents.contains("event=sync.failed"), "{contents}");
        assert!(contents.contains("provider=\"outlook\""), "{contents}");
        assert!(contents.contains("HTTP 401. InvalidAuthenticationToken"), "{contents}");
        for forbidden in [
            "alice@contoso.com",
            "Quarterly secret acquisition",
            "secret-oauth-token",
            "https://graph.microsoft.com",
            "token=abc",
            "eyJhbGciOiJIUzI1NiJ9",
            "C:\\Users\\Alice\\vault",
        ] {
            assert!(
                !contents.contains(forbidden),
                "log leaked {forbidden:?}: {contents}"
            );
        }
    }
}
