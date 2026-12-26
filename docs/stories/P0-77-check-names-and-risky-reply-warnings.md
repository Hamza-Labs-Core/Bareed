# P0-77 — Check Names and Warn Before Risky Replies

- **GitHub Issue:** [#77](https://github.com/Hamza-Labs-Core/Bareed/issues/77)
- **Priority / Size:** P0 / M
- **Accounts Covered:** All connected mailboxes

---

## 1. User Outcome

Before a message leaves Bareed, users can resolve typed names (`Ctrl+K` / **Check names**) into verified recipient chips, and Bareed warns them inline before risky sends:
1. **Unresolved or ambiguous recipients** (typed text that wasn't resolved to a valid address).
2. **External recipients** (sending outside the account's own organization domain).
3. **Reply-All to multiple / external recipients** (preventing accidental reply-all leaks).
4. **Missing attachment** (new body or subject mentions an attachment in English or Arabic while no file or inline image is attached).
5. **Large recipient list** (total `To + Cc + Bcc` ≥ threshold, default 10).

Users can either **Go back and edit** (default focus on the first issue) or **Send anyway** (proceeding cleanly into Undo Send / submission without re-prompting for the same snapshot).

---

## 2. Current State & Gaps

- `src/workspace.rs` (`parse_recipient_entries`, `compose_autocomplete_query`, `pick_autocomplete`) and `src/avatar.rs` (`AutocompleteWorker`) + `src/store.rs` (`autocomplete_people_with_eligibility`) already power the compose autocomplete dropdown (`RecipientChipBar` in `src/ui/desktop.slint`).
- `assets/free-email-domains.txt` already exists in the repo for distinguishing personal webmail domains from org domains.
- Missing today:
  - No explicit **Check names** (`Ctrl+K` in compose) resolution pass for raw typed tokens.
  - No pre-send risky-reply / missing-attachment / external-domain / large-list warning gate in `Workspace::submit("Send" | "Schedule", ui)`.

---

## 3. UX & Bilingual EN/AR RTL Design

- **Check Names (`Ctrl+K` in compose + toolbar button):**
  - Exact single match in `autocomplete_people`: auto-replaces token with a `RecipientChip`.
  - Multiple matches: highlights the token and opens the disambiguation picker (keyboard Up/Down/Enter/Esc) right beneath the field.
  - Zero matches (and not a valid `user@domain`): marks the chip/token with an error state and accessible error text (`"Could not resolve recipient"` / `"تعذّر التعرّف على المستلم"`).
- **Pre-Send Warning Bar / Dialog (inside compose):**
  - Shows a concise bulleted list of all triggered warnings at once (never 4 separate popups):
    - External: `"Sending to {n} external recipient(s) ({domains})"` / `"الإرسال إلى {n} مستلم خارجي ({domains})"`
    - Reply-All: `"Replying to all ({n} recipients)"` / `"الرد على الكل ({n} مستلمين)"`
    - Missing attachment: `"You mentioned an attachment, but no file is attached"` / `"ذكرت مرفقًا، لكن لا يوجد ملف مرفق"`
    - Large list: `"Sending to {n} recipients"` / `"الإرسال إلى {n} مستلمًا"`
  - Primary/focused action: **Keep editing** (`متابعة التحرير`); secondary action: **Send anyway** (`إرسال على أي حال`).
  - If the user edits recipients/attachments/body after dismissing, warnings re-evaluate on the next Send.
- **Arabic RTL & Accessibility:** All warning rows and chips respect `Dir.rtl`, wrap cleanly without clipping mixed LTR email addresses inside Arabic text, and are fully keyboard/screen-reader navigable.

---

## 4. Technical Design & Affected Files

- **New pure-Rust module `src/send_guard.rs`:**
  - `check_names(tokens, &Store, account) -> CheckNamesResult` (`Resolved`, `Ambiguous(Vec<Candidate>)`, `Unresolved`).
  - `evaluate_send_warnings(input: &SendGuardInput) -> Vec<SendWarning>`:
    - **External check:** Skip external warning if sender's own domain is in `assets/free-email-domains.txt` (personal Gmail/Outlook.com accounts shouldn't nag on every email!), OR warn only when sender has a custom/org domain and one or more recipients are on a different domain.
    - **Reply-All check:** Trigger when `is_reply_all && total_recipients >= 2` (and especially when external recipients are included).
    - **Missing-attachment detector:** Scans **only** the newly written body (strips quoted reply sections!) + subject for case-insensitive EN keywords (`attach`, `attached`, `attachment`, `attachments`, `enclosed`, `see attached`, `find attached`) and AR keywords (`مرفق`, `المرفق`, `مرفقات`, `المرفقات`, `مرفقة`, `أرفقت`, `بالمرفق`), skipping matches inside URLs/code or when `compose_files` or inline pictures are non-empty.
    - **Large recipient list:** Trigger when `to + cc + bcc >= 10`.
  - Compute a deterministic fingerprint (`u64` hash of recipients + attachment count + warning kinds) so clicking **Send anyway** approves that exact state only.
- `src/workspace.rs`:
  - Hook `evaluate_send_warnings` into `Workspace::submit("Send" | "Schedule", ui)` *before* emitting `op: "send"`.
  - Add `"CheckNames"` command handler and `"ConfirmRiskySend"` / `"DismissRiskySend"` handlers.
- `src/shortcuts.rs`:
  - Map `Ctrl+K` (or `Cmd+K` on macOS) in compose recipient fields to `"CheckNames"` (preserving `Ctrl+K` link insertion inside the rich text body!).
- `src/ui/desktop.slint` & `assets/translations/ar/LC_MESSAGES/bareed-desktop.po`:
  - Add Check Names button, unresolved chip state, and inline pre-send warning panel with EN/AR translations.

---

## 5. Tracing & Redacted File-Logging Rules

Never log recipient addresses, domains, subjects, or body snippets:
- `tracing::info!(event = "check_names.run", resolved_count, ambiguous_count, unresolved_count)`
- `tracing::info!(event = "send_guard.warned", warning_count, external, reply_all, missing_attachment, large_list)`
- `tracing::info!(event = "send_guard.decision", action = "edit" | "send_anyway")`

---

## 6. TDD Test Plan & Acceptance Criteria

Write failing unit & Slint UI tests first in `src/send_guard.rs`, `src/workspace.rs`, and `src/i18n_tests.rs`:
1. **Check names:** Exact match resolves to chip; 2+ matches open disambiguation picker; unknown token blocks send with clear error.
2. **External recipient detection:** Org account (`user@acme.com`) sending to `other@partner.org` triggers warning; personal account (`user@gmail.com`) does not false-positive on every email.
3. **Missing attachment (EN & AR):** `"See attached"` and `"تجدون المرفق"` warn when 0 attachments; do **not** warn when a file is attached OR when the word only appears inside the quoted original message!
4. **Reply-All & large list:** Reply-all to 3 recipients warns; 10+ recipients warns; confirming **Send anyway** proceeds once; editing recipients afterwards re-arms the check.
5. **Keyboard, screen reader & Arabic RTL:** Verified via `i-slint-backend-testing` + `ScopedLang(Lang::Ar)`.
