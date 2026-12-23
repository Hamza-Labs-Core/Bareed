# Accounts

## Add an account

1. Choose **Add account** in the **Accounts** view, in **Settings**, or in the Mail view when no account is connected yet.
2. Type your email address.
3. Choose **Continue**.

What happens next depends on the address:

- **Outlook.com and Microsoft 365.** Sign in with Microsoft in your browser.
- **Proton.** The Proton Mail form asks for your username and password.
- **Gmail.** Choose **Sign in with Google**, or **Use an app password instead**.
- **Other addresses.** Bareed looks up the settings for the address, then asks for your password.

### Advanced setup

Choose **Advanced setup** to pick the account type yourself: **Microsoft**, **Google**, **IMAP / SMTP**, **Proton Mail Bridge** or **Proton Mail**.

For **IMAP / SMTP** and **Proton Mail Bridge**, the form has:

- **Email** and **Password**.
- Choose **Server settings** to see **Username**, **Incoming (IMAP) server**, **IMAP port**, **IMAP security**, **Outgoing (SMTP) server**, **SMTP port**, **SMTP security** and **CardDAV address book URL (optional)**.
- **Your name** is the name people see next to your address.
- Choose **Connect**. **Back** returns to the first step.

Bareed refuses servers that send your password without encryption.

## Manage accounts

Open the **Accounts** view and choose an account. Under **Manage accounts** you find:

- **Reconnect** signs in to this account again. Use it when the sign-in has expired. The same mailbox is updated.
- **Sender name** sets the name on your mail, and an optional reply-to address.
- **Aliases** adds other addresses that belong to this account, so Bareed knows your own mail.
- **Signature** writes a signature. Choose **Add to new messages** and **Add to replies and forwards**.
- **Automatic replies** turns on replies while you are away. This is for Microsoft accounts.
- **Junk email** edits the blocked and safe senders of this account. See [Privacy and blocked content](09-privacy-and-blocked-content.md).
- **Remove account** deletes the local copy of the mailbox and the saved sign-in. Your mail stays on the server.

## Reconnect an account

Choose **Reconnect** for the account.

- For Microsoft and Google accounts, sign in again in your browser.
- For other accounts, enter the password again. The server settings are already filled in.

## When sign-in fails

- Wait, then choose **Retry**. Sign-in waits up to 10 minutes for you to finish.
- To add the same account again, choose **Add account** and enter the same address. The mailbox, its local mail and its rules stay as they were.
- For Gmail, you can use an app password instead.
- A Proton account that asks you to prove you are human opens a verification page in a small window.
