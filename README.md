# Bareed desktop

[Website](https://bareed.mahmoud-s-darwish.workers.dev) | [Desktop releases](https://github.com/Hamza-Labs-Core/Bareed/releases)

## Install and update

Run Bareed Setup for your platform, choose **Install**, then **Launch Bareed**. On Linux and macOS extract the setup archive first. Windows starts from the Start menu, Linux from the applications menu, and macOS from the Applications folder in your home directory. No administrator access is required. Existing portable users can close the old copy and install using the same OS account. The default mail profile is shared.

| Platform | Application | Profile and key storage |
| --- | --- | --- |
| Windows x64 | `%LOCALAPPDATA%\Programs\Bareed\current\Bareed.exe` | `%LOCALAPPDATA%\Bareed\Desktop` and Windows DPAPI |
| macOS Apple Silicon | `~/Applications/Bareed.app` | `~/Library/Application Support/Bareed/Desktop` and Keychain |
| Linux x64 | `~/.local/opt/Bareed/current/Bareed` | `$XDG_DATA_HOME/Bareed/Desktop` (defaults to `~/.local/share/Bareed/Desktop`) and Secret Service |

Installed copies check the Bareed website for a signed preview release at startup. Open **Settings** (the gear, bottom left) to check manually. Choose **Install** for the offered version, save your work and close Bareed. Setup waits for installed copies to exit before replacing files. Select **Launch Bareed** when complete. No mail content or credentials are required for update checks. The app verifies the signed version, platform, length and SHA-256 digest before starting the same per-user installer. Failed registration restores the previous application. Setup refuses downgrades and unmanaged destination folders. For unattended installation run the setup binary with `--quiet` while Bareed is closed.

Bareed starts with no account. Calendar, People and Tasks work on this computer until you add one. Live accounts require Python 3.12. Run `Setup mail providers.cmd` from the Windows installation directory, `sh ~/Applications/Bareed.app/Contents/Resources/setup-providers.sh` on macOS or `sh ~/.local/opt/Bareed/current/setup-providers.sh` on Linux. Run this once when moving from a portable Windows copy and again if provider dependencies change. Setup keeps the installed provider environment outside the application directory.

Windows builds have no Authenticode signature. The macOS app is ad hoc signed and has no Apple notarization. Linux targets Ubuntu 24.04 with GTK 3, `libxkbcommon-x11-0`, Ayatana AppIndicator and an unlocked Secret Service keyring. For Outlook on Ubuntu install `python3-gi gir1.2-secret-1 python3.12-venv` before running setup. Tray visibility depends on the desktop environment.

## Run from source

Use `cargo run --release --locked` or double-click **Start Bareed.cmd** on Windows. Bareed uses Rust, Slint and RocksDB TransactionDB. Open **Settings** for Light, Dark or Follow system, the background sync interval, accounts and updates.

## Mail and accounts

Use the sidebar to switch mailboxes. The desktop app can compose and save plain-text drafts, reply, forward, search the selected folder by subject or sender, file messages, flag them, and mark them read. **Rules** supports offline evaluation, including subject wildcards. Local filing and its pending provider operation commit together. Sync replays changes in order per message when Bareed is running and the provider is reachable. A failed change stays queued. Later changes to that message wait, while other messages can continue. The native UI currently reports the error and retries on sync. Closing the desktop app stops background work.

Choose **Add account** (Mail, Accounts or Settings) and enter your email address. Bareed picks the setup like Outlook does: Outlook.com, Hotmail, Live and MSN addresses go to Microsoft sign-in; Gmail, iCloud, Yahoo, AOL, Fastmail, Zoho, GMX, Yandex and Proton have built-in server settings, so you only enter a password or app password; any other domain is looked up through its published autoconfig and Mozilla's ISP database, with plaintext servers refused. **Server settings** and **Advanced setup** remain available. **Remove account** on the Accounts page deletes that mailbox's local copy and its cached Microsoft sign-in; nothing is deleted on the server. Provider work runs in short-lived Python processes. The UI, rule engine, search, and mailbox database run in Rust.

| Account | Desktop setup |
| --- | --- |
| Outlook.com or Microsoft 365 Family | Enter the address and sign in with Microsoft. Bareed ships its own public client registration (override with `BAREED_MS_CLIENT_ID` for testing). Each family member can connect separately. Work or school tenants may need an administrator to approve Bareed until its publisher is verified. |
| Proton Mail | Run Proton Mail Bridge on the same computer. Use the Bridge username, password, ports and TLS settings, and its exported public TLS certificate. Bridge handles Proton encryption and decryption. Bareed reads the decrypted messages locally. |
| IMAP and SMTP | Enter the provider's server names, TLS settings, ports and credentials. Use an app password when the provider requires one. |

## Storage and responsiveness

Pass `--data-dir DIRECTORY` to the executable for an isolated profile. Each mailbox has its own records, folders, indexes, rules and queue. Mail records and credentials are encrypted, and the operating system protects the profile key. The legacy SQLite profile has a separate location and requires a future importer for use in the desktop app.

The UI event loop posts work to bounded queues. Two workers handle local mutations and rules, two handle provider operations, and a dedicated reader handles paging and search. Newer navigation and search requests supersede older reads. Folder views read a consistent snapshot in pages of 50. Long messages render in sections of 8,192 characters. The current draft editor can reopen drafts up to that size. Transactions lock individual records and atomically update the mail, indexes, and pending changes. A provider call holds no open mailbox transaction.

## Build and verify locally

On macOS install Xcode command line tools and Rust. On Ubuntu install Rust, build-essential, pkg-config, libclang-dev, libgtk-3-dev, libayatana-appindicator3-dev, libdbus-1-dev and libxkbcommon-dev. For the loopback tests, create a Python 3.12 virtual environment at `.venv` and install `requirements.txt`.

On Windows, from an x64 Visual Studio Developer Command Prompt with the Rust MSVC toolchain, C++ build tools, Windows SDK and libclang available, run the following. Set `LIBCLANG_PATH` to the directory containing `libclang.dll` if necessary. The loopback provider test requires the provider environment and an interactive Windows desktop.

```powershell
cargo build --release --locked
cargo test --release --locked -- --include-ignored --nocapture
```

The desktop port is in progress. Calendar shows a month grid with a day agenda; events that last several days, or cross midnight, draw as one continuous bar per week, and the event form takes a start and end date, and Outlook recurring series are expanded into occurrences for about four months back and thirteen months ahead. People and Tasks have basic editors. Opening these views on Outlook refreshes the default calendar, contacts or default task list in the background. Shared calendars, advanced recurrence, scheduled delivery, rich compose, attachment management, Google sign-in for Gmail (app passwords work today), OAuth setup for generic IMAP, and password-protected Proton composition still lack native feature parity. Live provider behavior needs verification with authorized accounts. The browser client and its own verification instructions follow below.

## Legacy browser client

### Start the legacy client on Windows

Install Python 3.12, then double-click **Start Bareed Legacy.cmd**. The launcher installs dependencies on first use. Leave its window running for background sync. Closing the browser tab keeps the worker running. Reopening the launcher unlocks another browser session. Close the launcher window or press Ctrl+C in it to stop the service.

To run from PowerShell:

```powershell
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -m pip install -r requirements.txt
.\.venv\Scripts\python.exe run.py
```

The service listens on the loopback interface on port 8765. Use `run.py --no-browser` to print a single-use local sign-in link. Use `--data-dir` to choose a separate profile.

### Connect an account

Open **Sample mailbox → Accounts and sync** from the top right or use the account icon on the left rail.

| Provider | What you need |
| --- | --- |
| Outlook.com / Microsoft 365 Family | A Microsoft application registration accepting personal Microsoft accounts. In **Authentication**, add a **Mobile and desktop applications** redirect URI of `http://localhost:8765/auth/callback`. In Bareed, enter its application ID and sign in as the family member who owns the mailbox. The app uses delegated Microsoft Graph access to mail, calendars, contacts, and tasks. |
| Proton Mail | A Bridge-eligible Proton plan and Proton Mail Bridge running on this computer. Enter the username, Bridge-generated password, ports, and connection modes shown in Bridge. Export its TLS certificate from Bridge settings and select the public certificate file in Bareed. |
| Gmail | Register a desktop OAuth client with Gmail mail access. Choose **Gmail** in Bareed to prefill the mail servers, OAuth endpoints, and scope. Enter the client ID and the client secret if issued. The local callback is `http://localhost:8765/auth/imap`. Eligible accounts can also use an app password. |
| Other IMAP/SMTP | Enter the provider’s incoming and outgoing servers, ports, login, and TLS modes. Choose an app password or an OAuth client supporting authorization code with PKCE and XOAUTH2. Configure the provider’s offline-access scope for refresh tokens. Enable **Save an IMAP Sent copy** if the provider requires clients to append sent messages. |

The Outlook connection uses a personal-account authority. Microsoft 365 Family members connect their mailboxes individually. Account credentials, cached data, rules, and pending changes are scoped to the individual account.

[Microsoft desktop app registration](https://learn.microsoft.com/en-us/entra/identity-platform/scenario-desktop-app-registration) · [Using Proton Mail Bridge](https://proton.me/mail/bridge) · [Bridge TLS settings](https://proton.me/support/comprehensive-guide-to-bridge-settings) · [Gmail OAuth for IMAP and SMTP](https://developers.google.com/workspace/gmail/imap/xoauth2-protocol)

### Rules and offline sync

For an invoice filing rule, create a destination folder in **Accounts and sync → Create folder**, then open **Rules → New rule**. Choose **subject**, **wildcard**, enter `*invoice-??.pdf*`, and add a **move** action. Select **Test on a message** to see each condition, exception, and planned action before saving. This pattern matches “Re: Invoice-12.pdf received”. Matching ignores case, `*` matches any sequence, and `?` matches one character.

Rules can match subject, body, sender address, To, Cc, category, importance, and attachment presence. Combine conditions using **all** or **any**. Any matching exception skips its rule. Rules execute in list order. A matching rule can stop later rules. Actions can move, flag, categorize, or mark mail read or unread.

Newly imported inbox messages are evaluated as they enter the local cache. Use **Run on folder** for mail already cached, including while disconnected. The preview counts matching messages. Applying rules updates the cache and records server operations in a single SQLite transaction. Restarting Bareed preserves the queue. With the worker running, it polls accounts approximately every minute and wakes on local changes. After a shutdown it catches up on mail still available from the provider.

**Rules → Activity** shows recent evaluations, queued changes, and provider errors. Failed operations maintain their order for that message. A permanent conflict can be retried or resolved using the current server version. Existing provider-side rules still execute independently. Bareed synchronizes the *effects* of its rules to the provider. Rule definitions live on this device.

Outlook sync uses per-folder Graph delta cursors and immutable message IDs. IMAP sync checks folder UID validity, UIDs, and flags. Safe IMAP moves require MOVE and UIDPLUS. An ambiguous move is held for review. IMAP category sync requires writable keywords. Proton categories use existing Bridge label folders.

### Proton encryption and local data

Bridge encrypts and decrypts Proton mail. Proton-to-Proton messages use end-to-end encryption automatically. For external OpenPGP recipients, configure their public keys in Proton Contacts. For a password-protected external message, Bareed’s composer opens Proton Mail, where you compose and send it. Draft text and passwords are not transferred in that handoff. [Proton’s encryption guide](https://proton.me/support/messages-encrypted-via-bridge)

The default Windows profile is `%LOCALAPPDATA%\Bareed`. Message bodies, subjects, cached attachments, credentials, rule definitions, organizer records, and queued action payloads are encrypted. Windows DPAPI protects the local encryption key and Microsoft token cache. SQLite retains indexing metadata such as folder identifiers, message identifiers, and timestamps. Save exported attachments in a location suitable for their contents.

### Feature coverage

In **Calendar**, choose the Microsoft calendar you want to use, including calendars already shared into your mailbox. Bareed shows the owner and marks read-only calendars. On calendars you can share, **Sharing and permissions** lets you invite someone, change their role, or remove their access. Microsoft determines the roles available for each calendar and recipient. [Microsoft calendar sharing](https://learn.microsoft.com/en-us/graph/outlook-share-or-delegate-calendar)

Use **Repeat** in an event to set a daily, weekly, monthly, or yearly pattern. Monthly and yearly events can repeat on a date or a weekday such as the last Friday. Set the series time zone and end it by date or number of occurrences, or leave it open. Select a recurring event to edit or delete one occurrence or the entire series.

The composer's **Delivery** menu offers two scheduling options. **Schedule on mail server** submits an Outlook deferred-send request or uses an SMTP server's advertised FUTURERELEASE capability. Bareed can close once the server accepts the request. A rejected request leaves the draft available. **Schedule on this computer** keeps the message in the encrypted local profile until its due time. The local worker needs Bareed running and the account online. You can cancel a local schedule from **Drafts**. After an uncertain submission, check Sent before resending. [Outlook deferred-send example](https://pnp.github.io/script-samples/graph-delay-message-delivery/README.html) · [SMTP future release](https://www.rfc-editor.org/rfc/rfc4865)

| Area | Available in Bareed |
| --- | --- |
| Mail | Account switching, folder creation, paged inbox, local search across folders, conversation history, plain and formatted reading and composition, attachments, threaded replies, reply all, forward, local drafts, sent mail, read state, flag, move, and move to trash. Composer attachments total up to 2.5 MB per message. |
| Calendar | Multiple calendars, recurring series, individual exceptions, and agenda views. Outlook adds shared calendar access, permission management, meeting invitations, and invitation responses. Its agenda retrieves the past 90 days and next year. |
| People | Create, edit, and delete contacts with email addresses and company information. Outlook syncs its default contacts folder. |
| Tasks | Create, edit, complete, and delete tasks with due dates. Outlook syncs the default Microsoft To Do list. |
| Other providers | Calendar, contacts, and tasks are local records for IMAP and Bridge accounts. IMAP and SMTP provide the email transport. |

Full Outlook.com feature parity remains incomplete. Outlook add-ins and native password-protected Proton composition remain outstanding. Bareed includes an **Open Outlook.com** link for Microsoft accounts.

### Verification

```powershell
.\.venv\Scripts\python.exe -m unittest discover -s tests -v
```

The suite exercises offline rule evaluation, queue persistence, replay order, conflict resolution, encrypted storage, Graph resynchronization, IMAP UID checks, OAuth setup, and a local IMAP/SMTP STARTTLS fixture. One test downloads a message over TLS, disconnects, runs a subject wildcard rule, restarts the store, and verifies that the IMAP server receives the queued read flag. The fixture uses a generated certificate and local test messages. End-to-end delivery and provider encryption require verification with authorized live accounts.

After connecting an Outlook test mailbox, run either live check separately. Add `--account address` if your profile contains several Outlook accounts.

```powershell
.\.venv\Scripts\python.exe verify_outlook.py calendar
.\.venv\Scripts\python.exe verify_outlook.py delivery
```

The calendar check reads calendars already shared with the mailbox and requires a fresh agenda from Microsoft. The delivery check schedules one message to the mailbox's own address two minutes ahead, then checks its Inbox receipt time. Use a test mailbox whose rules leave the message in the Inbox. The check leaves the test message in place.
