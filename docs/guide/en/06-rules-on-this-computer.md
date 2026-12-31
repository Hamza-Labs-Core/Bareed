# Rules on this computer

Bareed rules work on the mail of the account they belong to. They run only while Bareed is open. For rules your mail server runs, see [Rules on the server](07-rules-on-the-server.md).

## Open Rules

Choose **Rules** in the side rail. The list of sources shows **Bareed rules** and the server rules of each account. Choose **Bareed rules** to see its rules in the order they run.

Each rule has a box to turn it on or off, what it matches, and what it does. The rule you pick shows in full below the list.

## Create a rule

1. Press <kbd>Ctrl+N</kbd>, or choose **New**.
2. Fill in the form:

- **Rule name**.
- **Match field**: **subject**, **sender**, **to**, **cc**, **body**, **category**, **importance** or **attachments**.
- **Match type**: **wildcard**, **contains**, **equals**, **starts with**, **ends with**, **domain** or **regex**.
- **Pattern**: the text to match.
- **Action**: **mark read**, **flag**, **unflag**, **mark unread**, **move**, **delete**, **archive**, **mark read and move**, **categorize**, **forward**, **redirect** or **reply**.
- **Destination folder or category**, or the addresses or the reply text, when the action needs one.

3. In **Apply to**, choose the folder the rule watches. Choose **Include subfolders** to watch its subfolders too.
4. In **What to keep**, leave **All messages**, or choose **Keep the latest messages** or **Messages older than** and type a number.
5. Choose **Stop processing more rules** to run no rule after this one.
6. Choose **Test rule** to see which recent messages the rule matches. Nothing is changed.
7. Choose **Save**.

A new rule acts on mail that arrives afterwards. A rule with a limit in **What to keep** also acts on mail that is already in the folder. Test a rule that deletes before you save it.

To make a rule from a message you received, open its menu and choose **Create rule**.

## Run rules on mail you already have

- **Run rule now** runs the selected rule. Choose the folder and which messages: all, read or unread. Bareed shows how many match before it starts.
- **Run on folder** runs all your Bareed rules on a folder. If that would send mail, Bareed asks first. Choose **Run without sending** to do everything except sending.

## Edit, order and delete

- Double-click a rule, or select it and press <kbd>Enter</kbd>, to edit it.
- **Move up** and **Move down** change the order. You can also hold <kbd>Alt</kbd> and press the up or down arrow. The list must be sorted by **Run order**.
- **Delete** removes a rule. Bareed asks first, and you cannot undo it.
- **Versions** shows the last 50 versions of a rule. Choose **View** to see one, and **Restore** to bring it back.

## Find rules in a long list

- Type in the search box to find rules by name, by what they match and by what they do. Press <kbd>Esc</kbd> to clear the search.
- **Show rules**: **All**, **Enabled**, **Disabled** or **With problems**.
- **Sort rules**: **Run order**, **Name** or **Enabled first**.
- **Rules per page**: 50, 100 or 250. Use **First page**, **Previous page**, **Next page** and **Last page**.
- The arrow next to a source folds it shut. It stays shut until you close Bareed.

## Change many rules at once

Hold <kbd>Ctrl</kbd> or <kbd>Shift</kbd> and click rules, or press <kbd>Ctrl+A</kbd> to pick every rule listed. Then turn them on or off, **Duplicate** them or **Delete** them with one confirmation. **Clear selection** lets them go. If some cannot be changed, Bareed says which ones and why.

## Import and export rules

With no rule picked, choose **Export rules** to save the Bareed rules of the account in a file:

- **Bareed rules** (`.json`) keeps everything. Use it to move rules to another account or computer.
- **Sieve script** (`.sieve`) is for mail servers and other mail apps. A rule that Sieve cannot express is left out of the script, and Bareed says why. Bareed can still read all your rules back from the file, as long as nobody changed it.

Choose **Import rules** to add rules from a Bareed rules file, a Sieve script, or a rules file (`.rwz`) from Outlook 2002 or later. Bareed cannot write Outlook files.

- A rule you already have is not added twice.
- A rule that did not fit completely is turned off, and listed under **With problems** with what was left out.
- A rule that sends mail, deletes for good or trusts a sender is also turned off. Check it before you turn it on.

## Rules that send mail

- Rules do not forward, redirect or reply to junk, suspicious mail or mail from blocked senders. Other actions can still run on that mail.
- A rule that sends mail outside your own domain needs your confirmation before you can save it.
- **reply** answers once in each conversation, and answers the same sender again only after 4 days.
- A rule may send 20 messages an hour, and all rules of one account together may send 60. A rule that reaches the limit pauses and shows **Paused**. Choose **Resume** to start it again.
- What a rule sends goes through the **Outbox** and Sent, like any other message.
