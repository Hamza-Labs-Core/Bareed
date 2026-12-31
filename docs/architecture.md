# Bareed architecture: one Rust program

Bareed is a single Rust program. Nothing in the app, its installer or its
updates needs Python, a browser runtime or any other interpreter.

## What changes

Before this work (0.4 and earlier) the app kept mail, rules, the calendar and the window in Rust,
but every network operation ran `desktop_transport.py`, plus about 1,500
lines of Python in `bareed/`, through a private Python install. People had to
run "Setup mail providers" before they could connect a mailbox. A Flask
browser client (`bareed/app.py`, `static/`, `run.py`) was still in the
repository, unused.

After this work:

- The network code is Rust, inside the same `bareed-desktop` binary.
- The Python bridge, the Flask client, its static files and the provider setup
  scripts are deleted.
- The installer ships one executable, and connecting a mailbox needs no setup
  step.

## Processes

```
bareed-desktop                 UI thread (Slint) + reader + local/network queues
  └─ bareed-desktop --provider  one short-lived process per network job
```

Each network job (sign-in, sync, the outgoing change queue, send, folder
create, calendar/people/tasks, settings lookup) runs `bareed-desktop
--provider`. It exchanges one JSON message per line on stdin and stdout, the
same protocol `jobs.rs` uses today.

Why keep a separate process when everything is Rust:

- **Closing never waits on the network.** A stalled TLS handshake or a server
  that stops answering cannot be cancelled from another thread with blocking
  sockets. Killing a process can. On Windows the job object kills it when
  Bareed closes. On macOS and Linux it exits when its stdin pipe closes.
- **Memory returns to the system** after every job. Parsing a large mailbox
  never inflates the long-running UI process.
- **A parser bug in untrusted mail can only crash the worker**, never the
  window or the database. The worker never opens RocksDB. Only the UI process
  writes the profile, so the database's thread-safety rules stay in one place.

Starting the same binary in provider mode skips Slint, the tray and RocksDB, so
it starts in milliseconds and uses a few MB.

## Modules

```
src/provider/
  mod.rs        entry point: read the request, dispatch, emit events, report errors
  net.rs        TLS (rustls; system roots via webpki-roots; pinned Proton Bridge
                certificate) and the HTTP agent (ureq: no redirects, timeouts)
  bridge.rs     finds Proton Mail Bridge on this computer and settles which
                certificate to pin before a password is sent
  oauth.rs      Microsoft sign-in: authorization code + PKCE, system browser,
                loopback redirect; token refresh
  graph.rs      Microsoft Graph: folders, delta sync, change queue, send,
                calendar view, contacts, To Do
  imap.rs       IMAP client: STARTTLS/TLS, LOGIN, LIST, EXAMINE/SELECT,
                UID SEARCH/FETCH/STORE/MOVE/COPY, CREATE
  smtp.rs       SMTP client: EHLO, STARTTLS, AUTH PLAIN/LOGIN,
                delivery-certainty rules
  mime.rs       read messages (mail-parser), sanitize HTML (ammonia), build
                outgoing mail (mail-builder)
  autoconfig.rs ISP autoconfig, then .well-known, then Mozilla's ISPDB
```

IMAP and SMTP are small hand-written clients over rustls, not async crates.
Bareed needs a narrow set of commands, and owning them keeps behaviour Bareed
already relies on:

- moves confirm the destination UID (UIDPLUS/COPYUID);
- flag changes are confirmed from the server's answer;
- send failures stay split into "safe to retry" and "check Sent before
  resending".

## Credentials

- Passwords and Microsoft tokens live in the account record, which the store
  encrypts with the profile key in the system keychain or DPAPI. There is no
  separate token cache file.
- Before a job, the provider refreshes the access token if it expires within
  two minutes. When Microsoft issues new tokens, the first event the worker
  sends is `{"credentials": {...}}`. The UI process merges it into the account
  record in a transaction before handling anything else.
- Removing an account deletes its tokens with the rest of its data.
- Upgrading on Windows: Bareed 0.4 kept Microsoft sign-ins in a DPAPI-protected
  MSAL cache (`msal-<client id>` in the profile). On open, the store copies the
  matching refresh token of each Outlook account that has none into the
  account record, once. On macOS and Linux the old cache sat in the keychain
  under msal-extensions' names, so those accounts sign in again.

## Not carried over

The Python provider also handled scheduled sending (SMTP FUTURERELEASE and
Graph deferred delivery), IMAP and SMTP XOAUTH2, and appending a copy to an
IMAP Sent folder. Only the retired browser client could turn these on; the
desktop app never set them, so nothing a desktop user had stops working. They
return with the desktop features that need them.

## Microsoft sign-in

1. Bind a loopback listener on a random port (IPv4, and IPv6 when available).
2. Open the system browser at `login.microsoftonline.com/common/oauth2/v2.0/authorize`
   with PKCE (S256), a random `state`, `prompt=select_account` and the typed
   address as `login_hint`.
3. Accept the redirect to `http://localhost:PORT`, check `state` and exchange
   the code. Wait at most three minutes.
4. Read the account's object and tenant IDs from the ID token (the identity
   used to recognize a reconnect), then the address from `/me`.

This uses Bareed's built-in public client ID, so nobody enters an application
ID.

## Tests

Every Python behaviour that moves gets a Rust test, and the Python suites that
cover provider behaviour become Rust tests. Network tests run against loopback
fixtures written in Rust, so `cargo test` needs nothing else installed.

- **IMAP and SMTP fixtures:**
  - STARTTLS with a generated certificate (rcgen), pinned like Proton Bridge;
  - logging in only after TLS;
  - offline rule replay after a restart;
  - MOVE with COPYUID;
  - an unretained flag;
  - refused recipients, and a connection lost after DATA (uncertain).
- **Graph fixture (local HTTP):**
  - delta paging and deletions;
  - an expired delta cursor (410) restarting the folder;
  - the send status (202, otherwise uncertain);
  - a 5xx error versus a connection that never opened;
  - token refresh and credential hand-back.
- **Sign-in:** PKCE and `state` checks, the loopback redirect and error
  callbacks, and reading the ID token.
- **MIME:** plain and HTML bodies, HTML stripped of scripts and remote images,
  attachments, encoded headers, a broken charset, the Proton identity key and
  category flags.
- **Autoconfig:** XML parsing, refusing plaintext servers, refusing private
  addresses, and the size limit.
- **Existing tests stay:** the stalled-server window test and the threading
  stress tests.
- **Upgrade:** an old DPAPI token cache hands its refresh token to the right
  account, and never replaces a sign-in Bareed already holds.

## Order of work

1. The provider entry point and protocol, the IMAP/SMTP/Proton path and its
   fixtures. This replaces the Python Bridge fixture test.
2. Microsoft sign-in and Graph.
3. Autoconfig.
4. Delete the Python bridge, the Flask client, `static/`, the provider setup
   scripts and the Python tests. The installer and CI stop shipping Python.
5. README, a review, and a release.

Release tooling is the Rust `xtask` crate (`cargo xtask`), run by the Release
workflow on every `v*` tag. The repository has no Python or shell scripts.
See packaging/RELEASING.md.
