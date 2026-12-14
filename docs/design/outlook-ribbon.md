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
