# P0-78 — Make Pane Navigation and Mail Status Accessible

- **GitHub Issue:** [#78](https://github.com/Hamza-Labs-Core/Bareed/issues/78)
- **Priority / Size:** P0 / M
- **Accounts Covered:** All connected mailboxes & all views

---

## 1. User Outcome

Keyboard-only and screen-reader users (NVDA / Narrator on Windows, VoiceOver on macOS, Orca on Linux) can:
1. Cycle cleanly between all visible panes with **`F6`** (forward) and **`Shift+F6`** (backward), matching Outlook.
2. Navigate folders and the message list entirely by keyboard with clear, localized EN/AR screen-reader descriptions for every mail row (unread, flagged, has attachments, sender, subject, date, thread count, selection state).
3. Hear immediate, non-intrusive status announcements whenever mail state changes (marked read/unread, flagged/unflagged, archived, deleted, moved, synced, or pane switched).

---

## 2. Current State & Gaps

- `Cargo.toml` already enables Slint's `accessibility` feature (`slint = "=1.19.1"`), and `i-slint-backend-testing` is already used in `src/workspace/view_tests/`.
- Gaps found in `src/shortcuts.rs`, `src/ui/desktop.slint`, and `src/workspace.rs`:
  1. `src/shortcuts.rs` has **no** `F6` / `Shift+F6` pane-cycling command and no entry in `help(mac)`.
  2. Panes lack landmark `FocusScope`s and a visibility-aware pane cycle (folder rows `favrow`/`frow` use `TouchArea` only and are not keyboard focusable).
  3. `mailrow := Rectangle` (`src/ui/desktop.slint`) has **no** `accessible-role: list-item`, no `accessible-label`, no `accessible-item-selected`, and no `accessible-item-index`.
  4. `Row` struct lacks `flagged: bool`, `has-attachments: bool`, and a localized `accessible-label: string` summary.
  5. Status bar (`desktop.slint`) displays `root.status` without a dedicated accessible live announcement update when actions complete.

---

## 3. UX & Bilingual EN/AR RTL Design

- **Pane Cycle Order (`F6` forward / `Shift+F6` backward):**
  1. Search input (`search-input`)
  2. Ribbon / Toolbar (when visible)
  3. Navigation Rail (Mail / Calendar / People / Tasks / Settings)
  4. Folder Pane (when `root.show-folders`)
  5. Message List Pane (`mailrow` list)
  6. Reading Pane (`readerscroll` / message header)
  7. Status Bar (only when an interactive action like Undo is visible)
  - Skips hidden/collapsed panes automatically; shows a visible focus ring (`>= 3:1` contrast) on the focused pane/item.
- **Mail Row Accessible Label:**
  - EN example: `"Unread, Flagged, Has attachments, From Sara Ali, Subject Q4 Budget, Today 2:15 PM, 3 messages"`
  - AR example: `"غير مقروءة، مميّزة بعلم، تحتوي على مرفقات، من سارة علي، الموضوع ميزانية الربع الرابع، اليوم 2:15 م، 3 رسائل"`
  - Omits false flags (e.g., no `"Not flagged"` noise).
- **Status & Pane Announcements:**
  - Concise localized announcements on state change: `"Marked as unread"`, `"Flagged"`, `"Archived"`, `"Folder pane"`, `"Message list"`, `"Reading pane"` (and natural Arabic equivalents).

---

## 4. Technical Design & Affected Files

- `src/shortcuts.rs`:
  - Add `Key::F6` -> `"NextPane"` and `Shift+F6` -> `"PrevPane"` (plus `Ctrl+F6` / `Ctrl+Shift+F6` aliases), and add them to `help(mac)`.
- `src/ui/desktop.slint`:
  - Add `flagged: bool`, `has-attachments: bool`, `accessible-label: string` to `struct Row`.
  - Wrap message list container with `accessible-role: list`, `accessible-item-count: root.rows.length`.
  - Add `accessible-role: list-item`, `accessible-label: r.accessible-label`, `accessible-item-index: idx`, `accessible-item-selected: ...` to `mailrow`.
  - Add keyboard-focusable `FocusScope` landmarks to Navigation Rail, Folder Pane (with Up/Down/Enter navigation on `favrow`/`frow`), Message List, and Reading Pane, plus a `focus-pane(string)` callback/dispatcher.
  - Add an accessible status announcement element updated on pane switch and mail status mutations.
- `src/workspace.rs`:
  - Build localized `Row.accessible_label` in the row-mapping function (`src/workspace.rs`) using `crate::i18n::tr*`.
  - Track active pane ID and compute next/prev visible pane in `"NextPane"` / `"PrevPane"`.
  - Emit accessible status updates on read/unread, flag, pin, archive, delete, move, and sync completion.
- `assets/translations/ar/LC_MESSAGES/bareed-desktop.po`:
  - Add all pane names, status phrases, and row-summary fragments; verify 100% coverage in `src/i18n_tests.rs`.

---

## 5. Tracing & Redacted File-Logging Rules

Log only pane IDs, counts, and action enums — never message subjects, senders, or content:
- `tracing::debug!(event = "a11y.pane_focus", from_pane, to_pane, direction = "next" | "prev")`
- `tracing::debug!(event = "a11y.status_announce", kind)`

---

## 6. TDD Test Plan & Acceptance Criteria

Write failing tests first using `i-slint-backend-testing` in `src/workspace/view_tests/accessibility.rs` and `src/shortcuts.rs`:
1. **`F6` / `Shift+F6` cycle:** Steps through every visible pane in order and wraps around; skips Folder Pane when `show-folders == false`.
2. **Folder Pane keyboard nav:** Focus Folder Pane with `F6`, move with Up/Down, activate with Enter; assert selected folder changes without mouse input.
3. **Mail row accessibility tree:** Inspect `mailrow` accessibility nodes for unread + flagged + attachments + multi-message thread; assert `role == ListItem`, `selected` matches cursor, and `label` contains expected EN and AR (`ScopedLang(Lang::Ar)`) tokens.
4. **Status announcements:** Toggle read/unread and flag via keyboard; assert the accessible status announcement updates immediately.
5. **Shortcuts help:** `shortcuts::help` includes `F6` / `Shift+F6` in both EN and AR.
