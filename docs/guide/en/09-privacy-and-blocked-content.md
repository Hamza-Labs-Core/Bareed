# Privacy and blocked content

Bareed keeps your mail and sign-ins encrypted on this computer. It also holds back content that could spy on you or trick you.

## Pictures in messages

Normal inbox mail shows its pictures automatically. Bareed holds them back when there is a clear reason:

- The message is in Junk, or your provider marked it as spam.
- You blocked the sender or their pictures.
- The sender failed the checks your provider made.
- A link or the sender's name pretends to be someone else.
- You turned on **Ask before downloading pictures** and have not trusted the sender.

A bar above the message says why, for example: *Pictures blocked. The sender failed authentication.*

- **Download pictures** shows the pictures of this message only.
- **Always allow sender** trusts the sender from now on. Bareed remembers this for each mailbox.
- To stop pictures from a sender again, choose **More** > **Block pictures from this sender**.
- If some pictures do not arrive, choose **Retry**.

Downloading pictures lets the sender and the picture's host see your IP address.

### Tracking and QR codes

Bareed tells you when a message contains a tracking picture. It also tells you when a picture contains a QR code, and where that code leads.

## Pretend senders and links

A bar warns you when:

- The sender address, the sender name or a link uses look-alike letters.
- A link shows one address but opens another.
- The message names more than one sender.
- Your address is not in To or Cc.
- The message came through another organization's mail servers, and the sender could not be confirmed.

Bareed checks a link before it opens it. Only web and email links open. Anything odd in a link is refused with a note in the status bar, and an email link cannot attach a file.

## Junk and blocked senders

- A message marked as junk shows: *This message was identified as junk. Pictures and links are disabled.* Choose **Not junk** to move it to the Inbox.
- Choose **Junk** to mark a message as junk.
- **Block sender** moves new mail from that sender to Junk after each sync. **Never block sender** keeps a sender's mail out of Junk.
- **Junk email options...** opens the blocked and safe senders lists of the account. An entry such as `@example.com` covers a whole domain.

The lists are kept encrypted on this computer. To edit them later, choose **Accounts**, then the account, then **Junk email**.

## Attachments

- Programs, scripts and macro-capable Office files can only be saved. They are never started from Bareed.
- Attachments you open are copied to a private folder, and removed after 1 hour. A copy that is still open, or that you changed, is kept.
- Bareed does not save shortcut and library files such as `.lnk`, `.url` and `.scf`.
- A link inside a file shows its site and its whole address, and Bareed asks before it opens your browser. A preview never goes online on its own.

## Settings for privacy

Open **Settings** > **Privacy**:

- **Ask before downloading pictures** asks before it downloads pictures from senders you have not trusted.
- **Ask before loading pictures from senders I have never written to**.
- **Load pictures through a proxy** routes picture downloads only. Type a **Proxy URL (empty to turn off)**, then choose **Save proxy** or **Clear proxy**.
- **Show sender logos (BIMI)** shows a verified brand logo. Mail that did not pass verification never shows a logo.
- **Use Cloudflare and Google encrypted DNS for sender logos**.

Spelling is checked on your computer. What you write is not sent anywhere to be checked.

## Report phishing

Choose **Report phishing**. For a Microsoft account, the message goes to Microsoft. For other accounts, Bareed points you to your webmail and can move the message to Junk.

## Calendar invitations from strangers

Invitations from people you don't know are kept out of your calendar and reminders until you answer. See [Calendar](08-calendar.md).
