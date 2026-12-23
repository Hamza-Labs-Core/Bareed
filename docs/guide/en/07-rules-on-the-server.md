# Rules on the server

Server rules run on your mail server. Bareed can show and change them for Microsoft accounts (Outlook), Gmail filters, Fastmail and other servers that use ManageSieve, and Proton Mail.

For rules that Bareed runs on this computer, see [Rules on this computer](06-rules-on-this-computer.md).

## Open server rules

1. Choose **Rules** in the side rail.
2. In the left column, choose the account under server rules.

Its rules show on the right, in the order they run. They load by themselves, marked as updating, and refresh in the background. Choose **Refresh** to open or refresh them now.

For Gmail, sign in with Google when Bareed asks, so that it can manage your Gmail filters. If the sign-in has expired, reconnect the account first. See [Accounts](02-accounts.md).

## Read a rule

Each rule has a box to turn it on or off, what it matches, and what it does. The rule you pick shows in full below the list. A rule can also show a state, such as read-only or unconfirmed.

## Change rules

- Double-click a rule, or select it and press <kbd>Enter</kbd>, to **Edit** it. The form previews a sample before you save.
- Hold <kbd>Alt</kbd> and press the arrow keys, or choose **Move up** and **Move down**, to change the order.
- **Delete** removes a rule. **Duplicate** makes a copy.
- **Turn off**, **Turn off and delete**, **Activate** and **Turn back on** change whether a rule runs.

A part that Bareed cannot edit is kept as it is when you save.

## When two people changed the same rule

If the rule changed on the server while you edited it, Bareed asks what to keep:

- **Reapply my changes** saves your version.
- **Load server version** drops your changes.

If the server has not answered yet, editing is paused while Bareed checks whether the rule was created.

## Copy server rules to Bareed rules

1. Pick one or more server rules and choose **Copy to Bareed rules**. Or choose **Copy all to Bareed rules** for the whole account.
2. The copies become Bareed rules on the same account, in the same order. See [Rules on this computer](06-rules-on-this-computer.md).

A rule that fits completely keeps its on or off state. A rule that only partly fits is copied turned off and listed under **With problems**, with what was left out. Bareed never widens a match, so a copy never acts on more mail than the server rule.

The confirmation can also turn off the server rules that copied completely, so that mail is not handled twice. It is off by default.

## Linked copies

A copied rule remembers the server rule it came from.

- If the server rule changes, the copy is flagged. **Update copy** brings it in line and keeps the name you gave it. **Keep my copy as it is** stops the flag.
- **Open copy** goes from a server rule to its Bareed copy. **Open server rule** goes the other way.
- **Keep as unlinked** makes the copy stand on its own.
- If you copied the same rule twice, choose **Keep this copy** or **Delete other copy**.

Search, sort, pages and turning rules on or off work the same as for Bareed rules.
