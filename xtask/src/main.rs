//! Bareed's build, packaging and release tasks. Run with `cargo xtask <task>`.
//!
//! Every release step runs here so CI and a maintainer's machine do the same
//! thing, with no Python or shell scripts.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use flate2::{write::GzEncoder, Compression};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsStr,
    fs,
    path::Path,
    process::{Command, ExitCode},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

mod notices;
mod nuget;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const TARGETS: [&str; 3] = ["windows-x64", "macos-arm64", "linux-x64"];
const MAX_SETUP: u64 = 100 * 1024 * 1024;
/// The uninstaller in the app's folder is small like other Windows apps'
/// (no payload, no UI toolkit): fail the build if it ever grows past this.
const MAX_UNINSTALLER: u64 = 3 * 1024 * 1024;
const REPO: &str = "https://github.com/Hamza-Labs-Core/Bareed";
/// Feed for Bareed 0.5.3 and later, signed in CI with packaging/release.pub's key.
const FEED: &str = "website/release.json";
/// Feed for Bareed 0.5.2 and earlier, signed on the maintainer's machine with
/// packaging/update.pub's key. It stays at the last bridge release.
const LEGACY_FEED: &str = "website/update.json";

const USAGE: &str = "usage: cargo xtask <task>

  package <target>        bundle the built app into dist/ (macOS .app, Linux folder)
  setup <target> [--test] build dist/BareedSetup-<version>-<target>; on Windows, Authenticode-sign
                          the app and the setup when BAREED_SIGN_THUMBPRINT names a certificate
  test-setup <target>     install the setup program into a throwaway home, twice
  smoke [--debug]         start target/{release,debug}/bareed-desktop on an empty profile,
                          verify theme switching, crash resistance, and live RSS memory bounds
  sums <dir>              write <dir>/SHA256SUMS.txt
  version                 print the version in Cargo.toml
  site [version]          point the website's pages at a version's downloads (default: Cargo.toml)
  sign <dir>              sign website/release.json (key hex in BAREED_RELEASE_KEY)
  sign-legacy <dir>       sign website/update.json with the local Windows key
  verify-feed             check both feeds' signatures and the download links
  keygen <secret-file>    make a release key; writes the secret, prints the public key
  notices [--check]       write THIRD-PARTY-NOTICES.txt from Cargo.lock; --check fails if it
                          is stale or a dependency's licence is not on the allowlist

targets: windows-x64, macos-arm64, linux-x64";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned();
    if let Err(e) = env::set_current_dir(&root).map_err(Into::into).and_then(|_| run(&args)) {
        eprintln!("xtask: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run(args: &[&str]) -> Result {
    match args {
        ["package", t] => package(target(t)?),
        ["setup", t] => setup(target(t)?, false),
        ["setup", t, "--test"] => setup(target(t)?, true),
        ["test-setup", t] => test_setup(target(t)?),
        ["smoke"] => smoke(false),
        ["smoke", "--debug"] => smoke(true),
        ["sums", dir] => sums(Path::new(dir)),
        ["site"] => site(&version()?),
        ["site", v] if is_version(v) => site(v),
        ["version"] => Ok(println!("{}", version()?)),
        ["sign", dir] => {
            let hex = Zeroizing::new(env::var("BAREED_RELEASE_KEY").map_err(|_| "Set BAREED_RELEASE_KEY")?);
            let key = SigningKey::from_bytes(&*Zeroizing::new(unhex::<32>(hex.trim())?));
            sign(&key, "packaging/release.pub", Path::new(dir), FEED)
        }
        #[cfg(windows)]
        ["sign-legacy", dir] => {
            let path = std::path::PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?)
                .join("BareedRelease/update.dpapi");
            let seed = dpapi::unprotect(&fs::read(path)?)?;
            let key = SigningKey::from_bytes(&seed.as_slice().try_into().map_err(|_| "Bad legacy key")?);
            sign(&key, "packaging/update.pub", Path::new(dir), LEGACY_FEED)
        }
        ["verify-feed"] => verify_feed(),
        ["keygen", secret] => keygen(Path::new(secret)),
        ["notices"] => write_notices(false),
        ["notices", "--check"] => write_notices(true),
        _ => Err(USAGE.into()),
    }
}

fn target(name: &str) -> Result<&'static str> {
    TARGETS.into_iter().find(|t| *t == name).ok_or_else(|| format!("Unknown target {name}\n\n{USAGE}").into())
}

fn exe(target: &str) -> &'static str {
    if target == "windows-x64" { ".exe" } else { "" }
}

/// The package version from the root Cargo.toml.
fn version() -> Result<String> {
    let text = fs::read_to_string("Cargo.toml")?;
    let package = text.split("\n[").next().unwrap_or_default();
    package
        .lines()
        .find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"').map(str::to_owned))
        .filter(|v| is_version(v))
        .ok_or_else(|| "No package version in Cargo.toml".into())
}

/// The version being released: the tag's in a release run, else Cargo.toml's.
/// The release job checks out main, which may already be a version further.
fn release_version() -> Result<String> {
    let tag = env::var("GITHUB_REF_TYPE").is_ok_and(|t| t == "tag").then(|| env::var("GITHUB_REF_NAME").ok()).flatten();
    match tag {
        Some(tag) => tag_version(&tag),
        None => version(),
    }
}

fn tag_version(tag: &str) -> Result<String> {
    tag.strip_prefix('v').filter(|v| is_version(v)).map(str::to_owned).ok_or_else(|| format!("{tag} is not a release tag").into())
}

fn is_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn helper(program: impl AsRef<OsStr>) -> Command {
    let command = Command::new(program);
    #[cfg(windows)]
    let command = {
        let mut command = command;
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    command
}

fn cmd(program: impl AsRef<OsStr>, args: &[&str]) -> Command {
    let mut c = crate::helper(program);
    c.args(args);
    c
}

fn status(mut c: Command) -> Result {
    let s = c.status().map_err(|e| format!("{c:?}: {e}"))?;
    if !s.success() {
        return Err(format!("{c:?} failed with {s}").into());
    }
    Ok(())
}

fn copy(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result {
    let (from, to) = (from.as_ref(), to.as_ref());
    fs::copy(from, to).map_err(|e| format!("copy {} -> {}: {e}", from.display(), to.display()))?;
    Ok(())
}

fn codesign(path: &Path) -> Result {
    exec("codesign", &[&"--force", &"--sign", &"-", &path])?;
    exec("codesign", &[&"--verify", &path])
}

/// The RFC 3161 timestamp server of the Certum certificate.
const TIMESTAMP_URL: &str = "http://time.certum.pl";

/// Authenticode-sign a Windows file when the release build provides the
/// certificate (packaging/simplysign.ps1 exports BAREED_SIGN_THUMBPRINT after
/// logging in). Without it, branch and pull request builds stay unsigned.
fn authenticode(path: &Path) -> Result {
    let Some(thumbprint) = env::var("BAREED_SIGN_THUMBPRINT").ok().filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    let signtool = env::var_os("BAREED_SIGNTOOL").unwrap_or_else(|| "signtool".into());
    let sign = || {
        let mut c = crate::helper(&signtool);
        c.args(["sign", "/sha1", &thumbprint, "/fd", "sha256", "/tr", TIMESTAMP_URL, "/td", "sha256", "/d", "Bareed", "/du", "https://bareed.hamzalabs.dev"])
            .arg(path);
        status(c)
    };
    // The timestamp server and the cloud key are remote: retry a few times.
    let mut attempt = 1;
    while let Err(e) = sign() {
        if attempt == 4 {
            return Err(e);
        }
        eprintln!("signing {} failed ({e}); retrying", path.display());
        thread::sleep(Duration::from_secs(10 * attempt));
        attempt += 1;
    }
    let mut verify = crate::helper(&signtool);
    verify.args(["verify", "/pa", "/tw"]).arg(path);
    status(verify)
}

/// Run a system tool with a mix of text and path arguments.
fn exec(program: &str, args: &[&dyn AsRef<OsStr>]) -> Result {
    let mut c = crate::helper(program);
    c.args(args.iter().map(|a| a.as_ref()));
    status(c)
}

/// The tests can give the key of a mailbox to a program they start. A program for people
/// must not know that way: its key comes from the system only.
fn no_test_key(program: &[u8]) -> Result {
    let name = b"BAREED_TEST_MAILBOX_KEY";
    if program.windows(name.len()).any(|part| part == name) {
        return Err("the built program reads BAREED_TEST_MAILBOX_KEY: it was built for tests".into());
    }
    Ok(())
}

/// Bundle target/release/bareed-desktop the way each platform expects.
fn package(target: &str) -> Result {
    let version = version()?;
    let name = format!("Bareed-{version}-{target}");
    let dir = Path::new("dist").join(&name);
    fs::create_dir_all(&dir)?;
    let built = format!("target/release/bareed-desktop{}", exe(target));
    no_test_key(&fs::read(&built).map_err(|e| format!("{built}: {e}"))?)?;
    let assets = match target {
        "macos-arm64" => {
            let contents = dir.join("Bareed.app/Contents");
            let resources = contents.join("Resources");
            fs::create_dir_all(&resources)?;
            fs::create_dir_all(contents.join("MacOS"))?;
            copy(&built, contents.join("MacOS/Bareed"))?;
            copy("packaging/Info.plist", contents.join("Info.plist"))?;
            let iconset = Path::new("dist/Bareed.iconset");
            let _ = fs::remove_dir_all(iconset);
            fs::create_dir_all(iconset)?;
            for size in [16, 32, 128, 256, 512] {
                let s = size.to_string();
                let out = iconset.join(format!("icon_{size}x{size}.png"));
                exec("sips", &[&"-z", &s, &s, &"website/logo.png", &"--out", &out])?;
            }
            exec("iconutil", &[&"-c", &"icns", &iconset, &"-o", &resources.join("Bareed.icns")])?;
            fs::remove_dir_all(iconset)?;
            resources
        }
        "linux-x64" => {
            copy(&built, dir.join("Bareed"))?;
            copy("website/logo.png", dir.join("logo.png"))?;
            dir.clone()
        }
        _ => {
            copy(&built, dir.join("Bareed.exe"))?;
            dir.clone()
        }
    };
    fs::write(assets.join(".bareed-version"), format!("{version}\n"))?;
    copy("assets/fonts/OFL.txt", assets.join("OFL-NotoSansArabic.txt"))?;
    copy("assets/fonts/Alexandria-OFL.txt", assets.join("OFL-Alexandria.txt"))?;
    // Bareed's own licence and the licences of everything it ships.
    copy("LICENSE", assets.join("LICENSE.txt"))?;
    copy(notices::FILE, assets.join(notices::FILE))?;
    copy("README.md", dir.join("README.md"))?;
    if target == "macos-arm64" {
        codesign(&dir.join("Bareed.app"))?;
    }
    if target != "windows-x64" {
        let mut tar = tar::Builder::new(GzEncoder::new(
            fs::File::create(Path::new("dist").join(format!("{name}.tar.gz")))?,
            Compression::default(),
        ));
        tar.append_dir_all(&name, &dir)?;
        tar.into_inner()?.finish()?;
    }
    println!("{}", dir.display());
    Ok(())
}

/// Extracts the full git revision hash from a `cargo metadata` package `source`
/// string (e.g. `git+https://github.com/Hamza-Labs-Core/Maktab-Kit?rev=...#<40-hex>`).
fn extract_git_rev(source: &str) -> Result<String> {
    let (_, rev) = source
        .rsplit_once('#')
        .ok_or_else(|| format!("maktab-kit source has no #<rev>: {source}"))?;
    if rev.len() < 7 || rev.len() > 40 || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid maktab-kit git revision: {rev}").into());
    }
    Ok(rev.to_ascii_lowercase())
}

/// Locates the pinned `maktab-kit` git checkout and its full commit revision
/// from `cargo metadata`.
fn maktab_kit_checkout() -> Result<(std::path::PathBuf, String)> {
    let meta = notices::metadata()?;
    let pkg = meta["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["name"] == "maktab-kit")
        .ok_or("maktab-kit is not in cargo metadata")?;
    let manifest = pkg["manifest_path"]
        .as_str()
        .ok_or("maktab-kit manifest_path missing")?;
    let root = Path::new(manifest)
        .parent()
        .ok_or("invalid maktab-kit manifest_path")?
        .to_owned();
    let rev = match pkg["source"].as_str() {
        Some(source) => extract_git_rev(source)?,
        None => "local".to_owned(),
    };
    Ok((root, rev))
}

/// Returns the revision-isolated target directory `target/maktab-kit-setup/<rev>`
/// and prunes any sibling folders/files from older kit revisions (including
/// legacy un-scoped `release/`/`debug/` directories) so Cargo never links stale
/// `maktab-kit` artifacts across revisions and CI caches stay bounded.
fn kit_target_dir(base_target: &Path, rev: &str) -> Result<std::path::PathBuf> {
    if rev.is_empty()
        || !rev
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("invalid kit target revision segment: {rev}").into());
    }
    let container = base_target.join("maktab-kit-setup");
    fs::create_dir_all(&container)?;
    for entry in fs::read_dir(&container)? {
        let entry = entry?;
        if entry.file_name().to_str() == Some(rev) {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            let _ = fs::remove_dir_all(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(container.join(rev))
}

/// Build the setup program with the packaged app embedded as its payload,
/// using the pinned `maktab-kit` workspace (`maktab-setup` and `maktab-uninstall`).
fn setup(target: &str, test: bool) -> Result {
    if env::var_os("MAKTAB_SETUP_TEST_UI").is_some() {
        return Err(
            "MAKTAB_SETUP_TEST_UI must not be set in the environment when running `xtask setup` (shipped binaries must omit Slint debug info)."
                .into(),
        );
    }
    let version = version()?;
    let dist = Path::new("dist");
    let folder = dist.join(format!("Bareed-{version}-{target}"));
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let (kit_root, kit_rev) = maktab_kit_checkout()?;
    let kit_manifest = kit_root.join("Cargo.toml");
    let base_target = fs::canonicalize("target")
        .unwrap_or_else(|_| env::current_dir().unwrap().join("target"));
    let kit_target = kit_target_dir(&base_target, &kit_rev)?;
    let icon = fs::canonicalize("website/bareed.ico")?;
    let uninstall_env = [
        ("MAKTAB_UNINSTALL_APP", "Bareed"),
        ("MAKTAB_UNINSTALL_APP_AR", "بريد"),
        ("MAKTAB_UNINSTALL_VERSION", version.as_str()),
        ("MAKTAB_UNINSTALL_URL", "https://bareed.hamzalabs.dev/"),
        ("MAKTAB_UNINSTALL_LAYOUT", "versioned"),
        ("MAKTAB_UNINSTALL_REGISTRY_KEY", "Bareed"),
        ("MAKTAB_UNINSTALL_NAME", "BareedUninstall.exe"),
        ("MAKTAB_UNINSTALL_PROFILE_SUBPATH", r"Bareed\Desktop"),
        ("MAKTAB_UNINSTALL_APP_CONTAINER", "hamzalabs.bareed.attachmentviewer"),
    ];
    if target == "windows-x64" {
        package(target)?;
        // Sign the app before the setup embeds it, so the installed copy is signed too.
        authenticode(&folder.join("Bareed.exe"))?;
        // The small uninstaller Settings > Apps runs ships in the app's folder.
        let mut build = cmd(&cargo, &["build", "--release", "--locked", "-p", "maktab-uninstall"]);
        if test && target.starts_with("windows-") {
            build.args(["--features", "test-registry"]);
        }
        build
            .arg("--manifest-path")
            .arg(&kit_manifest)
            .arg("--target-dir")
            .arg(&kit_target)
            .env_remove("MAKTAB_SETUP_TEST_UI")
            .envs(uninstall_env)
            .env("MAKTAB_UNINSTALL_ICON", &icon);
        status(build)?;
        let uninstaller = folder.join("BareedUninstall.exe");
        copy(kit_target.join("release/maktab-uninstall.exe"), &uninstaller)?;
        let size = fs::metadata(&uninstaller)?.len();
        println!("BareedUninstall.exe: {size} bytes, limit {MAX_UNINSTALLER}");
        if size > MAX_UNINSTALLER {
            return Err(format!("BareedUninstall.exe is {size} bytes, over the {MAX_UNINSTALLER} byte limit").into());
        }
        authenticode(&uninstaller)?;
    }
    let payload = dist.join(format!("{target}.tgz"));
    {
        let mut tar = tar::Builder::new(GzEncoder::new(fs::File::create(&payload)?, Compression::default()));
        tar.follow_symlinks(false);
        match target {
            "windows-x64" => {
                for name in [
                    "Bareed.exe",
                    "BareedUninstall.exe",
                    ".bareed-version",
                    "README.md",
                    "OFL-NotoSansArabic.txt",
                    "OFL-Alexandria.txt",
                    "LICENSE.txt",
                    notices::FILE,
                ] {
                    tar.append_path_with_name(folder.join(name), format!("app/{name}"))?;
                }
            }
            "macos-arm64" => tar.append_dir_all("app", folder.join("Bareed.app"))?,
            _ => tar.append_dir_all("app", &folder)?,
        }
        tar.into_inner()?.finish()?;
    }
    let payload = fs::canonicalize(&payload)?;
    let mut build = cmd(&cargo, &["build", "--release", "--locked", "-p", "maktab-setup"]);
    if test && target.starts_with("windows-") {
        build.args(["--features", "test-registry"]);
    }
    build
        .arg("--manifest-path")
        .arg(&kit_manifest)
        .arg("--target-dir")
        .arg(&kit_target)
        .env_remove("MAKTAB_SETUP_TEST_UI")
        .env("MAKTAB_SETUP_BRAND", "bareed")
        .env("MAKTAB_SETUP_VERSION", &version)
        .env("MAKTAB_SETUP_ICON", &icon)
        .env("MAKTAB_SETUP_PAYLOAD", &payload);
    status(build)?;
    let ext = exe(target);
    let out = dist.join(format!("BareedSetup-{version}-{target}{ext}"));
    copy(kit_target.join(format!("release/maktab-setup{ext}")), &out)?;
    if target == "macos-arm64" {
        codesign(&out)?;
    }
    if target == "windows-x64" {
        authenticode(&out)?;
    }
    if target != "windows-x64" {
        let bundle = dist.join(format!("BareedSetup-{version}-{target}.tar.gz"));
        let mut tar = tar::Builder::new(GzEncoder::new(fs::File::create(&bundle)?, Compression::default()));
        if target == "macos-arm64" {
            let app = dist.join("Bareed Setup.app");
            let _ = fs::remove_dir_all(&app);
            fs::create_dir_all(app.join("Contents/MacOS"))?;
            fs::create_dir_all(app.join("Contents/Resources"))?;
            copy(&out, app.join("Contents/MacOS/BareedSetup"))?;
            copy(folder.join("Bareed.app/Contents/Resources/Bareed.icns"), app.join("Contents/Resources/Bareed.icns"))?;
            let info = fs::read_to_string("packaging/Info.plist")?
                .replace("dev.hamzalabs.bareed", "dev.hamzalabs.bareed.setup")
                .replace("<string>Bareed</string>", "<string>BareedSetup</string>");
            fs::write(app.join("Contents/Info.plist"), info)?;
            codesign(&app)?;
            tar.append_dir_all("Bareed Setup.app", &app)?;
        } else {
            tar.append_path_with_name(&out, out.file_name().unwrap())?;
        }
        tar.into_inner()?.finish()?;
    }
    if test {
        // Run tests AFTER the shipped setup binary is copied to `dist/`,
        // enabling Slint debug info ONLY for test-time ElementHandle checks.
        let mut t = cmd(&cargo, &["test", "--release", "--locked", "-p", "maktab-setup", "-p", "maktab-install"]);
        t.arg("--manifest-path")
            .arg(&kit_manifest)
            .arg("--target-dir")
            .arg(&kit_target)
            .env("MAKTAB_SETUP_TEST_UI", "1")
            .env("MAKTAB_SETUP_BRAND", "bareed")
            .env("MAKTAB_SETUP_VERSION", &version)
            .env("MAKTAB_SETUP_ICON", &icon)
            .env("MAKTAB_SETUP_PAYLOAD", &payload);
        status(t)?;
        if target == "windows-x64" {
            let mut t = cmd(&cargo, &["test", "--release", "--locked", "-p", "maktab-uninstall"]);
            t.arg("--manifest-path")
                .arg(&kit_manifest)
                .arg("--target-dir")
                .arg(&kit_target)
                .envs(uninstall_env)
                .env("MAKTAB_UNINSTALL_ICON", &icon);
            status(t)?;
        }
    }
    println!("{}", out.display());
    Ok(())
}

/// Install the setup program twice into a throwaway home, as a fresh install and an upgrade.
fn test_setup(target: &str) -> Result {
    let version = version()?;
    let setup = fs::canonicalize(format!("dist/BareedSetup-{version}-{target}{}", exe(target)))?;
    let home = tempfile::tempdir()?;
    let h = home.path();
    // Every setup and uninstaller run below lists itself under this
    // throwaway key instead of the real Settings > Apps.
    let key = TestKey(format!(r"Software\BareedTest-{}", std::process::id()));
    if target == "windows-x64" {
        env::set_var("BAREED_TEST_REGISTRY_ROOT", format!(r"HKCU\{}", key.0));
    }
    for _ in 0..2 {
        let mut c = crate::helper(&setup);
        c.arg("--quiet");
        if target == "windows-x64" {
            // Both, so a test install never touches the real Start menu or app folder.
            c.env("LOCALAPPDATA", h.join("Local")).env("APPDATA", h.join("Roaming"));
        } else {
            c.env("HOME", h).env("XDG_DATA_HOME", h.join(".local/share"));
        }
        status(c)?;
    }
    let (app, extra, assets) = match target {
        "windows-x64" => (
            h.join("Local/Programs/Bareed/current/Bareed.exe"),
            h.join("Roaming/Microsoft/Windows/Start Menu/Programs/Bareed.lnk"),
            h.join("Local/Programs/Bareed/current"),
        ),
        "macos-arm64" => {
            exec("codesign", &[&"--verify", &h.join("Applications/Bareed.app")])?;
            (
                h.join("Applications/Bareed.app/Contents/MacOS/Bareed"),
                h.join("Applications/Bareed.app/Contents/Info.plist"),
                h.join("Applications/Bareed.app/Contents/Resources"),
            )
        }
        _ => (
            h.join(".local/opt/Bareed/current/Bareed"),
            h.join(".local/share/applications/dev.hamzalabs.bareed.desktop"),
            h.join(".local/opt/Bareed/current"),
        ),
    };
    let licences = ["OFL-NotoSansArabic.txt", "OFL-Alexandria.txt", "LICENSE.txt", notices::FILE].map(|f| assets.join(f));
    for file in [&app, &extra].into_iter().chain(&licences) {
        if fs::metadata(file).map(|m| m.len()).unwrap_or(0) == 0 {
            return Err(format!("Setup did not install {}", file.display()).into());
        }
    }
    if target == "windows-x64" {
        close_running_for_update(&setup, h, &app)?;
        uninstall_windows(h, &key)?;
        #[cfg(windows)]
        uninstall_with_data(&setup, h, &key)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(&app)?.permissions().mode() & 0o111 == 0 {
            return Err(format!("{} is not executable", app.display()).into());
        }
    }
    #[cfg(unix)]
    {
        // Exercise supervisor and worker without opening a real mailbox.
        use std::os::unix::fs::PermissionsExt;
        fs::remove_file(&app)?;
        fs::write(&app, br#"#!/bin/sh
if [ $# = 0 ]; then
    echo launched >> "$HOME/recoveries"
    printf no-args > "$HOME/relaunched"
else
    printf '%s' "$1" > "$HOME/relaunched"
fi
"#)?;
        fs::set_permissions(&app, fs::Permissions::from_mode(0o700))?;
        fs::write(assets.join(".bareed-version"), "999.0.0")?;
        #[cfg(target_os = "linux")]
        {
            let base = h.join(".local/opt/Bareed");
            // The second quiet install retained a backup. Move it aside in
            // this disposable home before simulating the next rename gap.
            let previous = base.join(".bareed-previous");
            if previous.try_exists()? {
                fs::rename(&previous, h.join("earlier-install"))?;
            }
            fs::rename(base.join("current"), &previous)?;
            let launcher = base.join(".bareed-recover");
            let launch = || crate::helper(&launcher).arg("--launch")
                .env("HOME", h).env("XDG_DATA_HOME", h.join(".local/share")).spawn();
            let mut first = launch()?;
            let mut second = launch()?;
            if !first.wait()?.success() || !second.wait()?.success() || !app.is_file()
                || base.join(".bareed-previous").exists() {
                return Err("Concurrent Linux launch failed to restore current".into());
            }
            let start = Instant::now();
            while fs::read_to_string(h.join("recoveries")).unwrap_or_default().lines().count() < 2 {
                if start.elapsed() > Duration::from_secs(5) {
                    return Err("Recovered app did not receive both launch requests".into());
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
        let expected = format!("{}:{}", sha256(&setup)?, fs::metadata(&setup)?.len());
        let base = if target == "macos-arm64" { h.join("Applications") } else { h.join(".local/opt/Bareed") };
        let reason = base.join(".bareed-update-failed");
        let relaunched = h.join("relaunched");
        for legacy in [false, true] {
            let staged = h.join("BareedSetup");
            fs::copy(&setup, &staged)?;
            let log = h.join("setup-stderr");
            let mut command = crate::helper(&staged);
            command.arg("--update").env("HOME", h).env("XDG_DATA_HOME", h.join(".local/share"))
                .stderr(fs::File::create(&log)?);
            if legacy {
                fs::remove_file(&reason)?;
                fs::remove_file(&relaunched)?;
            } else {
                command.args(["ar", "Dark", &expected]);
            }
            let mut child = command.spawn()?;
            if legacy {
                // 0.6.33 drops the staged TempPath immediately after spawn.
                fs::remove_file(&staged)?;
            }
            let start = Instant::now();
            loop {
                if start.elapsed() > Duration::from_secs(20) {
                    return Err(format!("Automatic setup did not exit and relaunch (legacy={legacy})").into());
                }
                if let Some(status) = child.try_wait()? {
                    if status.code() != Some(1) { return Err(format!("Unexpected setup status {status}").into()); }
                    let expected_arg = "--update-failed";
                    if fs::read_to_string(&relaunched).as_deref().ok() == Some(expected_arg) {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(50));
            }
            // A missing executable also returns failure. Require evidence that
            // the unlinked image actually reached the installer version check.
            if !fs::read_to_string(&log)?.contains("A newer version is already installed.") {
                return Err(format!("Setup stopped before downgrade validation (legacy={legacy})").into());
            }
            // Check the entire versioned handoff, including its ownership header.
            if fs::read(&reason)? != b"maktab-update-failure-v1\nA newer version is already installed." {
                return Err("Automatic setup did not reach the version check".into());
            }
        }
        let require_all_legacy = env::var_os("CI").is_some();
        let mut releases = vec![
            ("0.6.33", "BAREED_LEGACY_SETUP"),
            ("0.6.34", "BAREED_LEGACY_SETUP_34"),
            ("0.6.10", "BAREED_LEGACY_SETUP_10"),
            ("0.6.57", "BAREED_LEGACY_SETUP_57"),
            ("0.6.60", "BAREED_LEGACY_SETUP_60"),
            ("0.6.61", "BAREED_LEGACY_SETUP_61"),
            ("0.6.64", "BAREED_LEGACY_SETUP_64"),
            ("0.6.65", "BAREED_LEGACY_SETUP_65"),
        ];
        releases.retain(|(old, var)| require_all_legacy || env::var_os(var).is_some() || *old == "0.6.33");
        // Two at a time: each has a home of its own and mostly waits.
        let next = std::sync::atomic::AtomicUsize::new(0);
        let run = || -> std::result::Result<(), String> {
            while let Some((old, var)) = releases.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                legacy_upgrade(&setup, target, &version, old, var).map_err(|e| format!("Updating {old}: {e}"))?;
            }
            Ok(())
        };
        thread::scope(|s| {
            let other = s.spawn(run);
            let mine = run();
            mine.and(other.join().unwrap_or_else(|_| Err("An upgrade test panicked".into())))
        })?;
        // Last: macOS counts crashes per app, so the tests above would see them.
        #[cfg(target_os = "macos")]
        if let Some(homes) = env::var_os("BAREED_TEST_MAC_HOME") {
            close_after_crashes(&Path::new(&homes).join("0.6.65").canonicalize()?)?;
        }
    }
    println!("setup installed {version} twice");
    Ok(())
}

/// Exact `--update` arguments each released Bareed version passes to the new
/// setup executable: 0.6.10..0.6.34 pass bare `--update` (and unlink the staged
/// copy after spawn), while 0.6.35+ (including 0.6.57) pass
/// `--update <lang> <theme> <sha256:size>`.
#[allow(dead_code)]
fn legacy_update_args(old: &str, expected_digest: &str) -> (Vec<String>, bool) {
    let parts: Vec<u32> = old.split('.').filter_map(|p| p.parse().ok()).collect();
    let modern = parts.len() == 3 && (parts[0], parts[1], parts[2]) >= (0, 6, 35);
    if modern {
        (
            vec![
                "--update".into(),
                "en".into(),
                "Dark".into(),
                expected_digest.into(),
            ],
            false,
        )
    } else {
        (vec!["--update".into()], true)
    }
}

/// Tests upgrading from a pinned released Bareed installer (`old`) using the
/// exact `--update` invocation that released client sends. In CI, missing
/// fixture env vars fail immediately instead of substituting the current build.
#[cfg(unix)]
fn legacy_upgrade(setup: &Path, target: &str, version: &str, old: &str, fixture: &str) -> Result {
    let home = tempfile::tempdir()?;
    // Match the HOME used by security(1) to configure the CI keychain.
    let resolved = match env::var_os("BAREED_TEST_MAC_HOME") {
        Some(parent) if cfg!(target_os = "macos") => Path::new(&parent).join(old).canonicalize()?,
        _ => home.path().canonicalize()?,
    };
    let h = resolved.as_path();
    let data = h.join(".local/share");
    let mac = target == "macos-arm64";
    let base = if mac { h.join("Applications") } else { h.join(".local/opt/Bareed") };
    let current = base.join(if mac { "Bareed.app" } else { "current" });
    let marker = current.join(if mac { "Contents/Resources/.bareed-version" } else { ".bareed-version" });
    let profile = if mac { h.join("Library/Application Support") } else { data.clone() };
    if base.try_exists()? || profile.join("Bareed").try_exists()? {
        return Err("Expected a fresh legacy test home".into());
    }
    fs::create_dir_all(&profile)?;
    let legacy = env::var_os(fixture);
    if legacy.is_none() && env::var_os("CI").is_some() {
        return Err(format!("CI requires released {old} installer in {fixture}; refusing to substitute current setup").into());
    }
    let mut install = crate::helper(legacy.as_deref().unwrap_or_else(|| setup.as_os_str()));
    install.arg("--quiet").env("HOME", h).env("XDG_DATA_HOME", &data);
    status(install)?;
    if legacy.is_none() {
        fs::write(&marker, old)?;
    }
    if fs::read_to_string(&marker)?.trim() != old {
        return Err(format!("Expected a {old} installation").into());
    }
    let relative = if mac { "Contents/MacOS/Bareed" } else { "Bareed" };
    let original = sha256(&current.join(relative))?;
    let receipt = base.join(format!(".bareed-files-{original}"));
    let receipted = !mac && matches!(old, "0.6.61" | "0.6.64") && legacy.is_some();
    if receipted && !receipt.is_file() {
        return Err("Missing released Bareed receipt".into());
    }
    // The first release whose own setup records its files.
    if !mac && old == "0.6.65" && legacy.is_some() && !current.join(".maktab-manifest").is_file() {
        return Err("Missing released file record".into());
    }
    if !mac { fs::write(current.join("personal-note.txt"), b"keep this note")?; }
    let old_image = base.join(".bareed-previous").join(relative);
    // Setup carries the note over. Nothing needs reporting, so it must end
    // without a word.
    let log = h.join("setup-stderr");
    let mut update = start_update(setup, h, &data, old, &log)?;
    let start = Instant::now();
    loop {
        if let Some(status) = update.try_wait()? {
            if !status.success() { return Err(format!("Legacy setup failed with {status}").into()); }
            break;
        }
        if start.elapsed() > Duration::from_secs(60) {
            let notice = setup_notice(&log)?;
            let _ = update.kill();
            let _ = update.wait();
            return Err(format!("Setup for {old} did not exit. It reported: {notice:?}").into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    if let Some(notice) = setup_notice(&log)? {
        return Err(format!("Setup reported its own files after {old}: {notice}").into());
    }
    // The released and branch builds can share a version number. Verify both
    // sides of the swap against their actual payloads.
    let packaged = Path::new("dist").join(format!("Bareed-{version}-{target}"));
    let payload = if mac { packaged.join("Bareed.app") } else { packaged };
    if fs::read_to_string(&marker)?.trim() != version
        || sha256(&current.join(relative))? != sha256(&payload.join(relative))?
        || (!mac && fs::read(current.join("personal-note.txt"))? != b"keep this note")
        || (receipted && (receipt.exists() || old_image.exists()))
        || (!receipted && sha256(&old_image)? != original)
    {
        return Err("Legacy setup did not replace the installation".into());
    }
    let kept = kept_files(&base, &current)?;
    if !kept.is_empty() {
        return Err(format!("Setup left copies of its own files after {old}: {kept:?}").into());
    }
    opened_and_held(&base, &profile, None, old)?;
    close_installed(&base)?;
    let mailbox = mailbox_mark(&profile);

    // Now with something of the user's: a menu entry they changed on Linux, a
    // file of theirs in the retained copy on macOS.
    let desktop = data.join("applications/dev.hamzalabs.bareed.desktop");
    let custom = if mac {
        let custom = base.join(".bareed-previous/Contents/Resources/personal-note.txt");
        fs::write(&custom, "keep this note")?;
        custom
    } else {
        let custom = fs::read_to_string(&desktop)?.replace("Name=Bareed", "Name=My mail");
        fs::write(&desktop, custom)?;
        desktop.clone()
    };
    let wanted = fs::read(&custom)?;
    let launcher = base.join(".bareed-recover");
    if !mac && old == "0.6.65" {
        // As after an update that stopped right after the swap: the menu entry
        // still starts the old program. Setup must renew it without a word.
        fs::remove_file(&launcher)?;
        fs::copy(&old_image, &launcher)?;
    }
    let mut update = start_update(setup, h, &data, version, &log)?;
    let start = Instant::now();
    let notice = loop {
        if let Some(notice) = setup_notice(&log)? { break notice; }
        if let Some(status) = update.try_wait()? {
            return Err(format!("Setup ended with {status} and did not report a kept file").into());
        }
        if start.elapsed() > Duration::from_secs(60) {
            let _ = update.kill();
            let _ = update.wait();
            return Err("Setup did not report a kept file".into());
        }
        thread::sleep(Duration::from_millis(100));
    };
    let result = (|| -> Result {
        // The new Bareed opens its mailbox and runs while the window is up.
        opened_and_held(&base, &profile, mailbox, old)?;
        if let Some(status) = update.try_wait()? {
            return Err(format!("Setup ended with {status} before anyone read: {notice}").into());
        }
        if mac {
            let parked = fs::read_dir(&base)?.flatten()
                .find(|e| e.file_name().to_string_lossy().starts_with(".bareed-kept-"))
                .ok_or("Setup did not keep the changed copy")?.path();
            if fs::read(parked.join("Contents/Resources/personal-note.txt"))? != wanted {
                return Err("Setup changed a personal file".into());
            }
        } else {
            // That entry and nothing else: the retained copy went silently.
            if notice != format!("Kept existing desktop entry {}", desktop.display()) {
                return Err(format!("Unexpected report: {notice}").into());
            }
            if fs::read(&desktop)? != wanted {
                return Err("Setup changed the user's menu entry".into());
            }
            if sha256(&launcher)? != sha256(&current.join(relative))? {
                return Err("The menu entry still starts the old version".into());
            }
        }
        #[cfg(target_os = "linux")]
        {
            // Close it as a window manager does. Setup must then really end.
            close_window(update.id())?;
            let start = Instant::now();
            loop {
                match update.try_wait()? {
                    Some(status) if status.success() => break,
                    Some(status) => return Err(format!("Setup ended with {status} after its report").into()),
                    None if start.elapsed() > Duration::from_secs(20) =>
                        return Err("Setup kept running after its window was closed".into()),
                    None => thread::sleep(Duration::from_millis(100)),
                }
            }
        }
        Ok(())
    })();
    // macOS gives a runner no way to click another program's window, so the
    // test ends its own setup there, after everything above was checked.
    if update.try_wait()?.is_none() {
        let _ = update.kill();
        let _ = update.wait();
    }
    result?;
    close_installed(&base)?;
    println!("legacy {old} -> {version}: silent update, then a reported one, each with Bareed reopened");
    Ok(())
}

/// Starts setup the way released version `old` does, keeping its messages.
#[cfg(unix)]
fn start_update(setup: &Path, h: &Path, data: &Path, old: &str, log: &Path) -> Result<std::process::Child> {
    let staged = h.join("BareedSetup");
    fs::copy(setup, &staged)?;
    let expected = format!("{}:{}", sha256(&staged)?, fs::metadata(&staged)?.len());
    let (args, unlink_after_spawn) = legacy_update_args(old, &expected);
    let update = crate::helper(&staged)
        .args(&args)
        .env("HOME", h)
        .env("XDG_DATA_HOME", data)
        .stderr(fs::File::create(log)?)
        .spawn()?;
    if unlink_after_spawn {
        // 0.6.10..0.6.34 drop the staged TempPath immediately after spawn.
        fs::remove_file(&staged)?;
    }
    Ok(update)
}

/// What setup reported after updating, if anything. The Bareed it starts
/// writes to the same file, so only setup's own complete lines count.
#[cfg(unix)]
fn setup_notice(log: &Path) -> Result<Option<String>> {
    let text = String::from_utf8_lossy(&fs::read(log)?).into_owned();
    Ok(text.split_inclusive('\n').filter(|line| line.ends_with('\n'))
        .find_map(|line| line.strip_prefix("Bareed updated. "))
        .map(|notice| notice.trim_end().to_owned()))
}

/// Files setup set aside because it could not tell whose they were.
#[cfg(unix)]
fn kept_files(base: &Path, current: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut found = Vec::new();
    for folder in [base, current] {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains("(kept") || name.starts_with(".bareed-kept-") { found.push(entry.path()); }
        }
    }
    Ok(found)
}

/// The mailbox's CURRENT file. Opening the mailbox always replaces it.
#[cfg(unix)]
fn mailbox_mark(profile: &Path) -> Option<(u64, std::time::SystemTime)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(profile.join("Bareed/Desktop/mail.rocks/CURRENT")).ok()?;
    Some((meta.ino(), meta.modified().ok()?))
}

/// Waits until the relaunched Bareed opened its mailbox, then checks it stays
/// open by the lock it holds. `before` is the mailbox as the last one left it.
#[cfg(unix)]
fn opened_and_held(base: &Path, profile: &Path, before: Option<(u64, std::time::SystemTime)>, old: &str) -> Result {
    let lock = fs::OpenOptions::new().read(true).write(true).open(base.join(".bareed-install.lock"))?;
    // The mailbox cannot change until the relaunched desktop has acquired its
    // shared install lock. An earlier exclusive probe could win the race and
    // make installed_lock() fail during startup.
    let launched = Instant::now();
    while mailbox_mark(profile).is_none_or(|now| Some(now) == before) {
        if launched.elapsed() > Duration::from_secs(60) {
            let root = profile.join("Bareed/Desktop");
            return Err(format!("No mailbox after {old} upgrade (profile={}, vault lock={}, vault={}, database={})",
                root.is_dir(), root.join("vault.lock").exists(), root.join("vault").exists(),
                root.join("mail.rocks").is_dir()).into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    let held_since = Instant::now();
    loop {
        match lock.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {
                if held_since.elapsed() >= Duration::from_secs(3) { return Ok(()); }
            }
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            Ok(()) => return Err("Relaunched desktop released its install lock".into()),
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Close only this isolated installation through its normal setup request.
#[cfg(unix)]
fn close_installed(base: &Path) -> Result {
    let lock = fs::OpenOptions::new().read(true).write(true).open(base.join(".bareed-install.lock"))?;
    let request = fs::OpenOptions::new().create(true).truncate(false)
        .read(true).write(true).open(base.join(".bareed-quit"))?;
    // The running Bareed looks for a waiting setup by sharing this lock for a
    // moment. Setup simply asks again then, and so does this check.
    let asking = Instant::now();
    loop {
        match request.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if asking.elapsed() < Duration::from_secs(5) =>
                thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("Could not ask Bareed to close: {e}").into()),
        }
    }
    let closing = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if closing.elapsed() < Duration::from_secs(20) =>
                thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.into()),
        }
    }
}

/// A Bareed that crashed several times must still open its mailbox and close
/// for setup, without macOS first asking whether to reopen its windows.
#[cfg(target_os = "macos")]
fn close_after_crashes(h: &Path) -> Result {
    let (base, profile) = (h.join("Applications"), h.join("Library/Application Support"));
    let app = base.join("Bareed.app/Contents/MacOS/Bareed");
    // Seven are enough for the question; one more leaves some room.
    for crashes in 0..=8 {
        let mailbox = mailbox_mark(&profile);
        let mut running = crate::helper(&app)
            .env("HOME", h).env("XDG_DATA_HOME", h.join(".local/share")).spawn()?;
        let checked = opened_and_held(&base, &profile, mailbox, "the last")
            .and_then(|()| if crashes < 8 {
                exec("kill", &[&"-ABRT", &running.id().to_string()])
            } else {
                close_installed(&base)
            });
        if let Err(e) = checked {
            let _ = running.kill();
            let _ = running.wait();
            return Err(format!("Bareed after {crashes} crashes: {e}").into());
        }
        running.wait()?;
    }
    println!("Bareed closed for setup after 8 crashes");
    Ok(())
}

/// Asks the one visible window of process `pid` to close, the message a
/// window manager sends for its close button.
#[cfg(target_os = "linux")]
fn close_window(pid: u32) -> Result {
    use x11rb::{connection::Connection, protocol::xproto::*};
    let (x, screen) = x11rb::connect(None)?;
    let root = x.setup().roots[screen].root;
    let atom = |name: &str| -> Result<u32> { Ok(x.intern_atom(false, name.as_bytes())?.reply()?.atom) };
    let (owner, protocols, delete) = (atom("_NET_WM_PID")?, atom("WM_PROTOCOLS")?, atom("WM_DELETE_WINDOW")?);
    let start = Instant::now();
    loop {
        let mut windows = Vec::new();
        for window in x.query_tree(root)?.reply()?.children {
            // A window can go between these questions; that one is not ours.
            let Ok(owned) = x.get_property(false, window, owner, AtomEnum::CARDINAL, 0, 1)?.reply() else { continue };
            let Ok(attributes) = x.get_window_attributes(window)?.reply() else { continue };
            if owned.value32().and_then(|mut v| v.next()) == Some(pid) && attributes.map_state == MapState::VIEWABLE {
                windows.push(window);
            }
        }
        if let [window] = windows[..] {
            let event = ClientMessageEvent::new(32, window, protocols, [delete, x11rb::CURRENT_TIME, 0, 0, 0]);
            x.send_event(false, window, EventMask::NO_EVENT, event)?.check()?;
            x.flush()?;
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(format!("Expected one setup window, found {}", windows.len()).into());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Open the installed app on a throwaway profile, then update over it: setup
/// must close the app itself and replace its folder while files were in use.
fn close_running_for_update(setup: &Path, h: &Path, app: &Path) -> Result {
    let profile = tempfile::tempdir()?;
    // A request file left by a setup that was killed must not close Bareed.
    fs::write(h.join("Local/Programs/Bareed/.bareed-quit"), b"")?;
    // Started like the Start menu shortcut does, from its own folder.
    let mut running = crate::helper(app)
        .current_dir(app.parent().ok_or("No install folder")?)
        .arg("--data-dir")
        .arg(profile.path())
        .env("LOCALAPPDATA", h.join("Local"))
        .env("APPDATA", h.join("Roaming"))
        .spawn()?;
    let current = profile.path().join("mail.rocks/CURRENT");
    let start = Instant::now();
    while fs::metadata(&current).map(|m| m.len() == 0).unwrap_or(true) {
        if let Some(s) = running.try_wait()? {
            return Err(format!("Installed Bareed exited early with {s}").into());
        }
        if start.elapsed() > Duration::from_secs(60) {
            let _ = running.kill();
            let _ = running.wait();
            return Err("Installed Bareed did not open within 60 seconds".into());
        }
        thread::sleep(Duration::from_millis(200));
    }
    thread::sleep(Duration::from_secs(3));
    if let Some(s) = running.try_wait()? {
        return Err(format!("A leftover setup request closed Bareed ({s})").into());
    }
    let mut c = crate::helper(setup);
    // Like an update Bareed started: setup begins inside the folder it moves.
    c.args(["--quiet", "--close"])
        .current_dir(app.parent().ok_or("No install folder")?)
        .env("LOCALAPPDATA", h.join("Local"))
        .env("APPDATA", h.join("Roaming"));
    let mut update = c.spawn()?;
    let start = Instant::now();
    let updated: Result = loop {
        if let Some(s) = update.try_wait()? {
            break if s.success() { Ok(()) } else { Err(format!("setup --quiet --close failed with {s}").into()) };
        }
        if start.elapsed() > Duration::from_secs(180) {
            let _ = update.kill();
            let _ = update.wait();
            break Err("setup --quiet --close did not finish within 3 minutes".into());
        }
        thread::sleep(Duration::from_millis(200));
    };
    let start = Instant::now();
    let exited = loop {
        if let Some(status) = running.try_wait()? {
            break Some(status);
        }
        if start.elapsed() > Duration::from_secs(30) {
            let _ = running.kill();
            let _ = running.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(200));
    };
    updated?;
    // A crash on the way out shows only in the exit status.
    match exited {
        Some(status) if status.success() => {}
        Some(status) => return Err(format!("Bareed closed for setup with {status}").into()),
        None => return Err("Setup did not close the running Bareed".into()),
    }
    if fs::metadata(app).map(|m| m.len()).unwrap_or(0) == 0 {
        return Err("Setup lost Bareed while updating over a running copy".into());
    }
    println!("setup closed a running Bareed and updated it");
    Ok(())
}

/// A throwaway HKCU key, deleted when test-setup ends however it ends.
struct TestKey(String);
impl Drop for TestKey {
    fn drop(&mut self) {
        if cfg!(windows) {
            let _ = crate::helper("reg").args(["delete", &format!(r"HKCU\{}", self.0), "/f"])
                .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        }
    }
}

/// One value of the test install's Settings > Apps entry, as `reg` prints it.
fn listed(key: &TestKey, name: &str) -> Option<String> {
    let out = crate::helper("reg")
        .args(["query", &format!(r"HKCU\{}\Uninstall\Bareed", key.0), "/v", name])
        .output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    out.status.success().then(|| text.lines().find(|l| l.trim_start().starts_with(name))
        .and_then(|l| l.split("    ").filter(|p| !p.is_empty()).last()).unwrap_or_default().trim().to_owned())
}

/// Uninstall as Settings > Apps does, through the uninstaller in the app's
/// folder, and check it removes the program and its entry and keeps the
/// mail profile. The throwaway home and key keep it off the real ones.
fn uninstall_windows(h: &Path, key: &TestKey) -> Result {
    let base = h.join("Local/Programs/Bareed");
    let uninstaller = base.join("current/BareedUninstall.exe");
    let size = fs::metadata(&uninstaller).map(|m| m.len()).unwrap_or(0);
    if size == 0 || size > MAX_UNINSTALLER {
        return Err(format!("Setup installed an uninstaller of {size} bytes").into());
    }
    let command = listed(key, "QuietUninstallString").ok_or("Setup did not list Bareed in Settings > Apps")?;
    let expected = format!("\"{}\" --quiet", uninstaller.display().to_string().replace('/', "\\"));
    if !command.eq_ignore_ascii_case(&expected) {
        return Err(format!("Settings > Apps would run {command}, not {expected}").into());
    }
    let profile = h.join("Local/Bareed/Desktop");
    fs::create_dir_all(profile.join("updates"))?;
    fs::write(profile.join("keep-me"), b"mail")?;
    fs::write(profile.join("updates/BareedSetup-Ab12Cd.exe"), b"staged")?;
    let mut c = crate::helper(&uninstaller);
    c.arg("--quiet")
        .env("LOCALAPPDATA", h.join("Local"))
        .env("APPDATA", h.join("Roaming"));
    status(c)?;
    program_gone(&base, key)?;
    if h.join("Roaming/Microsoft/Windows/Start Menu/Programs/Bareed.lnk").exists() {
        return Err("Uninstall left the Start menu shortcut".into());
    }
    // A matching name does not prove ownership without a publisher signature.
    if fs::read(profile.join("updates/BareedSetup-Ab12Cd.exe"))? != b"staged" {
        return Err("Uninstall changed an unsigned download".into());
    }
    if fs::read(profile.join("keep-me")).ok().as_deref() != Some(&b"mail"[..]) {
        return Err("Uninstall touched the mail profile".into());
    }
    println!("BareedUninstall.exe ({size} bytes) removed Bareed and kept the mail profile");
    Ok(())
}

/// Waits for the uninstaller's work to end, then checks nothing is left.
fn program_gone(base: &Path, key: &TestKey) -> Result {
    // The uninstaller Settings > Apps started answers once the app is gone.
    // Its worker then removes that program's own file, the install lock and
    // the folder, in that order: the folder going is the end of the work.
    let start = Instant::now();
    while base.exists() && start.elapsed() < Duration::from_secs(30) {
        thread::sleep(Duration::from_millis(100));
    }
    if base.exists() {
        let entries = fs::read_dir(base)?.map(|entry| entry.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        return Err(format!("Uninstall left {} containing {entries:?}", base.display()).into());
    }
    if listed(key, "DisplayName").is_some() {
        return Err("Uninstall left Bareed in Settings > Apps".into());
    }
    Ok(())
}

/// Installs again and uninstalls through the window, with "Also delete my mail
/// data" ticked. The mail goes; the settings shared by all Maktab apps stay.
#[cfg(windows)]
fn uninstall_with_data(setup: &Path, h: &Path, key: &TestKey) -> Result {
    let in_home = |mut c: Command| {
        c.env("LOCALAPPDATA", h.join("Local")).env("APPDATA", h.join("Roaming"));
        c
    };
    let mut install = crate::helper(setup);
    install.arg("--quiet");
    status(in_home(install))?;
    let base = h.join("Local/Programs/Bareed");
    let profile = h.join("Local/Bareed/Desktop");
    if fs::read(profile.join("keep-me")).ok().as_deref() != Some(&b"mail"[..]) {
        return Err("No mail data to delete".into());
    }
    let shared = h.join("Roaming/Maktab/Shared");
    let files = [
        ("settings.json", r#"{"version":1,"language":"arabic","theme":"dark","dark_page":"slate","dark_pages":true}"#),
        ("settings.json.bak", r#"{"version":1,"language":"arabic"}"#),
        ("settings.lock", ""),
    ];
    fs::create_dir_all(&shared)?;
    for (name, text) in files {
        fs::write(shared.join(name), text)?;
    }
    let mut uninstall = in_home(crate::helper(base.join("current/BareedUninstall.exe"))).spawn()?;
    let start = Instant::now();
    let mut asked = false;
    let ended = loop {
        if let Some(status) = uninstall.try_wait()? {
            break if status.success() { Ok(()) } else { Err(format!("The uninstaller ended with {status}")) };
        }
        if start.elapsed() > Duration::from_secs(90) {
            let _ = crate::helper("taskkill").args(["/PID", &uninstall.id().to_string(), "/T", "/F"]).status();
            let _ = uninstall.wait();
            break Err(format!("The uninstaller did not finish (window seen: {asked}, mail data left: {})", profile.exists()));
        }
        if !asked {
            asked = task_dialog::tick_and_uninstall(uninstall.id());
        } else if !profile.exists() {
            // Only its report is left, or still to come. Until then this
            // changes nothing: the removal can no longer be cancelled.
            task_dialog::close(uninstall.id());
        }
        thread::sleep(Duration::from_millis(200));
    };
    ended?;
    program_gone(&base, key)?;
    if h.join("Local/Bareed").exists() {
        return Err("Delete my data left mail data".into());
    }
    for (name, text) in files {
        if fs::read(shared.join(name)).ok().as_deref() != Some(text.as_bytes()) {
            return Err(format!("Delete my data touched the shared Maktab file {name}").into());
        }
    }
    println!("BareedUninstall.exe deleted the mail data and kept the shared Maktab settings");
    Ok(())
}

/// Answers the uninstaller's window. Only windows of the process the test
/// started, and of those it started, are ever touched.
#[cfg(windows)]
mod task_dialog {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE, WM_USER,
        },
    };

    const TDM_CLICK_BUTTON: u32 = WM_USER + 102;
    const TDM_CLICK_VERIFICATION: u32 = WM_USER + 113;
    /// The uninstaller's own number for its Uninstall button.
    const UNINSTALL: usize = 100;

    struct Search {
        family: Vec<u32>,
        found: Option<HWND>,
    }

    /// `root` and every process below it.
    fn family(root: u32) -> Vec<u32> {
        let mut pairs = Vec::new();
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return vec![root];
            }
            let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snapshot, &mut entry);
            while more != 0 {
                pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
                more = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
        }
        let mut family = vec![root];
        let mut next = 0;
        while let Some(&parent) = family.get(next) {
            for &(id, above) in &pairs {
                if above == parent && !family.contains(&id) {
                    family.push(id);
                }
            }
            next += 1;
        }
        family
    }

    unsafe extern "system" fn look(window: HWND, data: LPARAM) -> i32 {
        let search = &mut *(data as *mut Search);
        let mut owner = 0;
        GetWindowThreadProcessId(window, &mut owner);
        let mut class = [0u16; 16];
        let length = GetClassNameW(window, class.as_mut_ptr(), class.len() as i32).max(0) as usize;
        if IsWindowVisible(window) != 0 && search.family.contains(&owner)
            && String::from_utf16_lossy(&class[..length]) == "#32770"
        {
            search.found = Some(window);
            return 0;
        }
        1
    }

    fn window(root: u32) -> Option<HWND> {
        let mut search = Search { family: family(root), found: None };
        unsafe { EnumWindows(Some(look), &mut search as *mut Search as LPARAM) };
        search.found
    }

    pub fn tick_and_uninstall(root: u32) -> bool {
        window(root).is_some_and(|w| unsafe {
            PostMessageW(w, TDM_CLICK_VERIFICATION, 1, 0) != 0 && PostMessageW(w, TDM_CLICK_BUTTON, UNINSTALL, 0) != 0
        })
    }

    pub fn close(root: u32) {
        if let Some(w) = window(root) {
            unsafe { PostMessageW(w, WM_CLOSE, 0, 0) };
        }
    }
}

const SMOKE_MIN_RSS_KIB: u64 = 1024;
const SMOKE_MAX_RELEASE_RSS_KIB: u64 = 300 * 1024;
const SMOKE_MAX_DEBUG_RSS_KIB: u64 = 420 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessMemory {
    rss_kib: u64,
    peak_kib: Option<u64>,
}

fn smoke_profile(debug: bool) -> (&'static str, String, u64) {
    if debug {
        (
            "debug",
            format!("target/debug/bareed-desktop{}", env::consts::EXE_SUFFIX),
            SMOKE_MAX_DEBUG_RSS_KIB,
        )
    } else {
        (
            "release",
            format!("target/release/bareed-desktop{}", env::consts::EXE_SUFFIX),
            SMOKE_MAX_RELEASE_RSS_KIB,
        )
    }
}

#[allow(dead_code)]
fn parse_proc_status_kib(text: &str) -> Result<ProcessMemory> {
    let mut rss_kib = None;
    let mut peak_kib = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            if let Some(tok) = rest.split_whitespace().next() {
                rss_kib = Some(tok.parse::<u64>()?);
            }
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            if let Some(tok) = rest.split_whitespace().next() {
                peak_kib = Some(tok.parse::<u64>()?);
            }
        }
    }
    let rss_kib = rss_kib.ok_or("Missing VmRSS in /proc/<pid>/status")?;
    Ok(ProcessMemory { rss_kib, peak_kib })
}

#[allow(dead_code)]
fn parse_ps_rss_kib(text: &str) -> Result<u64> {
    let token = text
        .split_whitespace()
        .next()
        .ok_or("Empty output from ps -o rss=")?;
    Ok(token.parse::<u64>()?)
}

#[allow(dead_code)]
fn parse_csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if in_quotes && chars.peek() == Some(&'"') => {
                let _ = chars.next();
                current.push('"');
            }
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                fields.push(std::mem::take(&mut current));
            }
            _ => current.push(c),
        }
    }
    fields.push(current);
    fields
}

#[allow(dead_code)]
fn parse_tasklist_csv_kib(text: &str, pid: u32) -> Result<u64> {
    let wanted = pid.to_string();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let fields = parse_csv_fields(line);
        if fields.len() >= 5 && fields[1].trim() == wanted {
            let digits: String = fields[4].chars().filter(char::is_ascii_digit).collect();
            if digits.is_empty() {
                return Err(format!("No numeric memory value in tasklist row: {line}").into());
            }
            return Ok(digits.parse::<u64>()?);
        }
    }
    Err(format!("PID {pid} not found in tasklist output: {}", text.trim()).into())
}

fn process_memory_kib(pid: u32) -> Result<ProcessMemory> {
    #[cfg(target_os = "linux")]
    {
        let text = fs::read_to_string(format!("/proc/{pid}/status"))?;
        parse_proc_status_kib(&text)
    }
    #[cfg(target_os = "macos")]
    {
        let out = crate::helper("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()?;
        if !out.status.success() {
            return Err(format!("ps failed for pid {pid} with {}", out.status).into());
        }
        let rss_kib = parse_ps_rss_kib(&String::from_utf8_lossy(&out.stdout))?;
        Ok(ProcessMemory {
            rss_kib,
            peak_kib: None,
        })
    }
    #[cfg(windows)]
    {
        let out = crate::helper("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()?;
        if !out.status.success() {
            return Err(format!("tasklist failed for pid {pid} with {}", out.status).into());
        }
        let rss_kib = parse_tasklist_csv_kib(&String::from_utf8_lossy(&out.stdout), pid)?;
        Ok(ProcessMemory {
            rss_kib,
            peak_kib: None,
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = pid;
        Err("Unsupported OS for process memory measurement".into())
    }
}

fn check_smoke_memory(
    profile: &str,
    mem: ProcessMemory,
    limit_kib: u64,
) -> std::result::Result<(), String> {
    let rss_mib = mem.rss_kib as f64 / 1024.0;
    let limit_mib = limit_kib / 1024;
    if mem.rss_kib < SMOKE_MIN_RSS_KIB {
        return Err(format!(
            "smoke ({profile}): rss = {rss_mib:.1} MiB is below the 1 MiB minimum sanity range"
        ));
    }
    if mem.rss_kib > limit_kib {
        return Err(format!(
            "smoke ({profile}): rss = {rss_mib:.1} MiB exceeded the {limit_mib} MiB limit"
        ));
    }
    Ok(())
}

fn format_smoke_memory_line(profile: &str, mem: ProcessMemory, limit_kib: u64) -> String {
    let rss_mib = mem.rss_kib as f64 / 1024.0;
    let limit_mib = limit_kib / 1024;
    match mem.peak_kib {
        Some(peak_kib) => format!(
            "smoke ({profile}): rss = {rss_mib:.1} MiB, peak = {:.1} MiB (limit {limit_mib} MiB)",
            peak_kib as f64 / 1024.0
        ),
        None => format!("smoke ({profile}): rss = {rss_mib:.1} MiB (limit {limit_mib} MiB)"),
    }
}

fn append_smoke_summary(
    path: &Path,
    profile: &str,
    mem: ProcessMemory,
    limit_kib: u64,
    passed: bool,
) -> Result {
    use std::io::Write as _;
    const HEADER: &str = "| Profile | OS | RSS (MiB) | Peak RSS (MiB) | Limit (MiB) | Status |";
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    if !existing.contains(HEADER) {
        writeln!(file)?;
        writeln!(file, "### Smoke Memory Gate")?;
        writeln!(file)?;
        writeln!(file, "{HEADER}")?;
        writeln!(file, "| --- | --- | ---: | ---: | ---: | --- |")?;
    }
    let peak = mem
        .peak_kib
        .map_or_else(|| "n/a".to_owned(), |k| format!("{:.1}", k as f64 / 1024.0));
    let status = if passed { "pass" } else { "FAIL" };
    writeln!(
        file,
        "| {profile} | {} | {:.1} | {peak} | {} | {status} |",
        env::consts::OS,
        mem.rss_kib as f64 / 1024.0,
        limit_kib / 1024
    )?;
    Ok(())
}

/// Start the built app on an empty profile and check it opens its mailbox,
/// keeps running without crashing, follows the theme another Maktab app chose,
/// and stays within the live OS RSS memory range.
fn smoke(debug: bool) -> Result {
    let profile = tempfile::tempdir()?;
    let shared = tempfile::tempdir()?;
    let (profile_name, app, limit_kib) = smoke_profile(debug);
    let startup_timeout = Duration::from_secs(if debug { 120 } else { 60 });
    let theme_timeout = Duration::from_secs(if debug { 10 } else { 2 });
    let mut child = crate::helper(&app)
        .arg("--data-dir")
        .arg(profile.path())
        .env("MAKTAB_SETTINGS_DIR", shared.path())
        .spawn()
        .map_err(|e| format!("Failed to start {app}: {e}"))?;
    let current = profile.path().join("mail.rocks/CURRENT");
    let start = Instant::now();
    let result = loop {
        if let Some(s) = child.try_wait()? {
            break Err(format!("Bareed ({profile_name}) exited early with {s}"));
        }
        if fs::metadata(&current).map(|m| m.len() > 0).unwrap_or(false) {
            thread::sleep(Duration::from_secs(2));
            break match child.try_wait()? {
                Some(s) => Err(format!(
                    "Bareed ({profile_name}) exited after opening its mailbox with {s}"
                )),
                None => follows_theme(shared.path(), profile.path(), &mut child, theme_timeout)
                    .and_then(|()| {
                        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                            return Err(format!(
                                "Bareed ({profile_name}) exited after theme checks with {s}"
                            ));
                        }
                        let mem = process_memory_kib(child.id()).map_err(|e| e.to_string())?;
                        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                            return Err(format!(
                                "Bareed ({profile_name}) exited while measuring memory with {s}"
                            ));
                        }
                        println!("{}", format_smoke_memory_line(profile_name, mem, limit_kib));
                        let check = check_smoke_memory(profile_name, mem, limit_kib);
                        if let Some(summary) =
                            env::var_os("GITHUB_STEP_SUMMARY").filter(|v| !v.is_empty())
                        {
                            if let Err(e) = append_smoke_summary(
                                Path::new(&summary),
                                profile_name,
                                mem,
                                limit_kib,
                                check.is_ok(),
                            ) {
                                eprintln!("xtask: failed to append GITHUB_STEP_SUMMARY: {e}");
                            }
                        }
                        check
                    }),
            };
        }
        if start.elapsed() > startup_timeout {
            break Err(format!(
                "Bareed ({profile_name}) did not open its mailbox within {} seconds",
                startup_timeout.as_secs()
            ));
        }
        thread::sleep(Duration::from_millis(250));
    };
    let _ = child.kill();
    let _ = child.wait();
    result?;
    println!("smoke ({profile_name}) test passed");
    Ok(())
}

/// This program stands in for another Maktab app: it writes the shared file as
/// Maktab-Kit does. Bareed notes the theme it shows in `theme.txt`, and must
/// leave the other app's file as it is.
fn follows_theme(
    shared: &Path,
    profile: &Path,
    child: &mut std::process::Child,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let file = shared.join("settings.json");
    for (word, language, shown) in [("dark", "arabic", "Dark"), ("light", "english", "Light")] {
        let new = shared.join("settings.json.new");
        let text = format!(
            r#"{{"version":1,"language":"{language}","theme":"{word}","dark_page":"slate","dark_pages":true}}"#
        );
        fs::write(&new, &text)
            .and_then(|()| fs::rename(&new, &file))
            .map_err(|e| e.to_string())?;
        let start = Instant::now();
        while fs::read_to_string(profile.join("theme.txt"))
            .ok()
            .as_deref()
            != Some(shown)
        {
            if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                return Err(format!(
                    "Bareed exited while following the shared {word} theme with {s}"
                ));
            }
            if start.elapsed() > timeout {
                return Err(format!(
                    "Bareed did not follow the shared {word} theme within {} seconds",
                    timeout.as_secs()
                ));
            }
            thread::sleep(Duration::from_millis(20));
        }
        println!(
            "followed the shared {word} theme after {} ms",
            start.elapsed().as_millis()
        );
        // Bareed saves its own copy now; the shared file is not its to change.
        thread::sleep(Duration::from_millis(500));
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            return Err(format!(
                "Bareed exited after applying the shared {word} theme with {s}"
            ));
        }
        if fs::read_to_string(&file).ok().as_deref() != Some(text.as_str()) {
            return Err("Bareed changed the shared settings of another app".into());
        }
    }
    Ok(())
}

fn sha256(path: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    Ok(hex(&hasher.finalize()))
}

fn sums(dir: &Path) -> Result {
    let mut names: Vec<String> = fs::read_dir(dir)?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("BareedSetup-"))
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(format!("No setup files in {}", dir.display()).into());
    }
    let mut out = String::new();
    for name in names {
        out += &format!("{} *{name}\n", sha256(&dir.join(&name))?);
    }
    fs::write(dir.join("SHA256SUMS.txt"), &out)?;
    print!("{out}");
    Ok(())
}

fn download_url(version: &str, target: &str) -> String {
    let file = if target == "windows-x64" { format!("BareedSetup-{version}-{target}.exe") } else { format!("BareedSetup-{version}-{target}.tar.gz") };
    format!("{REPO}/releases/download/v{version}/{file}")
}

/// The website's pages that carry the release links and version labels.
const PAGES: [&str; 2] = ["website/index.html", "website/ar/index.html"];

/// Rewrite the release links and version labels in every website page.
fn site(version: &str) -> Result {
    for path in PAGES {
        let html = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        fs::write(path, point_at(&html, version).map_err(|e| format!("{path}: {e}"))?)?;
    }
    println!("website points at {version}");
    Ok(())
}

/// Replace every "v<old>" release tag and "BareedSetup-<old>-" file name.
fn point_at(html: &str, version: &str) -> Result<String> {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(i) = rest.find(|c| c == 'v' || c == 'B') {
        out += &rest[..i];
        rest = &rest[i..];
        let (prefix, after) = if let Some(r) = rest.strip_prefix("BareedSetup-") { ("BareedSetup-", r) } else if let Some(r) = rest.strip_prefix('v') { ("v", r) } else { (&rest[..1], &rest[1..]) };
        let len = after.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(after.len());
        let candidate = after[..len].trim_end_matches('.');
        let boundary = out.chars().last().map_or(true, |c| !c.is_ascii_alphanumeric());
        if prefix != "B" && boundary && is_version(candidate) {
            out += prefix;
            out += version;
            rest = &after[candidate.len()..];
        } else {
            out += prefix;
            rest = after;
        }
    }
    out += rest;
    for t in TARGETS {
        if !out.contains(&download_url(version, t)) {
            return Err(format!("no download link for {t}").into());
        }
    }
    Ok(out)
}

fn manifest(dir: &Path, version: &str) -> Result<String> {
    let mut assets = serde_json::Map::new();
    for t in TARGETS {
        // Kit defaults to Unix archives. Bareed uses supervised setup on every OS.
        let filename = format!("BareedSetup-{version}-{t}{}", exe(t));
        let file = dir.join(&filename);
        let size = fs::metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?.len();
        if !(1..=MAX_SETUP).contains(&size) {
            return Err(format!("Invalid size for {}: {size} bytes, the limit is {MAX_SETUP}", file.display()).into());
        }
        assets.insert(
            t.into(),
            serde_json::json!({"filename": filename, "sha256": sha256(&file)?, "size": size}),
        );
    }
    let published = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    Ok(serde_json::json!({"version": version, "published": published, "assets": assets}).to_string())
}

fn public_key(path: &str) -> Result<VerifyingKey> {
    Ok(VerifyingKey::from_bytes(&unhex::<32>(fs::read_to_string(path)?.trim())?)?)
}

fn sign(key: &SigningKey, public: &str, dir: &Path, feed: &str) -> Result {
    if key.verifying_key() != public_key(public)? {
        return Err(format!("The signing key does not match {public}").into());
    }
    let body = manifest(dir, &release_version()?)?;
    if feed == FEED {
        // The release job checks out main. Authenticate its live feed before
        // replacing it, even when deliberately publishing an older version.
        let live = signed_manifest(feed, public)?;
        check_publication(&live, &serde_json::from_str(&body)?)?;
    }
    let signature = hex(&key.sign(body.as_bytes()).to_bytes());
    fs::write(feed, serde_json::json!({"body": body, "signature": signature}).to_string() + "\n")?;
    println!("signed {feed}");
    Ok(())
}

fn check_publication(live: &serde_json::Value, next: &serde_json::Value) -> Result {
    let published = next["published"].as_u64().ok_or("Missing publication time")?;
    // A pre-timestamp release is the only valid undated predecessor.
    if let Some(value) = live.get("published") {
        let previous = value.as_u64().ok_or("Invalid live publication time")?;
        if published < previous || (published == previous && live["version"] != next["version"]) {
            return Err("Publication time conflicts with the live release feed".into());
        }
    }
    Ok(())
}

fn signed_manifest(feed: &str, public: &str) -> Result<serde_json::Value> {
    let envelope: serde_json::Value = serde_json::from_slice(&fs::read(feed)?)?;
    let body = envelope["body"].as_str().ok_or_else(|| format!("{feed} has no body"))?;
    let signature = Signature::from_bytes(&unhex::<64>(envelope["signature"].as_str().ok_or("No signature")?)?);
    public_key(public)?
        .verify_strict(body.as_bytes(), &signature)
        .map_err(|_| format!("{feed} is not signed by {public}"))?;
    Ok(serde_json::from_str(body)?)
}

/// Check a feed's signature and manifest; returns its version.
fn check_feed(feed: &str, public: &str) -> Result<String> {
    let manifest = signed_manifest(feed, public)?;
    let version = manifest["version"].as_str().filter(|v| is_version(v)).ok_or("Unexpected release version")?;
    for t in TARGETS {
        let asset = &manifest["assets"][t];
        let sha = asset["sha256"].as_str().unwrap_or_default();
        let size = asset["size"].as_u64().unwrap_or(0);
        if sha.len() != 64 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) || !(1..=MAX_SETUP).contains(&size) {
            return Err(format!("{feed}: invalid asset for {t}").into());
        }
    }
    Ok(version.to_owned())
}

fn verify_feed() -> Result {
    let legacy = check_feed(LEGACY_FEED, "packaging/update.pub")?;
    let version = check_feed(FEED, "packaging/release.pub")?;
    for path in PAGES {
        let html = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        for t in TARGETS {
            if !html.contains(&download_url(&version, t)) {
                return Err(format!("{path} has no {version} download link for {t}").into());
            }
        }
    }
    println!("feeds verified: release {version}, legacy {legacy}");
    Ok(())
}

fn keygen(secret: &Path) -> Result {
    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *seed).map_err(|e| format!("No randomness: {e}"))?;
    let key = SigningKey::from_bytes(&seed);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    // Only the owner may read the secret.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(secret)?;
    std::io::Write::write_all(&mut file, hex(&*seed).as_bytes())?;
    println!("{}", hex(key.verifying_key().as_bytes()));
    Ok(())
}

/// Build THIRD-PARTY-NOTICES.txt, or check the committed one is current.
fn write_notices(check: bool) -> Result {
    // Every platform's packages, once each.
    let mut names = std::collections::BTreeSet::new();
    for platform in notices::PLATFORMS {
        names.extend(notices::tree("bareed-desktop", platform)?);
    }
    let packages = notices::shipped(&notices::metadata()?, &names)?;
    let mut bad = notices::violations(&packages);
    bad.extend(notices::missing_bundled(&packages));
    bad.extend(notices::missing_texts(&packages));
    if !bad.is_empty() {
        return Err(format!(
            "Dependencies Bareed (MPL-2.0) cannot ship as they are:\n  {}",
            bad.join("\n  ")
        )
        .into());
    }
    let mut extras = bundled_extras()?;
    extras.extend(nuget::extras(&packages, Path::new("target/notices-cache"))?);
    let text = notices::render(&packages, &extras)?;
    if check {
        let committed = fs::read_to_string(notices::FILE).unwrap_or_default();
        if !notices::same(&committed, &text) {
            // Say where it differs, so a platform-specific difference is easy to see in CI.
            let committed = committed.replace("\r\n", "\n");
            let line = committed.lines().zip(text.lines()).position(|(a, b)| a != b);
            let line = line.unwrap_or_else(|| committed.lines().count().min(text.lines().count()));
            let show = |t: &str| t.lines().skip(line.saturating_sub(2)).take(5).collect::<Vec<_>>().join("\n    ");
            fs::create_dir_all("target")?;
            fs::write("target/THIRD-PARTY-NOTICES.generated.txt", &text)?;
            return Err(format!(
                "{} is out of date: run cargo xtask notices and commit it.\nFirst difference at line {}:\n  committed:\n    {}\n  generated (target/THIRD-PARTY-NOTICES.generated.txt):\n    {}",
                notices::FILE,
                line + 1,
                show(&committed),
                show(&text)
            )
            .into());
        }
        println!("{} is current: {} packages, all licences allowed", notices::FILE, packages.len());
    } else {
        fs::write(notices::FILE, &text)?;
        println!("wrote {}: {} packages", notices::FILE, packages.len());
    }
    Ok(())
}

/// Parts of Bareed that are not crates but ship in it, with their licences.
fn bundled_extras() -> Result<Vec<(String, String, String)>> {
    Ok(vec![
        (
            "Noto Sans Arabic font (assets/fonts/NotoSansArabic-Variable.ttf)".into(),
            "OFL-1.1".into(),
            fs::read_to_string("assets/fonts/OFL.txt")?,
        ),
        (
            "Alexandria font (Maktab-Kit, ui/fonts/Alexandria-UI.ttf)".into(),
            "OFL-1.1".into(),
            fs::read_to_string("assets/fonts/Alexandria-OFL.txt")?,
        ),
        (
            "Cantarell font for window frames, on Linux only (sctk-adwaita, src/title/Cantarell-Regular.ttf)".into(),
            "OFL-1.1".into(),
            fs::read_to_string("assets/fonts/Cantarell-OFL.txt")?,
        ),
        (
            "free-email-domains list (assets/free-email-domains.txt)".into(),
            "MIT".into(),
            fs::read_to_string("assets/free-email-domains.LICENSE.txt")?,
        ),
        // The fonts and data the attachment viewers' engines carry inside them.
        (
            "Carlito fonts (Nosos, nosos-text/fonts)".into(),
            "OFL-1.1".into(),
            fs::read_to_string("assets/fonts/viewers/Carlito-OFL.txt")?,
        ),
        (
            "Caladea fonts (Nosos, nosos-text/fonts)".into(),
            "OFL-1.1".into(),
            fs::read_to_string("assets/fonts/viewers/Caladea-OFL.txt")?,
        ),
        (
            "Liberation fonts (Nosos, nosos-text/fonts)".into(),
            "OFL-1.1".into(),
            fs::read_to_string("assets/fonts/viewers/Liberation-OFL.txt")?,
        ),
        (
            "Noto Naskh Arabic font (Nosos, nosos-text/fonts)".into(),
            "OFL-1.1".into(),
            fs::read_to_string("assets/fonts/viewers/NotoNaskhArabic-OFL.txt")?,
        ),
        (
            "Noto Emoji font (Nosos, nosos-text/fonts)".into(),
            "OFL-1.1".into(),
            fs::read_to_string("assets/fonts/viewers/NotoEmoji-OFL.txt")?,
        ),
        (
            "Noto Sans Symbols 2 font (Nosos, nosos-text/fonts)".into(),
            "OFL-1.1".into(),
            fs::read_to_string("assets/fonts/viewers/NotoSansSymbols2-OFL.txt")?,
        ),
        (
            "Preset shape data (Rosoom, rosoom-core/src/presets.xml)".into(),
            "MIT".into(),
            fs::read_to_string("assets/fonts/viewers/rosoom-preset-data-MIT.txt")?,
        ),
        (
            "Foxit base PDF fonts (hayro-font, assets)".into(),
            "BSD-3-Clause".into(),
            fs::read_to_string("assets/fonts/viewers/hayro-foxit-fonts-LICENSE.txt")?,
        ),
        (
            "Adobe CMap resources (hayro-cmap, assets/cmaps.brotli)".into(),
            "BSD-3-Clause".into(),
            fs::read_to_string("assets/fonts/viewers/hayro-adobe-cmaps-LICENSE.txt")?,
        ),
        (
            "American English hyphenation patterns (hyphenation, patterns/hyph-en-us)".into(),
            "hyph-en-us".into(),
            fs::read_to_string("assets/fonts/viewers/hyph-en-us-LICENSE.txt")?,
        ),
    ])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex<const N: usize>(s: &str) -> Result<[u8; N]> {
    if s.len() != 2 * N || !s.is_ascii() {
        return Err("Malformed hex".into());
    }
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)?;
    }
    Ok(out)
}

#[cfg(windows)]
mod dpapi {
    use std::ptr;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
    };
    use zeroize::{Zeroize, Zeroizing};

    pub fn unprotect(bytes: &[u8]) -> super::Result<Zeroizing<Vec<u8>>> {
        let input = CRYPT_INTEGER_BLOB { cbData: bytes.len().try_into()?, pbData: bytes.as_ptr().cast_mut() };
        let mut output = CRYPT_INTEGER_BLOB::default();
        unsafe {
            if CryptUnprotectData(&input, ptr::null_mut(), ptr::null(), ptr::null(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            let copy = Zeroizing::new(buffer.to_vec());
            buffer.zeroize();
            LocalFree(output.pbData.cast());
            Ok(copy)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_that_takes_the_key_of_the_tests_is_not_packaged() {
        assert!(no_test_key(b"").is_ok());
        assert!(no_test_key(b"\0BAREED_TEST_MAILBOX\0_KEY").is_ok());
        assert!(no_test_key(b"\x7fELF\0BAREED_TEST_MAILBOX_KEY\0").is_err());
        // The name is the one the tests use.
        let vault = include_str!("../../src/vault.rs");
        assert!(no_test_key(vault.as_bytes()).is_err());
    }

    #[test]
    fn versions_and_hex_round_trip() {
        assert!(is_version("0.5.10"));
        for bad in ["0.5", "0.5.x", "v0.5.1", "0..1", "1.2.3.4"] {
            assert!(!is_version(bad), "{bad}");
        }
        let bytes = [0u8, 1, 0xab, 0xff];
        assert_eq!(unhex::<4>(&hex(&bytes)).unwrap(), bytes);
        assert!(unhex::<4>("00").is_err());
    }

    #[test]
    fn site_rewrites_release_links_in_every_language() {
        let links: String = TARGETS.iter().map(|t| format!("<a href=\"{}\">", download_url("0.6.29", t))).collect();
        for (page, kept) in [
            (format!("<span>v0.6.29</span><p>Draft v3, version 2.0 and vivid 1.2.3</p>{links}"), "<p>Draft v3, version 2.0 and vivid 1.2.3</p>"),
            (format!("<span dir=\"ltr\">v0.6.29</span><p>تنزيل بريد</p>{links}"), "<p>تنزيل بريد</p>"),
        ] {
            let out = point_at(&page, "0.6.30").unwrap();
            assert!(!out.contains("0.6.29"), "{out}");
            assert!(out.contains("v0.6.30</span>") && out.contains(kept), "{out}");
            for t in TARGETS {
                assert!(out.contains(&download_url("0.6.30", t)));
            }
        }
        assert!(point_at("<p>No links</p>", "0.6.30").is_err());
    }

    #[test]
    fn site_footers_carry_the_licence_and_the_slint_badge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let badge = root.join("website/MadeWithSlint-logo-dark.svg");
        let slint = fs::read(&badge).unwrap();
        assert!(slint.starts_with(b"<svg") && slint.len() > 1000, "the badge is the local, unmodified SVG");
        for (page, prefix) in [("website/index.html", ""), ("website/ar/index.html", "../")] {
            let html = fs::read_to_string(root.join(page)).unwrap();
            let footer = &html[html.find("<footer").unwrap()..html.find("</footer>").unwrap()];
            assert!(footer.contains("https://github.com/Hamza-Labs-Core/Bareed/blob/main/LICENSE"), "{page}");
            assert!(footer.contains("MPL-2.0"), "{page}");
            assert!(footer.contains(&format!("src=\"{prefix}MadeWithSlint-logo-dark.svg\"")), "{page}");
            assert!(footer.contains("href=\"https://slint.dev\""), "{page}");
            // Nothing in the footer loads from another site.
            assert!(!footer.contains("src=\"http"), "{page}");
        }
        assert!(fs::metadata(root.join("website/fonts/OFL.txt")).unwrap().len() > 0);
    }

    #[test]
    fn a_release_tag_names_the_version_to_sign() {
        assert_eq!(tag_version("v0.6.68").unwrap(), "0.6.68");
        for bad in ["0.6.68", "v0.6", "main", "v0.6.68-rc1"] {
            assert!(tag_version(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn signing_refuses_publication_before_live_feed() {
        let live = serde_json::json!({"version":"1.2.0", "published":200});
        let rollback = |published: u64| serde_json::json!({"version":"1.1.0", "published":published});
        assert!(check_publication(&live, &rollback(199)).is_err());
        assert!(check_publication(&live, &rollback(200)).is_err());
        check_publication(&live, &live).unwrap();
        check_publication(&live, &rollback(201)).unwrap();
        check_publication(&serde_json::json!({"version":"0.6.33"}), &live).unwrap();
    }

    #[test]
    fn signed_feed_verifies_and_tampering_fails() {
        let dir = tempfile::tempdir().unwrap();
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = dir.path().join("key.pub");
        fs::write(&public, hex(key.verifying_key().as_bytes())).unwrap();
        let v = "9.8.7";
        for t in TARGETS {
            fs::write(dir.path().join(format!("BareedSetup-{v}-{t}{}", exe(t))), t).unwrap();
        }
        let body = manifest(dir.path(), v).unwrap();
        let signed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(signed["published"].as_u64().unwrap() > 0);
        for t in TARGETS {
            assert_eq!(
                signed["assets"][t]["filename"],
                format!("BareedSetup-{v}-{t}{}", exe(t))
            );
        }
        let feed = dir.path().join("feed.json");
        let sig = hex(&key.sign(body.as_bytes()).to_bytes());
        fs::write(&feed, serde_json::json!({"body": body, "signature": sig}).to_string()).unwrap();
        let (f, p) = (feed.to_str().unwrap(), public.to_str().unwrap());
        assert_eq!(check_feed(f, p).unwrap(), v);
        fs::write(&feed, serde_json::json!({"body": body.replace("9.8.7", "9.8.8"), "signature": sig}).to_string()).unwrap();
        assert!(check_feed(f, p).is_err());
    }

    #[test]
    fn legacy_update_args_match_each_released_bareed_version() {
        for old in ["0.6.10", "0.6.33", "0.6.34"] {
            let (args, unlink) = legacy_update_args(old, "deadbeef:123");
            assert_eq!(args, vec!["--update"], "{old}");
            assert!(unlink, "{old} drops staged TempPath after spawn");
        }
        for modern in ["0.6.35", "0.6.57", "0.6.58", "0.6.60", "0.6.61", "0.6.64", "0.6.65"] {
            let (args, unlink) = legacy_update_args(modern, "deadbeef:123");
            assert_eq!(args, vec!["--update", "en", "Dark", "deadbeef:123"], "{modern}");
            assert!(!unlink, "{modern} keeps staged setup for digest verification");
        }
    }

    #[test]
    fn kit_target_dir_changes_with_rev_and_prunes_stale_revisions() {
        let rev1 = "74d33123bd44aac437fbe91607906e801f359511";
        let rev2 = "18d07a65f9cc189e4e45a84f27bcc378ef289981";
        assert_eq!(
            extract_git_rev(&format!(
                "git+https://github.com/Hamza-Labs-Core/Maktab-Kit?rev={rev1}#{rev1}"
            ))
            .unwrap(),
            rev1
        );
        assert!(extract_git_rev("git+https://example.com/no-hash").is_err());

        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("target");
        // Seed a legacy un-scoped `release/` folder and an older rev1 folder.
        let legacy_release = base.join("maktab-kit-setup/release");
        fs::create_dir_all(&legacy_release).unwrap();
        fs::write(legacy_release.join("stale.rlib"), b"old").unwrap();

        let dir1 = kit_target_dir(&base, rev1).unwrap();
        assert_eq!(dir1, base.join("maktab-kit-setup").join(rev1));
        assert!(!legacy_release.exists(), "legacy un-scoped cache dir pruned");
        fs::create_dir_all(&dir1).unwrap();
        fs::write(dir1.join("marker"), b"v1").unwrap();

        let dir2 = kit_target_dir(&base, rev2).unwrap();
        assert_ne!(dir1, dir2, "target dir must change when kit rev changes");
        assert_eq!(dir2, base.join("maktab-kit-setup").join(rev2));
        assert!(!dir1.exists(), "previous kit rev folder must be pruned");
    }

    #[test]
    fn smoke_memory_parsers_and_range_gate() {
        assert_eq!(
            smoke_profile(false),
            (
                "release",
                format!("target/release/bareed-desktop{}", env::consts::EXE_SUFFIX),
                SMOKE_MAX_RELEASE_RSS_KIB,
            )
        );
        assert_eq!(
            smoke_profile(true),
            (
                "debug",
                format!("target/debug/bareed-desktop{}", env::consts::EXE_SUFFIX),
                SMOKE_MAX_DEBUG_RSS_KIB,
            )
        );

        let proc_status =
            "Name:\tbareed-desktop\nVmPeak:\t412000 kB\nVmHWM:\t145200 kB\nVmRSS:\t120400 kB\n";
        assert_eq!(
            parse_proc_status_kib(proc_status).unwrap(),
            ProcessMemory {
                rss_kib: 120_400,
                peak_kib: Some(145_200),
            }
        );
        assert!(parse_proc_status_kib("Name:\tbareed-desktop\n").is_err());

        assert_eq!(parse_ps_rss_kib("  98304 \n").unwrap(), 98_304);
        assert!(parse_ps_rss_kib("   ").is_err());

        let tasklist_out = "\"bareed-desktop.exe\",\"4242\",\"Console\",\"1\",\"128,512 K\"\r\n";
        assert_eq!(parse_tasklist_csv_kib(tasklist_out, 4242).unwrap(), 128_512);
        assert!(parse_tasklist_csv_kib(tasklist_out, 9999).is_err());
        assert!(parse_tasklist_csv_kib(
            "INFO: No tasks are running which match the specified criteria.\r\n",
            4242
        )
        .is_err());

        let ok_mem = ProcessMemory {
            rss_kib: 128 * 1024,
            peak_kib: Some(140 * 1024),
        };
        assert!(check_smoke_memory("release", ok_mem, SMOKE_MAX_RELEASE_RSS_KIB).is_ok());
        assert!(check_smoke_memory(
            "release",
            ProcessMemory {
                rss_kib: 512,
                peak_kib: None,
            },
            SMOKE_MAX_RELEASE_RSS_KIB,
        )
        .is_err());
        assert!(check_smoke_memory(
            "release",
            ProcessMemory {
                rss_kib: SMOKE_MAX_RELEASE_RSS_KIB + 1,
                peak_kib: None,
            },
            SMOKE_MAX_RELEASE_RSS_KIB,
        )
        .is_err());
        assert!(check_smoke_memory(
            "debug",
            ProcessMemory {
                rss_kib: 350 * 1024,
                peak_kib: None,
            },
            SMOKE_MAX_DEBUG_RSS_KIB,
        )
        .is_ok());

        let line = format_smoke_memory_line("release", ok_mem, SMOKE_MAX_RELEASE_RSS_KIB);
        assert!(line.contains("smoke (release): rss = 128.0 MiB"), "{line}");
        assert!(line.contains("limit 300 MiB"), "{line}");

        let tmp = tempfile::tempdir().unwrap();
        let summary = tmp.path().join("summary.md");
        append_smoke_summary(&summary, "debug", ok_mem, SMOKE_MAX_DEBUG_RSS_KIB, true).unwrap();
        append_smoke_summary(
            &summary,
            "release",
            ProcessMemory {
                rss_kib: 96 * 1024,
                peak_kib: None,
            },
            SMOKE_MAX_RELEASE_RSS_KIB,
            true,
        )
        .unwrap();
        let md = fs::read_to_string(&summary).unwrap();
        assert_eq!(
            md.matches("| Profile | OS | RSS (MiB) |").count(),
            1,
            "{md}"
        );
        assert!(md.contains("| debug |"), "{md}");
        assert!(md.contains("| release |"), "{md}");

        // Live OS process memory probe on the running xtask test binary itself.
        let live = process_memory_kib(std::process::id()).unwrap();
        assert!(
            live.rss_kib >= SMOKE_MIN_RSS_KIB,
            "expected live xtask RSS >= 1 MiB, got {} KiB",
            live.rss_kib
        );
    }
}
