# Publishing Bareed

Releases run in GitHub Actions. Nothing is built or signed on a maintainer's machine.

1. Bump the version in Cargo.toml, Cargo.lock and packaging/Info.plist, and increase CFBundleVersion. Optionally add release notes as `packaging/notes/vX.Y.Z.md`; without them GitHub generates notes from the commits.
2. Commit, push to main, then tag and push the tag: `git tag vX.Y.Z && git push origin vX.Y.Z`.
3. The Release workflow (`.github/workflows/release.yml`) then:
   - checks the tag is on main and matches Cargo.toml;
   - builds and tests Windows, macOS and Linux through the Desktop workflow: unit tests, a smoke start, packaging, the setup program and a test install into a throwaway home;
   - signs the Windows app and setup in a job that builds nothing (see below), then installs, updates and uninstalls the signed setup on a clean runner;
   - takes exactly five setup files, and stops at any other or missing one or when the Windows setup is not the one that was signed. It publishes them with SHA256SUMS.txt as the GitHub release. Installed copies update with the plain setups, the website links to the archives;
   - signs `website/release.json` with the `BAREED_RELEASE_KEY` secret, points `website/index.html` and `website/ar/index.html` at the new downloads and pushes both to `release/vX.Y.Z-feed`.
4. Open a PR from that branch and merge it once its checks pass. The merge deploys the website to Cloudflare.

Running a failed release again is safe. If the release was published already, its files are checked against its SHA256SUMS.txt and used as they are. If a cancelled run left only a draft for the tag, the run deletes the draft and publishes again. It stops at a draft that a person made, at several drafts, and at a published release without checksums (`packaging/release.sh`, tested by `packaging/release-test.sh`).

The build and feed steps are `cargo xtask` commands (`xtask/src/main.rs`); run `cargo xtask` to list them. They work the same locally, e.g. `cargo xtask setup windows-x64 --test` then `cargo xtask test-setup windows-x64`. On Windows build from a Visual Studio x64 developer prompt with libclang. The ignored native window test (`cargo test --release --locked -- --include-ignored`) needs an unlocked interactive desktop, so Windows CI skips it.

## Windows code signing

The Windows app (`Bareed.exe`) and the setup program are Authenticode-signed with the owner's Certum open-source code-signing certificate, timestamped by `http://time.certum.pl`. Its key lives in Certum SimplySign (cloud). The Windows build has no signing secret: it hands over the setup, the app and the uninstaller as the artifact `unsigned-windows`. The job `sign` starts none of them. There `packaging/simplysign.ps1` installs a pinned SimplySign Desktop, logs in with the organisation secrets `CERTUM_USERNAME` (the SimplySign account) and `CERTUM_TOTP_SECRET` (the seed of the SimplySign mobile app's one-time codes), and finds the certificate in the runner's certificate store. It signs `Bareed.exe` and `BareedUninstall.exe`, `packaging/swap-app.py` puts them in the place of the unsigned ones inside the setup, and then the setup is signed. The job `test` checks all signatures and timestamps again. This happens before the checksums and the update feed are made, so they describe the signed files. Pull requests exchange the app in the setup in the same way, without signatures.

The SimplySign installer comes from the Actions cache, which `.github/workflows/certum-cache.yml` keeps filled on main, and from `files.certum.eu` only when it is not there. When it is not there, the signing job warns and asks Certum: 6 tries, about 7 minutes when Certum is silent and never more than 10. Its pinned SHA-256 and its signature are checked before every installation; a file that fails is deleted and downloaded again. Tag only when the Certum cache workflow has passed on main for the last merge. When it fails, Certum did not answer or the cache was not saved: run it again first. GitHub pauses its daily run after 60 days without activity in the repository.

Signing runs only for tag releases and manual dry runs, never for pull requests. If login or signing fails, the release fails: it never publishes unsigned Windows files. To test signing without releasing, run the Release workflow by hand on a branch with **publish** off; the signed setup is kept as the workflow artifact `windows-x64`.

## Update signing

Bareed 0.5.3 and later read `https://bareed.hamzalabs.dev/release.json`, verified with `packaging/release.pub`. Its private key exists only as the `BAREED_RELEASE_KEY` repository secret; `cargo xtask keygen FILE` made it.

Bareed 0.5.2 and earlier read `update.json`, verified with `packaging/update.pub`. That key is protected by Windows DPAPI for the original signing account at %LOCALAPPDATA%\BareedRelease\update.dpapi and never leaves that machine. `update.json` points old copies at a release whose setup handles their upgrade, re-signed there with `cargo xtask sign-legacy DIR` (DIR holds that release's downloads; run it with Cargo.toml at the same version). It points at 0.6.10: the 0.5.3 bridge setup could not retry a folder still in use and needed PowerShell for the Start menu shortcut, so old copies failed to update through it. Once updated, they follow `release.json`. Do not commit or upload update.dpapi.
