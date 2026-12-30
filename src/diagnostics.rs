//! Privacy-redacted rolling diagnostic file logger (`<profile_root>/logs/bareed.log`).
//!
//! Captures structured `tracing` events (`INFO`, `WARN`, `ERROR`, also `DEBUG` when
//! `BAREED_LOG=debug`, and Bareed's own `TRACE` when `BAREED_LOG=trace`) into a bounded
//! private two-file ring (`bareed.log` and `bareed.log.1`, 512 KiB each) inside the
//! unlocked profile directory.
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
    "account_id",
    "mailbox",
    "mailbox_name",
    "display_name",
    "sender_name",
    "initials",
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
    max_level: tracing::Level,
}

/// The most verbose level that `BAREED_LOG` asks for.
fn level_from(value: Option<&str>) -> tracing::Level {
    match value
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "trace" => tracing::Level::TRACE,
        "debug" | "1" => tracing::Level::DEBUG,
        _ => tracing::Level::INFO,
    }
}

impl SinkState {
    fn open_dir(profile_root: &Path) -> crate::Result<Self> {
        let asked = std::env::var("BAREED_LOG").ok();
        Self::open_dir_at(profile_root, level_from(asked.as_deref()))
    }

    fn open_dir_at(profile_root: &Path, max_level: tracing::Level) -> crate::Result<Self> {
        let log_dir = profile_root.join("logs");
        crate::security::directory(&log_dir)?;
        Ok(Self { log_dir, max_level })
    }

    /// `TRACE` is for Bareed's own events. The libraries put protocol data in
    /// theirs, which no field name here would redact.
    fn takes(&self, metadata: &tracing::Metadata<'_>) -> bool {
        let level = *metadata.level();
        level <= self.max_level
            && (level <= tracing::Level::DEBUG || metadata.target().starts_with("bareed"))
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
        Self::for_profile_at(profile_root, tracing::Level::INFO)
    }

    /// Like [`Self::for_profile`], as if `BAREED_LOG` had asked for `max_level`.
    #[cfg(test)]
    pub(crate) fn for_profile_at(
        profile_root: &Path,
        max_level: tracing::Level,
    ) -> crate::Result<Self> {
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
        let state = SinkState::open_dir_at(profile_root, max_level)?;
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
        state.takes(metadata)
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
mod tests {
    use super::*;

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

    const CANARIES: [(&str, &str); 7] = [
        ("account_id", "canary-account-7f3a"),
        ("mailbox", "canary-mailbox-box"),
        ("mailbox_name", "canary-mailbox-label"),
        ("display_name", "Canary Displayname"),
        ("sender_name", "Canary Sendername"),
        ("initials", "CanaryInitials"),
        ("email", "canary@example.com"),
    ];

    /// One event at each level, then what reached `<profile>/logs/bareed.log`.
    fn logged_at(level: tracing::Level) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let sub = RedactedFileSubscriber::for_profile_at(tmp.path(), level).unwrap();
        tracing::subscriber::with_default(sub, || {
            tracing::info!(event = "level.info", "Info");
            tracing::debug!(event = "level.debug", "Debug");
            tracing::trace!(event = "level.trace", "Trace");
            tracing::trace!(target: "h2::codec", event = "level.dependency", "Frame");
        });
        fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap()
    }

    #[test]
    fn bareed_log_chooses_the_most_verbose_level_written() {
        use tracing::Level;
        for (value, level) in [
            (None, Level::INFO),
            (Some(""), Level::INFO),
            (Some("0"), Level::INFO),
            (Some("info"), Level::INFO),
            (Some("1"), Level::DEBUG),
            (Some("debug"), Level::DEBUG),
            (Some(" DEBUG "), Level::DEBUG),
            (Some("trace"), Level::TRACE),
            (Some("Trace\n"), Level::TRACE),
        ] {
            assert_eq!(level_from(value), level, "{value:?}");
        }
    }

    #[test]
    fn trace_events_reach_the_log_only_when_asked_for() {
        use tracing::Level;
        for (level, debug, trace) in [
            (Level::INFO, false, false),
            (Level::DEBUG, true, false),
            (Level::TRACE, true, true),
        ] {
            let log = logged_at(level);
            assert!(log.contains("event=level.info"), "{level}: {log}");
            assert_eq!(log.contains("event=level.debug"), debug, "{level}: {log}");
            assert_eq!(log.contains("event=level.trace"), trace, "{level}: {log}");
            // What the libraries trace is protocol data, which nothing here names or redacts.
            assert!(!log.contains("level.dependency"), "{level}: {log}");
        }
    }

    #[test]
    fn who_a_mailbox_belongs_to_never_reaches_the_log() {
        for (name, _) in CANARIES {
            assert!(is_sensitive_field(name), "{name}");
            assert!(is_sensitive_field(&name.to_ascii_uppercase()), "{name}");
        }
        let tmp = tempfile::tempdir().unwrap();
        let sub =
            RedactedFileSubscriber::for_profile_at(tmp.path(), tracing::Level::TRACE).unwrap();
        let [id, mailbox, mailbox_name, shown_name, sender, initials, email] = CANARIES.map(|c| c.1);
        tracing::subscriber::with_default(sub, || {
            tracing::trace!(
                event = "mailbox.canary",
                account_id = id,
                mailbox = mailbox,
                mailbox_name = %mailbox_name,
                display_name = ?shown_name,
                sender_name = sender,
                initials = initials,
                email = email,
                account_count = 3_u64,
                combined = true,
                "Canary"
            );
            // The numbers and flags of such a field are left out too.
            tracing::info!(
                event = "mailbox.numbers",
                account_id = 90_210_u64,
                mailbox = true,
                "Numbers"
            );
        });
        let log = fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap();
        assert!(log.contains("event=mailbox.canary"), "{log}");
        assert!(log.contains("account_count=\"3\""), "{log}");
        assert!(log.contains("combined=\"true\""), "{log}");
        assert!(log.contains("event=mailbox.numbers"), "{log}");
        for (name, value) in CANARIES {
            assert!(!log.contains(value), "{name} leaked: {log}");
            assert!(!log.contains(&format!("{name}=")), "{name} is named: {log}");
        }
        assert!(!log.contains("90210"), "{log}");
    }
}
