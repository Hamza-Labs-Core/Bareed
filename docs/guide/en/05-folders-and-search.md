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
2. Type words. Every word must appear in the subject, the sender, a recipient, the body, or the name or text of an attachment.
3. Press <kbd>Esc</kbd> to leave the search.

Bareed searches the mail that is on this computer. Mail it has not downloaded yet does not appear.

Choose **Search filters** above the list for more:

- **Search in**: **This folder**, **With subfolders**, **All folders**, or **All mailboxes** when you have more than one.
- **Received**: **Any time**, **Today**, **Last 7 days**, **Last 30 days**, **This year** or **Custom dates**.
- **Unread**, **Flagged** and **Attachments** show only that mail.
- **Important** shows mail sent with high importance. **To me** shows mail with your address in To, or another address of the same account.
- Fields for the sender, a recipient, the subject, the folder, the category, and the first and last day.

Each filter that is on shows as a chip above the list. Click a chip to take that filter away, or choose **Clear filters**.

While you type, Bareed suggests people and your recent searches in this account. The list of searches stays on this computer. Click the cross beside one to forget it, or choose **Clear recent searches**.

Above the mail found, **People** shows up to three people whose name or address has the words you typed: your contacts, and people who wrote to you recently or whose mail was found. Senders you blocked are left out. Click one, or press <kbd>Tab</kbd> to reach it and then <kbd>Enter</kbd>, to see all mail from and to that person.

Right-click a message and choose **Find mail from this sender** or **Find related messages** to search all folders.

### Terms you can type

| Term | Finds mail where ... |
| --- | --- |
| `from:` | the sender matches |
| `to:` | a To recipient matches. `to:me` is any address of this account |
| `cc:` | a Cc recipient matches |
| `bcc:` | a Bcc recipient matches, in mail you sent |
| `participants:` | the sender or any recipient matches |
| `subject:` | the subject matches |
| `body:` | the body matches |
| `category:` | a color category with that name is set |
| `has:attachment` | there are attachments |
| `filename:` | an attachment has that name, once Bareed has the message's list of attachments |
| `size:` | the size fits, such as `size:>5mb`, `size:<100kb` or `size:1mb..5mb` |
| `is:unread` or `is:read` | the message is unread, or read |
| `is:flagged` | the message has a flag |
| `is:important` | it was sent with high importance |
| `folder:` | it is in the folder with that name |
| `before:` and `after:` | it arrived before, or on and after, a date such as `2026-12-01` |

A complete address, such as `from:ann@example.com`, finds only that address. A part of one finds every address with it.

Put words in double quotes to find them together, such as `subject:"quarterly report"`.

Every term must match. Write `OR` in capitals between two terms to accept either: `from:ann OR from:sam budget` finds mail about the budget from Ann or from Sam. Write `NOT` or a minus sign before a term to leave out what it matches: `budget -from:ann`.

When a word is only in a recipient, in the name of an attachment or inside one, the result says so, such as **To:** or **File:** with the name. It names people in Bcc only in your own mail and drafts.

Bareed marks what it found in the results and in the open message. Messages with simple formatting are not marked.

### Words inside attachments

Bareed also finds words inside Word, Excel, PowerPoint and OpenDocument files, PDFs, drawings, web pages, saved messages and text files. The result shows the name of the file and the words around the match.

- Bareed reads the files on this computer, in the background, soon after they arrive and while you don't type, click or scroll in Bareed. The newest mail comes first. Their text is stored encrypted with your mail, is deleted with the message and never leaves the computer.
- Bareed doesn't open files in Junk, in suspicious messages or from blocked senders for the search, and waits until it knows whether a message is suspicious. It reads them once you move the message out, mark it as not junk or unblock the sender.
- To know whether a message is suspicious, Bareed needs its headers. It gets them when the mailbox syncs. For Microsoft and Proton, it gets them when you open the message or download its attachments, and asks for a few of those still missing after each sync. While they are missing, a note above the results says that some attachments are not searched. If a Proton message is too large to fetch in 15 seconds, Bareed tries once more with 60 seconds. After that, or when the server refuses the headers twice, it gives up: the note goes away, and that message's attachments can't be searched until you open it. In a mailbox that no longer syncs, the note can stay.
- Microsoft and Proton attachments that you have not downloaded yet can't be read. Open the message and download them first.
- Pictures, scanned pages, files with a password and the older .doc, .xls and .ppt files are not read. Of each message, Bareed reads up to 20 files and keeps up to 1 MB of their text. When there is more, each file gets a share, and the end of the long ones is left out.
- A file that takes too long is tried once more, some hours later. The message's other files are searched meanwhile. If the second try is too slow as well, or if Bareed or the computer stops three times while it reads a message's files, Bareed gives up on what is left. Damaged files are not read either. The note doesn't mention these files.
- While files wait to be read, a note above the results says that some mail may be missing. If this computer doesn't let Bareed open files safely, the note says that instead.
- `body:` and `subject:` don't look inside attachments. `filename:` looks only for the name of one.

### Search every mailbox

With **All mailboxes**, the results of all your accounts are in one list, newest first. The colored dot and the address show which mailbox a result is in. Open a result to switch to its mailbox; the search stays. Until you open it, a result in another mailbox can't be selected, moved or deleted.

### Save a search

1. Search for something, then choose **Save search** above the list.
2. Type a name and choose **Save**.

The search is now under **Saved searches** below the folders. Click it to run it again. Right-click it to rename or delete it; **Undo** brings a deleted one back. Saving another search under the same name replaces it. **Unread mail** and **Large mail** are always there. Each mailbox has its own saved searches, and they stay on this computer.

Plain words don't find your own address among the recipients, because nearly all of your mail has it. Use `to:me` for that.

Search ignores Arabic diacritics, and treats the spellings of alef, yeh and ta marbuta as the same. You can type Arabic-Indic digits.

A search of the Inbox looks in **Focused** and in **Other**. The two tabs hide while you search.

When you clear a search, Bareed goes back to the mailbox and folder you searched from.

If the list says *Results may be incomplete while indexing*, wait a little and search again.

Microsoft lists mail without the size of its attachments or their names, and Proton often without their names. Bareed asks for them after it syncs, a part at a time and the newest mail first, and downloads no attachment. Until it is done, a search with `size:`, `filename:` or plain words says above the results that some mail may be missing. For plain words it also says how many messages are left. In a large mailbox this can take hours or even days, and it goes on where it stopped after you restart Bareed. When the server is busy or asks for a sign-in, Bareed leaves it alone for a while, for some minutes or up to a day. Messages the server refuses to tell about, or keeps failing on for days, are left out, so the note about names goes away by itself. The note for `size:` stays while such a message might match.

Proton may give the names together with its list of mail, so Bareed goes through that list once. For mail that is still without names after that, Bareed has to fetch the whole message, without its attachments. It does this for up to five messages after each sync, and only for mail of the last year. The attachments of older Proton mail are then not found by name until you open the message, and the note doesn't count them.
