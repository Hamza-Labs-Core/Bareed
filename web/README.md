# Bareed web mailbox

A standalone English and Arabic browser client for a personal Microsoft account with an Outlook mailbox, including Microsoft 365 Personal and Family. Each family member signs in to their own mailbox. This package shares the website logo and Arabic font and follows the [desktop Graph provider](../src/provider/graph.rs) for folders, draft submission and Sent verification. It runs independently of the desktop profile, update feed and website deployment.

## Run the browser tests

Use Node 24 and npm from this directory in a full checkout. The Web mailbox workflow runs these commands on Linux.

```sh
npm ci
npm audit --omit=dev
npm run build
npx playwright install --with-deps chromium firefox webkit
npm test -- --browser=all
```

CI packs [wrangler.jsonc](wrangler.jsonc) and the production `dist/` into one archive, extracts it in a clean directory and checks the host configuration, empty client ID, bundled scripts and license notices. Playwright serves that copy with local Wrangler at `http://localhost:4173` and checks the actual routes, response bodies and headers. Running `npm test` directly serves the local build with the same configuration.

Leave the committed [config.json](public/config.json) empty for this run. The unconfigured test checks that build as shipped. Other tests intercept the configuration request to supply a synthetic client ID. Playwright routes the Microsoft identity pages, token exchange and Graph calls inside each browser context. It blocks unexpected external requests and service workers. The real MSAL client and redirect bridge run in Chromium, Firefox and WebKit. No cloud account, credentials or registration are required. Test code stays outside the Vite entries.

CI saves screenshots of synthetic mail as the **synthetic-mailbox** artifact. The tests cover consent denial, opening and paging Inbox, custom folders, search, text rendering, downloads, recoverable errors, mobile navigation in both directions, composing and replying, attachment upload, reload recovery, failed uploads, quota limits, uncertain submission and sign-out. These checks cannot verify a tenant's registration, actual Outlook behavior or delivery.

## Run against a registered client

1. Use a Microsoft identity application that accepts personal Microsoft accounts and has a **Single-page application** platform. Register the exact redirect URI `https://app.bareed.hamzalabs.dev/redirect.html`. For Vite development use `http://localhost:5173/redirect.html`.
2. Enable delegated Microsoft Graph permissions `Mail.ReadWrite` and `Mail.Send`. MSAL uses the consumers authority, authorization code flow with PKCE and its standard identity scopes. No application permission, implicit flow, client secret or desktop registration is required. Only the public application (client) ID belongs in the browser.
3. For development put that ID in the `clientId` field of `public/config.json` and run `npm run dev -- --strictPort`. Keep local configuration out of commits. Empty or invalid IDs leave sign-in disabled.

## Deploy the checked archive manually

CI never deploys the mailbox. Only a successful **Web mailbox** push run on `main` uploads `bareed-web-<commit SHA>`. Download that artifact for the reviewed commit and unzip it into an empty directory outside the checkout. The archive includes everything Wrangler needs to serve the site. Keep the repository root Wrangler configuration, desktop site and update feed separate.

1. Run `tar -xzf bareed-web.tar.gz` in that directory. Confirm the extracted `wrangler.jsonc` targets only `bareed-web` at `app.bareed.hamzalabs.dev`. Both workers.dev and preview URLs are disabled.
2. In the extracted `dist/config.json` replace the empty `clientId` string with the public SPA application ID from the registration above. Leave the source and original archive unchanged. Anyone can read this file. Never include credentials or tokens.
3. Only when authorized to publish, confirm the intended Cloudflare account and that the hostname is available or already assigned to this mailbox. From the extracted directory with Node 24 and authenticated Wrangler access, run `npx wrangler@4.177.0 deploy --config ./wrangler.jsonc`. This publishes only `dist/` and can provision [custom domain DNS and TLS](https://developers.cloudflare.com/workers/configuration/routing/custom-domains/). No build or repository checkout is needed.
4. Verify HTTPS responses before signing in. Both `/` and `/index.html` must serve the mailbox and deny framing. The [single internal rewrite](public/_redirects) handles only the root. Expect direct 200 responses for `/redirect.html` (bridge HTML) and `/config.json` (JSON), and 404 for `/redirect` and unknown paths. Check `Cache-Control: no-store` on both documents and the JSON.

Keep the [response headers](public/_headers) intact. The [MSAL redirect bridge](https://learn.microsoft.com/en-us/entra/msal/javascript/browser/redirect-bridge) must allow same-origin framing, preserve the authentication fragment and omit Cross-Origin-Opener-Policy. The mailbox allows frames from its own origin, `https://login.microsoftonline.com` and `https://login.live.com` for silent authentication. Avoid analytics, third-party scripts, service workers and zone rules that change these responses.

## Using the mailbox

- Select Inbox or a top-level folder, then a message. Search with Enter across the mailbox. Quotes and backslashes turn into spaces. An empty search returns to the folder. A throttled read can retry once after a wait of up to five seconds. Longer delays require a later manual retry. Use Refresh for new mail. Opening a message leaves its read flag unchanged.
- Choose **New message** or **Reply**. Check the recipient addresses, including any Reply-To addresses. Separate plain email addresses with commas. Bareed checks that the addresses on the Outlook draft match the editor before submission. Close the editor to keep a single local draft for the active account. **Recover draft** restores the text and files after a reload in the same tab. Finish or discard that draft before starting another.
- Only **Send** creates an Outlook draft or reply and uploads the selected files. A preparation error can leave a partial draft in Outlook. Inspect Drafts before trying again. Discarding a local draft leaves Outlook untouched.
- If Outlook rejects submission with HTTP 400 or 401, the text and files stay editable. Sign in again if prompted. Retrying without edits checks that the Outlook draft still has the same ID, recipients and [change key](https://learn.microsoft.com/en-us/graph/api/resources/message?view=graph-rest-1.0). Local edits create a fresh draft on the next send and leave the earlier copy in Outlook. If Outlook changed the original, check it there before continuing.
- Submission records the [immutable message ID](https://learn.microsoft.com/en-us/graph/outlook-immutable-id) locally before handing off to Graph. After acceptance, Bareed makes up to four Sent lookups if the copy is missing. **Confirmed in Sent** requires the same ID in Sent Items with `isDraft` false. This confirms an Outlook copy, not receipt by the destination. If the check fails or the response is lost, reopen the draft and choose **Check Sent**. It only reads the mailbox. Check Sent, Outbox and Drafts in Outlook before manually starting another message. There is no automatic resubmission.

## Folder rules

Open **Rules** under the folder list, or **Create rule** in an open message. Rules are made and run here, on demand. They never run in the background, and Bareed doesn't create Outlook inbox rules ([messageRule](https://learn.microsoft.com/en-us/graph/api/resources/messagerule?view=graph-rest-1.0)). No permission beyond `Mail.ReadWrite` and `Mail.Send` is requested.

- A rule names one top-level folder and matches all or any of its conditions, unless an exception matches. Conditions and exceptions check the sender or a To address (exact address or exact domain), subject text and whether Outlook reports an attachment. Actions set the read state, set or clear the flag and move to one other folder. Deleted, Junk, Drafts, Sent, Outbox and search folders can be neither source nor destination. Rules can't delete, forward or send.
- Matching follows [src/rules.rs](../src/rules.rs). Rules run in order on the message as it was found, until a matching rule stops the rest. Invisible, full-width and compatibility characters in an address never match their ordinary letters, and a rule can't be saved with them. Ordinary letters of other scripts that look alike are different letters. Two matching rules that move a message to different folders leave it alone, where the desktop moves it twice. If Outlook leaves out a detail a rule needs, the message is left alone.
- **Preview** only reads. It checks the newest messages in the chosen folder, at most four pages of 50, and lists each message with its actions. It says whether older messages were left unchecked. Any change to the rules or folder discards the preview.
- **Apply** warns that an interrupted run loses its result and that there is no undo, asks for confirmation and uses a preview once. Before each message Bareed reads it again and skips it unless its [change key](https://learn.microsoft.com/en-us/graph/api/resources/message?view=graph-rest-1.0), folder, state and matched details are all unchanged. Outlook documents no conditional update for messages, so a change in the moment between that read and the write can't be excluded. Marks are [updated](https://learn.microsoft.com/en-us/graph/api/message-update?view=graph-rest-1.0) first, then the message is [moved](https://learn.microsoft.com/en-us/graph/api/message-move?view=graph-rest-1.0). Each answer must show the same [immutable ID](https://learn.microsoft.com/en-us/graph/outlook-immutable-id), the requested state and the destination folder.
- Changes are never retried. The run stops at the first refusal, throttling, lost response or answer that doesn't match. **Stop after this message** lets the current message finish, move included, and starts no other. The result counts applied, skipped, refused, partly applied, uncertain and not attempted messages. Check partly applied and uncertain messages in Outlook. There is no undo. Keep the tab open during a run. Closing or reloading it ends the run and loses the result. A second tab can't run rules for the same account at the same time in the same browser.
- Rules stay in this tab's session storage, separately for each account, unencrypted and with the addresses and text they contain. Closing the tab can lose them. **Sign out** warns, then deletes the active account's rules. If the stored list can't be read exactly, none of it runs.
- **Export** writes the desktop's `bareed-rules` version 1 JSON. **Import** reads that format up to 256 KiB and 100 rules. Imported rules start turned off. A rule with anything unsupported, such as another condition or action, a pattern, subfolders, no specific folder or a folder that is missing or ambiguous, is left out whole and listed by name. Sieve and Outlook rule files are desktop-only.
- [hasAttachments](https://learn.microsoft.com/en-us/graph/api/resources/message?view=graph-rest-1.0) is false for a message with only inline attachments. **No attachments** matches such a message.

The browser tests use a synthetic mailbox. They cover previews without writes, order, stop, exceptions, lookalike addresses, missing details, changed messages, refused, lost and misdirected moves, throttling, stopping during a write, two tabs competing for the same account, the scan limit, sign-out, import, export and Arabic on a phone. Before public release, check with a separately authorized test account that a real move keeps the immutable ID and returns the destination folder. Until Outlook answers that way, runs stop as uncertain after the first move.

## Privacy and limits

- The browser talks directly to Microsoft for authentication and Graph mail operations, including search terms. There is no Bareed mail server, sync database, remote image loading or analytics. The reader displays plain text and downloads files on request. Open downloaded files only if you trust them.
- The language preference uses local storage. MSAL and the account-scoped draft use session storage. Drafts and file bytes are unencrypted in the tab and subject to browser quotas and tab restoration. Closing a tab or clearing site data can lose recovery and pending confirmation data. **Sign out** clears only the active account’s MSAL cache and local draft. If you signed in as a different person after a session expired, the previous account’s cache and draft remain in the tab. Sign-out leaves Microsoft’s own login session and other tabs alone. Use a private browser profile on a shared device.
- One active account, one local draft per account, top-level folders, plain text, To and Reply only. Existing Outlook Drafts are readable. Editing server drafts, nested folders, rich text, inline images, offline mailbox sync, shared or organizational accounts and desktop-only tools remain outside this version.
- Outgoing attachments total at most 2 MiB before encoding. Incoming file attachments are offered up to 25 MiB each by declared size. Item and reference attachments and larger upload sessions are unsupported. Mailbox policy can impose further limits.
- Before public release, validate the registered redirect and consent, token renewal, Outlook search, reply threading, file operations and eventual Sent visibility with a separately authorized test account in each supported browser.
