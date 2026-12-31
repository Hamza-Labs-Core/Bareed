# Start here

Bareed (بريد) is a mail and calendar app for your computer. It connects to your mailboxes and also has a calendar, contacts and tasks.

## Install

Run Bareed Setup, choose **Install**, then **Launch Bareed**. You do not need administrator access.

## First start

Bareed starts with no account. To read mail, add an account first. See [Accounts](02-accounts.md).

Without an account, **Calendar**, **People** and **Tasks** work on this computer. What you add there stays in view beside the items of an account that you connect later. It stays on this computer and does not move to the account.

## The side rail

The narrow bar at the side of the window has these buttons. Point at a button to see its name.

- **New mail** starts a message.
- **Mail** (<kbd>Ctrl+1</kbd>), **Calendar** (<kbd>Ctrl+2</kbd>), **People** (<kbd>Ctrl+3</kbd>), **Tasks** (<kbd>Ctrl+4</kbd>) and **Rules** open the views.
- **Settings**, at the bottom, opens the settings.

## The title bar

- **Sync** syncs the mailbox. Next to it you see when it last synced, or that the last sync failed. You can also press <kbd>F9</kbd>.
- The search box searches the view you are in. Press <kbd>Ctrl+E</kbd> or <kbd>F3</kbd> to go to it.
- The button **Update ready** appears when there is an update.

## The Mail view

- **Folder pane.** Your account, **Favorites**, **Folders** and **Accounts**.
- **Message list.** The folder name, **Sort messages**, **Conversations**, **Search filters**, the Focused Inbox switch and **Refresh**.
- **Ribbon.** **New mail**, **Delete**, **Archive**, **Report**, **Sweep**, **Move to**, **Reply**, **Reply all**, **Forward**, **Read** or **Unread**, **Flag** or **Unflag**, **Pin** or **Unpin**, **Snooze** or **Unsnooze**, **Categorize**, **Quick steps**, **Rules**, **Print**, **Undo** and **More**. A command that does not apply is dimmed.
- **Reading pane.** The open message.

In a narrow window, commands that do not fit move into **More**.

## People and Tasks

- **People** keeps a name, an email address, a company and a photo for each contact.
- **Tasks** keeps a title, a due date, a reminder, notes and steps for each task. Choose **Complete** when a task is done. With a Microsoft account, tasks and their steps sync with Microsoft To Do, also after you edit them offline.
  - For a Google account, choose **Sync Google Tasks** in **Tasks** once and allow it in your browser. Lists, tasks, notes, due dates and steps then stay the same here and in Google Tasks. If you don't allow it, your tasks stay on this computer.
  - With CalDAV connected in **Manage calendars**, the task lists of that service sync as well.
- In a Microsoft work or school account, type a name in Search and choose **Search directory** in **People** to find people and groups of your organization. **Members** shows who is in a group, and **Add** puts the address in your contacts.

## When you close Bareed

Closing the window closes the app, unless you turned on **Keep in tray when closed** in **Settings**. While it is closed, Bareed does not check for mail, run its own rules, show reminders or send what waits in the **Outbox**. If mail is waiting there, Bareed asks before it closes.

If you are still writing, Bareed says how many drafts have unsaved changes. **Save draft** saves them all and then closes. **Keep editing** or <kbd>Esc</kbd> goes back to your message. **Discard** closes without the latest changes. If a draft cannot be saved, Bareed stays open. On a Mac, **Quit Bareed** (<kbd>Cmd+Q</kbd>) and **Quit** in the Dock ask the same.

An open form with changes, such as an event or a contact, gets the same kind of question: **Save**, **Keep editing** or **Discard changes**. A form that cannot be saved half way, such as a sign-in, has only the last two. Bareed also asks before it updates, before a waiting setup program closes it, and before it removes an account whose drafts have unsaved changes.

If a save or a send still runs, or a file is still being written, Bareed says what it is and what closing now would mean for it. **Keep waiting** or <kbd>Esc</kbd> lets it finish, and Bareed then closes by itself. If you open or change something in the meantime, Bareed stays open and says so. If it fails, Bareed stays open and shows why. **Close now** does not wait. Closing the window a second time is no answer.

While Bareed asks about unsaved drafts, it does not save them by itself, so **Discard** leaves each draft in **Drafts** as it was. Until you answer, Bareed keeps an encrypted copy of the changes in your mailbox. If the computer goes off before that, the changes are in **Drafts** when you start Bareed again. If the draft was changed somewhere else in the meantime, they are there as a separate draft. The copy is removed when you save, send, delete or discard the draft. It does not include a file that is still being attached. A signature or a form you are editing has no copy.

If the computer shuts down or you sign out on Windows or macOS while something is unsaved or a save or a send still runs, Bareed stops the shutdown and asks the same questions. On Windows, choose **Cancel** on the shutdown screen to get to the question. Answer it, then shut down again. On Linux, Bareed does not ask: it saves your open drafts in **Drafts** at once, without a file that is still being attached. A draft that waits for your answer about a changed key and a signature you are editing are not saved there.

## Read next

- [Accounts](02-accounts.md)
- [Reading mail](03-reading-mail.md)
- [Keyboard shortcuts](11-keyboard-shortcuts.md)

## Keep sticky notes with tasks

Open **Tasks** with <kbd>Ctrl+4</kbd> and choose **Sticky notes**. Select **New sticky note** or an existing note, choose **Continue**, edit the text, then **Save**. Use <kbd>Tab</kbd> and <kbd>Shift+Tab</kbd> to move between fields and buttons.

Notes are saved locally for the current mailbox even when offline. To sync them with a Microsoft account, choose **Connect OneNote** and approve access. Bareed stores each saved revision as a separate page in the Bareed section. It checks linked pages on reconnect and every five minutes. Choose **Sync notes** to check immediately. If both versions changed, look for **Conflict copy** and review both texts before combining them. Save a copy of important notes before removing a mailbox.
