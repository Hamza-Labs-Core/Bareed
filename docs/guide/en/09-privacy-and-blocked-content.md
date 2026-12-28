# Privacy and blocked content

Bareed keeps your mail and sign-ins encrypted on this computer. It also holds back content that could spy on you or trick you.

## Pictures in messages

Normal inbox mail shows its pictures. Bareed holds them back when:

- The message is in Junk, or your provider marked it as spam.
- You blocked the sender or their pictures.
- The sender failed the checks your provider made.
- A link or the sender's name pretends to be someone else.
- The message is too long for Bareed to check all its links.
- You turned on **Ask before downloading pictures** and have not trusted the sender.

A bar above the message says why, for example: *Pictures blocked. The sender failed authentication.*

- **Download pictures** shows the pictures of this message only.
- **Always allow sender** trusts the sender from now on, in this mailbox.
- To stop pictures from a sender again, choose **More** > **Block pictures from this sender**.
- If some pictures do not arrive, choose **Retry**.

When pictures are downloaded, the sender and the picture's host can see your IP address.

### Tracking and QR codes

Bareed blocks known open-tracking pictures and `1×1` tracking pixels by default while showing ordinary pictures in the message, and shows a compact **Tracking picture blocked** chip in the message header. It also shows a chip when it finds a QR code in a picture, and where the code leads.

## Pretend senders and links

A bar warns you when:

- The sender address, the sender name or a link uses look-alike letters.
- A link shows one address but opens another.
- The message names more than one sender.
- Your address is not in To or Cc.
- The message came through another organization's mail servers, and the sender could not be confirmed.

Bareed checks a link before it opens it. Only web and email links open. If Bareed refuses a link, it says so in the status bar. An email link cannot attach a file.

## Junk and blocked senders

- A message marked as junk shows: *This message was identified as junk. Pictures and links are disabled.* Choose **Not junk** to move it to the Inbox.
- Choose **Report junk** to mark a message as junk.
- **Block sender** moves new mail from that sender to Junk after each sync. **Never block sender** keeps a sender's mail out of Junk.
- **Junk email options…** opens the blocked and safe senders lists of the account. An entry such as `@example.com` covers a whole domain.

The lists are kept encrypted on this computer, and each holds up to 5,000 entries. Bareed moves mail by these lists only while it is open. To edit them later, open the **Accounts** view, choose the account, then **Junk email**.

## Attachments

- Programs and scripts can only be saved. Bareed does not start them. Office files with macros are shown without running the macros.
- When you choose **Open**, Bareed puts a copy in a private folder and removes it after 1 hour. A copy that is still open, or that you changed, is kept. To keep your changes, save the file to a folder of your own.
- Bareed does not save shortcut and library files such as `.lnk`, `.url` and `.scf`.
- A link inside a file shows its site and its whole address, and Bareed asks before it opens your browser. A preview does not go online by itself.

## Settings for privacy

Open **Settings** > **Privacy**:

- **Block tracking pictures** (on by default) blocks known open-tracking services and `1×1` tracking pixels while still loading normal pictures in the message.
- **Ask before downloading pictures** asks before it downloads pictures from senders you have not trusted.
- **Ask before loading pictures from senders I have never written to**.
- **Load pictures through a proxy** sends picture downloads, and nothing else, through your proxy. Type a **Proxy URL (empty to turn off)**, then choose **Save proxy** or **Clear proxy**.
- **Show sender logos (BIMI)** shows a verified brand logo. Mail that did not pass verification shows no logo.
- **Use Cloudflare and Google encrypted DNS for sender logos**.

What you write is not sent anywhere to check its spelling.

## Report phishing

Choose **Report phishing**. For a Microsoft account, the report goes to Microsoft and cannot be undone. The message stays in its folder. For other accounts, Bareed points you to your webmail and can move the message to Junk.

## Calendar invitations from strangers

Invitations from people you don't know are kept out of your calendar and reminders until you answer. See [Calendar](08-calendar.md).
