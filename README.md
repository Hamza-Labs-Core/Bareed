# Bareed desktop

[Website](https://bareed.hamzalabs.dev) | [Desktop releases](https://github.com/Hamza-Labs-Core/Bareed/releases)

The separate [Bareed web mailbox](web/README.md) supports personal and family Outlook accounts. It has its own build and browser tests. The public website still serves the desktop downloads.

## Install and update

Run Bareed Setup for your platform, choose **Install**, then **Launch Bareed**. On Linux and macOS extract the setup archive first. Windows starts from the Start menu, Linux from the applications menu, and macOS from the Applications folder in your home directory. No administrator access is required. Existing portable users can close the old copy and install using the same OS account. The default mail profile is shared.

| Platform | Application | Profile and key storage |
| --- | --- | --- |
| Windows x64 | `%LOCALAPPDATA%\Programs\Bareed\current\Bareed.exe` | `%LOCALAPPDATA%\Bareed\Desktop` and Windows DPAPI |
| macOS Apple Silicon | `~/Applications/Bareed.app` | `~/Library/Application Support/Bareed/Desktop` and Keychain |
| Linux x64 | `~/.local/opt/Bareed/current/Bareed` | `$XDG_DATA_HOME/Bareed/Desktop` (defaults to `~/.local/share/Bareed/Desktop`) and Secret Service |

Installed copies check the Bareed website for a signed preview release at startup. Open **Settings** (the gear, bottom left) to check manually. Choose **Install** for the offered version, save your work and close Bareed. Setup waits for installed copies to exit before replacing files. Select **Launch Bareed** when complete. No mail content or credentials are required for update checks. The app verifies the signed version, platform, length and SHA-256 digest before starting the same per-user installer. Failed registration restores the previous application. Setup refuses downgrades and unmanaged destination folders. For unattended installation run the setup binary with `--quiet` while Bareed is closed.

### Uninstall

On Windows, uninstall Bareed from **Settings → Apps → Installed apps** or from **Programs and Features**, like any other app. Settings runs the small uninstaller in the app's folder, which closes Bareed if it is running. Uninstalling removes the program, its Start menu shortcut, downloaded updates and the attachment viewer's sandbox, and keeps your mail profile (`%LOCALAPPDATA%\Bareed\Desktop`) unless you tick **Also delete my mail data**. For unattended removal run `"%LOCALAPPDATA%\Programs\Bareed\current\BareedUninstall.exe" --quiet`, which never deletes mail data.

On macOS, quit Bareed and drag **Bareed** from the Applications folder in your home folder to the Trash. On Linux, quit Bareed and delete `~/.local/opt/Bareed` and `~/.local/share/applications/dev.hamzalabs.bareed.desktop`. Your mail profile stays on your computer until you delete it.

Bareed starts with no account. Calendar, People and Tasks work on this computer until you add one. Bareed is a single Rust program with nothing else to install.

Upgrading from 0.4 or earlier: on Windows, Outlook accounts keep their Microsoft sign-in; Bareed moves it from the old token cache into the encrypted profile the first time it starts. On macOS and Linux, and whenever Bareed reports that Microsoft sign-in expired, choose **Add account** and enter the same address; the mailbox, its local mail and its rules stay as they were. The old Python provider environment is no longer used and can be deleted: the `providers` folder next to `current` in `%LOCALAPPDATA%\Programs\Bareed` on Windows, and the `providers` folder in the profile directory on macOS and Linux.

Windows builds have no Authenticode signature. The macOS app is ad hoc signed and has no Apple notarization. Linux targets Ubuntu 24.04 with GTK 3, `libxkbcommon-x11-0`, Ayatana AppIndicator and an unlocked Secret Service keyring. Tray visibility depends on the desktop environment.

## Run from source

Use `cargo run --release --locked` or double-click **Start Bareed.cmd** on Windows. Bareed uses Rust, Slint and RocksDB TransactionDB. Open **Settings** for Light, Dark or Follow system, the background sync interval, accounts and updates.

## Mail and accounts

Use the sidebar to switch mailboxes. The desktop app can compose and save plain-text drafts, reply, forward, search the selected folder by subject or sender, file messages, flag them, and mark them read. **Rules** supports offline evaluation, including subject wildcards. Every mailbox shows a Junk folder (Microsoft's Junk Email, the IMAP `\Junk` folder or a top-level one named Junk or Spam, or a Junk folder Bareed creates in the server's personal namespace, such as `INBOX.Junk`, when mail is first moved there). **More** offers Junk, Not junk, Block sender and Never block sender; Microsoft accounts also report Junk and Not junk to Microsoft. Each mailbox's blocked and safe senders, edited under **Accounts → Junk email** or **More → Junk email options…**, are kept encrypted in the profile: new inbox mail from a blocked sender moves to Junk after sync, and Bareed never moves a safe sender's mail there. An address entry beats its domain's entry (`@example.com`), and at the same level safe beats blocked. A message Bareed moved to Junk is not moved again if a server rule puts it back in the inbox. Outlook.com's own lists have no API, so they are managed in Outlook on the web. Local filing and its pending provider operation commit together. Sync replays changes in order per message when Bareed is running and the provider is reachable. A change that fails for a passing reason (no connection, a busy or full server, throttling) stays queued; later changes to that message wait, while other messages can continue. A move the server refuses for good, or one that finds the message already moved or deleted by someone else, leaves the queue while any later queued moves, read and flag changes wait; Bareed reconciles where the server has the message (with one status message saying where it is) and then replays those remaining changes from there. Bareed removes a message only once the server confirms it has none; when it can't tell for sure (no Message-ID, several matching copies, a folder it couldn't search or a folder list that looks incomplete), it keeps the message with its changes and looks again: on the next sync, then less often, up to once a day. Sync then says how many messages it couldn't find, and the message says why; **More** on it offers Retry placing (look again at the next sync) and Discard waiting changes (the next sync shows it as the server has it). Sender lists changed while a sync runs count for every message it stores after the change. A move to a folder that was deleted on the server doesn't create it again (only Bareed's own Junk folder is created). A deletion heard while changes of a message wait is settled the same way. The native UI currently reports the error and retries on sync. Closing the desktop app stops background work.

Inbox searches include both **Focused** and **Other**. The tabs hide during a search. Clear the search to return to the selected tab. Switching tabs starts at the first page.

Choose **Add account** (Mail, Accounts or Settings) and enter your email address. Outlook.com, Hotmail, Live and MSN addresses go to Microsoft sign-in. For Proton addresses, and domains whose mail is at Proton, Bareed looks for Proton Mail Bridge on this computer and opens its form, or the native Proton Mail form when there is no Bridge. Gmail offers Google sign-in or an app password. iCloud, Yahoo, AOL, Fastmail, Zoho, GMX and Yandex have built-in server settings. Bareed looks up other domains through published autoconfig and Mozilla's ISP database and refuses plaintext servers. **Server settings** and **Advanced setup** remain available. **Remove account** deletes that mailbox's local copy and cached sign-in. For Google and native Proton accounts, Bareed also requests session revocation. Mail remains on the server.

Each network job runs in a short-lived `Bareed --provider` process, so a stalled server never holds up the window. The Rust providers speak to Microsoft Graph, Proton Mail, IMAP and SMTP directly. Microsoft, Google and Proton tokens are encrypted with the account. See [docs/architecture.md](docs/architecture.md) for details.

| Account | Desktop setup |
| --- | --- |
| Outlook.com or Microsoft 365 Family | Enter the address and sign in with Microsoft. Bareed ships its own public client registration (override with `BAREED_MS_CLIENT_ID` for testing). Each family member can connect separately. Work or school tenants may need an administrator to approve Bareed until its publisher is verified. |
| Gmail or Google Workspace | Choose **Sign in with Google**, or **Use an app password instead** if Google sign-in is unavailable. For a custom domain, choose **Advanced setup** and **Google**. Reconnect an expired sign-in by adding the same address again. |
| Proton Mail (experimental) | Enter your Proton password, authenticator code if enabled, and mailbox password if you use two-password mode. Bareed identifies itself to Proton and sign-in depends on Proton accepting this client. Bareed prompts for extra credentials only when Proton requests them. CAPTCHA requires the system webview (WebView2 on Windows, WKWebView on macOS, WebKitGTK 4.1 on Linux). FIDO2-only sign-in is unsupported. |
| Proton Mail Bridge | Run Bridge on the same computer and enter the address, or choose **Advanced setup → Proton Mail Bridge**. Bareed finds the ports, TLS settings and certificate; use the username and password that Bridge shows. A certificate that nothing on this computer vouches for is shown by its SHA-256 fingerprint before the password is sent. Ports changed in Bridge 3 may have to be typed in. Existing Bridge accounts keep using Bridge. |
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

## License

Bareed is licensed under the [Mozilla Public License 2.0](LICENSE) (MPL-2.0).

Bareed is built with [Slint](https://slint.dev), used under the Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0; **Settings → About Bareed** shows the `AboutSlint` attribution. The bundled Alexandria font (the interface typeface) and Noto Sans Arabic font are under the SIL Open Font License 1.1 (`assets/fonts/Alexandria-OFL.txt`, `assets/fonts/OFL.txt`).

[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) holds the licences of every crate that ships in Bareed. Every installer and app bundle carries it, and **Settings → About Bareed → Open-source licences** shows it. It also carries Microsoft's WebView2 SDK licence for the WebView2 loader that `webview2-com-sys` links into the Windows build; `xtask/src/nuget.rs` pins the exact NuGet package and checks it against the crate. Pull requests that change `Cargo.lock`, Dependabot's included, get the file regenerated and committed to their branch by the *Third-party notices* workflow; otherwise run `cargo xtask notices` and commit the result. CI runs `cargo xtask notices --check`, which fails when the file is stale or when a dependency's licence is not on the allowlist in `xtask/src/notices.rs`: no GPL, AGPL or LGPL, except Slint's tri-licence, which Bareed takes under its royalty-free option.
