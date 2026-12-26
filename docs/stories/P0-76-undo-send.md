# P0-76 — Undo Send (Configurable 0–10s Cancel Window)

- **GitHub Issue:** [#76](https://github.com/Hamza-Labs-Core/Bareed/issues/76)
- **Priority / Size:** P0 / M
- **Accounts Covered:** All connected mailboxes (Microsoft 365, Google/Gmail, IMAP/SMTP, Proton Bridge)

---

## 1. User Outcome

When a user clicks **Send** (or presses `Ctrl+Enter` / `Alt+S`), Bareed holds the message locally for a configurable grace period (default **5 seconds**, configurable **0 / 5 / 10 seconds** in Settings) and shows a non-blocking **Sending… Undo** banner with a live countdown. Clicking **Undo** (or pressing the shortcut) cancels submission before any bytes touch the provider, reopens the draft in compose with all recipients, body, and attachments intact, and guarantees zero submissions. Expiry, restart, or reconnect together produce **at most one** submission.

---

## 2. Current State & Gaps

- `Workspace::submit("Send", ui)` (`src/workspace.rs`) immediately emits `{"op": "send", ...}`.
- `src/jobs.rs` `op == "send"` immediately opens `Transport::open(...)` unless `local_schedule` is set (`draft["sendAt"]`).
- `src/timed.rs` (`Clock::mail_due`) already delivers due `"outbox"` timers, and `src/jobs.rs` already has `"outbox-edit"` and `"outbox-retry"` with `claim_outbox` + `draft["revision"]` CAS checks.
- `src/ui/desktop.slint` has `show-undo` (8s timer, `Mail` mode only, wired to `undo-mail` for archive/delete/move). It does not cancel sends or work across non-Mail modes.

---

## 3. UX & Bilingual EN/AR RTL Design

- **Settings (`src/ui/desktop.slint`):** Add **"Undo send delay"** (`تأخير التراجع عن الإرسال`) selector under Mail / Composing with choices: `Off (0s)`, `5 seconds` *(default)*, `10 seconds`.
- **Countdown Banner:** Non-blocking floating/bottom bar visible across **all** modes (Mail, Calendar, People, Tasks, Settings):
  - EN: `"Sending in {n}s…"` + **`Undo`** button + **`Send now`** button.
  - AR (RTL): `"جارٍ الإرسال خلال {n} ث…"` + **`تراجع`** + **`إرسال الآن`**.
  - Respects `Dir.rtl`, light/dark theme tokens, and ≥ 4.5:1 text contrast.
- **Keyboard & Screen Reader:**
  - Banner uses accessible status announcement on appear (`"Sending message. Press Undo within {n} seconds to cancel."`).
  - `Undo` and `Send now` buttons are keyboard focusable with clear `accessible-label`.
- **App Close / Shutdown During Countdown:**
  - Integrate with `Workspace::confirm_exit_with_outbox` / shutdown prompt (`Maktab-Kit` v0.9.44): if an undo-send item is still counting down, ask the user before closing (**Send now**, **Keep editing / Cancel send**, or **Wait**) — never silently drop or double-send.

---

## 4. Technical Design & Affected Files

### Storage & Settings
- `src/store.rs`:
  - Add `undo_send_delay_secs(&self) -> Result<u8>` (default `5`, clamped `0..=10`) and `set_undo_send_delay_secs(&self, secs: u8)` under `key(&["settings", "undo-send-delay"])`.
  - Reuse Outbox record storage with an explicit `undoSendUntil: <unix_ms>` field and `revision` CAS guard so an uncommitted undo-send item is persisted safely in RocksDB before the countdown starts.
- `src/main.rs`:
  - Load `undo_send_delay_secs` on startup and persist changes via the existing preference FIFO (`theme_tx` -> `settings_store`).

### Submission & Cancellation State Machine
- `src/jobs.rs` & `src/timed.rs`:
  - When `op == "send"` and `delay_secs > 0` (and not a future `sendAt` schedule):
    1. Validate recipients & attachments as today (`crate::provider::mime::recipients`, `crate::compose::finish`).
    2. Persist draft in Outbox with `undoSendUntil = now + delay_secs * 1000`, `sendAt = undoSendUntil`, `state = "undo-pending"`, and a fresh `revision`.
    3. Return `{"undoSend": true, "id": ..., "account": ..., "revision": ..., "untilMs": ...}` without opening `Transport`.
  - New op `"undo-send-cancel"`:
    - Claims outbox via `claim_outbox(s, account)` and checks `revision` CAS.
    - If still `"undo-pending"` (not yet handed to `Transport`), removes from Outbox, restores as editable draft in `"drafts"`, and returns the restored draft payload so UI reopens compose.
    - If already handed to `Transport` (race at 0ms), returns `{"cancelled": false, "reason": "already-sending"}` and UI announces that the message was already sent.
  - New op `"undo-send-now"`:
    - Clears delay and hands immediately to `Transport::open` under the same `claim_outbox` + `revision` CAS lock.
  - `Clock::mail_due` (`src/timed.rs`):
    - Picks up expired `"undo-pending"` items on timer tick OR on app restart if the timer elapsed while offline/closed — guaranteeing **at most one** submission via the existing `sent` / `revision` CAS lock.

### UI & i18n
- `src/ui/desktop.slint`: Add `undo-send-visible`, `undo-send-remaining`, `undo-send-id`, `undo-send-account`, `undo-send-revision` properties, 1s countdown `Timer`, global banner, and Settings control.
- `src/workspace.rs`: Wire `"UndoSend"`, `"SendNow"`, `"SetUndoSendDelay"`, and reopen compose on successful cancel.
- `assets/translations/ar/LC_MESSAGES/bareed-desktop.po`: Add all new EN→AR strings and verify with `src/i18n_tests.rs`.

---

## 5. Tracing & Redacted File-Logging Rules

Per `docs/design/local-security.md`, log **only** opaque IDs, enums, counts, and durations — **never** addresses, subjects, bodies, or tokens:
- `tracing::info!(event = "undo_send.queued", delay_secs, revision, account_kind)`
- `tracing::info!(event = "undo_send.cancelled", remaining_ms, revision, outcome = "restored" | "already_sending")`
- `tracing::info!(event = "undo_send.dispatched", trigger = "timer" | "send_now" | "restart_due", revision)`

---

## 6. TDD Test Plan & Acceptance Criteria

Write failing tests first in `src/jobs.rs`, `src/workspace/view_tests/outbox.rs`, and `src/i18n_tests.rs`:
1. **Cancel during countdown:** `op: "send"` with `delay = 5s` makes **0** provider transport calls; `op: "undo-send-cancel"` restores the exact draft (recipients, HTML/plain body, attachments) and removes it from Outbox.
2. **At-most-once on expiry + restart + reconnect:** Simulate timer expiry, simulated crash/restart mid-countdown, and duplicate `mail_due` tick; assert provider receives **exactly 1** submission.
3. **Race at 0ms:** Cancel arriving after `claim_outbox` started transport returns `cancelled: false` without corrupting the draft or sending twice.
4. **Delay = 0s:** Setting delay to `0` sends immediately with no countdown banner.
5. **Exit/shutdown while counting down:** Closing the app during the countdown prompts the user instead of silently dropping the message.
6. **Keyboard, screen reader & Arabic RTL:** Verify via `i-slint-backend-testing` + `ScopedLang(Lang::Ar)` that banner controls are reachable by keyboard, announce properly, and do not clip in RTL.
