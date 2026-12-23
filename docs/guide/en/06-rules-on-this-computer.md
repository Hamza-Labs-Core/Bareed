# Rules on this computer

Bareed rules run on this computer, on the mail of the account they belong to. For rules your mail server runs, see [Rules on the server](07-rules-on-the-server.md).

## Open Rules

Choose **Rules** in the side rail. The left column lists where rules come from: **Bareed rules**, and the server rules of each account. Choose **Bareed rules**. Its rules show on the right, in the order they run.

Each rule has a box to turn it on or off, what it matches, and what it does. The rule you pick shows in full below the list.

## Create a rule

1. Press <kbd>Ctrl+N</kbd>, or choose **New**.
2. Fill in the form:
   - **Rule name**.
   - **Match field**: **subject**, **sender**, **to**, **cc**, **body**, **category**, **importance** or **attachments**.
   - **Match type**: **wildcard**, **contains**, **equals**, **starts with**, **ends with**, **domain** or **regex**.
   - **Pattern**: the text to match.
   - **Action**: **mark read**, **flag**, **unflag**, **mark unread**, **move**, **delete**, **archive**, **mark read and move**, **categorize**, **forward**, **redirect** or **reply**.
   - **Destination folder or category**, when the action needs one.
3. Set the **Folder** the rule watches. Choose **Include subfolders** to watch its subfolders too.
4. Choose **Stop processing more rules** to run no rule after this one.
5. Choose **Save**.

To make a rule from a message you received, open its menu and choose **Create rule from this message**.

## Test and run

- **Test rule** checks recent messages against the rule and shows **Test rule results**.
- **Run rule now** runs the rule on the folder now.
- **Run on folder** shows how many messages a rule would send, and asks first.

New and changed rules act only on mail that arrives afterwards.

## Edit, order and delete

- Double-click a rule, or select it and press <kbd>Enter</kbd>, to edit it.
- **Move up** and **Move down** change the order.
- **Delete** removes a rule. **Duplicate** makes a copy.
- **Versions** shows the last 50 versions of a rule. Choose **View** to see one, and **Restore** to bring it back.

## Find rules in a long list

- Type in the search box to find rules by name, by what they match and by what they do. Press <kbd>Esc</kbd> to clear the search.
- **Show rules**: **All**, **Enabled**, **Disabled** or **With problems**.
- **Sort rules**: **Run order**, **Name** or **Enabled first**.
- **Rules per page**: 50, 100 or 250. Use **First page**, **Previous page**, **Next page** and **Last page**.
- Each source in the left column folds shut with its arrow, and stays that way until you close Bareed.

## Change many rules at once

Hold <kbd>Ctrl</kbd> or <kbd>Shift</kbd> and click rules, or press <kbd>Ctrl+A</kbd> to pick every rule listed. Then turn them on or off, **Duplicate** them or **Delete** them with one confirmation. **Clear selection** lets them go. If some cannot be changed, Bareed says which ones and why.

## When a rule stops

Rules never act on junk, phishing, suspicious mail or blocked senders, and they never write to themselves in a loop.

A rule that sends too much pauses itself: more than 20 messages an hour for one rule, or 60 for an account. The rule shows **Paused**. Choose **Resume** to start it again.

Everything a rule sends goes through Drafts, the Outbox and Sent like any other message.
