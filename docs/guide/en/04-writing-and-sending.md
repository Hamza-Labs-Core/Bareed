# Writing and sending

## Start a message

Press <kbd>Ctrl+N</kbd>, or choose **New mail**.

## Fill in the message

- **From** is the account you send from. In a new message, changing it moves the local draft and its attachments to the chosen account. Wait for any save to finish first. The signature changes with it unless you edited or removed it. Once the draft is saved on Proton, the account stays fixed.
- Type names or addresses in **To**. Choose **Cc/Bcc** to show **Cc** and **Bcc**.
- Type the **Subject**.
- Write the **Message body**.

## Format the text

Select text, then use the toolbar:

- **Undo**, **Redo**, **Font**, **Font size**, **Decrease font size**, **Increase font size**.
- **Bold**, **Italic**, **Underline**, **Strikethrough**, **Code**, **Font colour**, **Highlight colour**.
- **Bulleted list**, **Numbered list**, **Decrease indent**, **Increase indent**.
- **Align left**, **Align center**, **Align right**, **Justify**.
- **Left-to-right text direction** and **Right-to-left text direction** set the direction of a paragraph.
- **Quote**, **Insert horizontal line**, **Insert link**, **Insert picture**, **Paste picture**, **Clear formatting**.

Choose **Plain** to send without formatting. The message then goes out without formatting and without the pictures in its text. Choose **Rich** to go back.

### Spelling

Spelling is checked on this computer, in English and in Arabic, with the spelling languages installed on your system. Click a marked word to see suggestions, or choose **Ignore** or **Add**.

## Signatures

Each account can have several signatures, with formatting and pictures.

1. Choose **Settings**, then **Signature** beside the account.
2. Choose **New signature**. A window opens with the same toolbar as a message.
3. Name the signature, write it, and choose **Save**.

Open **Signature** again to choose the signature for **New messages** and the one for **Replies and forwards**. Choose **No signature** for none. **Edit or delete** picks the signature that **Edit** and **Delete** work on.

While you write, the **Signature** button changes the signature of that message or removes it. The rest of your text stays. If you changed the signature inside the message, Bareed selects what would be replaced; choose again to replace it.

The pictures of one signature can be 1 MB together. In a plain text message the signature is text only.

## Choose how messages start

In **Settings**, under **Writing**:

- **Font** and **Font size** are used for the text you type. Signatures keep their own.
- **Message format** is **Formatted** or **Plain text**.
- **First way to reply** puts **Reply** or **Reply all** first in the toolbar and in the menu of a message. The keyboard shortcuts stay the same.
- **Write in** opens messages in the **Reading pane** or in **A separate window**.

These apply to every account.

## Attach files

Choose **Attach files**, or drop files on the message. On Windows, a picture dropped on the text goes into the text. Other files are attached. To remove a file, choose the remove button next to it.

A message carries up to 25 MB of attachments and up to 100 files. A picture inside the text can be up to 8 MB, 12 megapixels and 8,192 pixels on a side.

### Share a large file with OneDrive

With a Microsoft account, enter the To and Cc addresses before attaching a file over 25 MB. Leave Bcc empty. Review the file and every address. Use <kbd>Tab</kbd> to move from **Cancel** through the list to **Upload and share**. Press <kbd>Esc</kbd> before or during upload to cancel without granting access.

Sign in to the same Microsoft account and allow file access. Once the upload finishes, sharing starts and cancellation ends. OneDrive grants read access immediately. Bareed checks the permissions before inserting the file address at the cursor. If access cannot be confirmed, check OneDrive. Removing the link or discarding the draft does not revoke access. Manage permissions in OneDrive.

Other accounts keep the attachment limit. Bareed does not request Google Drive access.

## Sign and encrypt mail

In an IMAP, Gmail or Microsoft draft, press <kbd>Ctrl+Shift+D</kbd> for **Delivery options**. Use <kbd>Tab</kbd> to reach **Import trusted keys**. Verify each certificate or key fingerprint with its owner before importing it. A new import replaces the saved file for that address.

- For S/MIME, select the PEM certificate named person@example.org.crt and your matching unencrypted PKCS#8 file named person@example.org.key. Use your own address and import each recipient’s certificate. Certificates must include the email address and an RSA key of at least 2048 bits.
- For OpenPGP, select your unlocked armored private key and the recipients’ armored public keys. Name each file with the matching address, such as person@example.org.asc.
- Bareed stores the imported files encrypted on this computer. Secure the original files separately. Removing the account removes the saved keys.

In **Message protection**, choose signing alone or signing and encryption. Signing covers the body and attachments. Encryption also keeps them private. The subject and addresses remain visible. Encryption requires a valid key for every recipient and your own address. Send separate S/MIME messages to blind recipients.

To read protected mail, open **View message source**. Bareed shows the verification result and readable text above the original source. Verification uses your saved keys. S/MIME supports SHA-256 signatures and authenticated AES-256-GCM envelopes with RSA-OAEP. Microsoft protected messages must fit the 4 MB request limit and be sent immediately. Proton uses its own protection.

## Send now

Press <kbd>Ctrl+Enter</kbd>, or choose **Send**. A sent message cannot be called back.

If a Proton recipient's key has changed, Bareed stops before sending and shows **Changed recipient keys**. Choose **Trust new key & send** only if you trust the new key.

## Send later

1. Choose **Send later**.
2. Under **Send at:**, choose a time, or choose **Custom** and type one as `YYYY-MM-DD HH:MM`.
3. Choose **Schedule**.

The message waits in the **Scheduled** folder. Choose it there, then:

- **Edit time** changes the time.
- **Send now** sends it at once.
- **Cancel send** cancels the sending and keeps the message in **Drafts**.
- **Cancel & edit** cancels the sending and opens the message.

Microsoft accounts send on time even when Bareed is closed. With other accounts, keep Bareed open. If it is closed at that time, the message goes out the next time you open Bareed.

## Drafts

- Bareed saves a draft by itself a few seconds after you stop typing, and about every 15 seconds while you keep typing (about every minute if more than 5 MB of files are attached). To save at once, press <kbd>Ctrl+S</kbd> or choose **Save draft**.
- Drafts are in the **Drafts** folder, on this computer. You do not see them on your phone or on another computer. In a Proton account, a draft you save yourself is also saved with Proton.
- Open drafts are next to your mail, each in its own tab. **Pop out to window** gives a draft its own window. **Dock in reading pane** brings it back.
- A reply opens with the cursor at the top of the text, a new message or a forward with the cursor in **To**. While you write, no key deletes, archives or moves the mail in the list.
- **Discard draft** closes the draft without its latest changes. If there are unsaved changes, Bareed asks: *Save or discard this draft? Unsaved changes will be lost.* Choose **Save draft**, **Keep editing** or **Discard**. <kbd>Esc</kbd> also goes back to the draft.
- A version that was already saved stays in **Drafts**. To remove it, open **Drafts**, select it and choose **Delete**.

## Outbox

Mail you send while you are offline waits in the **Outbox**, and goes out when the connection returns. Bareed must be open.

If Bareed cannot tell whether a message was sent, it keeps it in the **Outbox** and says so. Look in your sent mail before you send it again, so that it does not go out twice.

## Voting and mentions in Microsoft mail

Open **Delivery options**. Under **Voting options**, choose **Approve;Reject** or **Yes;No;Maybe**, or type 2 to 32 different choices separated by semicolons. Your choices stay with the draft when you reopen it. Recipients need a client that supports Outlook voting.

Place the cursor in your message, then enter one email address in **Mention an email address**. Press <kbd>Enter</kbd> or choose **@Mention**. Review the added addresses above **To**. Mentioning someone again leaves one recipient. Quoted or pasted text does not add anyone. Remove an address from Bcc before mentioning it.

## Send from a shared mailbox

First allow **Send delegated mail** under **Enable Microsoft permissions** in **Microsoft resources**. The owner of the mailbox must also give you Send As or Send on Behalf permission in Microsoft 365.

When you answer or forward a message in a shared mailbox, **From** is already set to that mailbox. In any other message, choose the mailbox under **From**. For a mailbox that is not in your folder pane, choose **More**, **Microsoft resources**, then **Send as or on behalf of a mailbox**, and enter its address.

Choose **Send As** to show only the shared mailbox, or **Send on Behalf** to show your address too. The line below **From** shows what recipients see. If you have both permissions, Microsoft uses Send As.

Formatting, Cc, Bcc, pictures, attachments, drafts and **Send later** work as in your own mail. Message protection is not available for a shared mailbox. If Microsoft refuses to send, Bareed keeps your draft and says so. If sending is not confirmed, check the sent mail before you try again. Bareed never switches the sender to your own address.
