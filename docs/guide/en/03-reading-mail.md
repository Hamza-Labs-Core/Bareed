# Reading mail

## Open a folder

Click a folder in the folder pane. The number next to it is its unread mail.

## The message list

- **Conversations** switches between one row per conversation and one row per message.
- The Focused Inbox switch splits the Inbox into **Focused** and **Other**. Choose **Turn off Focused Inbox** to see one list again.
- **Sort messages** sorts by **Date**, **From**, **To**, **Subject**, **Size**, **Importance**, **Flagged**, **Category**, **Attachments** or **Unread**, in either direction. Each folder keeps its own order. **Use in every folder** gives all of them the order you see.
- **Refresh** syncs now.

Click a row to read it. Clicking a conversation also shows its messages under it.

Point at a row for quick buttons that delete, flag or pin the message, or mark it as read or unread.

To pick several messages, tick the check box that shows when you point at a row. You can also hold <kbd>Ctrl</kbd> and click, or hold <kbd>Shift</kbd> and click to pick a range. The ribbon then acts on all of them. Press <kbd>Esc</kbd> to clear the selection.

## Act on a message

The ribbon acts on the message you opened, or on the messages you picked.

- **Reply**, **Reply all** and **Forward** start an answer. With several messages picked, **Forward** attaches them to a new message.
- **Delete** moves the message to the deleted folder. **Archive** moves it to the archive.
- **Read** and **Unread** change how the message is marked.
- **Flag** marks a message for follow-up. The arrow next to it has **Today**, **Tomorrow**, **This week**, **Next week**, **No date** and **Custom...**. **Mark complete** and **Clear flag** take the flag away.
- **Pin** keeps a message at the top of the folder. **Unpin** takes it off. The first time you pin, a notice says where your pins are kept. On many IMAP servers they are saved in the mailbox, so Bareed shows them on your other computers. In other accounts they stay on this computer.
- **Snooze** hides a message in the Inbox until **Tomorrow 08:00**, **Monday 08:00** or a time you choose. It comes back to the top of the Inbox, unread. Only this computer brings it back, and only while Bareed is open. If Bareed is closed at that time, it comes back the next time you open Bareed. To bring it back sooner, open the **Snoozed** folder and choose **Unsnooze**.
- **Move to** offers your recent folders. Choose **Other folder...** for the rest.
- **Categorize** adds a color category.
- **Sweep** cleans up mail from one sender, now or for new mail too.
- **Quick steps** runs two actions with one click. Choose **Manage quick steps** to make one.
- **Undo** takes back your last changes, such as moves, deletes, flags and pins. It covers up to 32 changes, until you close Bareed. It cannot bring back mail that was deleted permanently.

Right-click a message, or press <kbd>Shift+F10</kbd>, for a menu on that message. It also has **Copy to...**, which puts a copy in another folder.

### Delete for good

In the deleted folder and in Junk, **Permanently delete** and **Empty folder** delete mail for good. Bareed asks first. You cannot undo it.

## More

**More** on the ribbon also has:

- **Reply with meeting**, which invites everyone in the message to a new event.
- **Move to Focused** or **Move to Other**. **Always move to Focused** or **Always move to Other** does the same for all mail from the sender.
- **Report junk** or **Not junk**, **Block sender**, **Never block sender** and **Junk email options…**
- **Ignore conversation** moves the conversation, and later replies to it, to the deleted folder. It makes a rule that you can turn off in **Rules**.
- **Message details** and **View message source**.
- **Recall message**, on a message you sent. See [Recall a message](#recall-a-message).
- **New folder**, **Run on folder** and **Create rule from this message**.

## Signed and encrypted messages

A card above the text says what Bareed found:

- **Signature verified** or **Encrypted and signed**: the signature matches the key you trust for this sender.
- **Signer not trusted yet**: you have not saved a key for this sender.
- **Signer's certificate expired**, **You stopped trusting this key** or **Signature is not valid**: do not rely on the signature.
- **Encrypted, not signed**: nothing proves who wrote the message.
- **Encrypted message**: the keys saved for this account cannot open it.

The card shows the signer, the kind of key and its fingerprint. **Copy fingerprint** copies it. To trust a signer, choose **Trust this signer…** and compare the fingerprint with them in person or by phone first. **Manage keys** opens the keys of the account. See [Manage your keys](04-writing-and-sending.md#manage-your-keys).

## Protected Microsoft messages

A sender can limit what you do with a message, for example with **Do Not Forward**. A banner then says so, and shows the sensitivity label when there is one. Bareed turns off **Forward**, **Print** and saving the message as a file when the sender does not allow them.

Bareed cannot decrypt a message that Microsoft encrypted. Choose **Open in Outlook** in the banner to read it, if your organization gives you access.

## Attachments

The attachments of a message are listed above the text.

- Click an attachment, or choose **Preview**, to show it in the reading pane. **Back to message** goes back, and **Open in a window** gives the file its own window.
- Double-click an attachment, or choose **Open**, to open it in its own program.
- **Save** keeps a copy on your computer.
- The arrow next to an attachment has more, such as **Quick print**, **Save all attachments…** and **Copy**.

For a Microsoft account, choose **Download attachments** when the files are still on the server. Bareed downloads files up to 50 MB each and up to 100 MB for one message.

### Which files open where

| Files | Preview in Bareed | Open in its own program |
| --- | --- | --- |
| `.docx`, `.xlsx`, `.pptx`, `.pdf`, `.csv`, `.txt`, `.rtf` | Yes | Yes |
| `.png`, `.jpg`, `.gif`, `.webp` | Yes | Yes |
| `.docm`, `.xlsm`, `.pptm` | Yes, macros are not run | No, save it first |
| `.odt`, `.ods`, `.odp`, `.odg`, `.tsv` | Yes | No, save it first |
| `.drawio`, `.vsdx`, `.svg` | Yes | No, save it first |
| `.html`, `.eml`, `.msg` | Yes, as text | No, save it first |
| `.mp3`, `.mp4`, `.wav`, `.m4a`, `.bmp`, `.heic`, `.tiff` | No | Yes |
| `.doc`, `.xls`, `.ppt`, archives, programs and scripts | No | No, save it first |

Bareed previews files up to 32 MB, and drawings up to 8 MB. A preview may show only a part of a file, and then says so.

In a preview with text, you can select and copy the text, and find in it with <kbd>Ctrl+F</kbd>.

### Changes to an opened attachment

**Open** gives the program a temporary copy. Changes you save there do not go into the message. To keep them, use Save as in that program and choose a folder of your own.

## Read better

- Hold <kbd>Ctrl</kbd> and press `+`, `-` or `0` to zoom the reading pane in, out, or back.
- In the dark theme, a bar says *Colors were adapted to the dark theme.* Choose **Show original colors** to see the message as it was made.
- **Message details** shows the sender checks. **View message source** shows the whole message, and **Save as .eml** keeps it as a file.
- Right-click in the text for **Copy**, **Copy image**, **Save image as...**, **Copy link address** and **Select all message text**.
- **Print** opens the message in your browser. Print it from there, or save it as a PDF.

## Microsoft resources

Select one Microsoft account and choose **More** then **Microsoft resources**. On a work or school account, use **Enable Microsoft permissions** to request one permission at a time. Sign in with the same account. Some permissions require an administrator.

To keep a shared mailbox beside your own mail, first allow **Sync shared mailboxes** under **Enable Microsoft permissions**. Then choose **Add a shared mailbox to the folder pane** and enter its address, and a name if you want one. Its folders appear under a heading of their own marked **Shared**, and their mail is saved on this computer for reading offline. Archive, Delete and Move stay inside that mailbox. A warning sign beside the name explains when it cannot sync. **Remove a shared mailbox from the folder pane** removes its mail from this computer and changes nothing on the server.

To look at a mailbox once without adding it, choose **Open a shared mailbox** and enter its address. Check the delegated mailbox and signed-in account shown above the list. Choose one of the 50 most recent inbox messages to read it. Closing the window returns you to your own mail. Reading a mailbox does not grant sending rights.

Choose **My Microsoft 365 groups** to see the groups this account belongs to. To set retention, choose **Assign a folder policy in Outlook** or open a message and choose **Assign a message policy in Outlook** under **Microsoft message options**. In Outlook, check the mailbox, select the folder or message, then choose **Assign policy** and a policy your organization makes available there. For shared mail, start in the shared inbox.

For an eligible work or school message, open **Microsoft message options**. Choose **Add a reaction in Outlook** or **Remove a reaction in Outlook**. In the opened message, choose the reaction or select your current reaction again to remove it. Outlook applies the change. Shared mailboxes and messages that disallow reactions do not offer these commands. Automated summaries are unavailable.

For a voting message, choose a vote under **Microsoft message options**, review the reply and select **Send**. Open the same options on a response to see the vote.

The **Voting summary** above a voting message or a reply shows how many people chose each option, and who chose what. Bareed counts the replies that are in this mailbox. When someone votes twice, the latest vote counts. Each vote counts only for the message it answers, and the count is brought up to date when a new reply arrives.

### Recall a message

Only Outlook can recall a message, and only for Microsoft 365 work and school accounts. Bareed takes you there:

1. Open the message in **Sent** and choose **More**, then **Recall message**.
2. Confirm. The message opens in Outlook on the web. Choose **Recall Message** there.

A recall works only for recipients in your organization, and only when its settings allow it. Outlook sends you a report about each recipient. Bareed cannot tell whether the recall worked.

## Translate and read aloud

Open a message and choose **Reading tools** beside the zoom controls, or press <kbd>Alt+R</kbd>. Select text with the mouse or Shift and the arrow keys. Use **Select All**, **Copy**, **Open link**, **Print selection** or **Print message**. Printing opens a local print copy in your browser. **Search selected text** shows exactly what would be sent. Only **Send to DuckDuckGo** opens an external search. Cancel or press Escape to keep the text private.

**Translate message** and **Translate selection** look up English and Arabic words and phrases on this computer. The first strong letter determines the direction. Unknown phrases stay as written. Choose **Replace original**, **Show alongside** or **Show original**. **Download business phrases** contacts GitHub only when you choose it and saves an optional dictionary in this profile. No message text is sent.

**Read aloud** uses a local voice. Choose English or Arabic, cycle through three speeds, pause, resume or stop. Changing voice or speed restarts playback. Install an appropriate desktop speech voice on Windows, Samantha or Maged on macOS, or eSpeak NG on Linux.

Cycle text, line and word spacing independently. **Line focus** highlights one, three or five lines. Move it with Up and Down. Set all four controls to zero for text selection. Escape closes the tools, stops speech and restores the original view.
