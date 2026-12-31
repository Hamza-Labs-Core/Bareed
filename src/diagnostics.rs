//! Privacy-redacted rolling diagnostic file logger (`<profile_root>/logs/bareed.log`).
//!
//! Captures structured `tracing` events (`INFO`, `WARN`, `ERROR`, also `DEBUG` when
//! `BAREED_LOG=debug`, and Bareed's own `TRACE` when `BAREED_LOG=trace`) into a bounded
//! private two-file ring (`bareed.log` and `bareed.log.1`, 512 KiB each) inside the
//! unlocked profile directory.
//! Sensitive field names and token/address/URL/path patterns are scrubbed before
//! anything touches disk.
use std::{
    cell::{Cell, RefCell},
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
    "account",
    "account_id",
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
        // The one path that is let through, cut down to where in the source it is.
        if name == "panic_site" {
            self.fields
                .push((name.to_owned(), sanitize_panic_file(&raw)));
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

/// Where a panic happened and what kind it was. Never what it said: the text
/// of a panic can quote mail, addresses and tokens.
#[derive(Debug)]
pub(crate) struct PanicSite {
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub kind: &'static str,
}

const UNKNOWN: &str = "unknown";
const MAX_SITE_BYTES: usize = 120;
const PANIC_KINDS: &[&str] = &[
    "json_index_mut",
    "index_oob",
    "utf8_boundary",
    "unwrap_none",
    "unwrap_err",
    "refcell_borrow",
    "div_zero",
    "overflow",
    "copy_slice_len",
    "assert",
    "other",
];
const PROVIDERS: &[&str] = &["outlook", "imap", "proton", "proton-native", "sample"];
/// The jobs a log may name. Any other is "other".
#[rustfmt::skip]
const JOBS: &[&str] = &[
    "account", "aliases", "archive-inbox", "attachments", "auto-replies", "auto-replies-read",
    "autoconfig", "backup-account", "backup-and-remove-account", "blocked", "calendar-master",
    "calendar-range", "calendar-reminders", "calendar-source", "calendar-visibility",
    "categories-create", "categories-delete", "categories-recolor", "categories-rename",
    "categories-sync", "check-invitation", "classification-override", "cleanup-folder",
    "cleanup-preview", "connect", "contact-photo", "continue-rename", "conversation",
    "copy-message", "download-attachments", "draft", "due", "event-categories", "exchange",
    "export-csv", "export-markdown", "export-vcf", "flush-moves", "folder", "folder-check",
    "folder-confirm", "folder-control", "folder-copy", "folder-delete", "folder-layout",
    "folder-mark-read", "folder-move", "folder-properties", "folder-rename", "folder-step",
    "ignore-conversation", "import-contacts", "import-server-rules", "inspect-backup", "item",
    "junk-senders", "keep", "local-rule-preview", "mail", "mailbox-preferences",
    "mark-folder-read", "message-details", "message-source", "move-draft", "open-attachment",
    "organizer-periodic", "organizer-tools", "outbox-edit", "outbox-retry", "people-directory", "directory-members", "series-remove", "series-split",
    "placement", "print-calendar", "print-conversation", "print-message", "proton-purge",
    "read-receipt", "recover-deleted", "recover-list", "refresh-organizer", "remove-account",
    "remove-item", "remove-rule", "remove-step", "remove-template", "reorder-rule",
    "report-phishing", "restore-backup", "resume-rule", "ribbon-delete", "rsvp", "rule",
    "rule-check", "rule-effect", "rule-link", "rule-preview", "rules-batch", "run",
    "run-rule-now", "run-step", "save-attachment", "save-step", "schedule-change", "selection",
    "send", "sender", "sender-identity", "server-rules", "server-rules-batch", "signature",
    "snooze", "sweep", "sweep-preview", "sweep-server", "sweep-tab", "sync", "template", "theme",
    "toggle-rule", "undo-mail", "undo-send-cancel", "undo-send-commit", "undo-server-rule",
    "unsubscribe", "update-rule-copy", "wake",
];

thread_local! {
    static LAST_PANIC: RefCell<Option<PanicSite>> = const { RefCell::new(None) };
    static JOB_PROVIDER: Cell<&'static str> = const { Cell::new(UNKNOWN) };
    static JOB_STAGE: Cell<&'static str> = const { Cell::new("init") };
}

/// `name` as it stands in `known`, or `otherwise`: a log never takes a name from elsewhere.
fn known_name(known: &[&'static str], name: &str, otherwise: &'static str) -> &'static str {
    known
        .iter()
        .copied()
        .find(|k| *k == name)
        .unwrap_or(otherwise)
}

/// Whether a folder is named as cargo names a crate (`parley-0.12.0`) or a
/// Git checkout (`kit-ab1b2c3d4e5f6071`) it unpacked.
fn is_unpacked_crate(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes
        .windows(2)
        .any(|w| w[0] == b'-' && w[1].is_ascii_digit())
        || name
            .rsplit_once('-')
            .is_some_and(|(_, hash)| hash.len() >= 7 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The place in the source a panic names, without the folders of the computer
/// it was built on: `src/...`, `<crate>/src/...`, or the last two names.
/// Anything that is not the path of a Rust source file is `unknown`.
pub(crate) fn sanitize_panic_file(raw: &str) -> String {
    source_path(raw).unwrap_or_else(|| UNKNOWN.to_owned())
}

/// The short path of the source file `raw` names, if it names one. A name
/// with anything unexpected in it is refused, not cleaned: what is left of
/// an address or a link could still tell whose it was.
fn source_path(raw: &str) -> Option<String> {
    if !raw.bytes().all(|b| b.is_ascii_graphic())
        || raw.contains("://")
        || raw.contains(['?', '=', '&'])
    {
        return None;
    }
    let path = raw.replace('\\', "/");
    let drive = matches!(path.as_bytes(), [letter, b':', b'/', ..] if letter.is_ascii_alphabetic());
    let absolute = drive || path.starts_with('/');
    let mut parts: Vec<&str> = path
        .split('/')
        .skip(usize::from(drive))
        .filter(|p| !matches!(*p, "" | "." | ".."))
        .collect();
    if absolute {
        // Whose home folder it is in is nobody's business.
        let home = parts
            .iter()
            .position(|p| p.eq_ignore_ascii_case("users") || p.eq_ignore_ascii_case("home"));
        if let Some(home) = home {
            parts.drain(..(home + 2).min(parts.len()));
        }
    }
    let after = |folder: [&str; 2]| parts.windows(2).position(|w| w == folder).map(|at| at + 2);
    let source = parts.iter().rposition(|p| *p == "src");
    let kept: Vec<&str> = if let Some(index) = after(["registry", "src"]) {
        // registry/src/<index>/<crate>/...
        parts.iter().skip(index + 1).copied().collect()
    } else if let Some(repo) = after(["git", "checkouts"]) {
        // git/checkouts/<repo>/<revision>/...
        let inside = source
            .filter(|at| *at > repo + 1)
            .unwrap_or_else(|| parts.len().saturating_sub(1).max(repo + 1));
        parts
            .get(repo)
            .into_iter()
            .chain(parts.iter().skip(inside))
            .copied()
            .collect()
    } else if !absolute && parts.len() > 1 && is_unpacked_crate(parts[0]) {
        parts
    } else {
        let from = source.unwrap_or_else(|| parts.len().saturating_sub(2));
        parts.split_off(from)
    };
    let (file, folders) = kept.split_last()?;
    let stem = file.strip_suffix(".rs")?;
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    if stem.is_empty()
        || !stem.bytes().all(plain)
        || !folders
            .iter()
            .all(|f| f.bytes().all(|b| plain(b) || b == b'.'))
    {
        return None;
    }
    // Too long: the outer folders go first, and the file keeps its whole name.
    let mut site = kept.join("/");
    while site.len() > MAX_SITE_BYTES {
        site = site.split_once('/')?.1.to_owned();
    }
    Some(site)
}

/// What kind of failure a panic is. Its text is read here and goes no further.
pub(crate) fn classify_panic_payload(info: &std::panic::PanicHookInfo<'_>) -> &'static str {
    let payload = info.payload();
    let text = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or_default();
    let says = |parts: &[&str]| parts.iter().any(|p| text.contains(p));
    if says(&["cannot access key", "cannot access index"]) {
        "json_index_mut"
    } else if says(&[
        "index out of bounds",
        "range end index",
        "range start index",
    ]) {
        "index_oob"
    } else if says(&["char boundary"]) {
        "utf8_boundary"
    } else if says(&["Option::unwrap()"]) {
        "unwrap_none"
    } else if says(&["Result::unwrap()"]) {
        "unwrap_err"
    } else if says(&["already borrowed", "already mutably borrowed"]) {
        "refcell_borrow"
    } else if says(&["divide by zero", "remainder with a divisor of zero"]) {
        "div_zero"
    } else if says(&["overflow"]) {
        "overflow"
    } else if says(&["copy_from_slice"]) {
        "copy_slice_len"
    } else if says(&["assertion"]) {
        "assert"
    } else {
        "other"
    }
}

/// Remembers where this thread panicked, for whoever catches it. Runs inside
/// the panic hook, so it neither logs nor panics itself.
pub(crate) fn record_panic_hook(info: &std::panic::PanicHookInfo<'_>) {
    let (file, line, col) = info.location().map_or_else(
        || (UNKNOWN.to_owned(), 0, 0),
        |at| (sanitize_panic_file(at.file()), at.line(), at.column()),
    );
    let site = PanicSite {
        file,
        line,
        col,
        kind: classify_panic_payload(info),
    };
    let _ = LAST_PANIC.try_with(|last| {
        if let Ok(mut last) = last.try_borrow_mut() {
            *last = Some(site);
        }
    });
}

pub(crate) fn clear_thread_panic() {
    LAST_PANIC.set(None);
}

/// The last panic of this thread, which is then forgotten.
pub(crate) fn take_thread_panic() -> PanicSite {
    LAST_PANIC.take().unwrap_or_else(|| PanicSite {
        file: UNKNOWN.to_owned(),
        line: 0,
        col: 0,
        kind: "other",
    })
}

/// A worker thread runs one job after another: nothing of the last one is
/// told of the next.
pub(crate) fn begin_job_diagnostics() {
    clear_thread_panic();
    JOB_PROVIDER.set(UNKNOWN);
    JOB_STAGE.set("init");
}

pub(crate) fn set_job_provider(provider: &str) {
    JOB_PROVIDER.set(known_name(PROVIDERS, provider, UNKNOWN));
}

pub(crate) fn set_job_stage(stage: &'static str) {
    JOB_STAGE.set(stage);
}

pub(crate) fn current_job_provider() -> &'static str {
    JOB_PROVIDER.get()
}

pub(crate) fn current_job_stage() -> &'static str {
    JOB_STAGE.get()
}

/// Logs the panic that ended the job `op` on this thread.
pub(crate) fn report_job_panic(op: &str) {
    let site = take_thread_panic();
    tracing::error!(
        event = "job.panic",
        op = known_name(JOBS, op, "other"),
        provider = current_job_provider(),
        stage = current_job_stage(),
        panic_site = %site.file,
        line = site.line,
        col = site.col,
        kind = site.kind,
        "Background job panicked"
    );
}

/// The last line the mail process writes when it panics.
pub(crate) fn provider_panic_frame(site: &PanicSite) -> serde_json::Value {
    serde_json::json!({
        "providerPanic": true,
        "site": site.file,
        "line": site.line,
        "col": site.col,
        "kind": site.kind,
    })
}

/// Logs what [`provider_panic_frame`] told.
pub(crate) fn report_provider_panic(frame: &serde_json::Value) {
    tracing::error!(
        event = "provider.panic",
        provider = current_job_provider(),
        stage = current_job_stage(),
        panic_site = %frame["site"].as_str().unwrap_or(UNKNOWN),
        line = frame["line"].as_u64().unwrap_or_default(),
        col = frame["col"].as_u64().unwrap_or_default(),
        kind = known_name(PANIC_KINDS, frame["kind"].as_str().unwrap_or_default(), "other"),
        "Mail provider process panicked"
    );
}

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
            // Whatever is not the name of a source file is not let through, nor made into one.
            ("", "unknown"),
            (".rs", "unknown"),
            ("foo.bar.rs", "unknown"),
            ("src/foo?a=1.rs", "unknown"),
            ("src/two words.rs", "unknown"),
            ("src/caf\u{e9}.rs", "unknown"),
            ("src/alice:7/foo.rs", "unknown"),
            ("alice@contoso.com", "unknown"),
            ("alice@contoso.rs", "unknown"),
            ("550e8400-e29b-41d4-a716-446655440000", "unknown"),
            ("https://evil.test/hidden/foo.rs", "unknown"),
            ("https://graph.microsoft.com/v1.0/me?token=hidden&user=alice@contoso.com", "unknown"),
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
        for (raw, site) in sites {
            assert_eq!(sanitize_panic_file(raw), site, "{raw}");
            assert_eq!(sanitize_panic_file(site), site, "{raw}, told again");
        }
        // Too long: the outer folders go, never the end of the file's name.
        let deep = sanitize_panic_file(&format!("src/{}/leaf.rs", "dir/".repeat(40)));
        assert!(deep.len() <= 120 && deep.ends_with("dir/leaf.rs"), "{deep}");
        assert_eq!(
            sanitize_panic_file(&format!("src/{}.rs", "a".repeat(130))),
            "unknown"
        );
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
            lines[sites.len()].contains("panic_site=\"unknown\""),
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
            "evil.test",
            "hidden",
        ] {
            assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
        }
    }

    #[test]
    fn which_account_an_event_is_about_never_reaches_the_log() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = RedactedFileSubscriber::for_profile(tmp.path()).unwrap();
        tracing::subscriber::with_default(sub, || {
            let account = "acct-secret-123";
            tracing::warn!(account, error = %"lost", "skipping a message that stopped the mail process");
            tracing::info!(
                event = "sync.failed",
                account_id = "acct-uuid-456",
                accounts = 2_usize,
                "Failed"
            );
        });
        let log = fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap();
        assert!(
            log.contains("error=\"lost\"") && log.contains("event=sync.failed"),
            "{log}"
        );
        assert!(log.contains("accounts=\"2\""), "{log}");
        for leaked in [
            "account=",
            "account_id=",
            "acct-secret-123",
            "acct-uuid-456",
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
