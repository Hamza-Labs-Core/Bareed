# Publishing Bareed

Releases run in GitHub Actions. Nothing is built or signed on a maintainer's machine.

1. Bump the version in Cargo.toml, Cargo.lock and packaging/Info.plist, and increase CFBundleVersion. Optionally add release notes as `packaging/notes/vX.Y.Z.md`; without them GitHub generates notes from the commits.
2. Commit, push to main, then tag and push the tag: `git tag vX.Y.Z && git push origin vX.Y.Z`.
3. The Release workflow (`.github/workflows/release.yml`) then:
   - builds and tests Windows, macOS and Linux through the Desktop workflow: unit tests, a smoke start, packaging, the setup program and a test install into a throwaway home;
   - checks the tag is on main and matches Cargo.toml;
   - writes SHA256SUMS.txt and publishes the five setup files with it as the GitHub release;
   - signs `website/release.json` with the `BAREED_RELEASE_KEY` secret, points `website/index.html` and `website/ar/index.html` at the new downloads, commits both to main;
   - deploys the website to Cloudflare.

Every step is a `cargo xtask` command (`xtask/src/main.rs`); run `cargo xtask` to list them. They work the same locally, e.g. `cargo xtask setup windows-x64 --test` then `cargo xtask test-setup windows-x64`. On Windows build from a Visual Studio x64 developer prompt with libclang. The ignored native window test (`cargo test --release --locked -- --include-ignored`) needs an unlocked interactive desktop, so Windows CI skips it.

## Windows code signing

The Windows app (`Bareed.exe`) and the setup program are Authenticode-signed with the owner's Certum open-source code-signing certificate, timestamped by `http://time.certum.pl`. Its key lives in Certum SimplySign (cloud). `packaging/simplysign.ps1` installs a pinned SimplySign Desktop on the Windows runner, logs in with the organisation secrets `CERTUM_USERNAME` (the SimplySign account) and `CERTUM_TOTP_SECRET` (the seed of the SimplySign mobile app's one-time codes), and finds the certificate in the runner's certificate store. `cargo xtask setup windows-x64` then signs `Bareed.exe` before the setup embeds it, and signs the setup. A later step checks both signatures and timestamps. This happens before the checksums and the update feed are made, so they describe the signed files.

The SimplySign installer comes from the Actions cache, which `.github/workflows/certum-cache.yml` keeps filled on main, and from `files.certum.eu` only when it is not there. A signed build takes it at the start of the Windows job, long before it signs, because GitHub may delete the entry during the build, and warns when there was none. It then asks Certum for up to 3 minutes, and if that fails, again when it signs: 6 tries, about 7 minutes when Certum is silent and never more than 10. Its pinned SHA-256 and its signature are checked before every installation; a file that fails is deleted and downloaded again. Tag only when the Certum cache workflow has passed on main for the last merge. When it fails, Certum did not answer or the cache was not saved: run it again first. GitHub pauses its daily run after 60 days without activity in the repository.

Signing runs only for tag releases and manual dry runs, never for pull requests. If login or signing fails, the release fails: it never publishes unsigned Windows files. To test signing without releasing, run the Release workflow by hand on a branch with **publish** off (or the Desktop workflow with **sign** on); the signed setup and app are kept as workflow artifacts.

## Update signing

Bareed 0.5.3 and later read `https://bareed.hamzalabs.dev/release.json`, verified with `packaging/release.pub`. Its private key exists only as the `BAREED_RELEASE_KEY` repository secret; `cargo xtask keygen FILE` made it.

Bareed 0.5.2 and earlier read `update.json`, verified with `packaging/update.pub`. That key is protected by Windows DPAPI for the original signing account at %LOCALAPPDATA%\BareedRelease\update.dpapi and never leaves that machine. `update.json` points old copies at a release whose setup handles their upgrade, re-signed there with `cargo xtask sign-legacy DIR` (DIR holds that release's downloads; run it with Cargo.toml at the same version). It points at 0.6.10: the 0.5.3 bridge setup could not retry a folder still in use and needed PowerShell for the Start menu shortcut, so old copies failed to update through it. Once updated, they follow `release.json`. Do not commit or upload update.dpapi.
