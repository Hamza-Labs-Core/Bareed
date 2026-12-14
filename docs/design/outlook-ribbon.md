# Mail ribbon parity

Baseline at origin/main c69ab88. Present means the mail command exists, even when reached through More. Partial means only some requested behavior exists. Sources are Toolbar.lookup and the reader header in src/ui/desktop.slint, plus Workspace::command, submit and list_target in src/workspace.rs.

| Command | Baseline | Coverage and gaps |
| --- | --- | --- |
| New mail | Partial | Compose on rail. New event, contact and task live in Calendar, People and Tasks. No mail split. |
| Delete | Partial | Trash moves to the trash role. Delete permanently and Empty folder only for native Proton folders 3 and 4. No Ignore conversation. |
| Archive | Present | Moves selection to archive role when available. |
| Sweep | Missing | No sender-wide move/delete, keep latest, older than ten days or always option. Rules are separate. |
| Move to | Partial | More offers a folder chooser. No recent destinations or Copy to. |
| Report junk | Missing | Junk icon exists. No Junk, Not junk or Block mail commands. |
| Report phishing | Missing | No confirmation or report transport. |
| Reply | Partial | Separate Reply, Reply all and Forward. No split, Forward as attachment or Reply with meeting. |
| Quick steps | Missing | No saved sequences, execution or manager. |
| Read / Unread | Present | Toggle read via More and explicit Mark read/unread shortcuts. |
| Categorize | Present | Menu with assignments and management. |
| Flag / Unflag | Partial | Toggle star flags without a date or clears. No Today, Tomorrow, This week, Next week, Custom, explicit No date, Mark complete or Clear flag menu. |
| Pin / Unpin | Missing | No per-folder ordering or pin state. |
| Snooze | Partial | Inbox custom date/time and Unsnooze via More. No ribbon menu. |
| Print | Present | More and keyboard shortcut for message or thread. |
| Undo | Missing | No user history for move, trash, archive, flag, read, category or sweep. |
| Apps | Missing | No installed add-in host. Optional control omitted. |
| More | Partial | Message actions dialog with fixed choices. No width-dependent overflow. |

The baseline uses a fixed icon strip with a separate invitation variant. Its Action component provides keyboard activation, focus rings, accessibility labels and delayed tooltips.

## Implementation and provider boundaries

The ribbon groups 32 px controls at the start of the row. The ribbon measures translated captions and dropdowns in the current font. It shows as many consecutive labels as fit, then places More immediately after the last visible control. The header below the title bar uses the mail selection and keeps invitation responses in the reading pane. Tab reaches the main and split actions independently. Space or Enter activates them. Escape closes the menu. The trailing More menu includes overflow commands and the previous message actions dialog. With no selection, New mail, New folder and Undo remain available. Apps is omitted.

| Action | Behavior |
| --- | --- |
| New mail | The split menu opens the existing Calendar, People or Tasks editor. |
| Delete | Moves the selected row to Trash. Ignore moves this folder's thread and adds an Inbox rule using a Graph conversation ID or RFC reply references. A matching subject alone will never trigger it. |
| Permanent deletion | Trash and Junk use folder capability checks and the existing queue. Empty folder operates on cached mail and preserves subfolders. Native Proton uses its own server purge in Trash or Spam, including uncached messages for Empty folder. |
| Archive | Uses the existing role lookup. Gmail archive mapping remains in the separate archive change. |
| Sweep | Selects a sender in one physical folder, skips snoozed and pending purge records, and moves to a destination including Trash. Keep latest compares receipt times after checking eligibility under record locks. Automatic runs skip missing source or destination folders. Older than ten days uses a strict elapsed-time cutoff. Always rules are client-side and run after mail sync, with moves sent through the existing queue. Disable or delete in Rules. |
| Move and copy | Three recent destinations from successful moves in this session are shown per account. Copy acts on the open message using Microsoft Graph or IMAP UID COPY into physical folders. The provider refresh supplies the new record. Both Proton connections omit Copy because Bridge can relocate the original. |
| Junk | Junk and Not junk use the mailbox junk controls, including provider reports where supported. Block sender and Never block sender update the account's blocked and safe senders. Virtual views hide Block sender. Junk email options are available from the Junk and More menus. |
| Phishing | Explicit confirmation sends the open message ID to [Microsoft Graph reportMessage](https://learn.microsoft.com/en-us/graph/api/message-reportmessage?view=graph-rest-1.0) without moving the message. Other providers direct the user to webmail and, where possible, offer a clearly labelled move to Junk. |
| Reply | Reply all, Forward and Forward as attachment. The latter builds an EML from the cached message in the worker, so it is a reconstruction. Meeting replies open a Microsoft event editor with recipients and subject. |
| Quick steps | Per-account saved pairs combine Mark read, Mark unread, Flag or Reply with a destination folder. Reply prompts for composition and files the original only after successful immediate sending. Delete is a move to Trash. The manager creates, edits and removes pairs. |
| Read, categories, snooze, print | Existing command handlers, including next morning, Monday morning and custom snooze times. |
| Flags | Week presets end on Sunday. Graph receives the follow-up object. Other providers receive a binary flag, with dates and completion held locally. |
| Pin | A reserved sort range promotes messages and threads while preserving member chronology and date search. IMAP stores BareedPinned on writable keyword-capable mailboxes. Graph, Bridge, native Proton and servers without keyword support use local state. |
| Undo | Up to 32 action groups per account in memory. Moves including Trash and Archive, flags, pins, read state, individual category changes, Sweep and quick-step filing use ordinary provider operations for their inverses. A stale group is discarded if a touched field changed or the original folder disappeared. Undo of Ignore or an Always sweep removes its unchanged rule and reverses the original moves only. Undo does not retract reports, sends or purges, or restore timers. |

### Rendering

Set the BAREED_RIBBON_SHOTS environment variable to an existing output directory and run the ribbon_order_collapse_and_render test to save the six toolbar crops from the Slint software renderer. The fixture uses a temporary store and a synthetic IMAP Inbox.
