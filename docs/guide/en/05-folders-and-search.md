# Folders and search

## Folders

Click a folder in the folder pane to open it. The number next to it is its unread mail.

The Inbox, Starred, Drafts, Sent, Scheduled, Outbox, Snoozed, Archive, Junk and the deleted folder come first. Your own folders follow.

### Favorites

Point at a folder and click the star to add it to **Favorites**. Click it again to remove it. The list holds folders from all your accounts.

### The folder menu

Right-click a folder, or select it and press <kbd>Shift+F10</kbd>. A command that the folder or the server does not allow is dimmed.

- **Create new subfolder**, **Rename** (<kbd>F2</kbd>) and **Delete folder** (<kbd>Delete</kbd>).
- **Empty folder** and **Mark all as read**.
- **Clean up folder** finds messages that a later reply quotes in full, and lets you pick which go to the deleted folder.
- **Move** and **Copy folder**.
- **Add to Favorites** or **Remove from Favorites**.
- **Sort subfolders A to Z**.
- **Recover deleted items**, on the deleted folder, brings back items deleted from it. This needs a Microsoft account.
- **Properties**.

Right-click the account name for **Create new folder**, **Sort folders A to Z**, **Mark all as read** and **Account settings**.

Drag a folder to move it into another. Drag a message onto a folder to move it there, or hold <kbd>Ctrl</kbd> to copy it. Dragging one of several picked messages takes all of them. <kbd>Ctrl+Z</kbd> takes the move back, and the copy too on most mail servers. When a copy cannot be taken back, Bareed says so before it goes back any further. Your Bareed rules follow a folder that you rename or move.

### What happens to the mail in a folder you delete

Bareed asks before it deletes a folder, and tells you what will happen:

- With Microsoft accounts, and most other mail servers, the folder and its mail go to the deleted folder.
- With Gmail and Proton, the folder goes and its mail stays in All Mail.
- A folder that is already inside the deleted folder is deleted for good with all its mail. The same happens on a mail server that has no deleted folder.

**Empty folder** moves the mail to the deleted folder. In the deleted folder and in Junk, it deletes the mail for good.

## Work on several messages

Tick the check boxes, or hold <kbd>Ctrl</kbd> or <kbd>Shift</kbd> and click, to pick several messages. Then delete, archive, move, flag, pin, categorize or mark them together, or run a quick step on all of them. The bar above the list counts messages: a conversation counts with all of its messages.

## Search

1. Press <kbd>Ctrl+E</kbd> or <kbd>F3</kbd>, or click the search box in the title bar.
2. Type words. Every word must appear in the subject, the sender, the address or the body.
3. Press <kbd>Esc</kbd> to leave the search.

Bareed searches the mail that is on this computer. Mail it has not downloaded yet does not appear.

Choose **Search filters** above the list for more:

- **Search in**: **This folder** or **All folders**.
- **Received**: **Any time**, **Today**, **Last 7 days**, **Last 30 days**, **This year** or **Custom dates**.
- **Unread**, **Flagged** and **Attachments** show only that mail.
- **From:**, **To:** and **Subject:** start a term in the search box.

### Terms you can type

| Term | Finds mail where ... |
| --- | --- |
| `from:` | the sender matches |
| `to:` | a To recipient matches |
| `cc:` | a Cc recipient matches |
| `subject:` | the subject matches |
| `body:` | the body matches |
| `category:` | a color category with that name is set |
| `has:attachment` | there are attachments |
| `is:unread` or `is:read` | the message is unread, or read |
| `is:flagged` | the message has a flag |
| `before:` and `after:` | it arrived before, or on and after, a date such as `2026-12-01` |

Put words in double quotes to find them together, such as `subject:"quarterly report"`.

Search ignores Arabic diacritics, and treats the spellings of alef, yeh and ta marbuta as the same. You can type Arabic-Indic digits.

A search of the Inbox looks in **Focused** and in **Other**. The two tabs hide while you search.

If the list says *Results may be incomplete while indexing*, wait a little and search again.
