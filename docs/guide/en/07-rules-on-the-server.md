# Rules on the server

Server rules run on your mail server, even when Bareed is closed. Bareed can show and change them for Microsoft accounts (Outlook), Gmail filters, Proton Mail, and Fastmail and other servers that use ManageSieve or JMAP.

They are not available for Proton Mail Bridge, for Gmail added with an app password, or for servers without ManageSieve or JMAP.

For rules that Bareed runs on this computer, see [Rules on this computer](06-rules-on-this-computer.md).

## Open server rules

1. Choose **Rules** in the side rail.
2. In the list of sources, choose the account under server rules.

Bareed loads the rules by itself. Choose **Refresh** to get them again now.

For Gmail, sign in with Google when Bareed asks, so that it can manage your Gmail filters. If a sign-in has expired, reconnect the account first. See [Accounts](02-accounts.md#reconnect-an-account).

## Read a rule

A rule shows what it matches and what it does. The rule you pick shows in full below the list. A rule can also show a state, such as read-only or unconfirmed. Some Outlook rules can only be read here.

## Change rules

- Double-click a rule, or select it and press <kbd>Enter</kbd>, to edit it.
- The box next to a rule turns it on or off. Gmail filters have no off state. You can only delete them.
- **Move up** and **Move down** change the order where the server allows it, as in Outlook. You can also hold <kbd>Alt</kbd> and press the up or down arrow.
- **Delete** removes a rule from the server. You cannot undo it. **Duplicate** makes a copy.
- With ManageSieve or JMAP, the server runs one script at a time. **Activate** on one script turns off the script that ran before.

When you edit a rule, Bareed keeps the parts it cannot edit as they are.

## When a rule changed in two places

If the rule changed on the server while you edited it, Bareed asks what to keep:

- **Reapply my changes** puts your changes on top of the server version.
- **Load server version** shows the version on the server. Your draft shows below it, so you can copy from it.

While the server has not confirmed a new rule, you cannot edit that rule.

## Copy server rules to Bareed rules

1. Pick one or more server rules and choose **Copy to Bareed rules**. Or choose **Copy all to Bareed rules** for the whole account.
2. The copies become Bareed rules on the same account, in the same order.

The copies run only while Bareed is open. See [Rules on this computer](06-rules-on-this-computer.md).

A rule that fits completely stays on or off as it was. A rule that fits only partly is copied turned off, and listed under **With problems** with what was left out.

While you confirm, you can also choose to turn off the server rules that copied completely, so that mail is not handled twice. Bareed does not do this unless you choose it.

## Linked copies

A copied rule remembers the server rule it came from.

- If the server rule changes, Bareed marks the copy. **Update copy** replaces the copy with the new rule and keeps the name you gave it. The earlier copy stays under **Versions**. **Keep my copy as it is** takes the mark away.
- **Open copy** goes from a server rule to its Bareed copy. **Open server rule** goes the other way.
- **Unlink** makes the copy stand on its own. If the server rule is gone, choose **Keep as unlinked** or **Delete copy**.
- If you copied the same rule twice, choose **Keep this copy** or **Delete other copy**.

Search, sorting and pages work the same as for Bareed rules.
