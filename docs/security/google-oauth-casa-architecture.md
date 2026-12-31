# Bareed — Google OAuth Architecture & ADA-CASA AL1 Evidence Packet

- **Application:** Bareed Desktop Mail, Calendar, Contacts & Tasks Client (Windows, macOS, Linux)
- **Publisher:** Hamza Labs Core (`https://bareed.hamzalabs.dev`)
- **Google Cloud Project:** `723948517322` (`bareed-517615`)
- **Privacy Policy:** `https://bareed.hamzalabs.dev/privacy` ([website/privacy.html](../../website/privacy.html))
- **Source Repository:** `https://github.com/Hamza-Labs-Core/Bareed`
- **Last Verified Against Code:** 20 December 2026 (`main`)

---

## 1. Executive Summary (Local-Only Native Client — Zero Backend Server)

Bareed is a **100% local, native Rust desktop application** with **no backend servers**. Every Google OAuth sign-in, token refresh, token revocation, IMAP/SMTP session, and Gmail filter API call occurs **directly between the user's computer and Google's endpoints over TLS**.

- **Zero server-side storage or transmission:** Hamza Labs Core does not operate any API server, OAuth proxy, database, sync relay, or logging service that receives, stores, or processes Google user data, OAuth tokens, or email content.
- **Zero telemetry / analytics / crash uploads:** Bareed contains no analytics SDKs, ad SDKs, or telemetry pipelines.
- **Only Hamza Labs Core endpoint contacted:** Static signed release feed `https://bareed.hamzalabs.dev/release.json` ([`src/update.rs`](../../src/update.rs)) containing public version metadata and release signatures — no account ID, email address, OAuth token, or user payload is sent.

---

## 2. Data-Flow Diagram

```text
+-------------------------------------------------------------------+
| User's Computer (Windows / macOS / Linux)                         |
|                                                                   |
|  +-----------------------+     Loopback 127.0.0.1:<ephemeral>     |
|  | System Web Browser    | <------------------------------------> |
|  | (accounts.google.com) |      Auth Code + PKCE (S256)           |
|  +-----------------------+                                        |
|                                                                   |
|  +-------------------------------------------------------------+  |
|  | Bareed Native Desktop Binary (Rust)                         |  |
|  |  - Local Profile Store: RocksDB + Fernet AEAD encryption    |  |
|  |  - Master Key: OS Vault (Windows DPAPI w/ entropy /         |  |
|  |    macOS Keychain / Linux Secret Service), zeroized in RAM  |  |
|  |  - Attachment Previews: isolated OS-sandboxed child process |  |
|  +-----+-----------------------------+--------------------+----+  |
+--------|-----------------------------|--------------------|-------+
         |                             |                    |
         | Direct TLS (HTTPS)          | Direct TLS         | Static GET only
         | Token exchange / refresh /  | IMAP XOAUTH2 (993) | (no user/auth data)
         | revoke + Gmail Filters API  | SMTP XOAUTH2 (465) |
         v                             v                    v
+-------------------+      +----------------------+   +-----------------------------+
| Google Endpoints  |      | Gmail Mail Servers   |   | bareed.hamzalabs.dev        |
| oauth2.googleapis |      | imap.gmail.com       |   | /release.json (static file) |
| gmail.googleapis  |      | smtp.gmail.com       |   | + GitHub Releases installers|
+-------------------+      +----------------------+   +-----------------------------+
```

---

## 3. Requested Google OAuth Scopes & Justification

| Scope | When Requested | Exact Purpose | Code Reference |
|---|---|---|---|
| `openid`, `email` | Default sign-in | Identify the signed-in Gmail address and validate `id_token` issuer (`accounts.google.com`) and `email_verified == true`. | [`src/provider/google.rs`](../../src/provider/google.rs) |
| `https://mail.google.com/` | Default sign-in | Standard Gmail IMAP (`imap.gmail.com:993`) and SMTP (`smtp.gmail.com:465`) authentication via XOAUTH2 so users can read, search, organize, compose, and send Gmail locally. | [`src/provider/google.rs`](../../src/provider/google.rs) |
| `https://www.googleapis.com/auth/gmail.settings.basic` | Optional incremental opt-in (only when user opens/reconnects Gmail filter management in Rules, or opens **Automatic replies** and chooses **Reconnect**) | Read, create, update, and delete the user's own Gmail server filters (`users.settings.filters`), read and update the user's own automatic replies (`users.settings.vacation`), and list labels directly against `gmail.googleapis.com`. Paired with `include_granted_scopes=true`. | [`src/provider/google.rs`](../../src/provider/google.rs), [`src/provider/server/gmail.rs`](../../src/provider/server/gmail.rs) |

All use of Google API data complies with the **Google API Services User Data Policy**, including the **Limited Use** requirements (disclosed in [`website/privacy.html`](../../website/privacy.html)).

---

## 4. OWASP ASVS / CASA AL1 Control Evidence Matrix

| Control Area | Bareed Implementation & Evidence | Code / CI Reference |
|---|---|---|
| **OAuth 2.0 Native Client (RFC 8252)** | System browser sign-in (never embedded WebView), CSPRNG 32-byte PKCE verifier (`getrandom`) with `S256` challenge, random `state`, ephemeral loopback listener on `127.0.0.1`, strict `id_token` issuer/audience/`email_verified` validation, and `Zeroizing` buffers for secrets. | [`src/provider/oauth.rs`](../../src/provider/oauth.rs), [`src/provider/google.rs`](../../src/provider/google.rs) |
| **Token & Data-at-Rest Protection** | Local RocksDB profile encrypts stored credentials and message data with authenticated encryption (Fernet: AES-128-CBC + HMAC-SHA256). Vault key is sealed by the OS credential store: Windows DPAPI (`CryptProtectData` with `CRYPTPROTECT_UI_FORBIDDEN` and context entropy `dev.hamzalabs.bareed/vault/dpapi/v1`), macOS Keychain, or Linux Secret Service. Keys and tokens are zeroized in memory (`zeroize`). | [`src/vault.rs`](../../src/vault.rs), [`src/store.rs`](../../src/store.rs) |
| **Token Revocation & Deletion** | Removing a Google account deletes local mail/tokens and directly posts the refresh token to `https://oauth2.googleapis.com/revoke`. Users can also revoke access at `myaccount.google.com/connections`. | [`src/provider/google.rs`](../../src/provider/google.rs) (`revoke`) |
| **Transport Security** | All Google OAuth, Gmail API, IMAP, and SMTP connections enforce TLS (HTTPS / IMAPS / SMTPS). Remote message images are blocked by default for junk, untrusted/spoofed senders, or failed auth checks, and never send cookies or follow redirects. | [`src/provider/net.rs`](../../src/provider/net.rs), [`src/pictures.rs`](../../src/pictures.rs) |
| **Sandboxed Untrusted Content** | Attachment previews run in dedicated per-file child processes locked down with OS sandboxes (Windows AppContainer + Job Object memory/UI limits, macOS Seatbelt sandbox, Linux Landlock + seccomp-bpf) with zero network access. | [`src/viewers/child.rs`](../../src/viewers/child.rs), [`src/viewers/tests/reach.rs`](../../src/viewers/tests/reach.rs) |
| **Static Analysis (SAST) & Supply Chain** | GitHub CodeQL (`Analyze (rust)` and `Analyze (javascript-typescript)`) runs automatically on every PR and `main`. Dependencies are pinned via `Cargo.lock` (`--locked` builds in CI) with automated license/notice auditing (`notices.yml`). | [`.github/workflows/desktop.yml`](../../.github/workflows/desktop.yml), [`.github/workflows/notices.yml`](../../.github/workflows/notices.yml) |
| **Release Integrity & Signing** | Release binaries and the update feed (`release.json`) are cryptographically signed in CI; the updater verifies signatures before offering or installing updates. | [`.github/workflows/release.yml`](../../.github/workflows/release.yml), [`src/update.rs`](../../src/update.rs) |
| **Web / Cloud Backend Controls (ASVS V3/V4/V14 Server Controls)** | **Not Applicable (N/A):** Bareed has no web application backend, no multi-tenant API server, no session cookies, and no server-side storage of Google user data. | Architecture diagram (§2) |

---

## 5. Lab & Google Verification Notes

1. **For Google Trust & Safety (Local-Only Exemption Request):** Share this document and `https://bareed.hamzalabs.dev/privacy` confirming zero server-side transfer/storage of restricted scope data.
2. **For an ADA-Authorized Lab (TAC Security AL1 SAQ, if required by Google):** State upfront that Bareed is a **native, local-only Rust desktop client with no cloud backend**, supply the latest GitHub CodeQL SARIF report + `Cargo.lock` dependency audit as SAST/SCA artifacts, and mark server-only web DAST controls (cookies, server HTTP headers, cloud tenancy) as N/A per §2 and §4.
