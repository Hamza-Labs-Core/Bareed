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

## Automatic Outlook Inbox rules

Open **Outlook Inbox rules** from the folder sidebar. Outlook runs these rules on arriving messages even when Bareed is closed. On-demand browser rules are separate. Opening the dialog requests no permissions. Each personal or Family mailbox grants access individually.

- **Allow reading rules** opens an MSAL popup for delegated `MailboxSettings.Read` and reads all pages of the [Inbox rules collection](https://learn.microsoft.com/en-us/graph/api/mailfolder-list-messagerules?view=graph-rest-1.0).
- **Allow managing rules** separately requests `MailboxSettings.ReadWrite` for [creation](https://learn.microsoft.com/en-us/graph/api/mailfolder-post-messagerules?view=graph-rest-1.0), [editing](https://learn.microsoft.com/en-us/graph/api/messagerule-update?view=graph-rest-1.0) and [removal](https://learn.microsoft.com/en-us/graph/api/messagerule-delete?view=graph-rest-1.0). Both grants cover mailbox settings beyond rules. Mail sign-in still requests only the mail and standard identity scopes.
- Allow popups and use the same account. Each attempt uses an isolated [in-memory MSAL cache](https://learn.microsoft.com/en-us/entra/msal/javascript/browser/caching). Session storage holds a temporary popup indicator so a reload can recover the mailbox. If you close the Microsoft popup, choose **Cancel permission request** before trying again. The popup times out after five minutes. Closing the dialog ends this editing session without revoking Microsoft consent. **Refresh rules** reloads rules and folder choices together. Review any new change before confirming.
- Every change needs review and confirmation. New rules start disabled at the end of the list. Use one sender address, one subject phrase or both, with mark-as-read, a move to a resolved eligible top-level folder or both. You can stop later rules, change values, enable or disable, move one place past another supported rule, or remove the rule. Removal leaves messages in place. Use Outlook for exceptions, forwarding, deletion actions, unsupported fields and locked rules. Unresolved or ambiguous moves stay locked.
- Before writing a move rule, Bareed checks the destination’s exact name, role and parent against a fresh folder list and reads the [folder](https://learn.microsoft.com/en-us/graph/api/mailfolder-get?view=graph-rest-1.0) and mailbox root directly. A folder moved under Deleted Items may keep its ID. Missing or ambiguous special-folder IDs block moves.
- Bareed compares the ordered list and existing target again before submission. This is optimistic verification. Outlook can still change between requests. A conflict needs a refresh and a new decision. Bareed never retries writes. If the result is uncertain or the confirmation refresh fails, inspect Outlook before acting again. A new permission grant never submits a pending change.

Microsoft documents [dynamic delegated consent](https://learn.microsoft.com/en-us/entra/identity-platform/consent-types-developer#incremental-and-dynamic-user-consent) and [MSAL popup token acquisition](https://learn.microsoft.com/en-us/entra/msal/javascript/browser/acquire-token). These describe supported flows. **No production SPA redirect URI was verified as configured.** The addresses above are registration requirements. This change neither configures a registration nor confirms live consent, mailbox behavior or deployment. CI uses simulated identity and Graph responses for the permission boundaries, cancellation, paging, conflicts, verification, failure recovery and Arabic layout. Validate the actual registration and behavior separately before activation.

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

## Privacy and limits

- The browser talks directly to Microsoft for authentication and Graph mail operations, including search terms. There is no Bareed mail server, sync database, remote image loading or analytics. The reader displays plain text and downloads files on request. Open downloaded files only if you trust them.
- The language preference uses local storage. MSAL and the account-scoped draft use session storage. Drafts and file bytes are unencrypted in the tab and subject to browser quotas and tab restoration. Closing a tab or clearing site data can lose recovery and pending confirmation data. **Sign out** clears only the active account’s MSAL cache and local draft. If you signed in as a different person after a session expired, the previous account’s cache and draft remain in the tab. Sign-out leaves Microsoft’s own login session and other tabs alone. Use a private browser profile on a shared device.
- One active account, one local draft per account, top-level folders, plain text, To and Reply only. Existing Outlook Drafts are readable. Editing server drafts, nested folders, rich text, inline images, offline mailbox sync, shared or organizational accounts and desktop-only tools remain outside this version.
- Outgoing attachments total at most 2 MiB before encoding. Incoming file attachments are offered up to 25 MiB each by declared size. Item and reference attachments and larger upload sessions are unsupported. Mailbox policy can impose further limits.
- Before public release, validate the registered redirect and consent, token renewal, Outlook search, reply threading, file operations and eventual Sent visibility with a separately authorized test account in each supported browser.
- Before enabling rule management, verify sender address readback and priority changes on an authorized personal test mailbox. Graph documents a writable `sequence` but does not promise how adjacent priorities shift. Bareed sends one PATCH and checks the full order. If priorities are duplicated or the result is unclear, inspect and repair the order in Outlook before refreshing. Never retry an ambiguous change.
