# Bareed desktop

[Website](https://bareed.hamzalabs.dev) | [Desktop releases](https://github.com/Hamza-Labs-Core/Bareed/releases)

## Install and update

Run Bareed Setup for your platform, choose **Install**, then **Launch Bareed**. On Linux and macOS extract the setup archive first. Windows starts from the Start menu, Linux from the applications menu, and macOS from the Applications folder in your home directory. No administrator access is required. Existing portable users can close the old copy and install using the same OS account. The default mail profile is shared.

| Platform | Application | Profile and key storage |
| --- | --- | --- |
| Windows x64 | `%LOCALAPPDATA%\Programs\Bareed\current\Bareed.exe` | `%LOCALAPPDATA%\Bareed\Desktop` and Windows DPAPI |
| macOS Apple Silicon | `~/Applications/Bareed.app` | `~/Library/Application Support/Bareed/Desktop` and Keychain |
| Linux x64 | `~/.local/opt/Bareed/current/Bareed` | `$XDG_DATA_HOME/Bareed/Desktop` (defaults to `~/.local/share/Bareed/Desktop`) and Secret Service |

Installed copies check the Bareed website for a signed preview release at startup. Open **Settings** (the gear, bottom left) to check manually. Choose **Install** for the offered version, save your work and close Bareed. Setup waits for installed copies to exit before replacing files. Select **Launch Bareed** when complete. No mail content or credentials are required for update checks. The app verifies the signed version, platform, length and SHA-256 digest before starting the same per-user installer. Failed registration restores the previous application. Setup refuses downgrades and unmanaged destination folders. For unattended installation run the setup binary with `--quiet` while Bareed is closed.

Bareed starts with no account. Calendar, People and Tasks work on this computer until you add one. Bareed is a single Rust program with nothing else to install.

Upgrading from 0.4 or earlier: on Windows, Outlook accounts keep their Microsoft sign-in; Bareed moves it from the old token cache into the encrypted profile the first time it starts. On macOS and Linux, and whenever Bareed reports that Microsoft sign-in expired, choose **Add account** and enter the same address; the mailbox, its local mail and its rules stay as they were. The old Python provider environment is no longer used and can be deleted: the `providers` folder next to `current` in `%LOCALAPPDATA%\Programs\Bareed` on Windows, and the `providers` folder in the profile directory on macOS and Linux.

Windows builds have no Authenticode signature. The macOS app is ad hoc signed and has no Apple notarization. Linux targets Ubuntu 24.04 with GTK 3, `libxkbcommon-x11-0`, Ayatana AppIndicator and an unlocked Secret Service keyring. Tray visibility depends on the desktop environment.

## Run from source

Use `cargo run --release --locked` or double-click **Start Bareed.cmd** on Windows. Bareed uses Rust, Slint and RocksDB TransactionDB. Open **Settings** for Light, Dark or Follow system, the background sync interval, accounts and updates.

## Mail and accounts

Use the sidebar to switch mailboxes. The desktop app can compose and save plain-text drafts, reply, forward, search the selected folder by subject or sender, file messages, flag them, and mark them read. **Rules** supports offline evaluation, including subject wildcards. Local filing and its pending provider operation commit together. Sync replays changes in order per message when Bareed is running and the provider is reachable. A failed change stays queued. Later changes to that message wait, while other messages can continue. The native UI currently reports the error and retries on sync. Closing the desktop app stops background work.

Inbox searches include both **Focused** and **Other**. The tabs hide during a search. Clear the search to return to the selected tab. Switching tabs starts at the first page.

Choose **Add account** (Mail, Accounts or Settings) and enter your email address. Outlook.com, Hotmail, Live and MSN addresses go to Microsoft sign-in. Proton addresses open the native Proton Mail form. Gmail offers Google sign-in or an app password. iCloud, Yahoo, AOL, Fastmail, Zoho, GMX and Yandex have built-in server settings. Bareed looks up other domains through published autoconfig and Mozilla's ISP database and refuses plaintext servers. **Server settings** and **Advanced setup** remain available. **Remove account** deletes that mailbox's local copy and cached sign-in. For Google and native Proton accounts, Bareed also requests session revocation. Mail remains on the server.

Each network job runs in a short-lived `Bareed --provider` process, so a stalled server never holds up the window. The Rust providers speak to Microsoft Graph, Proton Mail, IMAP and SMTP directly. Microsoft, Google and Proton tokens are encrypted with the account. See [docs/architecture.md](docs/architecture.md) for details.

| Account | Desktop setup |
| --- | --- |
| Outlook.com or Microsoft 365 Family | Enter the address and sign in with Microsoft. Bareed ships its own public client registration (override with `BAREED_MS_CLIENT_ID` for testing). Each family member can connect separately. Work or school tenants may need an administrator to approve Bareed until its publisher is verified. |
| Gmail or Google Workspace | Choose **Sign in with Google**, or **Use an app password instead** if Google sign-in is unavailable. For a custom domain, choose **Advanced setup** and **Google**. Reconnect an expired sign-in by adding the same address again. |
| Proton Mail (experimental) | Enter your Proton password, authenticator code if enabled, and mailbox password if you use two-password mode. For a custom domain, choose **Advanced setup → Proton Mail**. Bareed identifies itself to Proton and sign-in depends on Proton accepting this client. Bareed prompts for extra credentials only when Proton requests them. CAPTCHA requires the system webview (WebView2 on Windows, WKWebView on macOS, WebKitGTK 4.1 on Linux). FIDO2-only sign-in is unsupported. |
| Proton Mail Bridge | Choose **Advanced setup → Proton Mail Bridge**. Run Bridge on the same computer and use its username, password, ports, TLS settings and exported public TLS certificate. Existing Bridge accounts keep using Bridge. |
| IMAP and SMTP | Enter the provider's server names, TLS settings, ports and credentials. Use an app password when the provider requires one. |

### Enabling Google sign-in in a desktop build

Tagged release builds include Bareed's Google registration from the repository secrets; branch, pull request and local builds leave it empty. To test Sign in with Google in those, set both `BAREED_GOOGLE_CLIENT_ID` and `BAREED_GOOGLE_CLIENT_SECRET` when building or launching Bareed. Runtime values override build values. These identify the desktop app and are never requested from mailbox users. A distributed desktop client cannot keep a client secret confidential.

1. Create or select a Bareed project in Google Cloud and enable the Gmail API. In [Google Auth Platform](https://developers.google.com/workspace/guides/configure-oauth-consent), set the app name to Bareed, choose a monitored user support address, select External for personal Gmail accounts, and enter a developer contact address. Accept the user data policy.
2. In Audience, keep Testing and add each tester's Google address under Test users. In Data Access, declare `openid`, `email` (shown as `https://www.googleapis.com/auth/userinfo.email`), and [`https://mail.google.com/`](https://developers.google.com/workspace/gmail/imap/xoauth2-protocol) for IMAP and SMTP.
3. Under Clients, create a [Desktop app](https://developers.google.com/identity/protocols/oauth2/native-app) named Bareed Desktop. Use its client ID and client secret for the variables above. Bareed listens on `http://127.0.0.1:<random-port>`. Desktop clients need no manually registered redirect URL.
4. External testing refresh tokens [expire after seven days](https://developers.google.com/identity/protocols/oauth2#expiration) with this scope. For public distribution, supply a verified app domain, homepage and privacy policy, complete Google's restricted-scope verification and publish the app.

## Storage and responsiveness

Pass `--data-dir DIRECTORY` to the executable for an isolated profile. Each mailbox has its own records, folders, indexes, rules and queue. Mail records and credentials are encrypted, and the operating system protects the profile key. The SQLite profile of the retired browser client has a separate location and requires a future importer for use in the desktop app.

The UI event loop posts work to bounded queues. Two workers handle local mutations and rules, two handle provider operations, and a dedicated reader handles paging and search. Newer navigation and search requests supersede older reads. Folder views read a consistent snapshot in pages of 50. Long messages render in sections of 8,192 characters. The current draft editor can reopen drafts up to that size. Transactions lock individual records and atomically update the mail, indexes, and pending changes. A provider call holds no open mailbox transaction.

## Build and verify locally

On macOS install Xcode command line tools and Rust. On Ubuntu install Rust, build-essential, pkg-config, libclang-dev, libgtk-3-dev, libayatana-appindicator3-dev, libdbus-1-dev and libxkbcommon-dev. The tests run local IMAP, SMTP and HTTP fixtures on the loopback interface; they need no accounts or network access.

On Windows, from an x64 Visual Studio Developer Command Prompt with the Rust MSVC toolchain, C++ build tools, Windows SDK and libclang available, run the following. Set `LIBCLANG_PATH` to the directory containing `libclang.dll` if necessary. The ignored native window test needs an unlocked, interactive Windows desktop.

```powershell
cargo build --release --locked
cargo test --release --locked -- --include-ignored --nocapture
```

Messages display embedded PNG, JPEG, GIF and WebP pictures. Remote pictures stay blocked until you download them for that message or choose **Always allow from this sender**. Bareed remembers sender permissions locally for each mailbox. Loading remote pictures may tell the sender that you opened the message.

In **New message**, select text and choose a formatting button. For a link, enter the address and apply **Link** to the selection. **Insert picture** and **Paste picture** place a marker at the cursor. **Preview** shows the formatted body and embedded pictures. SMTP sends both plain text and HTML. Graph receives HTML with inline file attachments. Pictures are limited to 8 MB, 12 megapixels and 8192 pixels per side.

The desktop port is in progress. Calendar shows a month grid with a day agenda; events that last several days, or cross midnight, draw as one continuous bar per week, and the event form takes a start and end date, and Outlook recurring series are expanded into occurrences for about four months back and thirteen months ahead. People and Tasks have basic editors. Opening these views on Outlook refreshes the default calendar, contacts or default task list in the background. The reading pane lists a message's attachments to open or save (only documents, pictures and media open; everything else can only be saved), regular Outlook attachments download on request, and the compose form attaches files up to 25 MB per message. Shared calendars, advanced recurrence, attached Outlook items, OAuth setup for generic IMAP, and password-protected Proton composition still lack native feature parity. Live provider behavior needs verification with authorized accounts.
