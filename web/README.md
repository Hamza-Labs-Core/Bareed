# Bareed web mailbox

A standalone English and Arabic browser client for a personal Microsoft account with an Outlook mailbox, including Microsoft 365 Personal and Family. Each family member signs in to their own mailbox. This package shares the website logo and Arabic font and follows the [desktop Graph provider](../src/provider/graph.rs) for folders, draft submission and Sent verification. It runs independently of the desktop profile, update feed and website deployment.

## Run the browser tests

Use Node 24 and npm from this directory in a full checkout. The Web mailbox workflow runs these commands on Linux.

```sh
npm ci
npm run build
npx playwright install --with-deps chromium
npm test
```

The test runner serves the production build on `http://localhost:4173`. Leave the committed [config.json](public/config.json) empty for this run. The unconfigured test checks that build as shipped. Other tests intercept the configuration request to supply a synthetic client ID. Playwright routes the Microsoft identity pages, token exchange and Graph calls inside each browser context. It blocks unexpected external requests and service workers. The real MSAL client and redirect bridge run in Chromium. No cloud account, credentials or registration are required. Test code stays outside the Vite entries.

CI saves screenshots of synthetic mail as the **synthetic-mailbox** artifact. The tests cover consent denial, opening and paging Inbox, custom folders, search, text rendering, downloads, recoverable errors, mobile navigation in both directions, composing and replying, attachment upload, reload recovery, failed uploads, quota limits, uncertain submission and sign-out. These checks cannot verify a tenant's registration, actual Outlook behavior or delivery.

## Run against a registered client

1. Use a dedicated origin with HTTPS, or localhost for development. The build expects the origin root. Use a Microsoft identity application that accepts personal Microsoft accounts and has a **Single-page application** platform. Register the exact redirect URI, including the path and port. For Vite development this is `http://localhost:5173/redirect.html`. For a hosted build use `https://<mail-host>/redirect.html`.
2. Enable delegated Microsoft Graph permissions `Mail.ReadWrite` and `Mail.Send`. MSAL uses the consumers authority, authorization code flow with PKCE and its standard identity scopes. No application permission, implicit flow, client secret or desktop registration is required. Only the public application (client) ID belongs in the browser.
3. For development put that ID in the `clientId` field of `public/config.json` and run `npm run dev -- --strictPort`. Keep local configuration out of commits. Empty or invalid IDs leave sign-in disabled.
4. For hosting, build with the checked-in empty configuration and supply the ID in `dist/config.json` at deployment time. Serve only `dist/` as static files on the dedicated origin. Serve `/redirect.html` as its own HTML document and `/config.json` as JSON. Preserve the redirect path and fragment. Avoid caches for these files and the main HTML. Keep scripts and fonts local, omit analytics and third-party scripts, and exclude the [MSAL redirect bridge](https://learn.microsoft.com/en-us/entra/msal/javascript/browser/redirect-bridge) from Cross-Origin-Opener-Policy headers. Allow same-origin frames for silent authentication on that page. Restrict framing of the mailbox itself with a response header such as `Content-Security-Policy: frame-ancestors 'none'`.

This repository does not publish the mailbox. Do not point the existing website workflow or Wrangler configuration at this build.

## Using the mailbox

- Select Inbox or a top-level folder, then a message. Search with Enter across the mailbox. Clear the search to return to the folder. Use Refresh for new mail. Opening a message leaves its read flag unchanged.
- Choose **New message** or **Reply**. Check the recipient addresses, including any Reply-To addresses. Separate multiple addresses with commas. Close the editor to keep a single local draft for the active account. **Recover draft** restores the text and files after a reload in the same tab. Finish or discard that draft before starting another.
- Only **Send** creates an Outlook draft or reply and uploads the selected files. A preparation error can leave a partial draft in Outlook. Inspect Drafts before trying again. Discarding a local draft leaves Outlook untouched.
- Submission records the [immutable message ID](https://learn.microsoft.com/en-us/graph/outlook-immutable-id) locally before handing off to Graph. An accepted request alone does not establish success. **Confirmed in Sent** requires the same ID in Sent Items with `isDraft` false. This confirms an Outlook copy, not receipt by the destination. If the check fails or the response is lost, reopen the draft and choose **Check Sent**. It only reads the mailbox. Check Sent, Outbox and Drafts in Outlook before manually starting another message. There is no automatic resubmission.

## Privacy and limits

- The browser talks directly to Microsoft for authentication and Graph mail operations, including search terms. There is no Bareed mail server, sync database, remote image loading or analytics. The reader displays plain text and downloads files on request. Open downloaded files only if you trust them.
- The language preference uses local storage. MSAL and the account-scoped draft use session storage. Drafts and file bytes are unencrypted in the tab and subject to browser quotas and tab restoration. Closing a tab or clearing site data can lose recovery and pending confirmation data. **Sign out** clears Bareed's tab cache and drafts. It leaves Microsoft’s own login session and other tabs alone. Use a private browser profile on a shared device.
- One active account, one local draft per account, top-level folders, plain text, To and Reply only. Existing Outlook Drafts are readable. Editing server drafts, nested folders, rich text, inline images, offline mailbox sync, shared or organizational accounts and desktop-only tools remain outside this version.
- Outgoing attachments total at most 2 MiB before encoding. Incoming file attachments are offered up to 25 MiB each by declared size. Item and reference attachments and larger upload sessions are unsupported. Mailbox policy can impose further limits.
- Before public release, validate the registered redirect and consent, token renewal, Outlook search, reply threading, file operations and eventual Sent visibility with a separately authorized test account. Other browser engines still need testing.
