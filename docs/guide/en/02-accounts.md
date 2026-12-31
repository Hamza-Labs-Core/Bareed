# Accounts

To open the **Accounts** view, choose **Settings**, then **Manage accounts**.

## Add an account

1. Choose **Add account** in **Settings** or in the **Accounts** view. When no account is connected, the button is also in the Mail view.
2. Type your email address.
3. Choose **Continue**.

What happens next depends on the address:

- **Outlook.com and Microsoft 365.** Sign in with Microsoft in your browser. A work or school account may need approval from its administrator.
- **Proton.** Bareed first looks for Proton Mail Bridge on this computer. If it is there, the Bridge form opens with its server settings filled in. If not, enter your Proton username and password. If Proton needs more, such as an authenticator code, Bareed asks for it. **Use Proton Mail Bridge** and **Direct sign-in** switch between the two.
- **Gmail.** Choose **Sign in with Google**, or **Use an app password instead**.
- **Other addresses.** Bareed looks up the settings for the address, then asks for your password. It names the servers that will receive the password. Check them before you connect.

Some providers, such as iCloud and Yahoo, need an app password instead of your usual one. The form says so.

### Advanced setup

Choose **Advanced setup** to pick the **Account type** yourself: Microsoft, Google, IMAP / SMTP, Proton Mail Bridge or Proton Mail. If your address has your own domain and the mail is with Google, use this. Bareed recognizes a domain whose mail is with Proton by itself.

For manual setup, check the incoming and outgoing servers first. Choose **Continue** to enter your password. Bareed checks the protocol before asking for a password.

**POP3** downloads messages without syncing your folders and changes. Choose **Use IMAP** to look for compatible settings. If your provider offers only POP3, ask whether it can enable IMAP. Do not use a POP server or ports 110 and 995 for IMAP.

**On-premises Exchange** uses a server your organization runs. Bareed cannot use its EWS or Autodiscover endpoint. Ask your administrator about IMAP. For a cloud mailbox, choose **Microsoft 365** and sign in with Microsoft.

For IMAP / SMTP, the form has:

- **Email**, **Password** and **Your name**. Your name is what people see next to your address.
- **Server settings** adds **Username**, **Incoming (IMAP) server**, **IMAP port**, **IMAP security**, **Outgoing (SMTP) server**, **SMTP port**, **SMTP security** and **CardDAV address book URL (optional)**.
- **Connect** adds the account. **Back** returns to the first step.

For Proton Mail Bridge, Bridge must be running on the same computer. Use the password that Bridge shows; it isn't your Proton password. If you open Bridge after the form, choose **Detect Bridge**.

The certificate file is optional. Bareed uses the certificate that Bridge has installed or saved on this computer. When it finds none, it shows the fingerprint of the certificate and asks before your password is sent. Choose **Trust & Connect** only if you set up Bridge on this computer yourself. To check against a file you exported from Bridge, use **Choose certificate…**. If Bridge is reset later, reconnect the account and Bareed asks again.

Bareed never sends your password to a server without encryption.

## Switch accounts

Click the account at the top of the folder pane, or press <kbd>Ctrl+Shift+B</kbd> (<kbd>Cmd+Shift+B</kbd> on a Mac). The list shows each mailbox with its unread mail, and an icon when it is syncing, offline or could not sync.

- Choose a mailbox, or **All inboxes** to see them together.
- `⋮` opens the actions of a mailbox, as a right-click on its row does.
- **Add account** offers Gmail, Outlook, Proton, Fastmail, iCloud and IMAP / SMTP. The form that fits opens right away.
- **Manage** opens the **Accounts** view.

With the keyboard, use the arrow keys and <kbd>Enter</kbd>, or press <kbd>1</kbd> to <kbd>9</kbd> for a mailbox and <kbd>0</kbd> for **All inboxes**. <kbd>Esc</kbd> closes the list.

## Manage accounts

In the **Accounts** view, choose an account. You then have:

- **Reconnect** signs in to the account again when the sign-in has expired.
- **Sender name** sets the name on your mail, and an optional reply-to address. Microsoft and Proton accounts send under the name set with the provider.
- **Aliases** adds other addresses that belong to you, so Bareed knows your own mail. Bareed finds the addresses you can send from in Gmail and Proton by itself. See [Choose the address you send from](04-writing-and-sending.md#choose-the-address-you-send-from).
- **Signature** makes the signatures of the account and chooses when they are used. See [Signatures](04-writing-and-sending.md#signatures).
- **Automatic replies** turns on replies while you are away. It works with Microsoft accounts, Gmail accounts added with Google sign-in, and IMAP accounts whose server supports it. For Gmail, choose **Reconnect** if Bareed asks for permission, and allow it in your browser.
- **Encryption keys** shows the certificates and keys saved for the account. It is in **Settings**, under **More** beside the account. See [Manage your keys](04-writing-and-sending.md#manage-your-keys).
- **Junk email** edits the blocked and safe senders of the account. See [Privacy and blocked content](09-privacy-and-blocked-content.md).
- **Remove account** removes the account from Bareed. Bareed asks first. Read the next part before you do.

### What you lose when you remove an account

**Remove account** deletes everything Bareed keeps for that account on this computer. Mail on the server stays. These exist only on this computer, so they are gone for good:

- Bareed rules and signatures.
- Drafts, and messages waiting in the **Outbox**. Only drafts you saved in a Proton account are also on the server.
- Scheduled messages of accounts that are not Microsoft accounts.
- Changes that have not reached the server yet.
- Events, contacts and tasks that no service syncs. Microsoft accounts, CalDAV, CardDAV and Google Tasks keep theirs on the server.

To fix a sign-in, use **Reconnect** instead. It deletes nothing.

After you remove a Proton account, also end Bareed's session in your Proton account settings.

## Reconnect an account

Choose the account, then **Reconnect**.

- For Microsoft accounts, and Google accounts added with Google sign-in, sign in again in your browser.
- For other accounts, enter the password again. The server settings are kept.

## When sign-in fails

- Bareed waits up to 10 minutes for you to finish signing in in the browser. After that, start again.
- You can also choose **Add account** and enter the same address. The mailbox, its local mail and its rules stay as they were.
- For Gmail, you can use an app password. An account added that way cannot show or change Gmail filters or automatic replies.
- If Proton asks you to prove you are human, a verification page opens in a small window.
