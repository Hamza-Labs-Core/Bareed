# P0-79 — Back Up Local Mail and Restore It Before Removing Accounts

- **GitHub Issue:** [#79](https://github.com/Hamza-Labs-Core/Bareed/issues/79)
- **Priority / Size:** P0 / L
- **Accounts Covered:** All connected mailboxes (and standalone local archive restore)

---

## 1. User Outcome

Before removing an account (or at any time from Settings → Accounts), users can export a **portable, encrypted, checksum-verified backup** of all local mail, drafts, rules, quick steps, contacts, calendars, tasks, categories, and signatures — and restore it later into Bareed on the same or another machine without losing data or accidentally re-sending Outbox messages.

---

## 2. Current State & Gaps

- Local storage is **RocksDB** (`<profile>/mail.rocks`) encrypted with Fernet keyed by a machine-bound secret (`src/vault.rs`: Windows DPAPI or macOS/Linux OS keyring). Raw `mail.rocks` copies are **not** portable across machines or OS resets.
- `Workspace` `"Remove account"` (`src/workspace.rs`) shows a confirmation dialog `["Cancel", "Remove"]` and runs `Store::remove_account` (`src/store.rs`), permanently deleting `account/<id>` and all 56 `ACCOUNT_FAMILIES` with **no** backup option.
- `docs/design/local-security.md` mandates:
  - Never export OAuth tokens, passwords, or vault keys in a backup.
  - Never silently reset, merge, or auto-send restored Outbox items.
  - Atomic write (`tempfile::NamedTempFile` + `sync_all` + persist) and explicit passphrase encryption (or explicit warning if exporting plaintext).

---

## 3. UX & Bilingual EN/AR RTL Design

- **Remove Account Dialog (`src/workspace.rs` + `src/ui/desktop.slint`):**
  - Upgrade buttons from `["Cancel", "Remove"]` to **`["Cancel", "Back up & remove", "Remove without backup"]`**.
  - **"Back up & remove"** opens a passphrase prompt (with confirmation + strength hint) + OS save-file picker (`rfd::AsyncFileDialog`, `.bareed-backup`), shows progress (`"Backing up {done} / {total} items…"`), verifies the backup archive checksum before calling `remove_account`, and aborts removal if backup fails or is cancelled.
- **Settings → Accounts / Data:**
  - Add **"Back up account…"** (`نسخ الحساب احتياطيًا…`) and **"Restore backup…"** (`استعادة نسخة احتياطية…`).
  - Restore flow: pick `.bareed-backup` file → enter passphrase → preview summary (account label, date, counts of messages/drafts/rules/contacts/events/tasks) → restore into a **Local Archive** (read/search/copy) or merge into a chosen account without duplicates.
  - Any Outbox items in the backup are restored into **Drafts** with a clear banner (`"Restored unsent message — not sent automatically"`).
- **Keyboard, Screen Reader & Arabic RTL:** Full keyboard flow, progress announcements, RTL layout, and 100% EN/AR `.po` coverage.

---

## 4. Technical Design & Affected Files

### Portable Encrypted Backup Format (`src/backup.rs`, new module)
- **Format (`bareed-backup-v1`):**
  - Header (JSON + magic bytes `BRDBKP01`): `version: 1`, `createdAt`, `kdf` (`argon2id` parameters + random 16-byte salt), `cipher: "xchacha20poly1305"` (or existing audited AEAD in `Cargo.toml` — check `deny.toml` / permissive licenses only!), `nonce`.
  - Encrypted payload: compressed stream (`lz4` or `flate2`) of manifest + logical JSON records from `Store` for the account:
    - Included: `record/<account>/{Mail, drafts, people, tasks, events, Rules, RuleVersions, QuickSteps}`, `categories`, `signature`, `alias`, `favorite-folders`, `junk-senders`, `pictures-blocked`, `calendars`, `folder-layout`.
    - **Explicitly excluded:** `account/<id>` credentials/OAuth tokens/passwords, `identity/*` secrets, transient sync cursors, and search indexes (rebuilt cleanly on restore).
  - Footer / Manifest: per-family item counts + SHA-256 checksum over the decrypted stream, verified by a post-write read-back pass before reporting success!
- **Atomic File IO:** Write to `NamedTempFile` in target directory -> `sync_all()` -> `persist()` -> reopen and verify header + decrypt + SHA-256 before returning `Ok`.

### Consistency & Account Removal Integration
- `src/jobs.rs`:
  - Add `"backup-account"` op: acquires `AccountSync::claim` on `""`, `"/calendar"`, `"/people"`, `"/tasks"` (so no concurrent sync mutates records mid-export), streams logical records into `src/backup.rs`, verifies archive, returns `BackupSummary`.
  - Add `"backup-and-remove-account"` op: runs verified backup first; **only** calls `s.remove_account(account)` if backup + verification succeeded.
  - Add `"inspect-backup"` & `"restore-backup"` ops: decrypts & validates manifest/checksum, imports records idempotently (deduplicating by `messageId` / record ID), converts any Outbox items to **Drafts** (`state = "draft"`, never queued in Outbox), and triggers offline search index rebuild.
- `src/main.rs`: Use `rfd::AsyncFileDialog` off the UI thread for save/open dialogs (matching existing file pickers in `src/main.rs`).
- `src/workspace.rs`, `src/ui/desktop.slint`, `assets/translations/ar/LC_MESSAGES/bareed-desktop.po`: Wire dialogs, progress, passphrase modal, and EN/AR strings.

---

## 5. Tracing & Redacted File-Logging Rules

Never log file paths, passphrases, addresses, subjects, or message contents:
- `tracing::info!(event = "backup.started", version = 1)`
- `tracing::info!(event = "backup.completed", item_count, byte_len, duration_ms, verified = true)`
- `tracing::info!(event = "backup.restore_completed", imported_count, skipped_duplicates, outbox_to_drafts_count, duration_ms)`
- `tracing::warn!(event = "backup.failed", error_code)`

---

## 6. TDD Test Plan & Acceptance Criteria

Write failing tests first in `src/backup.rs`, `src/jobs.rs`, and `src/workspace/view_tests/`:
1. **Round-trip fidelity:** Export account with mail + attachments, drafts, rules, quick steps, contacts, calendar events, tasks, categories, and signatures → `remove_account` → restore into a fresh `Store` with a **different** Fernet vault key → assert 100% logical equality and searchable index.
2. **Zero secrets leaked:** Scan raw backup file bytes and decrypted payload for OAuth tokens, refresh tokens, passwords, and vault keys; assert none exist.
3. **Outbox safety invariant:** Account with an unsent Outbox item restores it as a **Draft** with 0 provider send calls and 0 Outbox entries.
4. **Tamper & wrong-passphrase detection:** Flip 1 byte in archive or pass wrong passphrase → restore fails cleanly with clear error and leaves destination `Store` untouched.
5. **Abort removal on backup failure:** Simulate write error during `"backup-and-remove-account"` → assert account and all local mail remain intact.
6. **Idempotent restore:** Restoring the same archive twice creates 0 duplicate messages or rules.
7. **Keyboard, screen reader & Arabic RTL:** Verified via `i-slint-backend-testing` + `ScopedLang(Lang::Ar)`.
