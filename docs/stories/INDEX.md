# Bareed — Feature Parity Story Implementation Index

> Every story below is a standalone, TDD-ready implementation plan grounded in Bareed's current `main` codebase (RocksDB + Fernet vault, Slint 1.19.1, `maktab-kit`, single `.po` EN/AR catalog, redacted `tracing` allowlist).
>
> Source audit: [Outlook Parity Audit](https://lawh.hamzalabs.dev/p/hamza-labs/outlook-parity-audit) and GitHub `parity`-labeled issues (`P0`–`P3`).

## Reconciled P0 Parity Stories (Must Ship First)

| Story | Issue | Status | Summary |
|---|---|---|---|
| [P0-76](P0-76-undo-send.md) | [#76](https://github.com/Hamza-Labs-Core/Bareed/issues/76) | Ready to build | Give senders a configurable 0–10s window to cancel delivery before provider submission |
| [P0-77](P0-77-check-names-and-risky-reply-warnings.md) | [#77](https://github.com/Hamza-Labs-Core/Bareed/issues/77) | Ready to build | Check names (`Ctrl+K`) and warn before risky sends (external, reply-all, missing attachment, large list) |
| [P0-78](P0-78-accessible-pane-navigation-and-mail-status.md) | [#78](https://github.com/Hamza-Labs-Core/Bareed/issues/78) | Ready to build | `F6` / `Shift+F6` pane cycling, accessible mail list rows, and screen-reader status announcements |
| [P0-79](P0-79-backup-and-restore-local-mail.md) | [#79](https://github.com/Hamza-Labs-Core/Bareed/issues/79) | Ready to build | Encrypted portable backup & verified restore of local mail before removing an account |

*(Closed/superseded P0/P1 issues: [#75](https://github.com/Hamza-Labs-Core/Bareed/issues/75) completed by #68 + #214; [#80](https://github.com/Hamza-Labs-Core/Bareed/issues/80) completed by #71.)*

## Next Up (P1 Parity Stories)

- [#81](https://github.com/Hamza-Labs-Core/Bareed/issues/81) — Complete local body search, scopes and saved queries
- [#84](https://github.com/Hamza-Labs-Core/Bareed/issues/84) — Filter mail by people, flags, folders and dates
- [#215](https://github.com/Hamza-Labs-Core/Bareed/issues/215) — Persist in-memory pending actions so none are lost when Bareed closes
