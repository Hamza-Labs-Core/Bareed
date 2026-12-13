# Folders and Favorites

Design for Bareed desktop at **0fe477d** · [Static walkthrough](folders-mockup.html)

**Keep the sidebar personal to each account on this device.** Send message changes through Bareed’s existing durable mail queue. Empty acts on a fixed set of messages that the user confirms. A retry can never expand that set to include tomorrow’s mail.

## What the user sees

Keep the 216 px sidebar and account header. Put **Favorites**, then **Folders**, in the same scroll area above the existing Accounts footer. Keep the section visible even with no favorites. Show “Right-click a folder to add it here.” No default pins, Settings additions or changes to Settings geometry.

A favorite is a shortcut. Opening either occurrence loads the same folder, with the same icon, name and progress. Show the selected paper background on the last activated occurrence and a focus outline on the keyboard target. Removing the active shortcut leaves the folder open and focuses its original row. If the folder disappears, close its menu/dialog, clear stale detail and select Inbox, then the first available folder. With no folders show “No folders yet” and Refresh.

### Navigation and ordering

Replace the index-only `Nav` callback and `pick_folder(i)` lookup with a row carrying account ID, section, tagged folder ID, model revision, caption, icon and enabled actions. Validate the captured identity again at dispatch. Never compare `heading` with a caption for selection. Equal names, a reordered model and delayed menu commands must be safe. Preserve `pick_folder` routing for local Drafts and Scheduled. Keep the canonical list separate from shortcuts so move destinations never duplicate.

Start with the exact stable `Workspace::sidebar()` projection. Keep its synthetic rows and “Server drafts” rename. Rank Inbox, Starred, local Drafts, server drafts, Sent, other draft-role rows including Scheduled, Snoozed, Archive, Junk/Spam, Trash, remaining folders, labels. Preserve provider order inside ties. Use the existing flat list including full paths. Moving one row changes its position only. It never reparents a mailbox or drags descendants along.

On first move materialize the section’s IDs and swap adjacent entries. Keep surviving entries in saved order and append new folders in default order. Favorites have a separate insertion list and optional manual order. Adding appends, removing drops both references, re-adding goes last. Reset in Favorites restores insertion order without unpinning. Reset in Folders drops the override and immediately recomputes the current rank. Keep accounts independent.

### Context menu

Right-click focuses the target without opening it or changing the reading pane. Shift+F10 and the Menu key open the same menu at the focused row. Clamp within the window and flip above when needed. Show these actions in order, with separators between groups.

| Action | Availability and result |
| --- | --- |
| Add to Favorites / Remove from Favorites | Exactly one, based on membership. All navigable rows including local views and labels. |
| Mark all as read | Writable physical mail folder with read-flag support. Disable for a known complete zero unread count. Covers both Inbox tabs, all pages and collapsed threads, independent of search. |
| Empty folder… | Writable physical folder with a verified safe destination or supported purge. Disable for a known complete zero count. Opens the review below. |
| Move up / Move down | Only where a neighbor exists in this section. Keep focus on the moved row and scroll it into view. |
| Reset order | Only with an override in this section. Clear redundant overrides after a move back to default. |

Disable both bulk actions on synthetic views, search folders, aggregate views such as All Mail, Bridge labels, read-only folders and while a bulk operation for that folder is outstanding. Treat unknown folder type or write capability as pending verification. Offer Refresh with a reason such as “Checking folder access…” or “This server can’t safely empty this folder.” A real server drafts folder is distinct from local compose drafts. A missing count on a synced folder is safe to check in the background. Sample mail uses local actions only.

**Empty review.** Start a cancellable count immediately. Show “Checking Archive…” with Cancel and a disabled confirm button until the target set is sealed. Display the account address, full folder path and exact count, with singular forms. Use the verified destination’s display name.

* **Empty Archive?** “Move 248 messages from Archive to Deleted Items? Subfolders won’t be affected.” Buttons **Cancel** and **Move to Deleted Items**.
* **Empty Junk Email?** “Permanently delete 18 messages from Junk Email? You can’t undo this in Bareed. Subfolders won’t be affected.” Buttons **Cancel** and **Delete permanently**. Same wording for verified Deleted Items/Trash. Treat Junk/Spam as permanent only with positive role identification.
* For a cached snapshot show “Only messages already synced to this device are included.” If a first full sync has never finished, wait for it or offer “Connect to finish loading this folder.” No deferred instruction to empty unseen mail. On zero close with “This folder is already empty.” Mark-all skips confirmation and reports “All messages are already read” on zero.

Cancel has initial focus. Enter activates only the focused control. Escape cancels. Recheck account, folder, role, destination ID and operation at confirmation and replay. Any changed meaning requires fresh review. Never change a move into a purge.

### Slint and accessibility

* In `desktop.slint` extract `FolderRow` (`Rectangle`, 32 px high, 6 px radius, `HorizontalLayout`, 15 px `Image`, `Label`, `TouchArea`, `FocusScope`). Use `Colors.sidebar/paper/hover/accent` and existing light/dark bindings. Handle right-button down separately and suppress its selection click. Use a single Tab stop for the list, Up/Down and Home/End for focus, Return/Space to open. Supply the full path, section, selected state and activity in the accessible label. Expose default activation and a focusable “More actions for {folder}” button as a keyboard/assistive fallback. Route the platform context-menu key through the window event adapter if Slint omits it.
* Model `FolderMenu` and `EmptyConfirmation` on the category overlays. Use mutually exclusive root `FocusScope` layers with a background `TouchArea`, paper `Rectangle`, `VerticalLayout` and `Action` buttons. Extend buttons with real disabled guards for pointer, key and accessible activation. Menu arrows skip disabled items. Outside click dismisses only the menu. Trap Tab/Shift+Tab inside the dialog, announce title, account, body and buttons, consume underlying shortcuts and restore focus by ID. Close on account switch. Route typed `folder-action(section,id,action,revision)` separately from `cmd` and `Workspace::command` on selected messages.
* `FolderActivity` on both rows uses a 14 px rotating `Image` while indeterminate, or a 2 px accent `Rectangle` over an edge track with width proportional to completed/total. Use a static icon if motion is reduced. `FolderStatus` reuses the 30 px toolbar status slot on Mail/Drafts only, with `Label` and Cancel, Stop, Retry or Review as applicable. Keep global sync state and unrelated errors available. Prioritize a failure, then selected work, then oldest job with “+2 more” opening an activity list. Never set global `busy` for folder jobs.
* List states are idle, loading, refreshing, ready, empty and failed. Clear old rows and detail on target change. After 150 ms show six noninteractive `SkeletonRow` rectangles in `Colors.edge` with two unequal text bars each. For same-view refresh keep usable rows. Show “Loading Inbox…” until the list arrives, then “Updating Inbox · 120 messages” during background sync. Only show a fraction when a real total exists. Render “No messages in this folder” only after coverage is known. Distinguish “No matches”, “Offline · Showing saved messages” and “Couldn’t load Inbox” with Retry.
* Bulk states progress through checking, awaiting confirmation (Empty only), applying, queued, sending, complete or stopped/needs attention. Examples include “Marking as read · 64 of 248”, “Offline · 184 changes waiting”, “Sending changes · 220 of 248”, “Stopped · 64 changes will still sync” and “3 messages couldn’t be moved · Review”. Report skipped and failed separately. Announce phase changes and final totals, without announcing every tick.

## Storage and execution

### Account-scoped data

Use `key(&[family, account, …])` and versioned packed values. Add **all four** prefixes to both `Store::remove_account` and test helper `all_keys_for_account`, ideally via one shared family list. Keep `change_folders` authoritative for discovery only. Absent keys on upgrade give defaults.

| Family and suffix | Value |
| --- | --- |
| `folder-layout` | Revision, insertion-ordered favorite IDs, nullable favorite and folder order arrays. |
| `folder-coverage / folder` | Last completed full baseline, last successful round, source incarnation (IMAP UIDVALIDITY), verified type, role provenance, permissions and capability hints. Invalidate on source replacement. |
| `folder-job / uuid` | Account incarnation, source, destination, mode, phase, sealed count, next chunk, committed/queued/acknowledged/skipped/failed counts, stop flag, next retry time. |
| `folder-target / uuid / padded-chunk` | At most 64 unique local IDs with observed remote identity, expected membership and relevant state, per-item result, pending sequence and retry/reconciliation evidence. |

Tag synthetic vs provider IDs explicitly. Use Graph folder ID or the exact IMAP mailbox name as stored by `imap::folders`. Keep same-ID renames. A changed path without a stable mapping is a new folder. Never match by display text. Deduplicate and filter on read, prune stale IDs only after complete successful discovery. Hide missing synthetic rows temporarily. Serialize layout edits per account off-thread with revision checks. Optimistically update from the last acknowledged layout plus outstanding edits, rebase after rejection and report “Couldn’t save folder order” with Retry. Reject unknown schema versions without overwriting.

### Read and worker boundaries

1. `main.rs` callbacks enqueue bounded, nonblocking requests. Return immediately even on saturation (“Please try again”). No database, network, worker joins, blocking sends or lock waits in Slint callbacks. Load layout and capabilities alongside account snapshots on `reader.rs` workers. Build ID maps and ordered projections off-thread and install only current revisions. Virtualize large folder models with `ListView`. Patch activity by row instead of rebuilding the sidebar each tick.
2. Reuse `refresh → Query::List → Reader::request → loading.list_asked`. A new list generation supersedes list and detail. Check account, view (including search, tab, page and expansion) and token for success, error, drop and cancellation. Cancel invalidates the token and restores the previous usable view or a Retry state. Coalesce stale cache misses into an account sync, prioritizing the selected folder next where possible. Navigation cancels interest in that refresh while shared sync continues. Install cached results immediately and request one fresh page after relevant commits. Never reset pagination for unrelated progress.
3. Add a bounded folder executor independent of the list/detail lanes and foreground command queue. One local bulk producer per account, fair rotation across accounts. Hold the existing shared lifecycle guard per work slice, validate account incarnation after acquiring it, and drop it between slices. Removal uses the existing exclusive path, invalidates tokens and scheduled work, and prevents late writes after re-add. Use `AccountSync::claim` for all provider sends and inbound sync. Local edits may proceed during network waits.
4. Publish immutable events `(account, incarnation, folder, job, revision, phase, done, total?, skipped, failed, reason?)` via a coalescing mailbox and weak Slint event-loop callback at most ten times per second per active view. Always deliver terminal states. Keep per-account progress across switches and discard stale revisions. Use durable counters to reconstruct after launch.

### Freeze membership, then apply in short transactions

* For an online request finish a folder sync round first. Persist coverage only after complete enumeration, successful merge/prune and valid final cursor or completion event. An IMAP keyword cursor alone proves nothing about coverage. Offline, use the last completed baseline plus current local edits, show the cached scope and time before Empty and in mark-all status. Invalidate coverage during an incomplete full rebuild. No destructive work on a partial initial cache.
* Take a short-lived RocksDB read snapshot for enumeration only. Stream the ordinary folder list index, resolving records against that snapshot, independent of UI filters. Select only direct members and, for mark-all, unread ones. Persist bounded target chunks outside the snapshot, then release it before review. Bound snapshot lifetime and disk usage, abort cleanly on limits or read errors. Never hold a transaction across enumeration, user input or IPC. A crash during capture discards unsealed chunks. After restart abandon unconfirmed Empty reviews, resume sealed authorized jobs at their durable offset. Do not silently recapture more messages.
* For each chunk inside `Store::retrying`, lock unique **sorted record(Mail) → alias/conv/tablist/convstat → correspondent → tabstat → sequence → dirty**. Sort by encoded record key and acquire every record before writing indexes. Re-read under lock, skip missing, moved, changed identity, already-read or newer conflicting user edits. Track a per-record local edit revision for relevant fields, bumped by individual edits too. Defer rows with unresolved prior moves until identity is reconciled, report uncertain targets as skipped. Use normal `apply_with` with `mark read` or `move`, `write_mail_with`, one fresh `WriteBatchCtx` and one `flush_batch_ctx` per transaction. Preserve wake cleanup, search, threads and Focused counts. Include source ID, job and target slot in queued actions. Sample skips the outbound queue.
* Permanent deletion needs a new action. Keep the record and remote mapping until success. Under the record lock set a pending-purge marker, make the row unavailable for further edits including rules and timers, and enqueue through the same context. Show “Waiting to delete” until confirmed. On success use the indexed removal path in the acknowledgement transaction, including wake, summary and remote cleanup. On refusal clear the marker and keep the message. Prevent merge/prune from overwriting dirty rows or dropping their queue entries.
* Commit target outcomes, sequence references and job checkpoint atomically with mail and queue writes. Acquire additional target then job keys last, consistently on ack too. Control-only transactions never take mail locks afterward. Compare expected checkpoint and stop flag before commit, retry conflicts with fresh state, halve chunks under contention and yield between commits. Cap by decoded bytes as well as 64 records. Publish invalidations only after commit. Stop cancels future chunks, leaving committed changes to sync. Serialize Stop against checkpoint advancement. Clean terminal chunks incrementally after all associated queue entries settle.

### Durable delivery and failure handling

At this revision the entry points are `jobs::drain`, `flush_moves_at`, `run_at` and `sync`. There is no `drain_at`. Factor a time-injected `drain_at` behind `drain` for retries. Broaden the `has_pending_moves` timer gate to include bulk reads and purges. Kick after commit, on startup, on due ticks even with manual sync, and on explicit Retry. If another sync owns the claim, schedule the next pass. Give bulk sends a bounded budget per pass (for example four network batches), yield to inbound sync and schedule continuation. Keep the existing drain-before-pull behavior and dirty protections for work still pending.

Use `pending_after` in sequence order. Group consecutive compatible actions for distinct IDs only, by operation, source, destination and IMAP validity. Preserve failed-ID blocking for later actions on that message while allowing unrelated mail through. Verify the current remote binding and source before sending. Extend `Transport` queue mode in `provider/mod.rs`. Keep `ready`, credential/cursor events, null termination and final `ok`. Add a typed bulk envelope carrying sequence, remote and action, returning one result per sequence with remote or gone, status, retry delay and evidence. Adapt existing Graph classify batching without changing its response contract. Missing, duplicate or malformed results are unresolved. Never acknowledge an entire batch based on transport success.

Extend `Store::ack` to settle the exact pending key, update remote indexes, decrement dirty once and advance job counters in one commit. A missing pending key is a no-op even for a removed record. Retain dirty protection for later edits. For definitive conflicts use a dedicated reconciliation path rather than blindly invoking timed-move `source_gone`. Fetch authoritative state, restore affected fields, replay newer pending intents under record lock and retire the failed action with a visible reason. If identity is uncertain, pause that ID for Review and force source/destination sync. Offer Retry after resolution or “Keep server version” with explicit confirmation for discarded changes.

Honor Retry-After and `mail_retries` with capped exponential backoff and jitter for offline, timeout, 429 and 5xx. Persist next attempt per affected chunk. Refresh expired credentials once, then prompt for sign-in. Stop automatic destructive retries on permission, capability or identity changes. A lost response triggers verification before a new send. Close or time out stuck workers off-thread. Cancel during checking makes no changes. During sending allow Pause/Resume for that job between requests, persist pause, and continue processing any in-flight acknowledgements. Closing the window never discards accepted work.

## Provider contracts and evidence

### What can roam

[New Outlook for Windows](https://support.microsoft.com/en-us/outlook/getstarted/what-s-new-in-new-outlook-for-windows) offers pinned favorites and drag reordering with custom folder order. That UI does not establish an API contract. Graph [v1.0 mailFolder](https://learn.microsoft.com/en-us/graph/api/resources/mailfolder?view=graph-rest-1.0) and [beta mailFolder](https://learn.microsoft.com/en-us/graph/api/resources/mailfolder?view=graph-rest-beta) expose neither favorite membership nor sibling display position. `GET /me/mailFolders` and `GET /me/mailFolders/{id}/childFolders` enumerate hierarchy. [PATCH /me/mailFolders/{id}](https://learn.microsoft.com/en-us/graph/api/mailfolder-update?view=graph-rest-1.0) documents displayName for updates. Folder move changes parent. [Beta userConfigurations](https://learn.microsoft.com/en-us/graph/api/userconfiguration-get?view=graph-rest-beta) exposes generic configuration objects without a documented Outlook Favorites/order schema. Avoid private properties, extra consent and hidden writes.

[IMAP](https://www.rfc-editor.org/rfc/rfc9051.html) LIST and SUBSCRIBE convey names and subscriptions. [SPECIAL-USE](https://www.rfc-editor.org/rfc/rfc6154.html) conveys mailbox roles. [METADATA](https://www.rfc-editor.org/rfc/rfc5464.html) GETMETADATA/SETMETADATA can hold private application data on supporting servers, with no standard order or favorite keys. A Bareed-only roaming format would require opt-in, conflict resolution and quota handling. [Proton Bridge](https://proton.me/support/labels-in-bridge) presents labels as folders with overlapping membership. Never infer independent storage from that appearance.

Set native favorite and ordering capabilities independently to false for Graph, IMAP and Bridge. Save both locally. No subscription changes, METADATA writes or provider jobs for layout. If a provider later documents one capability, import its revision and queue only that supported field with conditional writes and conflict refresh. Keep synthetic IDs local.

### Microsoft Graph

Use `https://graph.microsoft.com/v1.0`, existing delegated Mail.ReadWrite, escaped IDs and `Prefer: IdType="ImmutableId"` on each relevant request including batch subrequests. Extend `Graph::folders` well-known ID lookup with `junkemail` alongside `deleteditems`. Detect search folders from type. Never infer purge from a localized caption.

| Operation | Request and acknowledgement |
| --- | --- |
| Load | Reuse [GET /me/mailFolders/{id}/messages/delta](https://learn.microsoft.com/en-us/graph/delta-query-messages) with existing selected fields, trusted next links and final delta link. On 410 restart full enumeration. Only prune a complete full pass. [GET /me/mailFolders/{id}/messages](https://learn.microsoft.com/en-us/graph/api/mailfolder-list-messages?view=graph-rest-1.0) can list IDs for verification without advancing delta. |
| Mark all as read | [PATCH /me/mailFolders/{source}/messages/{id}](https://learn.microsoft.com/en-us/graph/api/message-update?view=graph-rest-1.0) with `{"isRead":true}`. Verify returned read state. |
| Empty ordinary folder | [POST /me/mailFolders/{source}/messages/{id}/move](https://learn.microsoft.com/en-us/graph/api/message-move?view=graph-rest-1.0) with `{"destinationId":"deleteditems"}`. Expect 201 and bind the returned ID. |
| Empty verified Trash or Junk | [POST /users/{userId}/mailFolders/{source}/messages/{id}/permanentDelete](https://learn.microsoft.com/en-us/graph/api/message-permanentdelete?view=graph-rest-1.0), no body, 204. Use the signed-in user’s Graph ID. Limit to supported cloud deployments. Exchange places mail in Purges, subject to holds and retention. Never promise immediate physical erasure. |

Use [POST /$batch](https://learn.microsoft.com/en-us/graph/json-batching) with at most 20 independent subrequests, JSON content type for bodies and unique IDs. Match out-of-order responses by ID and retry only unresolved items. A source 404 alone cannot establish success. Check `GET /me/messages/{immutableId}?$select=id,parentFolderId,isRead`. A move already at destination is complete. A different parent means skip and reconcile. For purge verify absence through successful authoritative sync, distinguish “already gone” from a confirmed deletion. Never retry with an unscoped write or delete the folder itself.

### IMAP and Proton Bridge

Use existing authenticated worker and `remote_key(folder, validity, uid)`. Refresh CAPABILITY, LIST flags, SELECT read/write state and PERMANENTFLAGS. Preserve provenance separately from `imap::folders` name heuristics. Require a unique trusted Trash mapping, verified special-use for purge, and a selectable physical source. On UIDVALIDITY change invalidate coverage and stop stale jobs. Verify destination identity too. Never apply old UIDs to a recreated mailbox.

* **Load** through existing EXAMINE/SELECT, UID SEARCH ALL, chunked UID FETCH of flags and missing bodies with BODY.PEEK, and the existing need/response exchange. Preserve Bridge label reconciliation. Reject incomplete searches before pruning.
* **Read** via `UID STORE 3:5,9 +FLAGS.SILENT (\Seen)` then `UID FETCH 3:5,9 (UID FLAGS)`. Verify each flag. Preserve other flags. Build compact ranges only from contiguous selected UIDs, bounded by command bytes and chunk size. Never use `1:*`.
* **Move** via [UID MOVE](https://www.rfc-editor.org/rfc/rfc6851.html) to the encoded quoted Trash name. Retain Bareed’s MOVE and [UIDPLUS](https://www.rfc-editor.org/rfc/rfc4315.html) requirements. Parse COPYUID validity and paired UID sets, checking cardinality and membership. Persist each new remote key. On partial success or lost mapping reselect both folders, reconcile exact evidence and pause ambiguous items. Never guess by subject or blindly copy again. Disable ordinary Empty without safe move support.
* **Purge** requires UIDPLUS, delete/expunge rights and verified role. Send `UID STORE 3:5,9 +FLAGS.SILENT (\Deleted)`, verify flags, then `UID EXPUNGE 3:5,9`. Verify absence with UID SEARCH over the exact set. Journal intent before STORE and resume verification across disconnects. Pause only between complete sets. Never send plain EXPUNGE or CLOSE, which could remove someone else’s flagged mail. On failure after STORE warn that messages may still be marked for deletion. Never clear another client’s pre-existing flag.
* Bridge uses the same runtime checks. No assumed extension support or direct Proton API. If safe delivery is unavailable, explain “Empty this folder in webmail.” Keep independent read and layout actions available.

## Two parallel work packages

Agree on this boundary before editing. A owns a small adapter calling B’s `Store::folder_snapshot(account) -> Result<Value>` (layout, revision, coverage, capabilities, activities) on a reader thread and `jobs::execute` on workers. Requests carry `op` = `folder-layout`, `folder-check`, `folder-confirm`, `folder-mark-read`, `folder-control` or `folder-step`, plus `body` containing tagged folder ID, revision, job UUID and command-specific fields. Results carry the activity fields above and `more` for scheduling another slice. B exposes `Store::take_folder_events()` for a background pump to pick up sync/ack events. Snapshots are authoritative after missed events. A can use an in-memory adapter until integration. B tests requests directly.

| Owner | Exclusive files | Deliverable |
| --- | --- | --- |
| A · Navigation and presentation | `src/ui/desktop.slint`, `src/workspace.rs`, `src/main.rs`, `src/reader.rs`, new UI assets and inline headless tests | Projection, callbacks, key routing, overlays, activity pump, worker scheduling, reader cancellation and recovery UI. Leave Settings coordinates unchanged. |
| B · Persistence and delivery | `src/store.rs`, `src/jobs.rs`, `src/provider/{mod,graph,imap,fixtures,tests}.rs`, `src/tests.rs` | Layout and manifest storage, capability discovery, safe mutations, queue replay, provider IPC, restart recovery and integration fixtures. |

A wires the real adapter after B lands. Keep test helpers inside owned modules. Neither package requires a dependency change.

## Acceptance tests

Use temporary stores, synthetic identities, deterministic clocks and loopback fixtures only. Never open an installed profile or contact a live mailbox.

1. **Unit** — assert the exact baseline including synthetic suppression, server drafts, labels and ties. Exercise first/last moves, pin twice, remove/re-add, both resets, sparse discovery, same-name folders, path change, account isolation and stale menu revisions.
2. **Store and scheduler** — seed 100,000 messages with nested paths, both tabs, threads and wake records. Stop after chunk two, inject a held record lock, simultaneous rule, move, new delivery, sync prune and account deletion. Assert bounded transactions, no deadlock, accurate indexes and dirty counts, no missed or duplicate sequence, zero keys after removal and no resurrection. Reopen before seal, after confirm, after commit and between send and ack. Verify new arrivals and subfolders survive. Test disk-full and malformed manifests.
3. **Graph fixtures** — verify scoped URLs, headers, 20+1 splitting, shuffled and missing replies, 429 inside HTTP 200, 503, 403, expired delta, lost move/purge replies and external moves. Assert no folder DELETE or layout traffic.
4. **IMAP fixtures** — cover sparse ranges, read-only SELECT, ignored flags, UIDVALIDITY changes, missing MOVE/UIDPLUS, partial COPYUID, expunge interruption, unrelated deleted UIDs, localized Trash, deceptive “Junk” names and Bridge labels. Assert no bare EXPUNGE, CLOSE, subscription or metadata writes.
5. **Headless Slint** — extend the workspace reader harness with delayed and reversed completions. Navigate through both occurrences, exercise right-click and both keyboard triggers, disabled items, Escape, focus restoration, confirmation text, offline, retry, stop and restart. Advance fake time through skeleton delay. With provider and store deliberately stalled, assert navigation, typing and a UI heartbeat continue before release. Check both themes, narrow windows, long names and existing fixed-position native Settings tests in isolation.
