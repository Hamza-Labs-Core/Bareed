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

Bareed searches the mail that is on this computer. While a folder is still being downloaded, you can also search on the mail server, as described below.

Choose **Search filters** above the list for more:

- **Search in**: **This folder**, **With subfolders**, **All folders**, or **All mailboxes** when you have more than one.
- **Received**: **Any time**, **Today**, **Last 7 days**, **Last 30 days**, **This year** or **Custom dates**.
- **Unread**, **Flagged** and **Attachments** show only that mail.
- **Important** shows mail sent with high importance. **To me** shows mail with your address in To, or another address of the same account.
- Fields for the sender, a recipient, the subject, the folder, the category, and the first and last day.

Each filter that is on shows as a chip above the list. Click a chip to take that filter away, or choose **Clear filters**.

While you type, Bareed suggests people and your recent searches in this account. The list of searches stays on this computer. Click the cross beside one to forget it, or choose **Clear recent searches**.

Above the mail found, **People** shows up to three people whose name or address has the words you typed: your contacts, and people who wrote to you recently or whose mail was found. Click one, or press <kbd>Tab</kbd> to reach it and then <kbd>Enter</kbd>, to see all mail from and to that person.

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
| `filename:` | an attachment has that name, once Bareed has read the message's list of attachments |
| `size:` | the size fits, such as `size:>5mb`, `size:<100kb` or `size:1mb..5mb` |
| `is:unread` or `is:read` | the message is unread, or read |
| `is:flagged` | the message has a flag |
| `is:important` | it was sent with high importance |
| `folder:` | it is in the folder with that name |
| `before:` and `after:` | it arrived before, or on and after, a date such as `2026-12-01` |

A complete address, such as `from:ann@example.com`, finds only that address. A part of one finds every address with it.

Put words in double quotes to find them together, such as `subject:"quarterly report"`.

Every term must match. Write `OR` in capitals between two terms to accept either: `from:ann OR from:sam budget` finds mail about the budget from Ann or from Sam. Write `NOT` or a minus sign before a term to leave out what it matches: `budget -from:ann`.

Bareed marks what it found in the results and in the open message. Messages with simple formatting are not marked.

### Words inside attachments

Bareed also finds words inside Word, Excel, PowerPoint and OpenDocument files, PDFs, drawings, web pages, saved messages and text files. The result shows the name of the file and the words around the match.

- Bareed reads the files on this computer, in the background, a while after they arrive. The newest mail comes first. Their text is stored encrypted with your mail, is deleted with the message and never leaves the computer.
- Bareed doesn't open files in Junk, in suspicious messages or from blocked senders for the search. It reads them once you move the message out, mark it as not junk or unblock the sender.
- Microsoft and Proton attachments that you have not downloaded yet can't be read. Open the message and download them first.
- Pictures, scanned pages, files with a password and the older .doc, .xls and .ppt files are not read. From a very long file, only the first part is.
- Until every file has been read, a note above the results says that some mail may be missing. If this computer doesn't let Bareed open files safely, the note says that instead.
- `body:` and `subject:` don't look inside attachments. `filename:` looks only for the name of one.

### Search every mailbox

With **All mailboxes**, the results of all your accounts are in one list, newest first. The colored dot and the address show which mailbox a result is in. Open a result to switch to its mailbox; the search stays. Until you open it, a result in another mailbox can't be selected, moved or deleted.

### Search on the mail server

When a folder you search is not fully downloaded yet, a note above the results says that some mail is not on this computer. Choose **Search on the server** to look for the rest. Bareed asks the server only when you choose this, and only about those folders.

What it finds is in a list of its own above the results, marked as on the server and not on this computer. Click a message, or press <kbd>Tab</kbd> to reach the list, then the arrow keys and <kbd>Enter</kbd>. Bareed then downloads that message, opens it, and keeps it like any other.

- For each search, the server's list shows up to 50 messages, the newest first. Add words to find older ones.
- Servers compare words in their own way. They may miss Arabic words with other diacritics or another spelling of alef, and some find only whole words.
- Servers other than Microsoft's can't search by attachment, file name, category or importance. Bareed tells you when a filter has to be taken out.
- Proton's server can't read your mail, so it can't search it. Bareed still tells you that mail is missing. With Proton Mail Bridge, the search works, because Bridge runs on your computer.
- Without a connection, Bareed tells you that it can't reach the server. Choose **Search the server again** when you are online.

### Save a search

1. Search for something, then choose **Save search** above the list.
2. Type a name and choose **Save**.

The search is now under **Saved searches** below the folders. Click it to run it again. Right-click it to rename or delete it; **Undo** brings a deleted one back. Saving another search under the same name replaces it. **Unread mail** and **Large mail** are always there. Each mailbox has its own saved searches, and they stay on this computer.

Plain words don't find your own address among the recipients, because nearly all of your mail has it. Use `to:me` for that.

Search ignores Arabic diacritics, and treats the spellings of alef, yeh and ta marbuta as the same. You can type Arabic-Indic digits.

A search of the Inbox looks in **Focused** and in **Other**. The two tabs hide while you search.

When you clear a search, Bareed goes back to the mailbox and folder you searched from.

If the list says *Results may be incomplete while indexing*, wait a little and search again.

Microsoft lists mail without the size of its attachments or their names. Bareed asks for the sizes after it syncs, a part at a time, and reads the names when you open a message. Until then, a search with `size:` or `filename:` says above the results that some mail may be missing.
