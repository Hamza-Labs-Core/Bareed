//! Portable, encrypted, checksum-verified local mail backup and restore (`bareed-backup-v1`).
//!
//! Security & safety invariants (see `docs/design/local-security.md` and
//! `docs/stories/P0-79-backup-and-restore-local-mail.md`):
//! - Never exports OAuth tokens, passwords, vault keys, certificates, or transient sync cursors.
//! - Encrypts the compressed logical payload with a key derived from the user's passphrase via
//!   PBKDF2-HMAC-SHA256 + random 16-byte salt + authenticated Fernet (AES-128-CBC + HMAC-SHA256).
//! - Atomically writes via `tempfile::NamedTempFile` in the target directory + `sync_all()` +
//!   `persist()`, then reopens and verifies header, decryption, decompression, and SHA-256 digest
//!   before reporting success.
//! - On restore, converts any Outbox / scheduled / submitting items into safe Drafts
//!   (`state = "draft"`, `restoredFromOutbox = true`) so restored backups can NEVER auto-send mail.
//! - Redacted tracing: never logs file paths, passphrases, email addresses, subjects, or bodies.

use crate::store::Store;
use crate::Result;
use base64::Engine;
use chrono::Utc;
use fernet::Fernet;
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Instant;
use subtle::ConstantTimeEq;
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

/// Magic bytes prefixing every `bareed-backup-v1` archive.
pub const MAGIC: &[u8; 8] = b"BRDBKP01";
pub const FORMAT_VERSION: u32 = 1;
pub const KDF_NAME: &str = "pbkdf2-hmac-sha256";
pub const CIPHER_NAME: &str = "fernet-aes128-cbc-hmac-sha256";
pub const DEFAULT_ITERATIONS: u32 = 100_000;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_DECOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ITERATIONS: u32 = 2_000_000;

/// Unencrypted outer header of a `bareed-backup-v1` file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupHeader {
    pub version: u32,
    pub created_at: String,
    pub kdf: String,
    pub iterations: u32,
    pub salt_b64: String,
    pub cipher: String,
    pub payload_sha256: String,
}

/// Strict allowlist of non-secret account metadata exported in a backup.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupAccountMeta {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub provider: String,
    #[serde(default)]
    pub folders: Value,
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// Per-family item counts stored in the encrypted manifest and returned in summaries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupCounts {
    pub mail: usize,
    pub drafts: usize,
    pub people: usize,
    pub tasks: usize,
    pub calendar: usize,
    pub rules: usize,
    pub rule_versions: usize,
    pub quick_steps: usize,
}

impl BackupCounts {
    pub fn total(&self) -> usize {
        self.mail
            + self.drafts
            + self.people
            + self.tasks
            + self.calendar
            + self.rules
            + self.rule_versions
            + self.quick_steps
    }
}

/// Full logical backup payload (serialized to JSON, gzipped, then encrypted).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupPayload {
    pub version: u32,
    pub created_at: String,
    pub account: BackupAccountMeta,
    pub counts: BackupCounts,
    #[serde(default)]
    pub mail: Vec<Value>,
    #[serde(default)]
    pub drafts: Vec<Value>,
    #[serde(default)]
    pub people: Vec<Value>,
    #[serde(default)]
    pub tasks: Vec<Value>,
    #[serde(default)]
    pub calendar: Vec<Value>,
    #[serde(default)]
    pub rules: Vec<Value>,
    #[serde(default)]
    pub rule_versions: Vec<Value>,
    #[serde(default)]
    pub quick_steps: Vec<Value>,
    #[serde(default)]
    pub categories: Option<Value>,
    #[serde(default)]
    pub signature: Option<Value>,
    #[serde(default)]
    pub favorite_folders: Option<Value>,
    #[serde(default)]
    pub junk_senders: Option<Value>,
    #[serde(default)]
    pub pictures_blocked: Option<Value>,
    #[serde(default)]
    pub calendars_list: Option<Value>,
    #[serde(default)]
    pub calendars_hidden: Option<Value>,
    #[serde(default)]
    pub folder_layout: Option<Value>,
}

/// Summary returned by `export_account_to_path` and `inspect_backup`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupSummary {
    pub version: u32,
    pub created_at: String,
    pub account_email: String,
    pub account_provider: String,
    pub counts: BackupCounts,
    pub payload_sha256: String,
    pub byte_len: u64,
    pub verified: bool,
}

/// Summary returned by `restore_backup`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreSummary {
    pub target_account: String,
    pub imported_count: usize,
    pub skipped_duplicates: usize,
    pub outbox_to_drafts_count: usize,
    pub counts: BackupCounts,
}

/// RFC 2898 PBKDF2-HMAC-SHA256 deriving a 32-byte key (single block `dkLen = 32`).
fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> Zeroizing<[u8; 32]> {
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(password).expect("HMAC accepts keys of any length");
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u: [u8; 32] = mac.finalize().into_bytes().into();
    let mut out = Zeroizing::new(u);
    for _ in 1..iterations {
        let mut step =
            <HmacSha256 as Mac>::new_from_slice(password).expect("HMAC accepts keys of any length");
        step.update(&u);
        u = step.finalize().into_bytes().into();
        for (dst, src) in out.iter_mut().zip(u.iter()) {
            *dst ^= *src;
        }
    }
    out
}

fn fernet_from_passphrase(passphrase: &str, salt: &[u8], iterations: u32) -> Result<Fernet> {
    let derived = pbkdf2_hmac_sha256(passphrase.as_bytes(), salt, iterations);
    let key_b64 = Zeroizing::new(base64::engine::general_purpose::URL_SAFE.encode(&*derived));
    Fernet::new(&key_b64).ok_or_else(|| "Could not initialize backup cipher".into())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Sanitizes a restored draft so an Outbox / scheduled / submitting message can
/// NEVER auto-send after restore. Returns `true` if the draft was converted from
/// an unsent/outbox/scheduled state into a plain draft.
pub(crate) fn sanitize_restored_draft(draft: &mut Value) -> bool {
    let Some(obj) = draft.as_object_mut() else {
        return false;
    };
    let was_unsent = obj.get("outbox").and_then(Value::as_bool) == Some(true)
        || obj.get("sendAt").is_some_and(Value::is_number)
        || obj.get("retryAt").is_some_and(Value::is_number)
        || obj.get("undoSend").and_then(Value::as_bool) == Some(true)
        || obj.get("ruleSend").and_then(Value::as_bool) == Some(true)
        || obj.get("delivery").is_some_and(Value::is_string)
        || obj.get("serverSchedule").is_some_and(|v| !v.is_null())
        || obj.get("state").and_then(Value::as_str) == Some("outbox");
    for key in [
        "outbox",
        "sendAt",
        "retryAt",
        "delivery",
        "deliveryNote",
        "serverSchedule",
        "ruleSend",
        "undoSend",
        "submitting",
        "queuedAt",
        "sendError",
        "retryAfter",
    ] {
        obj.remove(key);
    }
    if was_unsent {
        obj.insert("state".into(), Value::String("draft".into()));
        obj.insert("restoredFromOutbox".into(), Value::Bool(true));
    }
    was_unsent
}

/// Export `account` from `store` into an encrypted, checksum-verified `bareed-backup-v1`
/// archive at `path`. Atomically writes and reads back the archive to verify integrity
/// before returning `Ok`.
pub fn export_account_to_path(
    store: &Store,
    account: &str,
    path: &Path,
    passphrase: &str,
) -> Result<BackupSummary> {
    export_account_with_iterations(store, account, path, passphrase, DEFAULT_ITERATIONS)
}

pub(crate) fn export_account_with_iterations(
    store: &Store,
    account: &str,
    path: &Path,
    passphrase: &str,
    iterations: u32,
) -> Result<BackupSummary> {
    let started = Instant::now();
    if passphrase.is_empty() {
        tracing::warn!(event = "backup.failed", error_code = "empty_passphrase");
        return Err(crate::i18n::tr("Enter a passphrase to encrypt the backup.").into());
    }
    let iterations = iterations.clamp(1, MAX_ITERATIONS);
    tracing::info!(event = "backup.started", version = FORMAT_VERSION);

    let payload = match store.export_account_backup(account) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(event = "backup.failed", error_code = "export_store");
            return Err(e);
        }
    };

    let json_bytes = Zeroizing::new(serde_json::to_vec(&payload)?);
    let payload_sha256 = sha256_hex(&json_bytes);

    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&json_bytes)?;
    let compressed = Zeroizing::new(gz.finish()?);

    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|_| "Could not generate backup salt")?;
    let cipher = fernet_from_passphrase(passphrase, &salt, iterations)?;
    let token = cipher.encrypt(&compressed);

    let header = BackupHeader {
        version: FORMAT_VERSION,
        created_at: payload.created_at.clone(),
        kdf: KDF_NAME.to_owned(),
        iterations,
        salt_b64: base64::engine::general_purpose::STANDARD.encode(salt),
        cipher: CIPHER_NAME.to_owned(),
        payload_sha256: payload_sha256.clone(),
    };
    let header_bytes = serde_json::to_vec(&header)?;
    let header_len: u32 = header_bytes
        .len()
        .try_into()
        .map_err(|_| "Backup header too large")?;

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut tmp = match NamedTempFile::new_in(parent) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(event = "backup.failed", error_code = "atomic_create");
            return Err(e.into());
        }
    };
    if let Err(e) = (|| -> std::io::Result<()> {
        tmp.write_all(MAGIC)?;
        tmp.write_all(&header_len.to_be_bytes())?;
        tmp.write_all(&header_bytes)?;
        tmp.write_all(token.as_bytes())?;
        tmp.as_file().sync_all()?;
        Ok(())
    })() {
        tracing::warn!(event = "backup.failed", error_code = "atomic_write");
        return Err(e.into());
    }
    if let Err(e) = tmp.persist(path) {
        tracing::warn!(event = "backup.failed", error_code = "atomic_persist");
        return Err(e.error.into());
    }

    // Post-write read-back verification before reporting success.
    let verified = match inspect_backup(path, passphrase) {
        Ok(v) if v.payload_sha256 == payload_sha256 && v.counts == payload.counts => v,
        Ok(_) => {
            let _ = std::fs::remove_file(path);
            tracing::warn!(event = "backup.failed", error_code = "verify_mismatch");
            return Err(crate::i18n::tr(
                "Backup verification failed. The backup file was removed.",
            )
            .into());
        }
        Err(e) => {
            let _ = std::fs::remove_file(path);
            tracing::warn!(event = "backup.failed", error_code = "verify_readback");
            return Err(e);
        }
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    tracing::info!(
        event = "backup.completed",
        item_count = verified.counts.total(),
        byte_len = verified.byte_len,
        duration_ms,
        verified = true
    );
    Ok(verified)
}

fn read_and_decrypt(path: &Path, passphrase: &str) -> Result<(BackupHeader, BackupPayload, u64)> {
    if passphrase.is_empty() {
        return Err(crate::i18n::tr("Enter the backup passphrase.").into());
    }
    let raw = std::fs::read(path)?;
    let byte_len = raw.len() as u64;
    if raw.len() < MAGIC.len() + 4 || &raw[..MAGIC.len()] != MAGIC {
        return Err(crate::i18n::tr("This file is not a valid Bareed backup.").into());
    }
    let header_len = u32::from_be_bytes(raw[MAGIC.len()..MAGIC.len() + 4].try_into()?) as usize;
    if header_len == 0 || header_len > MAX_HEADER_BYTES || MAGIC.len() + 4 + header_len >= raw.len()
    {
        return Err(crate::i18n::tr("This backup file is damaged.").into());
    }
    let header_slice = &raw[MAGIC.len() + 4..MAGIC.len() + 4 + header_len];
    let header: BackupHeader = serde_json::from_slice(header_slice)
        .map_err(|_| crate::i18n::tr("This backup file is damaged."))?;
    if header.version != FORMAT_VERSION
        || header.kdf != KDF_NAME
        || header.cipher != CIPHER_NAME
        || header.iterations == 0
        || header.iterations > MAX_ITERATIONS
    {
        return Err(crate::i18n::tr("Unsupported backup version or format.").into());
    }
    let salt = base64::engine::general_purpose::STANDARD
        .decode(&header.salt_b64)
        .map_err(|_| crate::i18n::tr("This backup file is damaged."))?;
    if salt.len() < 8 {
        return Err(crate::i18n::tr("This backup file is damaged.").into());
    }
    let token_bytes = &raw[MAGIC.len() + 4 + header_len..];
    let token_str = std::str::from_utf8(token_bytes)
        .map_err(|_| crate::i18n::tr("This backup file is damaged."))?;

    let cipher = fernet_from_passphrase(passphrase, &salt, header.iterations)?;
    let compressed = Zeroizing::new(
        cipher
            .decrypt(token_str)
            .map_err(|_| crate::i18n::tr("Wrong passphrase or damaged backup file."))?,
    );

    let mut decoder = GzDecoder::new(compressed.as_slice()).take(MAX_DECOMPRESSED_BYTES + 1);
    let mut json_bytes = Zeroizing::new(Vec::new());
    decoder
        .read_to_end(&mut json_bytes)
        .map_err(|_| crate::i18n::tr("This backup file is damaged."))?;
    if json_bytes.len() as u64 > MAX_DECOMPRESSED_BYTES {
        return Err(crate::i18n::tr("Backup file exceeds maximum supported size.").into());
    }

    let actual_sha = sha256_hex(&json_bytes);
    if actual_sha
        .as_bytes()
        .ct_eq(header.payload_sha256.as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(crate::i18n::tr("Backup checksum mismatch. The file may be damaged.").into());
    }

    let payload: BackupPayload = serde_json::from_slice(&json_bytes)
        .map_err(|_| crate::i18n::tr("This backup file is damaged."))?;
    if payload.version != FORMAT_VERSION {
        return Err(crate::i18n::tr("Unsupported backup version or format.").into());
    }
    Ok((header, payload, byte_len))
}

/// Decrypts and verifies a `bareed-backup-v1` archive without modifying any `Store`.
pub fn inspect_backup(path: &Path, passphrase: &str) -> Result<BackupSummary> {
    let (header, payload, byte_len) = read_and_decrypt(path, passphrase)?;
    Ok(BackupSummary {
        version: header.version,
        created_at: header.created_at,
        account_email: payload.account.email,
        account_provider: payload.account.provider,
        counts: payload.counts,
        payload_sha256: header.payload_sha256,
        byte_len,
        verified: true,
    })
}

/// Restores a verified `bareed-backup-v1` archive into `store`.
/// - If `target_account` is `Some(id)` and exists, merges records idempotently into that account.
/// - If `target_account` is `None`, creates or reuses a Local Archive account (never auto-syncs).
/// - All Outbox / scheduled / submitting items are converted to safe Drafts.
pub fn restore_backup(
    store: &Store,
    path: &Path,
    passphrase: &str,
    target_account: Option<&str>,
) -> Result<RestoreSummary> {
    let started = Instant::now();
    let (_header, payload, _byte_len) = match read_and_decrypt(path, passphrase) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(event = "backup.failed", error_code = "restore_decrypt");
            return Err(e);
        }
    };
    let summary = store.restore_account_backup(target_account, &payload)?;
    let duration_ms = started.elapsed().as_millis() as u64;
    tracing::info!(
        event = "backup.restore_completed",
        imported_count = summary.imported_count,
        skipped_duplicates = summary.skipped_duplicates,
        outbox_to_drafts_count = summary.outbox_to_drafts_count,
        duration_ms
    );
    Ok(summary)
}

/// Builds a sanitized default filename for an account backup (e.g. `alice-example-com-backup.bareed-backup`).
pub fn default_backup_filename(email: &str) -> String {
    let safe: String = email
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = safe.trim_matches('-');
    let stem = if trimmed.is_empty() {
        "mailbox"
    } else {
        trimmed
    };
    let date = Utc::now().format("%Y%m%d");
    format!("{stem}-{date}.bareed-backup")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn seed_rich_account(store: &Store) -> String {
        let account = store
            .connect_account(json!({
                "email": "alice@example.com",
                "displayName": "Alice Example",
                "provider": "imap",
                "accessToken": "SECRET_OAUTH_ACCESS_TOKEN_XYZ",
                "refreshToken": "SECRET_OAUTH_REFRESH_TOKEN_ABC",
                "password": "SUPER_SECRET_PASSWORD_999",
                "clientSecret": "SECRET_CLIENT_KEY_777",
                "aliases": ["alice.work@example.com"],
                "folders": [
                    {"id": "Inbox", "name": "Inbox", "kind": "inbox"},
                    {"id": "Sent", "name": "Sent", "kind": "sent"},
                    {"id": "Drafts", "name": "Drafts", "kind": "drafts"},
                    {"id": "Archive", "name": "Archive", "kind": "archive"},
                    {"id": "Trash", "name": "Trash", "kind": "trash"}
                ]
            }))
            .expect("connect account");

        store
            .import_backup_test_mail(
                &account,
                json!({
                    "id": "m-backup-1",
                    "messageId": "<msg-1@example.com>",
                    "folder": "Inbox",
                    "subject": "Quarterly budget plan",
                    "isRead": false,
                    "flagged": true,
                    "categories": ["Finance"],
                    "from": {"emailAddress": {"name": "Bob", "address": "bob@example.com"}},
                    "body": {"content": "Please review the attached quarterly spreadsheet."},
                    "attachments": [{"name": "budget.xlsx", "size": 2048, "contentType": "application/octet-stream"}],
                    "receivedDateTime": "2026-05-01T10:00:00Z"
                }),
            )
            .expect("write mail");

        store
            .save_item(
                &account,
                "drafts",
                json!({
                    "subject": "Draft reply",
                    "to": ["bob@example.com"],
                    "body": "Working on it."
                }),
            )
            .expect("save draft");

        store
            .save_item(
                &account,
                "Rules",
                json!({
                    "name": "Flag Finance",
                    "mode": "all",
                    "enabled": true,
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "budget"}],
                    "actions": [{"type": "flag"}],
                    "exceptions": []
                }),
            )
            .expect("save rule");

        store
            .save_item(
                &account,
                "QuickSteps",
                json!({
                    "name": "Archive & Read",
                    "actions": [{"type": "markRead"}, {"type": "archive"}]
                }),
            )
            .expect("save quick step");

        store
            .save_item(
                &account,
                "people",
                json!({
                    "displayName": "Bob Finance",
                    "emailAddresses": [{"address": "bob@example.com"}]
                }),
            )
            .expect("save contact");

        store
            .save_item(
                &account,
                "calendar",
                json!({
                    "subject": "Budget review",
                    "start": {"dateTime": "2026-05-02T14:00:00Z"},
                    "end": {"dateTime": "2026-05-02T15:00:00Z"}
                }),
            )
            .expect("save event");

        store
            .save_item(
                &account,
                "tasks",
                json!({
                    "title": "Finalize budget slides",
                    "status": "notStarted"
                }),
            )
            .expect("save task");

        store
            .save_favorite_folders(&account, &["Inbox".to_owned(), "Archive".to_owned()])
            .expect("save favorites");

        account
    }

    #[test]
    fn round_trip_across_different_vault_keys() {
        let dir1 = tempdir().unwrap();
        let store1 = Store::open(dir1.path()).unwrap();
        let account = seed_rich_account(&store1);

        let backup_dir = tempdir().unwrap();
        let backup_path = backup_dir.path().join("alice.bareed-backup");
        let summary = export_account_with_iterations(
            &store1,
            &account,
            &backup_path,
            "correct horse battery staple",
            1_000,
        )
        .expect("export backup");
        assert!(summary.verified);
        assert_eq!(summary.counts.mail, 1);
        assert_eq!(summary.counts.drafts, 1);
        assert_eq!(summary.counts.rules, 1);
        assert_eq!(summary.counts.quick_steps, 1);
        assert_eq!(summary.counts.people, 1);
        assert_eq!(summary.counts.calendar, 1);
        assert_eq!(summary.counts.tasks, 1);

        // Remove account from store1.
        store1.remove_account(&account).unwrap();
        assert!(store1.try_config(&account).unwrap().is_none());

        // Restore into a completely fresh Store (different directory & different Fernet vault key).
        let dir2 = tempdir().unwrap();
        let store2 = Store::open(dir2.path()).unwrap();
        let restored = restore_backup(&store2, &backup_path, "correct horse battery staple", None)
            .expect("restore backup");
        assert_eq!(restored.counts.mail, 1);
        assert_eq!(restored.counts.drafts, 1);
        assert_eq!(restored.counts.rules, 1);
        assert_eq!(restored.counts.quick_steps, 1);
        assert_eq!(restored.counts.people, 1);
        assert_eq!(restored.counts.calendar, 1);
        assert_eq!(restored.counts.tasks, 1);
        assert_eq!(restored.outbox_to_drafts_count, 0);
        assert_eq!(restored.skipped_duplicates, 0);

        // Verify restored mail is readable AND searchable.
        let dest = &restored.target_account;
        let restored_export = store2.export_account_backup(dest).unwrap();
        assert_eq!(restored_export.mail.len(), 1);
        assert_eq!(restored_export.mail[0]["subject"], "Quarterly budget plan");
        assert_eq!(
            restored_export.mail[0]["attachments"][0]["name"],
            "budget.xlsx"
        );
        assert_eq!(restored_export.rules[0]["name"], "Flag Finance");
        assert_eq!(restored_export.quick_steps[0]["name"], "Archive & Read");
        assert_eq!(restored_export.people[0]["displayName"], "Bob Finance");
        assert_eq!(restored_export.calendar[0]["subject"], "Budget review");
        assert_eq!(restored_export.tasks[0]["title"], "Finalize budget slides");

        let found = store2
            .search_mail(
                dest,
                &crate::store::Scope::All,
                &crate::search::parse("quarterly").unwrap(),
                0,
                &|| false,
            )
            .expect("search restored mail");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Quarterly budget plan");
    }

    #[test]
    fn zero_secrets_leaked_in_backup() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let account = seed_rich_account(&store);

        let backup_dir = tempdir().unwrap();
        let backup_path = backup_dir.path().join("secrets-check.bareed-backup");
        export_account_with_iterations(&store, &account, &backup_path, "pass1234!", 1_000)
            .expect("export backup");

        let raw_bytes = std::fs::read(&backup_path).unwrap();
        let raw_lossy = String::from_utf8_lossy(&raw_bytes);
        let (_hdr, payload, _len) = read_and_decrypt(&backup_path, "pass1234!").unwrap();
        let payload_json = serde_json::to_string(&payload).unwrap();

        for secret in [
            "SECRET_OAUTH_ACCESS_TOKEN_XYZ",
            "SECRET_OAUTH_REFRESH_TOKEN_ABC",
            "SUPER_SECRET_PASSWORD_999",
            "SECRET_CLIENT_KEY_777",
        ] {
            assert!(
                !raw_lossy.contains(secret),
                "raw backup bytes must not contain {secret}"
            );
            assert!(
                !payload_json.contains(secret),
                "decrypted backup payload must not contain {secret}"
            );
        }
    }

    #[test]
    fn outbox_items_restore_as_drafts_never_sent() {
        let dir1 = tempdir().unwrap();
        let store1 = Store::open(dir1.path()).unwrap();
        let account = seed_rich_account(&store1);

        // Save an unsent Outbox item and a scheduled item.
        store1
            .save_item(
                &account,
                "drafts",
                json!({
                    "subject": "Queued Outbox Message",
                    "to": ["bob@example.com"],
                    "body": "Do not auto-send on restore!",
                    "outbox": true
                }),
            )
            .expect("save outbox item");
        store1
            .save_item(
                &account,
                "drafts",
                json!({
                    "subject": "Scheduled Message",
                    "to": ["bob@example.com"],
                    "body": "Do not auto-send scheduled either!",
                    "sendAt": Utc::now().timestamp() + 3600
                }),
            )
            .expect("save scheduled item");

        let backup_dir = tempdir().unwrap();
        let backup_path = backup_dir.path().join("outbox.bareed-backup");
        export_account_with_iterations(&store1, &account, &backup_path, "safe-pass", 1_000)
            .expect("export backup");

        let dir2 = tempdir().unwrap();
        let store2 = Store::open(dir2.path()).unwrap();
        let restored = restore_backup(&store2, &backup_path, "safe-pass", None).unwrap();

        assert_eq!(restored.outbox_to_drafts_count, 2);
        assert_eq!(
            store2.unsent_count(&restored.target_account),
            0,
            "restored account must have 0 Outbox items"
        );
        let exported = store2
            .export_account_backup(&restored.target_account)
            .unwrap();
        let outbox_draft = exported
            .drafts
            .iter()
            .find(|d| d["subject"] == "Queued Outbox Message")
            .expect("outbox draft present");
        assert_eq!(outbox_draft["state"], "draft");
        assert_eq!(outbox_draft["restoredFromOutbox"], true);
        assert!(outbox_draft.get("outbox").is_none());
        assert!(outbox_draft.get("sendAt").is_none());
    }

    #[test]
    fn tamper_and_wrong_passphrase_rejected_cleanly() {
        let dir1 = tempdir().unwrap();
        let store1 = Store::open(dir1.path()).unwrap();
        let account = seed_rich_account(&store1);

        let backup_dir = tempdir().unwrap();
        let backup_path = backup_dir.path().join("tamper.bareed-backup");
        export_account_with_iterations(&store1, &account, &backup_path, "right-pass", 1_000)
            .expect("export backup");

        let dir2 = tempdir().unwrap();
        let store2 = Store::open(dir2.path()).unwrap();
        let accounts_before = store2.accounts().unwrap().len();

        // Wrong passphrase must fail cleanly without mutating store2.
        assert!(restore_backup(&store2, &backup_path, "wrong-pass", None).is_err());
        assert_eq!(store2.accounts().unwrap().len(), accounts_before);

        // Flip 1 byte near the end of the file (inside ciphertext/HMAC).
        let mut bytes = std::fs::read(&backup_path).unwrap();
        let last = bytes.len() - 5;
        bytes[last] ^= 0x01;
        let tampered_path = backup_dir.path().join("tampered.bareed-backup");
        std::fs::write(&tampered_path, bytes).unwrap();

        assert!(restore_backup(&store2, &tampered_path, "right-pass", None).is_err());
        assert_eq!(store2.accounts().unwrap().len(), accounts_before);
    }

    #[test]
    fn idempotent_double_restore_creates_zero_duplicates() {
        let dir1 = tempdir().unwrap();
        let store1 = Store::open(dir1.path()).unwrap();
        let account = seed_rich_account(&store1);

        let backup_dir = tempdir().unwrap();
        let backup_path = backup_dir.path().join("idempotent.bareed-backup");
        export_account_with_iterations(&store1, &account, &backup_path, "idempotent-pass", 1_000)
            .expect("export backup");

        let dir2 = tempdir().unwrap();
        let store2 = Store::open(dir2.path()).unwrap();
        let first = restore_backup(&store2, &backup_path, "idempotent-pass", None).unwrap();
        assert!(first.imported_count >= 7);
        assert_eq!(first.skipped_duplicates, 0);

        let second = restore_backup(
            &store2,
            &backup_path,
            "idempotent-pass",
            Some(&first.target_account),
        )
        .unwrap();
        assert_eq!(second.imported_count, 0);
        assert_eq!(second.skipped_duplicates, first.imported_count);

        let exported = store2.export_account_backup(&first.target_account).unwrap();
        assert_eq!(exported.mail.len(), 1);
        assert_eq!(exported.rules.len(), 1);
    }

    #[test]
    fn backup_and_remove_aborts_removal_on_backup_failure() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let account = seed_rich_account(&store);

        // Point backup path into a non-existent directory so atomic create fails.
        let bad_path = dir.path().join("no-such-subdir").join("out.bareed-backup");
        let res = crate::jobs::execute(
            &store,
            &account,
            json!({
                "op": "backup-and-remove-account",
                "account": account,
                "outbox": 0,
                "body": {
                    "path": bad_path.to_string_lossy(),
                    "passphrase": "valid-passphrase"
                }
            }),
        );
        assert!(res.is_err(), "expected backup failure to abort removal");
        assert!(
            store.try_config(&account).unwrap().is_some(),
            "account must remain intact when backup fails"
        );
        let still_there = store.export_account_backup(&account).unwrap();
        assert_eq!(still_there.mail.len(), 1);
    }

    #[test]
    fn backup_and_remove_succeeds_and_removes_account() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let account = seed_rich_account(&store);

        let backup_dir = tempdir().unwrap();
        let backup_path = backup_dir.path().join("before-remove.bareed-backup");
        let res = crate::jobs::execute(
            &store,
            &account,
            json!({
                "op": "backup-and-remove-account",
                "account": account,
                "outbox": 0,
                "body": {
                    "path": backup_path.to_string_lossy(),
                    "passphrase": "valid-passphrase"
                }
            }),
        )
        .expect("backup-and-remove-account should succeed");
        assert_eq!(res["backup"]["verified"], true);
        assert!(
            store.try_config(&account).unwrap().is_none(),
            "account must be removed after verified backup"
        );
        let inspected = inspect_backup(&backup_path, "valid-passphrase").unwrap();
        assert_eq!(inspected.counts.mail, 1);
    }
}
