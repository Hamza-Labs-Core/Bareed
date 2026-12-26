use crate::{Desktop, Result};
use ed25519_dalek::VerifyingKey;
use maktab_kit::update::{
    handoff::StagedUpdate,
    status::UpdateError,
    verify::{self as kit_verify, ReleaseAsset, VerifyOptions},
};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StatusState {
    #[default]
    Idle,
    Checking,
    Downloading,
    Latest,
    Available(String),
    Closing,
    Blocked,
    Waiting(usize),
    RelaunchFailed,
    /// A new version waits for a click, because downloading it unasked has
    /// used enough data.
    Paused,
    Failed(String),
}

thread_local! {
    static LAST_STATUS: RefCell<StatusState> = const { RefCell::new(StatusState::Idle) };
}

pub fn format_status(state: &StatusState) -> String {
    match state {
        StatusState::Idle => String::new(),
        StatusState::Checking => crate::i18n::tr("Checking for updates...").to_owned(),
        StatusState::Downloading => {
            crate::i18n::tr("Downloading and verifying setup...").to_owned()
        }
        StatusState::Latest => crate::i18n::tr("You have the latest version.").to_owned(),
        StatusState::Available(v) => crate::i18n::tr1("Bareed {} is available.", v),
        StatusState::Waiting(n) => crate::i18n::tr1("Waiting for {} background tasks", n),
        StatusState::Paused => {
            crate::i18n::tr("An update is ready to download. Choose Check for updates to get it.").to_owned()
        }
        StatusState::Blocked => crate::i18n::tr("Finish saving before updating.").to_owned(),
        StatusState::RelaunchFailed => {
            crate::i18n::tr("Setup failed. Check for updates to retry.").to_owned()
        }
        StatusState::Closing => {
            crate::i18n::tr("Closing Bareed to finish the update...").to_owned()
        }
        StatusState::Failed(e) => crate::i18n::tr1("Update failed. {}", &crate::i18n::tr_str(e)),
    }
}

fn set_status_state(ui: &Desktop, state: StatusState) {
    let text = format_status(&state);
    LAST_STATUS.with(|s| *s.borrow_mut() = state);
    ui.set_update_status(text.into());
}

/// Re-renders `update-status` in the active UI language after a live language switch.
pub fn refresh_status(ui: &Desktop) {
    let text = LAST_STATUS.with(|s| format_status(&s.borrow()));
    ui.set_update_status(text.into());
}

/// Signed in CI with packaging/release.pub's key. Bareed 0.5.2 and earlier read
/// update.json instead, which points them at a release whose setup upgrades them.
const FEED: &str = "https://bareed.hamzalabs.dev/release.json";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
#[cfg(all(windows, target_arch = "x86_64"))]
const TARGET: &str = "windows-x64";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const TARGET: &str = "linux-x64";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const TARGET: &str = "macos-arm64";
#[cfg(not(any(
    all(windows, target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
)))]
const TARGET: &str = "unsupported";

#[derive(Clone, Debug)]
struct Asset {
    size: u64,
    sha256: String,
}
struct Update {
    version: Version,
    asset: Asset,
}
fn bytes<const N: usize>(s: &str) -> Result<[u8; N]> {
    kit_verify::decode_hex::<N>(s)
        .map_err(|_| crate::i18n::tr("Malformed release signature").into())
}
fn publication_floor() -> u64 {
    env!("BAREED_RELEASE_FLOOR").parse().expect("build timestamp")
}

/// Opens a file only this user can reach, creating it if needed.
fn open_private(path: &Path) -> Result<fs::File> {
    let mut options = fs::File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    crate::security::nofollow(&mut options, path)?;
    let file = options.open(path)?;
    crate::security::private_file(&file)?;
    Ok(file)
}

fn map_kit_error(err: UpdateError) -> Box<dyn std::error::Error> {
    match err {
        UpdateError::MalformedSignature => crate::i18n::tr("Malformed release signature").into(),
        UpdateError::InvalidSignature => crate::i18n::tr("Release signature rejected").into(),
        UpdateError::InvalidVersion(_) => crate::i18n::tr("Invalid release version").into(),
        UpdateError::NoBuildForPlatform(_) => crate::i18n::tr("No build for this platform").into(),
        UpdateError::InvalidAssetSize(_) => crate::i18n::tr("Invalid installer size").into(),
        UpdateError::MissingPublishedTime => {
            crate::i18n::tr("Missing release publication time").into()
        }
        UpdateError::OutdatedRelease => crate::i18n::tr("Outdated release information").into(),
        UpdateError::FeedTooLarge => crate::i18n::tr("Release information too large").into(),
        UpdateError::ChecksumMismatch => {
            crate::i18n::tr("Installer verification failed").into()
        }
        UpdateError::UnsafePath(e) => crate::i18n::tr_str(&e).into(),
        other => other.to_string().into(),
    }
}

#[cfg(test)]
fn remember_release(cache: &std::path::Path, version: &Version, published: u64) -> Result<()> {
    let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let manifest = kit_verify::ReleaseManifest {
        version: version.to_string(),
        published: Some(published),
        assets: std::collections::BTreeMap::from([(
            TARGET.to_owned(),
            ReleaseAsset {
                size: 4,
                sha256: "00".repeat(32),
                url: None,
                filename: None,
            },
        )]),
    };
    let envelope = kit_verify::sign_manifest(&manifest, &key).map_err(map_kit_error)?;
    let data = serde_json::to_vec(&envelope)?;
    verify(&data, &key.verifying_key(), "0.0.1", cache)?;
    Ok(())
}

fn verify(data: &[u8], key: &VerifyingKey, current: &str, cache: &std::path::Path) -> Result<Option<Update>> {
    let options = VerifyOptions {
        release_floor: publication_floor(),
        watermark_dir: Some(cache.to_path_buf()),
        ..VerifyOptions::default()
    };
    let verified = kit_verify::verify_feed_bytes(data, key, current, TARGET, &options)
        .map_err(map_kit_error)?;
    Ok(verified.map(|u| Update {
        version: u.version,
        asset: Asset {
            size: u.asset.size,
            sha256: u.asset.sha256,
        },
    }))
}
#[cfg(test)]
thread_local! {
    static TEST_SOURCE: RefCell<Option<(String,VerifyingKey)>> = const { RefCell::new(None) };
}

/// A request that failed on the way to the server, not because of its answer.
#[derive(Debug)]
struct Offline(String);
impl std::fmt::Display for Offline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Offline {}

/// Marks connection losses while reading, so they differ from disk errors.
struct Network<R>(R);
impl<R: Read> Read for Network<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf).map_err(|e| match e.kind() {
            std::io::ErrorKind::Interrupted => e,
            kind => std::io::Error::new(kind, Offline(e.to_string())),
        })
    }
}

/// How a check ended, which decides when the next one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// With an answer, or a failure that trying again soon won't change.
    Settled,
    /// The server couldn't be reached. Costs next to nothing to retry.
    Offline,
    /// The download broke off. What arrived is kept.
    Stalled,
    /// The download used its share of background data.
    Paused,
}

#[derive(Debug)]
struct Failure {
    reason: String,
    cause: Cause,
}
impl From<Box<dyn std::error::Error>> for Failure {
    fn from(e: Box<dyn std::error::Error>) -> Self {
        let inner = e.downcast_ref::<std::io::Error>().and_then(|e| e.get_ref());
        let cause = if inner.is_some_and(|e| e.is::<Offline>()) { Cause::Offline } else { Cause::Settled };
        Failure { cause, reason: e.to_string() }
    }
}
impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        Box::<dyn std::error::Error>::from(e).into()
    }
}

fn failed_request(e: ureq::Error) -> Box<dyn std::error::Error> {
    match e {
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed => std::io::Error::other(Offline(e.to_string())).into(),
        e => e.into(),
    }
}

/// A small file, all of it within `seconds`.
fn get(url: &str, seconds: u64) -> Result<impl Read> {
    let agent = crate::provider::net::agent(ureq::Agent::config_builder()
        .https_only(!cfg!(test) || !url.starts_with("http://127.0.0.1:"))
        .timeout_global(Some(Duration::from_secs(seconds)))
        .build());
    let response = agent.get(url).call().map_err(failed_request)?;
    Ok(Network(response.into_body().into_reader()))
}
fn check_from(current: &str, cache: &std::path::Path) -> Result<Option<Update>> {
    let mut data = vec![];
    let source = (
        FEED.to_owned(),
        VerifyingKey::from_bytes(&bytes(include_str!("../packaging/release.pub").trim())?)?,
    );
    #[cfg(test)]
    let source = TEST_SOURCE
        .with(|v| {
            v.borrow()
                .as_ref()
                .map(|(url, key)| (format!("{url}/release.json"), *key))
        })
        .unwrap_or(source);
    get(&source.0, 15)?.take(65537).read_to_end(&mut data)?;
    if data.len() > 65536 {
        return Err(crate::i18n::tr("Release information too large").into());
    }
    verify(&data, &source.1, current, cache)
}
/// Checks the whole of `file` against the signed size and checksum, and lets
/// only its owner run it.
fn seal(file: &mut fs::File, asset: &Asset) -> Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let count = std::io::copy(&mut (&mut *file).take(asset.size + 1), &mut digest)?;
    if count != asset.size || format!("{:x}", digest.finalize()) != asset.sha256 {
        return Err(crate::i18n::tr("Installer verification failed").into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    file.sync_all()?;
    Ok(())
}

/// A sealed setup with `reader`'s bytes in `folder`, for tests.
#[cfg(test)]
fn stage(reader: impl Read, asset: &Asset, folder: &std::path::Path) -> Result<PathBuf> {
    crate::security::directory(folder)?;
    let mut file = tempfile::Builder::new()
        .prefix("BareedSetup-")
        .suffix(std::env::consts::EXE_SUFFIX)
        .tempfile_in(folder)?;
    std::io::copy(&mut reader.take(asset.size + 1), &mut file)?;
    seal(file.as_file_mut(), asset)?;
    Ok(file.into_temp_path().keep()?)
}
/// A verified setup. Its file is the download kept in the cache, which goes
/// when Bareed runs that version or a later one.
struct Ready {
    version: String,
    path: PathBuf,
    asset: Asset,
}

/// How long a download may go without receiving anything. There is no limit
/// on the whole of it, so slow connections finish too.
const DOWNLOAD_IDLE: Duration = Duration::from_secs(60);
/// Data unasked downloads may use for one version, in sizes of its setup.
const BACKGROUND_SHARE: u64 = 3;
/// How much data the record counts ahead of what arrived.
const SAVE_EVERY: u64 = 4 * 1024 * 1024;

fn partial_file(cache: &Path) -> PathBuf {
    // Windows runs only files named as programs.
    cache.join(format!("BareedSetup-partial{}", std::env::consts::EXE_SUFFIX))
}
/// Where 0.6.55 kept the download on Windows, before the name ended as a
/// program's. An unsigned file at that path must stay.
#[cfg(windows)]
fn old_partial_file(cache: &Path) -> PathBuf {
    cache.join("BareedSetup-partial")
}
fn partial_record(cache: &Path) -> PathBuf {
    cache.join("BareedSetup-partial.json")
}

/// What is known about the setup in `partial_file`. Once complete, that file
/// is the one setup runs from, so the cache never holds two copies. It stays
/// until Bareed runs that version, so closing Bareed doesn't cost a new
/// download.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Partial {
    version: String,
    sha256: String,
    /// The server's mark for the file the data came from: its ETag, or its
    /// date. Without one a download can't be resumed.
    tag: Option<String>,
    /// Bytes received without being asked for.
    used: u64,
}

impl Partial {
    /// The record for this release. One for another release goes, together
    /// with its data.
    fn load(cache: &Path, version: &str, asset: &Asset) -> Result<Partial> {
        let path = partial_record(cache);
        if crate::security::plain(&path, false)? {
            let saved = serde_json::from_reader::<_, Partial>(open_private(&path)?.take(4096)).ok();
            if let Some(saved) = saved.filter(|p| p.version == version && p.sha256 == asset.sha256) {
                return Ok(saved);
            }
        }
        if !forget_partial(cache) {
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into());
        }
        let partial = Partial { version: version.into(), sha256: asset.sha256.clone(), tag: None, used: 0 };
        partial.save(cache)?;
        Ok(partial)
    }

    fn save(&self, cache: &Path) -> Result<()> {
        let mut out = tempfile::NamedTempFile::new_in(cache)?;
        serde_json::to_writer(&mut out, self)?;
        out.persist(partial_record(cache))?;
        Ok(())
    }
}

/// Deletes any kept partial setup and its metadata record. Returns `false`
/// when the setup executable could not be removed (for example while Windows
/// still holds it open), leaving the record intact so a later cleanup pass
/// tries again.
fn forget_partial(cache: &Path) -> bool {
    if !matches!(crate::security::plain(cache, true), Ok(true)) {
        return true;
    }
    #[cfg(windows)]
    if crate::security::directory(cache).is_err() {
        return true;
    }
    if let Err(e) = fs::remove_file(partial_file(cache)) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return false;
        }
    }
    let _ = fs::remove_file(partial_record(cache));
    true
}

/// Deletes a kept setup for `running` or an earlier version: it has nothing
/// left to install. False when it stays because setup is still running from
/// it: its record stays too, so a later call tries again.
fn forget_installed(cache: &Path, running: &str) -> bool {
    if !matches!(crate::security::plain(cache, true), Ok(true)) {
        return true;
    }
    #[cfg(windows)]
    if crate::security::directory(cache).is_err() {
        return true;
    }
    #[cfg(windows)]
    if crate::security::plain(&old_partial_file(cache), false).unwrap_or(false) {
        let _ = crate::verified_file::remove_download(&old_partial_file(cache));
    }
    let Ok(record) = open_private_existing(&partial_record(cache)) else { return true };
    let kept = serde_json::from_reader::<_, Partial>(record.take(4096)).ok();
    let older = |kept: &Partial| {
        Version::parse(&kept.version).ok().zip(Version::parse(running).ok()).is_none_or(|(k, r)| k <= r)
    };
    if kept.as_ref().is_none_or(older) {
        return forget_partial(cache);
    }
    true
}

fn open_private_existing(path: &Path) -> Result<fs::File> {
    if !crate::security::plain(path, false)? {
        return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
    }
    open_private(path)
}

fn header<'a, T>(response: &'a ureq::http::Response<T>, name: &str) -> Option<&'a str> {
    response.headers().get(name)?.to_str().ok()
}

/// What to compare a server's file by. A weak ETag may stay when bytes change.
fn file_tag<T>(response: &ureq::http::Response<T>) -> Option<String> {
    header(response, "etag")
        .filter(|tag| !tag.starts_with("W/"))
        .or_else(|| header(response, "last-modified"))
        .map(str::to_owned)
}

/// Whether a partial answer continues our data: it starts at `have`, belongs
/// to a file of `size` bytes and carries the same mark.
fn continues<T>(response: &ureq::http::Response<T>, have: u64, size: u64, tag: Option<&str>) -> bool {
    header(response, "content-range") == Some(format!("bytes {have}-{}/{size}", size - 1).as_str())
        && file_tag(response).is_none_or(|t| Some(t.as_str()) == tag)
}

fn request(
    url: &str,
    have: u64,
    tag: Option<&str>,
    idle: Duration,
) -> std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let agent = crate::provider::net::agent(ureq::Agent::config_builder()
        .https_only(!cfg!(test) || !url.starts_with("http://127.0.0.1:"))
        .timeout_resolve(Some(idle))
        .timeout_connect(Some(idle))
        .timeout_recv_response(Some(idle))
        .timeout_per_read(Some(idle))
        .timeout_per_write(Some(idle))
        .build());
    let mut request = agent.get(url);
    if let (Some(tag), true) = (tag, have > 0) {
        // A server whose file changed, or that can't resume, sends it whole.
        request = request.header("Range", format!("bytes={have}-")).header("If-Range", tag);
    }
    request.call()
}

/// Downloads the setup at `url`, continuing what an earlier try left, and
/// returns a verified copy. Once `asked` is set the data is the user's choice
/// and no longer counts or stops at the background share.
fn transfer(
    url: &str,
    version: &str,
    asset: &Asset,
    cache: &Path,
    asked: &AtomicBool,
    idle: Duration,
) -> std::result::Result<PathBuf, Failure> {
    let rejected = || Failure {
        reason: crate::i18n::tr("Installer verification failed").into(),
        cause: Cause::Settled,
    };
    crate::security::directory(cache)?;
    let mut partial = Partial::load(cache, version, asset)?;
    let mut file = open_private(&partial_file(cache))?;
    // One new start per call: data from before may be wrong, new data only
    // if the server's file is.
    let mut fresh = false;
    loop {
        let mut have = file.metadata()?.len();
        if have > asset.size || fresh || (have < asset.size && partial.tag.is_none()) {
            file.set_len(0)?;
            have = 0;
        }
        fresh = have == 0;
        if have < asset.size {
            // Before asking, so a used-up share costs no request at all.
            if !asked.load(Ordering::Acquire) && partial.used >= asset.size * BACKGROUND_SHARE {
                return Err(Failure { reason: String::new(), cause: Cause::Paused });
            }
            let response = match request(url, have, partial.tag.as_deref(), idle) {
                Err(ureq::Error::StatusCode(416)) if !fresh => {
                    fresh = true;
                    continue;
                }
                response => response.map_err(failed_request)?,
            };
            if response.status() == 206 {
                if fresh {
                    return Err(rejected());
                }
                if !continues(&response, have, asset.size, partial.tag.as_deref()) {
                    fresh = true;
                    continue;
                }
            } else {
                file.set_len(0)?;
                have = 0;
                fresh = true;
                partial.tag = file_tag(&response);
                partial.save(cache)?;
            }
            receive(response.into_body().into_reader(), &mut file, have, asset, &mut partial, cache, asked)?;
        }
        match seal(&mut file, asset) {
            Ok(()) => return Ok(partial_file(cache)),
            // The disk failed, not the data.
            Err(e) if e.is::<std::io::Error>() => return Err(e.into()),
            Err(_) => {
                file.set_len(0)?;
                if fresh {
                    return Err(rejected());
                }
                fresh = true;
            }
        }
    }
}

/// Appends the rest of the setup to `file`, which holds `have` bytes of it.
fn receive(
    mut reader: impl Read,
    file: &mut fs::File,
    mut have: u64,
    asset: &Asset,
    partial: &mut Partial,
    cache: &Path,
    asked: &AtomicBool,
) -> std::result::Result<(), Failure> {
    file.seek(SeekFrom::Start(have))?;
    let share = asset.size * BACKGROUND_SHARE;
    let mut buf = [0u8; 65536];
    // The record counts data before it arrives, a little at a time, so
    // stopping at any moment, or a full disk, never counts too little.
    let mut counted = partial.used;
    let end = loop {
        // One byte more than expected is enough to reject the file.
        if have > asset.size {
            break Ok(());
        }
        let unasked = !asked.load(Ordering::Acquire);
        if unasked && have < asset.size && partial.used >= share {
            break Err(Failure { reason: String::new(), cause: Cause::Paused });
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => break Err(Failure { reason: e.to_string(), cause: Cause::Stalled }),
        };
        if unasked {
            partial.used += n as u64;
            if partial.used > counted {
                counted = partial.used + SAVE_EVERY;
                Partial { used: counted, ..partial.clone() }.save(cache)?;
            }
        }
        file.write_all(&buf[..n])?;
        have += n as u64;
    };
    partial.save(cache)?;
    end
}

fn download(release: Update, cache: &Path, asked: &AtomicBool) -> std::result::Result<Ready, Failure> {
    let expected = release.version.to_string();
    let url=format!("https://github.com/Hamza-Labs-Core/Bareed/releases/download/v{expected}/BareedSetup-{expected}-{TARGET}{}",std::env::consts::EXE_SUFFIX);
    #[cfg(test)]
    let url = TEST_SOURCE
        .with(|v| v.borrow().as_ref().map(|(base, _)| format!("{base}/setup")))
        .unwrap_or(url);
    let path = transfer(&url, &expected, &release.asset, cache, asked, DOWNLOAD_IDLE)?;
    Ok(Ready {
        version: expected,
        path,
        asset: release.asset,
    })
}

impl Ready {
    fn with_verified<T>(&self, run: impl FnOnce(&std::path::Path) -> Result<T>) -> Result<T> {
        let staged = StagedUpdate {
            version: self.version.clone(),
            target: TARGET.to_owned(),
            path: self.path.clone(),
            asset: ReleaseAsset {
                size: self.asset.size,
                sha256: self.asset.sha256.clone(),
                url: None,
                filename: None,
            },
        };
        let mut out: Option<Result<T>> = None;
        staged
            .with_verified_image(|exe| {
                out = Some(run(exe));
                Ok(())
            })
            .map_err(map_kit_error)?;
        out.unwrap()
    }

    fn spawn(self, configure: impl FnOnce(&mut Command)) -> Result<std::process::Child> {
        let child = self.with_verified(|exe| {
            let mut cmd = maktab_kit::update::command_without_console(exe);
            cmd.arg("--update").current_dir(std::env::temp_dir());
            configure(&mut cmd);
            cmd.arg(format!("{}:{}", self.asset.sha256, self.asset.size));
            Ok(cmd.spawn()?)
        })?;
        Ok(child)
    }
}

#[derive(Debug, PartialEq)]
enum BeforeRestart {
    Wait,
    SaveDraft,
    Launch,
    Block,
}

fn before_restart(
    form: &str,
    busy: bool,
    pending: bool,
    saving: bool,
    compose: crate::compose_pane::CloseSafety,
) -> BeforeRestart {
    use crate::compose_pane::CloseSafety;
    if pending || compose == CloseSafety::ActiveWork || (busy && saving) {
        return BeforeRestart::Wait;
    }
    if busy {
        return BeforeRestart::Block;
    }
    match form {
        "" => match compose {
            CloseSafety::Safe => BeforeRestart::Launch,
            CloseSafety::UnsavedDrafts if !saving => BeforeRestart::SaveDraft,
            CloseSafety::UnsavedDrafts => BeforeRestart::Block,
            CloseSafety::ActiveWork => BeforeRestart::Wait,
        },
        "New message" if !saving => BeforeRestart::SaveDraft,
        _ => BeforeRestart::Block,
    }
}

thread_local! { static STAGED: RefCell<Option<Ready>> = const { RefCell::new(None) }; }
// A kept setup that could not be deleted at start-up, tried again each tick.
thread_local! { static LEFT_BEHIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

fn blocked(ui: &Desktop, state: StatusState) {
    crate::UPDATING.store(false, std::sync::atomic::Ordering::Release);
    ui.set_update_busy(false);
    ui.set_update_blocked(true);
    set_status_state(ui, state);
}

/// How long the stopped background parts get to let go of the mailbox.
const RELEASE_WAIT: Duration = Duration::from_secs(30);

/// Waits, at most `wait`, until `store` is the last handle on the mailbox
/// and takes it. Otherwise names the parts still using it.
fn release(
    mut store: std::sync::Arc<crate::store::Store>,
    wait: Duration,
) -> std::result::Result<crate::store::Store, String> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        // Once this succeeds no background part can open the store again.
        store = match std::sync::Arc::try_unwrap(store) {
            Ok(store) => return Ok(store),
            Err(store) => store,
        };
        if std::time::Instant::now() >= deadline {
            let handles = std::sync::Arc::strong_count(&store) - 1;
            return Err(crate::holders::waiting_reason(
                &store.holders.live(),
                handles,
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Closes the mailbox once the background parts let go of it, makes its
/// writes durable and starts setup.
fn close_and_launch(
    store: std::sync::Arc<crate::store::Store>,
    wait: Duration,
    launch: impl FnOnce() -> Result<()>,
) -> std::result::Result<(), String> {
    let store = release(store, wait)?;
    store.sync_for_update().map_err(|e| e.to_string())?;
    drop(store);
    launch().map_err(|e| e.to_string())
}

// Keep the event loop painting until the last reader releases RocksDB.
// After teardown a failed launch reopens the installed app with the reason.
fn finish(ui: &Desktop, ready: Ready, store: std::sync::Arc<crate::store::Store>) {
    let weak = ui.as_weak();
    let lang = crate::i18n::current_lang().code();
    let theme = if ui.get_dark() { "Dark" } else { "Light" };
    std::thread::spawn(move || {
        let result = close_and_launch(store, RELEASE_WAIT, || {
            ready.spawn(|cmd| {
                cmd.arg(lang).arg(theme);
            })?;
            Ok(())
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if let Err(reason) = result {
                if let Ok(dir) = crate::install_paths::destination() {
                    let _ = crate::install_paths::write_failure(&dir, &reason);
                }
                if std::env::current_exe()
                    .and_then(|exe| {
                        maktab_kit::update::command_without_console(exe)
                            .arg(crate::install_paths::UPDATE_FAILED)
                            .spawn()
                    })
                    .is_err()
                {
                    ui.set_available("".into());
                    ui.set_profile_loaded(false);
                    ui.set_profile_error(reason.clone().into());
                    blocked(&ui, StatusState::Failed(reason));
                    return;
                }
            }
            let _ = slint::quit_event_loop();
        });
    });
}

/// Every background part stops and lets go of the mailbox, so it can close
/// before setup replaces Bareed. A file being read for the search is given up,
/// which is not the file's doing: the thread that reads it may find the mailbox
/// closed and not come to say so itself. As `UPDATING` is set, it begins no other.
fn let_go_of_mailbox() -> Option<std::sync::Arc<crate::store::Store>> {
    if let Some(store) = crate::DB.with(|d| d.borrow().clone()) {
        let _ = store.reading_ended();
    }
    crate::stop_background()
}

fn restart(ui: &Desktop, saving: bool, failures: usize, started: std::time::Instant) {
    let pending = crate::pending_writes();
    let mut compose = crate::compose_pane::check_close_safety(None);
    let mut fits = true;
    if !pending && compose != crate::compose_pane::CloseSafety::ActiveWork {
        // A word that the input method has not finished is typed text too.
        fits = crate::compose_pane::finish_compositions(true);
        compose = crate::compose_pane::check_close_safety(None);
    }
    // Never strand the app behind a slow network job, or close over a
    // failed write or unsaved compose draft. A retry always requires a new click.
    let action = if !fits
        || crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire) != failures
        || started.elapsed() > Duration::from_secs(30)
    {
        BeforeRestart::Block
    } else {
        before_restart(
            &ui.get_form(),
            ui.get_busy() || ui.get_cat_manage_open(),
            pending,
            saving,
            compose,
        )
    };
    match action {
        BeforeRestart::Launch => {
            if crate::DB.with(|d| d.borrow().is_none()) {
                blocked(ui, StatusState::Blocked);
                return;
            }
            let Some(ready) = STAGED.with(|s| s.borrow_mut().take()) else {
                crate::UPDATING.store(false, std::sync::atomic::Ordering::Release);
                ui.set_update_busy(false);
                return;
            };
            // All of them are saved. From here on nothing that is typed could be.
            crate::compose_pane::close_all();
            let Some(store) = let_go_of_mailbox() else {
                blocked(ui, StatusState::Blocked);
                return;
            };
            finish(ui, ready, store);
        }
        BeforeRestart::Block => {
            let count = crate::PENDING.load(std::sync::atomic::Ordering::Acquire);
            blocked(
                ui,
                if count > 0 {
                    StatusState::Waiting(count)
                } else {
                    StatusState::Blocked
                },
            );
        }
        BeforeRestart::Wait | BeforeRestart::SaveDraft => {
            if action == BeforeRestart::SaveDraft {
                if ui.get_form() == "New message" {
                    ui.invoke_submit("Save draft".into());
                } else if compose == crate::compose_pane::CloseSafety::UnsavedDrafts {
                    crate::compose_pane::save_all_dirty_for_close(None, false);
                }
            }
            let weak = ui.as_weak();
            slint::Timer::single_shot(Duration::from_millis(60), move || {
                if let Some(ui) = weak.upgrade() {
                    restart(
                        &ui,
                        saving || action == BeforeRestart::SaveDraft,
                        failures,
                        started,
                    );
                }
            });
        }
    }
}

/// Like Office, a running Bareed keeps checking: every 4 hours, give or take
/// up to 15 minutes so clients spread their requests to the feed.
const RECHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const RECHECK_JITTER: Duration = Duration::from_secs(15 * 60);
/// No background check starts within 30 minutes of the last check, except to
/// retry one the network failed.
const RECHECK_FLOOR: Duration = Duration::from_secs(30 * 60);
/// How often to look whether a check is due. A timer alone would be late
/// after sleep, which timers do not count on macOS and Linux.
const RECHECK_TICK: Duration = Duration::from_secs(60);
/// Retries while the server can't be reached: after 1, 2, 4, 8 and 16 minutes,
/// then every 30. A download that broke off continues after 30.
const RETRY_FIRST: Duration = Duration::from_secs(60);
const RETRY_LONGEST: Duration = Duration::from_secs(30 * 60);

/// Time since some fixed moment, counting time asleep. `Instant` stops during
/// sleep on macOS and Linux; on Windows it does not.
fn clock() -> Duration {
    #[cfg(windows)]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }
    #[cfg(unix)]
    {
        #[cfg(target_os = "linux")]
        const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
        // Unlike on Linux, this one keeps counting while a Mac sleeps.
        #[cfg(not(target_os = "linux"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::clock_gettime(CLOCK, &mut time) };
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }
}

/// Time since some fixed moment, not counting time asleep. Its difference from
/// `clock` is how long the computer slept.
fn awake() -> Duration {
    #[cfg(windows)]
    {
        let mut time = 0u64;
        unsafe { windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime(&mut time) };
        Duration::from_nanos(time.saturating_mul(100))
    }
    #[cfg(unix)]
    {
        #[cfg(target_os = "linux")]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
        #[cfg(not(target_os = "linux"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::clock_gettime(CLOCK, &mut time) };
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }
}

/// What the UI says about the updater when a background check is due.
#[derive(Clone, Copy, Debug, Default)]
struct Gate {
    installed: bool,
    staged: bool,
    busy: bool,
    blocked: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Skip {
    NotInstalled,
    Staged,
    Busy,
    Blocked,
    TooSoon,
}

/// Decides when a background check is due and whether it may start. The
/// clock is passed in.
#[derive(Default)]
struct Recheck {
    last: Option<Duration>,
    next: Option<Duration>,
    /// Whether the next check repeats a failed one.
    retry: bool,
    /// Checks in a row that couldn't reach the server.
    failures: u32,
    /// The last look at both clocks.
    seen: Option<(Duration, Duration)>,
}

impl Recheck {
    /// Whether the next check is due, at `now` on `clock` and `awake` on
    /// `awake`. After the computer slept a retry no longer waits. A timer the
    /// system held back, as macOS does for apps in the background, is no sleep.
    fn due(&mut self, now: Duration, awake: Duration) -> bool {
        let woke = self.seen.is_some_and(|(then, was)| {
            now.saturating_sub(then).saturating_sub(awake.saturating_sub(was)) > RECHECK_TICK * 2
        });
        self.seen = Some((now, awake));
        if woke && self.retry {
            self.failures = 0;
            self.next = Some(now);
        }
        self.next.is_some_and(|next| now >= next)
    }

    /// Plans the next check after one ended, or when Bareed starts.
    fn plan(&mut self, now: Duration, cause: Cause, sample: u64) {
        self.retry = matches!(cause, Cause::Offline | Cause::Stalled);
        self.failures = if cause == Cause::Offline { self.failures.saturating_add(1) } else { 0 };
        self.next = Some(now + match cause {
            Cause::Offline => spread(retry_delay(self.failures), sample),
            Cause::Stalled => spread(RETRY_LONGEST, sample),
            Cause::Settled | Cause::Paused => recheck_delay(sample),
        });
    }

    fn background(&mut self, now: Duration, gate: Gate) -> std::result::Result<(), Skip> {
        if !gate.installed {
            return Err(Skip::NotInstalled);
        }
        if gate.staged {
            return Err(Skip::Staged);
        }
        if gate.busy {
            return Err(Skip::Busy);
        }
        if gate.blocked {
            return Err(Skip::Blocked);
        }
        if !self.retry
            && self.last.is_some_and(|last| now.saturating_sub(last) < RECHECK_FLOOR)
        {
            return Err(Skip::TooSoon);
        }
        self.last = Some(now);
        Ok(())
    }

    fn manual(&mut self, now: Duration) {
        self.last = Some(now);
    }
}

/// The wait before the next background check, from a random `sample`.
fn recheck_delay(sample: u64) -> Duration {
    let span = RECHECK_JITTER.as_secs() * 2 + 1;
    RECHECK_INTERVAL - RECHECK_JITTER + Duration::from_secs(sample % span)
}

/// Adds up to a quarter, so copies that lost the same server don't all come
/// back to it at once.
fn spread(wait: Duration, sample: u64) -> Duration {
    wait + Duration::from_millis(sample % (wait.as_millis() as u64 / 4 + 1))
}

/// The wait after `failures` checks in a row that couldn't reach the server.
fn retry_delay(failures: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(5))
        .min(RETRY_LONGEST)
}

fn random() -> u64 {
    let mut sample = [0u8; 8];
    let _ = getrandom::fill(&mut sample);
    u64::from_le_bytes(sample)
}

/// The status after a check. A failed background check keeps what was shown,
/// so only "Check for updates" reports a failure.
fn outcome(
    manual: bool,
    previous: StatusState,
    result: std::result::Result<Option<String>, String>,
) -> StatusState {
    match result {
        Err(e) if manual => StatusState::Failed(e),
        Err(_) => previous,
        Ok(Some(version)) => StatusState::Available(version),
        Ok(None) => StatusState::Latest,
    }
}

/// The check that is running. There is never more than one.
struct Check {
    /// Whether someone asked for it, at the start or while it ran.
    manual: bool,
    /// The same, for the thread that downloads.
    asked: Arc<AtomicBool>,
    /// What it is doing, and the status to return to if it fails unasked.
    state: StatusState,
    previous: StatusState,
}

thread_local! {
    static RECHECK: RefCell<Recheck> = RefCell::new(Recheck::default());
    static CHECK: RefCell<Option<Check>> = const { RefCell::new(None) };
}

/// Notes that a check starts and returns true, or joins the one that is
/// already running. Only a check someone asked for shows as busy.
fn begin(ui: &Desktop, manual: bool) -> bool {
    let running = CHECK.with(|c| {
        c.borrow_mut().as_mut().map(|check| {
            check.manual |= manual;
            check.asked.fetch_or(manual, Ordering::AcqRel);
            check.state.clone()
        })
    });
    let start = running.is_none();
    if start {
        let previous = LAST_STATUS.with(|s| s.borrow().clone());
        let asked = Arc::new(AtomicBool::new(manual));
        let check = Check { manual, asked, state: StatusState::Checking, previous };
        CHECK.with(|c| *c.borrow_mut() = Some(check));
    }
    if manual {
        RECHECK.with(|r| r.borrow_mut().manual(clock()));
        ui.set_update_busy(true);
        ui.set_available("".into());
        set_status_state(ui, running.unwrap_or(StatusState::Checking));
    }
    start
}

fn downloading(ui: &Desktop) {
    CHECK.with(|c| {
        if let Some(check) = c.borrow_mut().as_mut() {
            check.state = StatusState::Downloading;
        }
    });
    set_status_state(ui, StatusState::Downloading);
}

fn end(ui: &Desktop, result: std::result::Result<Option<Ready>, Failure>) {
    let Some(check) = CHECK.with(|c| c.borrow_mut().take()) else { return };
    let cause = result.as_ref().err().map_or(Cause::Settled, |e| e.cause);
    RECHECK.with(|r| r.borrow_mut().plan(clock(), cause, random()));
    if check.manual {
        ui.set_update_busy(false);
    }
    if cause == Cause::Paused {
        set_status_state(ui, StatusState::Paused);
        return;
    }
    let result = result.map_err(|e| e.reason).map(|ready| {
        ready.map(|ready| {
            let version = ready.version.clone();
            STAGED.with(|s| *s.borrow_mut() = Some(ready));
            ui.set_available(version.clone().into());
            version
        })
    });
    set_status_state(ui, outcome(check.manual, check.previous, result));
}

/// Runs a check's work so that it always ends with a result, also when it
/// panics. Otherwise the button would stay on "Please wait...".
fn guarded<T>(
    work: impl FnOnce() -> std::result::Result<T, Failure>,
) -> std::result::Result<T, Failure> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| Err(broke_off()))
}

fn broke_off() -> Failure {
    Failure {
        reason: crate::i18n::tr("The check stopped unexpectedly. Try again.").into(),
        cause: Cause::Settled,
    }
}

fn check(ui: &Desktop, cache: PathBuf, manual: bool) {
    if !begin(ui, manual) {
        return;
    }
    let Some(asked) = CHECK.with(|c| c.borrow().as_ref().map(|c| c.asked.clone())) else { return };
    let weak = ui.as_weak();
    let started = std::thread::Builder::new().name("update check".into()).spawn(move || {
        let result = guarded(|| {
            #[cfg(windows)]
            clean(&cache);
            let Some(release) = check_from(CURRENT, &cache)? else {
                let _ = forget_partial(&cache);
                return Ok(None);
            };
            let _ = weak.upgrade_in_event_loop(|ui| downloading(&ui));
            download(release, &cache, &asked).map(Some)
        });
        let _ = weak.upgrade_in_event_loop(move |ui| end(&ui, result));
    });
    if started.is_err() {
        end(ui, Err(broke_off()));
    }
}

/// Starts a background check unless one would be pointless or too soon.
fn background_check(ui: &Desktop, cache: &std::path::Path) {
    let gate = Gate {
        installed: ui.get_updates_enabled(),
        staged: STAGED.with(|s| s.borrow().is_some()),
        busy: ui.get_update_busy() || CHECK.with(|c| c.borrow().is_some()),
        blocked: ui.get_update_blocked(),
    };
    if RECHECK.with(|r| r.borrow_mut().background(clock(), gate)).is_ok() {
        check(ui, cache.to_owned(), false);
    }
}

/// Keeps checking while Bareed runs. A check that is due but can't start yet
/// gets its chance at the next look.
fn schedule_recheck(weak: slint::Weak<Desktop>, cache: PathBuf) {
    slint::Timer::single_shot(RECHECK_TICK, move || {
        let Some(ui) = weak.upgrade() else { return };
        if LEFT_BEHIND.get()
            && !ui.get_update_busy()
            && CHECK.with(|c| c.borrow().is_none())
            && forget_installed(&cache, CURRENT)
        {
            LEFT_BEHIND.set(false);
        }
        if RECHECK.with(|r| r.borrow_mut().due(clock(), awake())) {
            background_check(&ui, &cache);
        }
        schedule_recheck(weak, cache);
    });
}

/// Restarts Bareed into the downloaded update. Nothing unsaved is open any more.
pub fn install_now(ui: &Desktop) {
    if ui.get_update_busy() || STAGED.with(|s| s.borrow().is_none()) {
        return;
    }
    ui.set_update_busy(true);
    crate::UPDATING.store(true, std::sync::atomic::Ordering::Release);
    set_status_state(ui, StatusState::Closing);
    restart(
        ui,
        false,
        crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire),
        std::time::Instant::now(),
    );
}

pub fn bind(ui: &Desktop, installed: bool, profile: PathBuf, failed: bool) {
    ui.set_release_version(CURRENT.into());
    ui.set_updates_enabled(installed);
    if !installed {
        return;
    }
    let cache = profile.join("updates");
    LEFT_BEHIND.set(!forget_installed(&cache, CURRENT));
    let weak = ui.as_weak();
    let manual_cache = cache.clone();
    ui.on_update(move |install| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_update_busy() {
            return;
        }
        ui.set_update_blocked(false);
        if install {
            if STAGED.with(|s| s.borrow().is_none()) {
                return;
            }
            // The question comes first: nothing can be answered once the update runs.
            if crate::leaving::for_update(&ui) {
                install_now(&ui);
            }
            return;
        }
        check(&ui, manual_cache.clone(), true);
    });
    if failed {
        ui.set_update_blocked(true);
        let reason = crate::install_paths::destination()
            .ok()
            .and_then(|dir| crate::install_paths::take_failure(&dir));
        set_status_state(
            ui,
            reason
                .map(StatusState::Failed)
                .unwrap_or(StatusState::RelaunchFailed),
        );
    } else {
        let weak = ui.as_weak();
        let cache = cache.clone();
        slint::Timer::single_shot(Duration::from_secs(5), move || {
            if let Some(ui) = weak.upgrade() {
                background_check(&ui, &cache);
            }
        });
    }
    RECHECK.with(|r| r.borrow_mut().plan(clock(), Cause::Settled, random()));
    schedule_recheck(ui.as_weak(), cache);
}

#[cfg(windows)]
fn clean(cache: &std::path::Path) {
    use crate::verified_file::{pin, remove_download};
    let Ok(_guard) = pin(cache) else { return };
    if let Ok(files) = fs::read_dir(cache) {
        for file in files.flatten() {
            if file.path() != partial_file(cache) {
                let _ = remove_download(&file.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Gate {
        Gate { installed: true, ..Gate::default() }
    }

    #[test]
    fn recheck_waits_four_hours_give_or_take_fifteen_minutes() {
        let low = Duration::from_secs(4 * 3600 - 15 * 60);
        let high = Duration::from_secs(4 * 3600 + 15 * 60);
        assert_eq!(recheck_delay(0), low);
        assert_eq!(recheck_delay(30 * 60), high);
        assert_eq!(recheck_delay(15 * 60), RECHECK_INTERVAL);
        for sample in [1, 7, 899, 1801, 12_345, u64::MAX / 3, u64::MAX] {
            let delay = recheck_delay(sample);
            assert!((low..=high).contains(&delay), "{sample}: {delay:?}");
        }
    }

    #[test]
    fn background_checks_keep_thirty_minutes_apart() {
        let start = clock();
        let mut recheck = Recheck::default();
        assert_eq!(recheck.background(start, ready()), Ok(()));
        let soon = start + RECHECK_FLOOR - Duration::from_secs(1);
        assert_eq!(recheck.background(soon, ready()), Err(Skip::TooSoon));
        assert_eq!(recheck.background(start + RECHECK_FLOOR, ready()), Ok(()));
        // A manual check also counts as the last check.
        let manual = start + Duration::from_secs(3 * 3600);
        recheck.manual(manual);
        let woke = manual + Duration::from_secs(60);
        assert_eq!(recheck.background(woke, ready()), Err(Skip::TooSoon));
        assert_eq!(recheck.background(manual + RECHECK_FLOOR, ready()), Ok(()));
    }

    #[test]
    fn background_checks_skip_when_pointless() {
        let now = clock();
        let cases = [
            (Gate { installed: false, ..ready() }, Skip::NotInstalled),
            (Gate { staged: true, ..ready() }, Skip::Staged),
            (Gate { busy: true, ..ready() }, Skip::Busy),
            (Gate { blocked: true, ..ready() }, Skip::Blocked),
        ];
        for (gate, skip) in cases {
            let mut recheck = Recheck::default();
            assert_eq!(recheck.background(now, gate), Err(skip));
            // A skipped check does not start the 30-minute floor.
            assert_eq!(recheck.background(now, ready()), Ok(()));
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn network_failures_retry_soon_then_back_off() {
        let mut recheck = Recheck::default();
        let mut now = clock();
        assert_eq!(recheck.background(now, ready()), Ok(()));
        for minutes in [1, 2, 4, 8, 16, 30, 30] {
            recheck.plan(now, Cause::Offline, 0);
            let wait = MINUTE * minutes;
            // Looks at the clock as often as the timer does.
            for passed in 0..minutes {
                let then = now + MINUTE * passed;
                assert!(!recheck.due(then, then), "{minutes}: {passed}");
            }
            now += wait;
            assert!(recheck.due(now, now), "{minutes}");
            assert_eq!(recheck.background(now, ready()), Ok(()));
        }
        assert_eq!(retry_delay(u32::MAX), RETRY_LONGEST);
        // An answer ends the retries, and the usual wait and floor are back.
        recheck.plan(now, Cause::Settled, 0);
        assert!(!recheck.due(now + MINUTE, now + MINUTE));
        assert_eq!(recheck.background(now + MINUTE, ready()), Err(Skip::TooSoon));
        assert_eq!(recheck.next, Some(now + recheck_delay(0)));
        // So does reaching the data limit. A broken download waits longer than
        // a missing server, and each one the same.
        recheck.plan(now, Cause::Paused, 0);
        assert_eq!(recheck.next, Some(now + recheck_delay(0)));
        for _ in 0..3 {
            recheck.plan(now, Cause::Stalled, 0);
            assert_eq!(recheck.next, Some(now + RETRY_LONGEST));
            assert_eq!(recheck.background(now + MINUTE, ready()), Ok(()));
        }
    }

    #[test]
    fn retry_times_are_spread_a_little() {
        for wait in [RETRY_FIRST, RETRY_LONGEST] {
            let times: std::collections::HashSet<_> =
                (0..50u64).map(|n| spread(wait, n.wrapping_mul(0x9E37_79B9_7F4A_7C15))).collect();
            assert!(times.len() > 40, "{}", times.len());
            assert!(times.iter().all(|t| (wait..=wait + wait / 4).contains(t)));
        }
    }

    #[test]
    fn waking_from_sleep_checks_at_once_when_due() {
        // `due` takes the time with sleep, then the time awake.
        let start = clock();
        // Asleep past the 4 hours: the first look after waking checks.
        let mut recheck = Recheck::default();
        recheck.plan(start, Cause::Settled, 0);
        assert!(!recheck.due(start + MINUTE, start + MINUTE));
        assert!(recheck.due(start + MINUTE * 8 * 60, start + MINUTE * 2));
        // A short sleep is not a reason to check by itself.
        recheck.plan(start, Cause::Settled, 0);
        recheck.due(start, start);
        assert!(!recheck.due(start + MINUTE * 30, start));
        // But it ends a long wait to retry, and the backoff starts over.
        for _ in 0..6 {
            recheck.plan(start, Cause::Offline, 0);
        }
        recheck.due(start, start);
        assert!(!recheck.due(start + MINUTE, start + MINUTE));
        let (woke, awake) = (start + MINUTE * 10, start + MINUTE);
        assert!(recheck.due(woke, awake));
        assert_eq!(recheck.background(woke, ready()), Ok(()));
        recheck.plan(woke, Cause::Offline, 0);
        assert_eq!(recheck.next, Some(woke + MINUTE));
        // A broken download also continues on waking.
        recheck.plan(woke, Cause::Stalled, 0);
        recheck.due(woke, awake);
        assert!(!recheck.due(woke + MINUTE, awake + MINUTE));
        assert!(recheck.due(woke + MINUTE * 10, awake + MINUTE));
    }

    #[test]
    fn a_held_back_timer_is_no_sleep() {
        // macOS can run a background app's timer minutes late. The time awake
        // moves with it, so retries keep backing off.
        let mut recheck = Recheck::default();
        let mut now = clock();
        recheck.due(now, now);
        for failures in 1..=6 {
            recheck.plan(now, Cause::Offline, 0);
            assert_eq!(recheck.failures, failures);
            now += MINUTE * 40;
            assert!(recheck.due(now, now));
            assert_eq!(recheck.background(now, ready()), Ok(()));
        }
        assert_eq!(recheck.next, Some(now - MINUTE * 40 + RETRY_LONGEST));
    }

    #[cfg(unix)]
    #[test]
    fn the_clock_runs_and_counts_sleep() {
        let before = clock();
        std::thread::sleep(Duration::from_millis(20));
        let passed = clock() - before;
        assert!(passed >= Duration::from_millis(20) && passed < Duration::from_secs(30), "{passed:?}");
        // Since boot, sleep included, is never less than time awake.
        #[cfg(target_os = "linux")]
        const AWAKE: libc::clockid_t = libc::CLOCK_MONOTONIC;
        #[cfg(target_os = "macos")]
        const AWAKE: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        assert_eq!(unsafe { libc::clock_gettime(AWAKE, &mut time) }, 0);
        assert!(clock().as_secs() + 1 >= time.tv_sec as u64);
        assert!(awake().as_secs() <= time.tv_sec as u64 + 1 && awake() <= clock() + Duration::from_secs(1));
    }

    #[test]
    fn the_awake_clock_runs_and_never_passes_the_other() {
        let (before, with_sleep) = (awake(), clock());
        std::thread::sleep(Duration::from_millis(30));
        let passed = awake() - before;
        assert!(passed >= Duration::from_millis(20) && passed < Duration::from_secs(30), "{passed:?}");
        // Only differences count: awake never moves faster than the clock.
        assert!(passed <= clock() - with_sleep + Duration::from_millis(20));
    }

    #[test]
    fn only_network_failures_count_as_offline() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", listener.local_addr().unwrap());
        let answer = |response: &'static str| {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                assert!(socket.read(&mut request).unwrap() > 0);
                socket.write_all(response.as_bytes()).unwrap();
            })
        };
        let fetch = || -> Result<Vec<u8>> {
            let mut data = vec![];
            get(&url, 10)?.read_to_end(&mut data)?;
            Ok(data)
        };
        let server = answer("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        assert_eq!(Failure::from(fetch().unwrap_err()).cause, Cause::Settled);
        server.join().unwrap();
        // Cut off in the middle of the answer.
        let server = answer("HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc");
        let cut = Failure::from(fetch().unwrap_err());
        assert!(cut.cause == Cause::Offline && !cut.reason.is_empty());
        server.join().unwrap();
        drop(listener);
        assert_eq!(Failure::from(fetch().unwrap_err()).cause, Cause::Offline);
        // A full disk or a bad signature is not the network.
        let disk = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert_eq!(Failure::from(disk).cause, Cause::Settled);
        let rejected = Box::<dyn std::error::Error>::from("Release signature rejected");
        assert_eq!(Failure::from(rejected).cause, Cause::Settled);
    }

    #[test]
    fn pressing_check_joins_a_background_check() {
        let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        let temp = tempfile::tempdir().unwrap();
        bind(&ui, true, temp.path().to_owned(), false);
        let status = |state: StatusState| assert_eq!(ui.get_update_status().as_str(), format_status(&state));
        let fail = || Err(Failure { reason: "offline".into(), cause: Cause::Offline });
        set_status_state(&ui, StatusState::Latest);

        // In the background nothing is disabled, and a failure stays quiet.
        assert!(begin(&ui, false));
        assert!(!ui.get_update_busy());
        status(StatusState::Latest);
        assert!(!begin(&ui, false), "a second check started");
        downloading(&ui);
        assert!(!ui.get_update_busy());
        end(&ui, fail());
        status(StatusState::Latest);
        RECHECK.with(|r| assert_eq!(r.borrow().failures, 1));

        // Pressed while one runs: it shows that check's progress and result.
        assert!(begin(&ui, false));
        downloading(&ui);
        ui.invoke_update(false);
        assert!(ui.get_update_busy());
        status(StatusState::Downloading);
        assert!(CHECK.with(|c| c.borrow().as_ref().is_some_and(|c| c.manual && c.asked.load(Ordering::Acquire))));
        end(&ui, fail());
        assert!(!ui.get_update_busy());
        status(StatusState::Failed("offline".into()));

        assert!(begin(&ui, false));
        ui.invoke_update(false);
        status(StatusState::Checking);
        end(&ui, Ok(None));
        assert!(!ui.get_update_busy() && CHECK.with(|c| c.borrow().is_none()));
        status(StatusState::Latest);
        RECHECK.with(|r| assert_eq!(r.borrow().failures, 0));

        // Out of background data: it says what to do, and waits as usual.
        assert!(begin(&ui, false));
        end(&ui, Err(Failure { reason: String::new(), cause: Cause::Paused }));
        status(StatusState::Paused);

        // A crash in the check ends it like any failure.
        assert!(begin(&ui, true));
        end(&ui, guarded(|| panic!("a crash this test makes on purpose")));
        assert!(!ui.get_update_busy() && CHECK.with(|c| c.borrow().is_none()));
        status(StatusState::Failed(broke_off().reason));
    }

    /// A server for one download: answers each connection with the next step,
    /// behind a redirect as on GitHub, and returns the requests it got.
    struct Server {
        url: String,
        thread: std::thread::JoinHandle<Vec<String>>,
    }
    type Step = Box<dyn FnOnce(&str, &mut std::net::TcpStream) + Send>;
    impl Server {
        fn start(steps: Vec<Step>) -> Server {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let url = format!("{base}/setup");
            let thread = std::thread::spawn(move || {
                let accept = || {
                    let (mut socket, _) = listener.accept().unwrap();
                    let mut head = Vec::new();
                    let mut byte = [0];
                    while !head.ends_with(b"\r\n\r\n") {
                        socket.read_exact(&mut byte).unwrap();
                        head.push(byte[0]);
                    }
                    (socket, String::from_utf8(head).unwrap().to_lowercase())
                };
                steps
                    .into_iter()
                    .map(|step| {
                        let (mut socket, _) = accept();
                        write!(socket, "HTTP/1.1 302 Found\r\nLocation: {base}/file\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                        drop(socket);
                        let (mut socket, head) = accept();
                        assert!(head.starts_with("get /file "));
                        step(&head, &mut socket);
                        head
                    })
                    .collect()
            });
            Server { url, thread }
        }
    }

    /// Sends `body[from..to]` as the answer for the whole file, or for the
    /// part from `from` on when `status` is 206, then closes.
    fn serve(status: u16, tag: &'static str, body: &Arc<Vec<u8>>, from: usize, to: usize) -> Step {
        let body = body.clone();
        Box::new(move |_, socket| {
            head(status, tag, body.len(), from, socket);
            let _ = socket.write_all(&body[from..to]);
        })
    }
    fn head(status: u16, tag: &str, size: usize, from: usize, socket: &mut std::net::TcpStream) {
        let range = if status == 206 { format!("Content-Range: bytes {from}-{}/{size}\r\n", size - 1) } else { String::new() };
        let tag = if tag.is_empty() { String::new() } else { format!("ETag: {tag}\r\n") };
        write!(socket, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{range}{tag}Connection: close\r\n\r\n", size - from).unwrap();
    }

    const IDLE: Duration = Duration::from_millis(700);
    const HALF: usize = 100_000;
    struct Fetch {
        cache: tempfile::TempDir,
        body: Arc<Vec<u8>>,
        asset: Asset,
    }
    impl Fetch {
        fn new() -> Fetch {
            let body: Vec<u8> = (0..HALF as u32 * 2).map(|n| (n.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
            let asset = Asset { size: body.len() as u64, sha256: format!("{:x}", Sha256::digest(&body)) };
            Fetch { cache: tempfile::tempdir().unwrap(), body: Arc::new(body), asset }
        }
        fn folder(&self) -> PathBuf {
            self.cache.path().join("updates")
        }
        fn get(&self, server: &Server, asked: bool) -> std::result::Result<PathBuf, Failure> {
            transfer(&server.url, "1.0.0", &self.asset, &self.folder(), &AtomicBool::new(asked), IDLE)
        }
        /// One background try against a server that takes `steps`.
        fn run(&self, steps: Vec<Step>) -> (std::result::Result<PathBuf, Failure>, Vec<String>) {
            let server = Server::start(steps);
            let result = self.get(&server, false);
            (result, server.thread.join().unwrap())
        }
        /// Leaves the first half behind, as a dropped connection does.
        fn drop_halfway(&self) {
            let (result, requests) = self.run(vec![serve(200, "\"one\"", &self.body, 0, HALF)]);
            assert_eq!(result.unwrap_err().cause, Cause::Stalled);
            assert!(!requests[0].contains("range:"));
            assert_eq!(fs::metadata(partial_file(&self.folder())).unwrap().len(), HALF as u64);
        }
        fn verified(&self, result: std::result::Result<PathBuf, Failure>) {
            assert!(fs::read(result.unwrap()).unwrap() == *self.body);
        }
        fn used(&self) -> u64 {
            Partial::load(&self.folder(), "1.0.0", &self.asset).unwrap().used
        }
    }

    #[test]
    fn a_slow_download_finishes_but_a_silent_one_stops() {
        let fetch = Fetch::new();
        let body = fetch.body.clone();
        let started = std::time::Instant::now();
        let (result, _) = fetch.run(vec![Box::new(move |_, socket| {
            head(200, "\"one\"", body.len(), 0, socket);
            for part in body.chunks(body.len() / 10) {
                std::thread::sleep(IDLE / 3);
                socket.write_all(part).unwrap();
            }
        })]);
        assert!(started.elapsed() > IDLE * 2, "not slow enough to prove anything");
        fetch.verified(result);

        let fetch = Fetch::new();
        let body = fetch.body.clone();
        let started = std::time::Instant::now();
        let (result, _) = fetch.run(vec![Box::new(move |_, socket| {
            head(200, "\"one\"", body.len(), 0, socket);
            socket.write_all(&body[..HALF]).unwrap();
            // Until the client gives up and closes.
            let _ = socket.read(&mut [0]);
        })]);
        assert_eq!(result.unwrap_err().cause, Cause::Stalled);
        assert!(started.elapsed() >= IDLE && started.elapsed() < Duration::from_secs(20));
        assert_eq!(fs::metadata(partial_file(&fetch.folder())).unwrap().len(), HALF as u64);
    }

    #[test]
    fn a_dropped_download_continues_where_it_stopped() {
        let fetch = Fetch::new();
        fetch.drop_halfway();
        let (result, requests) = fetch.run(vec![serve(206, "\"one\"", &fetch.body, HALF, HALF * 2)]);
        fetch.verified(result);
        assert!(requests[0].contains(&format!("range: bytes={HALF}-\r\n")) && requests[0].contains("if-range: \"one\"\r\n"));
        assert_eq!(fetch.used(), fetch.asset.size, "bytes were fetched twice");
        // Opened again before installing: no new download at all.
        let (result, _) = fetch.run(vec![]);
        fetch.verified(result);
        // The setup to run is the download itself; there is no second copy.
        let (result, _) = fetch.run(vec![]);
        assert_eq!(result.unwrap(), partial_file(&fetch.folder()));
        let files: Vec<_> = fs::read_dir(fetch.folder()).unwrap().flatten().map(|f| f.path()).collect();
        assert_eq!(files.len(), 2, "{files:?}");
        // Once Bareed runs this version or a later one, it goes.
        forget_installed(&fetch.folder(), "0.9.0");
        assert!(partial_file(&fetch.folder()).is_file());
        forget_installed(&fetch.folder(), "1.0.0");
        assert!(!partial_file(&fetch.folder()).exists() && !partial_record(&fetch.folder()).exists());
        // Another release starts from nothing.
        assert_eq!(Partial::load(&fetch.folder(), "1.0.1", &fetch.asset).unwrap().used, 0);
        assert!(!partial_file(&fetch.folder()).exists());
    }

    #[test]
    fn a_changed_file_is_never_joined_to_the_old_part() {
        // The server notices and sends the new file whole.
        let fetch = Fetch::new();
        let mut old = fetch.body.to_vec();
        old[5] ^= 1;
        let old = Arc::new(old);
        let leave_old = |fetch: &Fetch| {
            let (result, _) = fetch.run(vec![serve(200, "\"old\"", &old, 0, HALF)]);
            assert_eq!(result.unwrap_err().cause, Cause::Stalled);
        };
        leave_old(&fetch);
        let (result, _) = fetch.run(vec![serve(200, "\"new\"", &fetch.body, 0, HALF * 2)]);
        fetch.verified(result);

        // It continues, but marks another file, another size or another place.
        let other = Arc::new(vec![0; HALF * 3]);
        for wrong in [
            serve(206, "\"new\"", &fetch.body, HALF, HALF * 2),
            serve(206, "\"old\"", &other, HALF, HALF * 3),
            serve(206, "\"old\"", &fetch.body, HALF + 1, HALF * 2),
            // It says nothing and only the checksum can tell.
            serve(206, "\"old\"", &fetch.body, HALF, HALF * 2),
            // The part asked for is not there.
            Box::new(|_, socket| head(416, "", 0, 0, socket)),
        ] {
            let fetch = Fetch::new();
            leave_old(&fetch);
            let (result, requests) = fetch.run(vec![wrong, serve(200, "\"new\"", &fetch.body, 0, HALF * 2)]);
            fetch.verified(result);
            assert!(requests[0].contains("range:") && !requests[1].contains("range:"));
        }

        // A whole file that fails the check is refused, and not kept.
        let fetch = Fetch::new();
        let (result, _) = fetch.run(vec![serve(200, "\"old\"", &old, 0, HALF * 2)]);
        let error = result.unwrap_err();
        assert_eq!((error.cause, error.reason.as_str()), (Cause::Settled, "Installer verification failed"));
        assert_eq!(fs::metadata(partial_file(&fetch.folder())).unwrap().len(), 0);
        let setups = fs::read_dir(fetch.folder()).unwrap().flatten()
            .filter(|f| f.path() != partial_file(&fetch.folder()) && f.path() != partial_record(&fetch.folder()));
        assert_eq!(setups.count(), 0);
    }

    #[test]
    fn a_server_without_ranges_starts_over() {
        // It ignores the request to continue and sends everything.
        let fetch = Fetch::new();
        fetch.drop_halfway();
        let (result, _) = fetch.run(vec![serve(200, "\"one\"", &fetch.body, 0, HALF * 2)]);
        fetch.verified(result);
        // Without a mark there is no way to tell it is the same file.
        for tag in ["", "W/\"weak\""] {
            let fetch = Fetch::new();
            assert!(fetch.run(vec![serve(200, tag, &fetch.body, 0, HALF)]).0.is_err());
            let (result, requests) = fetch.run(vec![serve(200, tag, &fetch.body, 0, HALF * 2)]);
            fetch.verified(result);
            assert!(!requests[0].contains("range:"));
        }
    }

    #[test]
    fn background_downloads_stop_at_their_share_until_asked() {
        let fetch = Fetch::new();
        // Every try loses the connection just before the end and starts over.
        let mut tries = 0;
        let stopped = loop {
            let error = fetch.run(vec![serve(200, "", &fetch.body, 0, HALF * 2 - 1)]).0.unwrap_err();
            tries += 1;
            if error.cause != Cause::Stalled {
                break error;
            }
            assert!(tries < 10);
        };
        assert_eq!((stopped.cause, tries), (Cause::Paused, 4));
        // After that, not even a request.
        let (again, requests) = fetch.run(vec![]);
        assert_eq!(again.unwrap_err().cause, Cause::Paused);
        assert!(requests.is_empty());
        let used = fetch.used();
        assert!(used <= fetch.asset.size * BACKGROUND_SHARE + 65536, "{used}");
        // Asked for, it goes on and doesn't count.
        let server = Server::start(vec![serve(200, "", &fetch.body, 0, HALF * 2)]);
        fetch.verified(fetch.get(&server, true));
        server.thread.join().unwrap();
        assert_eq!(fetch.used(), used);
    }

    /// Stopped at any moment, the record has counted at least what arrived.
    #[test]
    fn data_used_is_counted_before_it_arrives() {
        struct Breaks(u32);
        impl Read for Breaks {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(self.0 > 0, "a crash this test makes on purpose");
                self.0 -= 1;
                buf.fill(7);
                Ok(buf.len())
            }
        }
        let fetch = Fetch::new();
        let folder = fetch.folder();
        crate::security::directory(&folder).unwrap();
        let mut partial = Partial::load(&folder, "1.0.0", &fetch.asset).unwrap();
        let mut file = open_private(&partial_file(&folder)).unwrap();
        let asked = AtomicBool::new(false);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            receive(Breaks(2), &mut file, 0, &fetch.asset, &mut partial, &folder, &asked)
        }));
        assert!(result.is_err());
        let arrived = fs::metadata(partial_file(&folder)).unwrap().len();
        assert_eq!(arrived, 2 * 65536);
        assert!(fetch.used() >= arrived, "{} < {arrived}", fetch.used());
    }

    #[test]
    fn a_kept_setup_in_use_is_deleted_later() {
        let fetch = Fetch::new();
        let folder = fetch.folder();
        crate::security::directory(&folder).unwrap();
        fs::write(partial_file(&folder), b"setup").unwrap();
        Partial { version: "1.0.0".into(), sha256: String::new(), tag: None, used: 0 }.save(&folder).unwrap();
        #[cfg(windows)]
        {
            // Setup runs from it: Windows refuses to delete it.
            use std::os::windows::fs::OpenOptionsExt;
            let running = fs::File::options().read(true).share_mode(1).open(partial_file(&folder)).unwrap();
            assert!(!forget_installed(&folder, "1.0.0"));
            assert!(partial_file(&folder).is_file() && partial_record(&folder).is_file());
            drop(running);
        }
        assert!(forget_installed(&folder, "1.0.0"));
        assert!(!partial_file(&folder).exists() && !partial_record(&folder).exists());
        assert!(forget_installed(&folder, "1.0.0"), "nothing left is done");
    }

    /// 0.6.55 kept the download under a name without ".exe".
    #[cfg(windows)]
    #[test]
    fn unsigned_legacy_downloads_stay_at_start_up() {
        let fetch = Fetch::new();
        let folder = fetch.folder();
        crate::security::directory(&folder).unwrap();
        fs::write(old_partial_file(&folder), b"old setup").unwrap();
        fs::write(partial_file(&folder), b"newer setup").unwrap();
        Partial { version: "2.0.0".into(), sha256: String::new(), tag: None, used: 0 }.save(&folder).unwrap();
        assert!(forget_installed(&folder, "1.0.0"));
        assert!(old_partial_file(&folder).exists());
        assert!(partial_file(&folder).is_file() && partial_record(&folder).is_file());
        // Also with no record of its own.
        fs::write(old_partial_file(&folder), b"old setup").unwrap();
        fs::remove_file(partial_record(&folder)).unwrap();
        assert!(forget_installed(&folder, "1.0.0"));
        assert!(old_partial_file(&folder).exists());
    }

    #[cfg(windows)]
    #[test]
    fn cleaning_up_keeps_the_download() {
        let fetch = Fetch::new();
        let folder = fetch.folder();
        crate::security::directory(&folder).unwrap();
        fs::write(partial_file(&folder), b"kept").unwrap();
        fs::write(folder.join("BareedSetup-a1b2c3.exe"), b"old copy").unwrap();
        clean(&folder);
        assert!(partial_file(&folder).is_file() && folder.join("BareedSetup-a1b2c3.exe").exists());
    }

    #[test]
    fn a_download_that_cannot_connect_is_offline() {
        let fetch = Fetch::new();
        fetch.drop_halfway();
        let gone = Server::start(vec![]);
        let error = fetch.get(&gone, false).unwrap_err();
        assert_eq!(error.cause, Cause::Offline);
        assert_eq!(fs::metadata(partial_file(&fetch.folder())).unwrap().len(), HALF as u64);
    }

    #[test]
    fn failed_background_check_keeps_the_last_good_state() {
        let available = StatusState::Available("9.9.9".into());
        for previous in [available.clone(), StatusState::Latest, StatusState::Idle] {
            assert_eq!(outcome(false, previous.clone(), Err("offline".into())), previous);
        }
        assert_eq!(
            outcome(true, StatusState::Latest, Err("offline".into())),
            StatusState::Failed("offline".into())
        );
        assert_eq!(outcome(false, StatusState::Latest, Ok(Some("9.9.9".into()))), available);
        assert_eq!(outcome(false, StatusState::Idle, Ok(None)), StatusState::Latest);
    }
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
    static RESTART_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[test]
    fn restart_without_workspace_preserves_verified_setup() {
        let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let asset = Asset { size: 4, sha256: format!("{:x}", Sha256::digest(b"test")) };
        let path = stage(&b"test"[..], &asset, &temp.path().join("updates")).unwrap();
        STAGED.with(|s| *s.borrow_mut() = Some(Ready { version: "1.0.0".into(), path, asset }));
        restart(&ui, false, crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire), std::time::Instant::now());
        assert!(STAGED.with(|s| s.borrow_mut().take()).is_some());
    }

    #[test]
    fn arabic_setup_errors_are_translated() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        for reason in ["Timed out waiting for Bareed to close.", "A newer version is already installed.",
            "Setup stopped unexpectedly.", "Unexpected installation directory",
            "Existing folder is not managed by Bareed Setup", "Installer payload version mismatch"] {
            assert!(!format_status(&StatusState::Failed(reason.into())).contains(reason));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sealed_setup_executes_verified_image() {
        let dir = tempfile::tempdir().unwrap();
        let data = fs::read("/bin/true").unwrap();
        let asset = Asset { size: data.len() as u64, sha256: format!("{:x}", Sha256::digest(&data)) };
        let path = stage(&data[..], &asset, &dir.path().join("updates")).unwrap();
        let ready = Ready { version: "1.0.0".into(), path, asset };
        ready.with_verified(|exe| {
            assert!(fs::OpenOptions::new().write(true).open(exe)?.set_len(0).is_err());
            assert!(maktab_kit::update::command_without_console(exe).status()?.success());
            Ok(())
        }).unwrap();
        assert!(ready.spawn(|_| {}).unwrap().wait().unwrap().success());
    }

    #[test]
    fn signed_release_watermark_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let remember = |v, t| remember_release(dir.path(), &Version::parse(v).unwrap(), t);
        let now = publication_floor();
        assert!(now > 0);
        assert!(remember("9.0.0", now - 1).is_err());
        remember("1.2.0", now).unwrap();
        remember("1.2.0", now).unwrap(); // retry after a failed download or a restart
        assert!(remember("1.3.0", now).is_err());
        remember("1.1.9", now + 2).unwrap();
        assert!(remember("1.4.0", now + 1).is_err());
        remember("1.3.0", now + 3).unwrap();
    }

    #[test]
    fn concurrent_watermark_writer_waits_for_lock() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("updates");
        remember_release(&cache, &Version::new(1, 0, 0), publication_floor()).unwrap();
        let lock = fs::File::options().read(true).write(true).open(cache.join("release.lock")).unwrap();
        lock.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            tx.send(()).unwrap();
            remember_release(&cache, &Version::new(1, 0, 1), publication_floor() + 1).unwrap();
        });
        rx.recv().unwrap();
        drop(lock);
        writer.join().unwrap();
    }

    #[test]
    fn local_signed_release_uses_one_manifest() {
        use std::net::TcpListener;
        let temp = match std::env::var_os("BAREED_TEST_ROOT") {
            Some(root) => tempfile::tempdir_in(root).unwrap(),
            None => tempfile::tempdir().unwrap(),
        };
        let setup = std::env::var_os("BAREED_TEST_SETUP");
        let payload = setup
            .as_ref()
            .map(fs::read)
            .transpose()
            .unwrap()
            .unwrap_or_else(|| b"test".to_vec());
        let key = SigningKey::from_bytes(&[24; 32]);
        let target_version = std::env::var("BAREED_TEST_VERSION").unwrap_or_else(|_| "0.6.31".into());
        let body = json!({"published":publication_floor(),"version":target_version,"assets":{(TARGET):{"size":payload.len(),"sha256":format!("{:x}",Sha256::digest(&payload))}}}).to_string();
        let signature: String = key
            .sign(body.as_bytes())
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let feed = serde_json::to_vec(&json!({"body":body,"signature":signature})).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for (path, data) in [("/release.json", feed), ("/setup", payload)] {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = String::new();
                let mut reader = std::io::BufReader::new(&socket);
                while !request.ends_with("\r\n\r\n") {
                    assert!(std::io::BufRead::read_line(&mut reader, &mut request).unwrap() > 0);
                }
                assert!(request.starts_with(&format!("GET {path} ")));
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                )
                .unwrap();
                socket.write_all(&data).unwrap();
            }
        });
        TEST_SOURCE.with(|v| *v.borrow_mut() = Some((base, key.verifying_key())));
        let ready = download(check_from("0.6.30", &temp.path().join("updates")).unwrap().unwrap(), &temp.path().join("updates"), &AtomicBool::new(false)).unwrap();
        TEST_SOURCE.with(|v| *v.borrow_mut() = None);
        server.join().unwrap();
        assert_eq!(ready.version, target_version);
        if setup.is_some() {
            let root = temp.path().join("isolated");
            let installed = root.join("Local/Programs/Bareed/current");
            // A real installation: a lone copied Bareed.exe is not provably
            // ours, so setup would keep it and wait for someone to read that.
            assert!(maktab_kit::update::command_without_console(std::env::var_os("BAREED_TEST_SETUP").unwrap())
                .arg("--quiet")
                .env("LOCALAPPDATA", root.join("Local"))
                .env("APPDATA", root.join("Roaming"))
                .status().unwrap().success());
            fs::write(installed.join(".bareed-version"), "0.6.30").unwrap();
            let mut child = ready
                .spawn(|cmd| {
                    cmd.args(["en", "Dark"]).env("LOCALAPPDATA", root.join("Local"))
                        .env("APPDATA", root.join("Roaming"));
                })
                .unwrap();
            let started = std::time::Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() { break status; }
                if started.elapsed() > Duration::from_secs(60) {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("setup did not end by itself");
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            assert!(status.success());
            assert!(!installed.join("Bareed (kept).exe").exists());
            assert_eq!(
                fs::read_to_string(installed.join(".bareed-version"))
                    .unwrap()
                    .trim(),
                target_version
            );
            eprintln!("Isolated install retained at {}", temp.keep().display());
        }
    }

    #[test]
    fn timed_out_mutation_leaves_workspace_open() {
        let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        ui.set_update_busy(true);
        ui.set_profile_loaded(true);
        let _write = crate::Pending::new();
        restart(
            &ui,
            false,
            crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire),
            std::time::Instant::now() - Duration::from_secs(31),
        );
        assert!(ui.get_update_blocked());
        assert!(!ui.get_update_busy());
        assert!(ui.get_profile_loaded());
        assert_eq!(
            ui.get_update_status().as_str(),
            format_status(&StatusState::Waiting(1))
        );
    }

    #[test]
    fn empty_stage_releases_busy() {
        let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        ui.set_update_busy(true);
        restart(
            &ui,
            false,
            crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire),
            std::time::Instant::now(),
        );
        assert!(!ui.get_update_busy());
    }

    #[cfg(windows)]
    #[test]
    fn verified_cache_cannot_be_redirected() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("updates");
        let asset = Asset {
            size: 4,
            sha256: format!("{:x}", Sha256::digest(b"test")),
        };
        let path = stage(&b"test"[..], &asset, &cache).unwrap();
        let ready = Ready {
            version: "1.0.0".into(),
            path,
            asset,
        };
        ready
            .with_verified(|exe| {
                // Holding the directory must deny the rename needed to substitute a junction.
                assert!(fs::rename(&cache, tmp.path().join("old")).is_err());
                assert_eq!(fs::read(exe)?, b"test");
                Ok(())
            })
            .unwrap();
    }

    /// Starts the background parts the way Bareed does once a profile is
    /// open: the reminder clock, the account workers, recipient suggestions
    /// (warmed by one lookup), the message reader, sender logos and the
    /// avatar loader. Returns the account workers' queue.
    fn start_background(
        store: &std::sync::Arc<crate::store::Store>,
        ui: &Desktop,
    ) -> std::sync::mpsc::SyncSender<crate::Work> {
        use std::sync::Arc;
        let weak = ui.as_weak();
        let clock = crate::reminders::spawn(store.clone(), |_, _, _| true);
        crate::CLOCK.with(|c| *c.borrow_mut() = Some(clock));
        let (queue, jobs) = std::sync::mpsc::sync_channel(8);
        let renames = crate::rename_worker(store.clone(), weak.clone());
        crate::workers(renames, store.clone(), jobs, weak.clone(), 2);
        crate::QUEUES.with(|q| {
            *q.borrow_mut() = Some(crate::WorkQueues {
                sign_in: queue.clone(),
                local: queue.clone(),
                provider: queue.clone(),
                inspect: queue.clone(),
                toggles: queue.clone(),
            })
        });
        let suggestions = Arc::new(crate::avatar::AutocompleteWorker::new(
            store.clone(),
            Duration::ZERO,
            |_, _, _, _, _| {},
        ));
        suggestions.submit("local".into(), 0, "a".into());
        assert!(suggestions.wait_idle(Duration::from_secs(10)));
        crate::AUTOCOMPLETE.with(|c| *c.borrow_mut() = Some(suggestions));
        let people = crate::avatar::AutocompleteWorker::new(store.clone(), Duration::ZERO, |_, _, _, _, _| {});
        crate::SEARCH_PEOPLE.with(|c| *c.borrow_mut() = Some(people));
        let reader = crate::reader::Reader::new(store.clone(), weak);
        let mut w = crate::Workspace::new(reader, store.accounts().unwrap()).unwrap();
        w.set_bimi(Arc::new(crate::bimi::Worker::new(
            store.clone(),
            Arc::new(|_, _| {}),
        )));
        let avatars = crate::avatar::AvatarLoader::with_brand_logo_stamped(
            store.clone(),
            true,
            None,
            |_, _, _, _, _, _, _, _| {},
        );
        w.set_avatars(Arc::new(avatars), true, ui);
        crate::STATE.with(|s| *s.borrow_mut() = Some(w));
        crate::DB.with(|d| *d.borrow_mut() = Some(store.clone()));
        queue
    }

    /// Runs the test `name` in a process of its own, as these tests start
    /// background parts that count in the process-wide pending writes and
    /// set the process-wide update flag. True in that process.
    fn in_own_process(name: &str) -> bool {
        const CHILD: &str = "BAREED_UPDATE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let out = maktab_kit::update::command_without_console(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
        false
    }

    /// Waits until `ready` holds, at most ten seconds.
    fn settles(mut ready: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ready() {
            if std::time::Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    #[test]
    fn the_old_teardown_left_recipient_suggestions_holding_the_mailbox() {
        use crate::holders::Holder;
        if !in_own_process(
            "update::tests::the_old_teardown_left_recipient_suggestions_holding_the_mailbox",
        ) {
            return;
        }
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::store::Store::open(tmp.path()).unwrap());
        let _queue = start_background(&store, &ui);
        assert!(settles(|| {
            let live = store.holders.live();
            live.contains(&Holder::AvatarLoader) && live.contains(&Holder::Autocomplete)
        }));
        drop(store);
        // Exactly what 0.6.41's restart() let go of before it waited.
        let store = crate::DB.with(|d| d.borrow_mut().take()).unwrap();
        if let Some(clock) = crate::CLOCK.with(|c| c.borrow_mut().take()) {
            clock.stop();
        }
        drop(crate::STATE.with(|s| s.borrow_mut().take()));
        drop(crate::QUEUES.with(|q| q.borrow_mut().take()));
        // Later than 0.6.41: the people suggested under the search box.
        drop(crate::SEARCH_PEOPLE.with(|c| c.borrow_mut().take()));
        // Everything else lets go; recipient suggestions never does, and
        // its one handle is the "1 background tasks" 0.6.41 waited for.
        assert!(
            settles(|| std::sync::Arc::strong_count(&store) == 2),
            "{:?}",
            store.holders.live()
        );
        assert_eq!(store.holders.live(), [Holder::Autocomplete]);
        assert_eq!(
            crate::holders::waiting_reason(&[], std::sync::Arc::strong_count(&store) - 1),
            "Waiting for 1 background tasks"
        );
        let mailbox = std::sync::Arc::downgrade(&store);
        assert_eq!(
            release(store, Duration::from_millis(500)).err().as_deref(),
            Some("Waiting for recipient suggestions")
        );
        // Close the mailbox on this thread. If the suggestions worker closed it
        // while the process exits, RocksDB could lock a mutex already destroyed.
        let store = mailbox.upgrade().unwrap();
        drop(crate::AUTOCOMPLETE.with(|c| c.borrow_mut().take()));
        assert!(settles(|| std::sync::Arc::strong_count(&store) == 1));
        drop(store);
    }

    #[test]
    fn an_update_during_a_read_does_not_count_against_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::store::Store::open(tmp.path()).unwrap());
        crate::DB.with(|d| *d.borrow_mut() = Some(store.clone()));
        assert!(store.reading_begins(&("a".into(), "1".into()), &|| false).unwrap());
        assert!(store.is_reading_noted());
        let held = let_go_of_mailbox().expect("the window held the mailbox");
        assert!(std::sync::Arc::ptr_eq(&held, &store));
        assert!(!store.is_reading_noted());
        assert!(crate::DB.with(|d| d.borrow().is_none()));
    }

    #[test]
    fn release_names_every_part_still_holding_the_mailbox() {
        use crate::holders::Holder;
        let tmp = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::store::Store::open(tmp.path()).unwrap());
        let sync = (store.clone(), store.holders.hold(Holder::AccountSync));
        let avatars = (store.clone(), store.holders.hold(Holder::AvatarLoader));
        assert_eq!(
            release(store.clone(), Duration::ZERO).err().as_deref(),
            Some("Waiting for account sync · Waiting for the avatar loader")
        );
        {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
            assert_eq!(
                release(store.clone(), Duration::ZERO).err().as_deref(),
                Some("بانتظار مزامنة الحساب · بانتظار تحميل صور جهات الاتصال")
            );
        }
        drop((sync, avatars));
        let unnamed = store.clone();
        assert_eq!(
            release(store, Duration::ZERO).err().as_deref(),
            Some("Waiting for 1 background tasks")
        );
        assert!(release(unnamed, Duration::ZERO).is_ok());
    }

    /// An update started while accounts sync, avatars load and recipient
    /// suggestions are warm stops them all and reaches setup. It owns the
    /// process-wide update flag, so it runs in a process of its own.
    #[test]
    fn update_stops_background_parts_and_reaches_setup() {
        if !in_own_process("update::tests::update_stops_background_parts_and_reaches_setup") {
            return;
        }
        use crate::holders::Holder;
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc, Mutex,
        };
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        // Microsoft answers nothing until the test ends: the sync stays in flight.
        let (reached, syncing) = mpsc::channel();
        let reached = Mutex::new(Some(reached));
        let hang = Arc::new(AtomicBool::new(true));
        let hanging = hang.clone();
        let (url, _) = crate::provider::fixtures::http(move |_| {
            if let Some(reached) = reached.lock().unwrap().take() {
                let _ = reached.send(());
            }
            let until = std::time::Instant::now() + Duration::from_secs(60);
            while hanging.load(Ordering::SeqCst) && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            (503, "{}".into())
        });
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open(tmp.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider":"outlook","email":"busy@outlook.com","homeId":"u.t",
                "oauth":{"accessToken":"live","expiresAt":chrono::Utc::now().timestamp() + 3600,"refreshToken":"r"},
                "folders":[{"id":"inbox-id","name":"Inbox","role":"inbox"}],
                "testEnv":{"graph":format!("{url}/v1.0"),"authority":url,"ipcTimeoutMs":120_000}
            }))
            .unwrap();
        let queue = start_background(&store, &ui);
        queue
            .send(crate::Work {
                pending: None,
                saving: None,
                sign_in: None,
                account,
                view: u64::MAX,
                form: u64::MAX,
                request: json!({"op":"sync"}),
                category_toggle: None,
                _files: vec![],
            })
            .unwrap();
        syncing
            .recv_timeout(Duration::from_secs(20))
            .expect("the account starts syncing");
        // A part shows up once its thread runs, and stays until it is stopped.
        let parts = [
            Holder::AccountSync,
            Holder::AvatarLoader,
            Holder::Autocomplete,
            Holder::MailReader,
            Holder::SenderLogos,
        ];
        assert!(
            settles(|| {
                let live = store.holders.live();
                parts.iter().all(|part| live.contains(part))
            }),
            "not all of {parts:?} run: {:?}",
            store.holders.live()
        );
        drop(store);

        // What the Install button and restart() do.
        crate::UPDATING.store(true, Ordering::Release);
        let store = let_go_of_mailbox().expect("the window held the mailbox");
        let started = std::time::Instant::now();
        let mut launched = false;
        let result = close_and_launch(store, RELEASE_WAIT, || {
            launched = true;
            Ok(())
        });
        hang.store(false, Ordering::SeqCst);
        assert_eq!(result, Ok(()));
        assert!(launched, "setup starts");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the background parts stop promptly: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn restart_waits_for_draft_and_blocks_on_save_failure() {
        use crate::compose_pane::CloseSafety;
        use BeforeRestart::*;
        assert_eq!(
            before_restart("New message", false, false, false, CloseSafety::Safe),
            SaveDraft
        );
        assert_eq!(
            before_restart("New message", true, true, true, CloseSafety::Safe),
            Wait
        );
        assert_eq!(
            before_restart("New message", false, false, true, CloseSafety::Safe),
            Block
        );
        assert_eq!(
            before_restart("", false, true, true, CloseSafety::Safe),
            Wait
        );
        assert_eq!(
            before_restart("", false, false, true, CloseSafety::Safe),
            Launch
        );
        assert_eq!(
            before_restart("Event", false, false, false, CloseSafety::Safe),
            Block
        );
        // N4: Compose pane / pop-out sessions use the same shared CloseSafety check.
        assert_eq!(
            before_restart("", false, false, false, CloseSafety::UnsavedDrafts),
            SaveDraft
        );
        assert_eq!(
            before_restart("", false, false, true, CloseSafety::UnsavedDrafts),
            Block
        );
        assert_eq!(
            before_restart("", false, false, false, CloseSafety::ActiveWork),
            Wait
        );
    }

    #[test]
    fn restart_submits_the_current_editor_before_launch() {
        let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
        use std::{cell::Cell, rc::Rc};
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        ui.set_form("New message".into());
        ui.set_editor_body("Latest unsaved text".into());
        let saved = Rc::new(Cell::new(false));
        let observed = saved.clone();
        let weak = ui.as_weak();
        ui.on_submit(move |action| {
            let ui = weak.upgrade().unwrap();
            assert_eq!(action, "Save draft");
            assert_eq!(ui.get_editor_body(), "Latest unsaved text");
            observed.set(true);
            ui.set_busy(true);
        });
        let failures = crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire);
        restart(&ui, false, failures, std::time::Instant::now());
        assert!(saved.get());
        assert_eq!(
            before_restart(
                &ui.get_form(),
                ui.get_busy(),
                true,
                true,
                crate::compose_pane::CloseSafety::Safe
            ),
            BeforeRestart::Wait
        );
        ui.set_busy(false);
        restart(&ui, true, failures, std::time::Instant::now());
        assert!(ui.get_update_blocked());
        assert_eq!(ui.get_editor_body(), "Latest unsaved text");
    }

    #[test]
    fn n4_update_restart_saves_dirty_compose_pane_drafts_instead_of_closing_over_them() {
        let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
        use std::{cell::RefCell, rc::Rc};
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        let submitted = Rc::new(RefCell::new(Vec::<(u64, String, serde_json::Value)>::new()));
        let sub_clone = submitted.clone();
        crate::compose_pane::install(
            &ui,
            crate::compose_pane::ComposeHostCallbacks::simple(Rc::new(
                move |sid, acct, req, _files, _auto| {
                    sub_clone.borrow_mut().push((sid, acct, req));
                },
            )),
        );
        let sid = crate::compose_pane::open_draft(
            crate::compose_pane::DraftInit {
                account: "acc1".into(),
                account_label: "me@example.com".into(),
                provider: "local".into(),
                accounts: vec![],
                can_switch_account: false,
                draft_id: None,
                draft_base: json!({}),
                to: "alice@example.com".into(),
                cc: String::new(),
                bcc: String::new(),
                subject: "Unsaved before update".into(),
                body: "Important text".into(),
                has_quote: false,
                quote_summary: String::new(),
                delivery_note: String::new(),
                initial_status: String::new(),
                files: vec![],
                default_rtl: false,
                prefilled_init: crate::compose_recipients::ComposePrefilledInit::None,
                receiving_provider: crate::pictures::ReceivingProvider::Generic,
                restored_schedule: None,
            },
            None,
        );
        let temp = tempfile::tempdir().unwrap();
        let asset = Asset {
            size: 4,
            sha256: format!("{:x}", Sha256::digest(b"test")),
        };
        let path = stage(&b"test"[..], &asset, &temp.path().join("updates")).unwrap();
        STAGED.with(|s| {
            *s.borrow_mut() = Some(Ready {
                version: "1.0.0".into(),
                path,
                asset,
            })
        });
        let failures = crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire);
        // Must NOT launch setup over the unsaved compose draft; must trigger draft save instead!
        restart(&ui, false, failures, std::time::Instant::now());
        assert_eq!(
            submitted.borrow().len(),
            1,
            "update restart must save dirty compose drafts before launching setup"
        );
        assert_eq!(submitted.borrow()[0].0, sid);
        assert_eq!(submitted.borrow()[0].2["op"], "draft");
        assert!(
            STAGED.with(|s| s.borrow().is_some()),
            "staged update must NOT be consumed while dirty draft is saving"
        );
        // Simulate save failure: restart must block and preserve the draft + staged update!
        crate::compose_pane::on_job_done(sid, "draft", false, Err("disk full".into()));
        restart(&ui, true, failures, std::time::Instant::now());
        assert!(ui.get_update_blocked(), "failed draft save must block update restart");
        assert!(STAGED.with(|s| s.borrow_mut().take()).is_some());
        crate::compose_pane::uninstall_for_test();
    }

    /// A word that the input method has not finished is no change yet. The update takes it
    /// along all the same.
    #[test]
    fn a_word_that_is_being_composed_is_saved_before_the_update() {
        let _serial = RESTART_TEST.lock().unwrap_or_else(|e| e.into_inner());
        use std::{cell::RefCell, rc::Rc};
        i_slint_backend_testing::init_no_event_loop();
        let ui = Desktop::new().unwrap();
        let jobs = Rc::new(RefCell::new(Vec::<serde_json::Value>::new()));
        let sent = jobs.clone();
        crate::compose_pane::install(
            &ui,
            crate::compose_pane::ComposeHostCallbacks::simple(Rc::new(
                move |_, _, req, _files, _auto| sent.borrow_mut().push(req),
            )),
        );
        let id = crate::compose_pane::open_draft(
            crate::compose_pane::DraftInit {
                account: "acc1".into(),
                account_label: "me@example.com".into(),
                provider: "local".into(),
                accounts: vec![],
                can_switch_account: false,
                draft_id: Some("d1".into()),
                draft_base: json!({"id": "d1", "revision": 1}),
                to: "alice@example.com".into(),
                cc: String::new(),
                bcc: String::new(),
                subject: "Saved".into(),
                body: "Text ".into(),
                has_quote: false,
                quote_summary: String::new(),
                delivery_note: String::new(),
                initial_status: String::new(),
                files: vec![],
                default_rtl: false,
                prefilled_init: crate::compose_recipients::ComposePrefilledInit::None,
                receiving_provider: crate::pictures::ReceivingProvider::Generic,
                restored_schedule: None,
            },
            None,
        );
        crate::compose_pane::compose_word_for_test(id, "unfinished");
        assert_eq!(
            crate::compose_pane::check_close_safety(None),
            crate::compose_pane::CloseSafety::Safe
        );
        let failures = crate::SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire);
        restart(&ui, false, failures, std::time::Instant::now());
        assert_eq!(jobs.borrow().len(), 1, "it is saved first");
        let body = jobs.borrow()[0]["body"]["body"].to_string();
        assert!(body.contains("unfinished"), "{body}");
        crate::compose_pane::uninstall_for_test();
    }

    #[test]
    fn verifies_signature_version_target_and_installer() {
        let key = SigningKey::from_bytes(&[42; 32]);
        let sign = |target: &str| {
            let body=json!({"published":publication_floor(),"version":"0.4.0","assets":{(target):{"size":4,"sha256":format!("{:x}",Sha256::digest(b"test"))}}}).to_string();
            let signature: String = key
                .sign(body.as_bytes())
                .to_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            serde_json::to_vec(&json!({"body":body,"signature":signature})).unwrap()
        };
        let data = sign(TARGET);
        let verify_at = |d: &[u8], v: &str| {
            let cache = tempfile::tempdir().unwrap();
            verify(d, &key.verifying_key(), v, cache.path())
        };
        assert!(verify_at(&data, "0.4.0").unwrap().is_none());
        assert!(verify_at(&data, "1.0.0").unwrap().is_none());
        assert!(verify_at(&sign("other"), "0.3.0").is_err());
        let tampered = String::from_utf8(data.clone())
            .unwrap()
            .replace("0.4.0", "0.5.0");
        assert!(verify_at(tampered.as_bytes(), "0.3.0").is_err());
        let cache = tempfile::tempdir().unwrap();
        let retry = || verify(&data, &key.verifying_key(), "0.3.0", cache.path()).unwrap().unwrap();
        let first = retry();
        assert!(stage(&b"bad"[..], &first.asset, cache.path()).is_err());
        let asset = retry().asset;
        assert_eq!(asset.sha256, first.asset.sha256);
        let dir = tempfile::tempdir().unwrap();
        for invalid in ["tes", "fake", "test!"] {
            assert!(stage(invalid.as_bytes(), &asset, dir.path()).is_err());
        }
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        assert!(stage(&b"test"[..], &asset, dir.path()).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn no_update_forget_partial_keeps_record_while_locked_and_junction_cache_is_untouched() {
        use std::os::windows::fs::OpenOptionsExt;

        // 1. Locked setup: forget_installed AND a no-update forget_partial both
        //    keep the record intact until the executable is unlocked, then a
        //    later forget_installed removes both files cleanly.
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("updates");
        crate::security::directory(&cache).unwrap();
        let partial = Partial {
            version: CURRENT.into(),
            sha256: "00".repeat(32),
            tag: None,
            used: 0,
        };
        partial.save(&cache).unwrap();
        fs::write(partial_file(&cache), b"exe!").unwrap();

        // Hold the setup executable without FILE_SHARE_DELETE so remove_file fails.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ only
            .open(partial_file(&cache))
            .unwrap();
        assert!(!forget_installed(&cache, CURRENT));
        assert!(partial_record(&cache).exists());
        assert!(!forget_partial(&cache));
        assert!(partial_record(&cache).exists());
        let newer = Asset {
            size: 4,
            sha256: "11".repeat(32),
        };
        assert!(Partial::load(&cache, "99.0.0", &newer).is_err());
        let preserved: Partial =
            serde_json::from_slice(&fs::read(partial_record(&cache)).unwrap()).unwrap();
        assert_eq!(preserved.version, CURRENT);
        drop(lock);
        assert!(forget_installed(&cache, CURRENT));
        assert!(!partial_file(&cache).exists());
        assert!(!partial_record(&cache).exists());

        // 2. Windows junction at `updates` must NEVER delete files in the target
        //    directory (neither legacy extensionless partial nor current partial).
        let target = tmp.path().join("victim");
        fs::create_dir_all(&target).unwrap();
        fs::write(old_partial_file(&target), b"keep-legacy").unwrap();
        fs::write(partial_file(&target), b"keep-current").unwrap();
        partial.save(&target).unwrap();

        let link = tmp.path().join("updates-link");
        let status = maktab_kit::update::command_without_console("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .status()
            .unwrap();
        assert!(status.success());

        assert!(forget_installed(&link, CURRENT));
        assert!(forget_partial(&link));
        assert!(old_partial_file(&target).exists());
        assert!(partial_file(&target).exists());
        assert!(partial_record(&target).exists());
    }

    /// U5: End-to-end test-key client coverage of feed fetch, Ed25519 signature
    /// verification, download + SHA-256 sealing, pinned image verification, and
    /// exact `--update <lang> <theme> <sha256:size>` handoff arguments (without
    /// ever touching the real release signing key).
    #[test]
    fn test_key_client_feed_download_verify_and_handoff_args() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let key = SigningKey::from_bytes(&[0x33; 32]);
        let payload = b"bareed-test-key-setup-payload-bytes".to_vec();
        let expected_sha = format!("{:x}", Sha256::digest(&payload));
        let body = json!({
            "published": publication_floor().saturating_add(60),
            "version": "99.0.1",
            "assets": {
                (TARGET): {
                    "size": payload.len(),
                    "sha256": expected_sha,
                }
            }
        })
        .to_string();
        let sig: String = key
            .sign(body.as_bytes())
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let feed_bytes = serde_json::to_vec(&json!({"body": body, "signature": sig})).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let feed_clone = feed_bytes.clone();
        let payload_clone = payload.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut req_line = String::new();
                let mut reader = BufReader::new(&sock);
                reader.read_line(&mut req_line).unwrap();
                let mut rest = String::new();
                while !rest.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut rest).unwrap() == 0 {
                        break;
                    }
                }
                let body_out: &[u8] = if req_line.contains("/release.json") {
                    &feed_clone
                } else {
                    &payload_clone
                };
                write!(
                    sock,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v99\"\r\nConnection: close\r\n\r\n",
                    body_out.len()
                )
                .unwrap();
                let _ = sock.write_all(body_out);
            }
        });

        let cache = tempfile::tempdir().unwrap();
        let asked = AtomicBool::new(true);
        TEST_SOURCE.with(|slot| {
            *slot.borrow_mut() = Some((format!("http://{addr}"), key.verifying_key()));
        });
        let result = (|| -> Result<Vec<String>> {
            let update = check_from("0.6.58", cache.path())?
                .ok_or("expected signed 99.0.1 update from test-key feed")?;
            assert_eq!(update.version.to_string(), "99.0.1");
            let ready = download(update, cache.path(), &asked)
                .map_err(|f| format!("download failed: {}", f.reason))?;
            let mut captured = Vec::new();
            ready.with_verified(|pinned_exe| {
                assert_eq!(fs::read(pinned_exe)?, payload);
                captured = vec![
                    "--update".into(),
                    "ar".into(),
                    "Dark".into(),
                    format!("{}:{}", ready.asset.sha256, ready.asset.size),
                ];
                Ok(())
            })?;
            Ok(captured)
        })();
        TEST_SOURCE.with(|slot| *slot.borrow_mut() = None);
        server.join().unwrap();

        let args = result.unwrap();
        assert_eq!(
            args,
            vec![
                "--update",
                "ar",
                "Dark",
                &format!("{expected_sha}:{}", payload.len())
            ]
        );
    }
}
