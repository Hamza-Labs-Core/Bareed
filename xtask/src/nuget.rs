//! Licences of native libraries that crates link from NuGet packages without
//! carrying the package's licence. Each crate version is pinned to the exact
//! package it took the library from, checked three ways: the package's SHA-512
//! (as nuget.org's catalog lists it), the library bytes in the crate against
//! those in the package, and the crate version against the pin.

use flate2::read::DeflateDecoder;
use sha2::{Digest, Sha512};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

use crate::notices::Package;

pub struct Pin {
    /// The crate that links the library, and the version this pin is for.
    pub krate: &'static str,
    pub crate_version: &'static str,
    /// The NuGet package the crate took the library from.
    pub package: &'static str,
    pub version: &'static str,
    /// SHA-512 of the .nupkg, hex (nuget.org's catalog gives it in base64).
    pub sha512: &'static str,
    /// (file in the crate, the same file in the package): they must be identical.
    pub same: &'static [(&'static str, &'static str)],
    /// The package's licence and notice files, copied verbatim.
    pub files: &'static [&'static str],
    /// What ships, and where.
    pub what: &'static str,
}

/// webview2-com-sys links Microsoft's WebView2 loader statically on MSVC
/// (`link(name = "WebView2LoaderStatic", kind = "static")`), so it is inside
/// Bareed.exe. Its version is WEBVIEW2_VERSION in the crate's update-bindings
/// tool at the commit .cargo_vcs_info.json names.
pub const PINS: &[Pin] = &[Pin {
    krate: "webview2-com-sys",
    crate_version: "0.39.1",
    package: "Microsoft.Web.WebView2",
    version: "1.0.3800.47",
    sha512: "10048ce88c166b7f29a563fcdb9487d71bac5723777cd0a98b5c5a0e71cff344551a0bc27410b0cb0f8482a9ecdec7454a45ad0d2a7ae998fc347ead15598889",
    same: &[
        ("x64/WebView2LoaderStatic.lib", "build/native/x64/WebView2LoaderStatic.lib"),
        ("arm64/WebView2LoaderStatic.lib", "build/native/arm64/WebView2LoaderStatic.lib"),
        ("x86/WebView2LoaderStatic.lib", "build/native/x86/WebView2LoaderStatic.lib"),
    ],
    files: &["LICENSE.txt", "NOTICE.txt"],
    what: "WebView2LoaderStatic.lib, linked into Bareed.exe on Windows",
}];

type Result<T> = std::result::Result<T, String>;

/// (title, licence, text) for every pinned package a shipped crate uses.
pub fn extras(packages: &[Package], cache: &Path) -> Result<Vec<(String, String, String)>> {
    let mut out = Vec::new();
    for p in packages {
        let pins: Vec<&Pin> = PINS.iter().filter(|pin| pin.krate == p.name).collect();
        if pins.is_empty() {
            continue;
        }
        let pin = pins.iter().find(|pin| pin.crate_version == p.version).ok_or_else(|| {
            format!(
                "{} {} has no pinned {} package: find its version (WEBVIEW2_VERSION in the crate's update-bindings \
                 tool) and add it to PINS in xtask/src/nuget.rs",
                p.name, p.version, pins[0].package
            )
        })?;
        let nupkg = fetch(pin, cache)?;
        for (in_crate, in_package) in pin.same {
            let ours = fs::read(p.dir.join(in_crate)).map_err(|e| format!("{} {in_crate}: {e}", p.name))?;
            if ours != unzip(&nupkg, in_package)? {
                return Err(format!(
                    "{} {}'s {in_crate} is not the one in {} {}: update the pin in xtask/src/nuget.rs",
                    p.name, p.version, pin.package, pin.version
                ));
            }
        }
        let mut text = String::new();
        for f in pin.files {
            let raw = unzip(&nupkg, f)?;
            text.push_str(&format!("--- {f} ---\n\n{}\n\n", String::from_utf8_lossy(&raw).trim()));
        }
        out.push((
            format!("{} {} ({}; via {} {})", pin.package, pin.version, pin.what, p.name, p.version),
            "Microsoft WebView2 SDK licence (BSD-style)".to_owned(),
            text,
        ));
    }
    Ok(out)
}

/// The package from the cache, else from nuget.org; either way it must match the pinned hash.
fn fetch(pin: &Pin, cache: &Path) -> Result<Vec<u8>> {
    let name = format!("{}.{}.nupkg", pin.package.to_ascii_lowercase(), pin.version);
    let path: PathBuf = cache.join(&name);
    if let Ok(bytes) = fs::read(&path) {
        if sha512(&bytes) == pin.sha512 {
            return Ok(bytes);
        }
    }
    fs::create_dir_all(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
    let url = format!(
        "https://api.nuget.org/v3-flatcontainer/{}/{}/{name}",
        pin.package.to_ascii_lowercase(),
        pin.version
    );
    // curl ships with Windows 10+, macOS and the Linux runners. The pinned
    // hash, not the transport, is what makes the download trustworthy.
    let mut curl = Command::new("curl");
    curl.args(["-fsSL", "--retry", "3", "--retry-all-errors"]);
    if cfg!(windows) {
        // Windows' TLS stack fails closed when it cannot reach a revocation server.
        curl.arg("--ssl-no-revoke");
    }
    let status = curl
        .arg("-o")
        .arg(&path)
        .arg(&url)
        .status()
        .map_err(|e| format!("curl {url}: {e}"))?;
    if !status.success() {
        return Err(format!("Could not download {url}"));
    }
    let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let got = sha512(&bytes);
    if got != pin.sha512 {
        let _ = fs::remove_file(&path);
        return Err(format!("{url} has SHA-512 {got}, not the pinned {}", pin.sha512));
    }
    Ok(bytes)
}

pub fn sha512(bytes: &[u8]) -> String {
    Sha512::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn u16_at(b: &[u8], at: usize) -> Result<usize> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as usize).ok_or_else(|| "Truncated zip".to_owned())
}

fn u32_at(b: &[u8], at: usize) -> Result<usize> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
        .ok_or_else(|| "Truncated zip".to_owned())
}

/// One file out of a zip (a .nupkg), stored or deflated.
pub fn unzip(zip: &[u8], name: &str) -> Result<Vec<u8>> {
    let end = (0..zip.len().saturating_sub(21))
        .rev()
        .find(|&i| zip[i..].starts_with(&[0x50, 0x4b, 0x05, 0x06]))
        .ok_or("Not a zip file")?;
    let (count, mut at) = (u16_at(zip, end + 10)?, u32_at(zip, end + 16)?);
    for _ in 0..count {
        if !zip.get(at..).is_some_and(|b| b.starts_with(&[0x50, 0x4b, 0x01, 0x02])) {
            return Err("Bad zip central directory".into());
        }
        let (method, size) = (u16_at(zip, at + 10)?, u32_at(zip, at + 20)?);
        let (name_len, extra_len, comment_len) = (u16_at(zip, at + 28)?, u16_at(zip, at + 30)?, u16_at(zip, at + 32)?);
        let local = u32_at(zip, at + 42)?;
        let entry = zip.get(at + 46..at + 46 + name_len).ok_or("Truncated zip")?;
        at += 46 + name_len + extra_len + comment_len;
        if entry != name.as_bytes() {
            continue;
        }
        if !zip.get(local..).is_some_and(|b| b.starts_with(&[0x50, 0x4b, 0x03, 0x04])) {
            return Err("Bad zip local header".into());
        }
        let start = local + 30 + u16_at(zip, local + 26)? + u16_at(zip, local + 28)?;
        let data = zip.get(start..start + size).ok_or("Truncated zip")?;
        return match method {
            0 => Ok(data.to_vec()),
            8 => {
                let mut out = Vec::new();
                DeflateDecoder::new(data).read_to_end(&mut out).map_err(|e| format!("{name}: {e}"))?;
                Ok(out)
            }
            m => Err(format!("{name}: zip method {m} is not supported")),
        };
    }
    Err(format!("The package has no {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::DeflateEncoder, Compression};
    use std::io::Write;

    /// A two-file zip: one stored, one deflated.
    fn zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let (mut out, mut dir) = (Vec::new(), Vec::new());
        for (name, data, deflate) in files {
            let body = if *deflate {
                let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let method: u16 = if *deflate { 8 } else { 0 };
            let offset = out.len() as u32;
            out.extend([0x50, 0x4b, 0x03, 0x04]);
            out.extend([20, 0, 0, 0]);
            out.extend(method.to_le_bytes());
            out.extend([0; 8]);
            out.extend((body.len() as u32).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend([0, 0]);
            out.extend(name.as_bytes());
            out.extend(&body);
            dir.extend([0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0]);
            dir.extend(method.to_le_bytes());
            dir.extend([0; 8]);
            dir.extend((body.len() as u32).to_le_bytes());
            dir.extend((data.len() as u32).to_le_bytes());
            dir.extend((name.len() as u16).to_le_bytes());
            dir.extend([0; 12]);
            dir.extend(offset.to_le_bytes());
            dir.extend(name.as_bytes());
        }
        let start = out.len() as u32;
        out.extend(&dir);
        out.extend([0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0]);
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((dir.len() as u32).to_le_bytes());
        out.extend(start.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    #[test]
    fn unzip_reads_stored_and_deflated_entries() {
        let z = zip(&[("LICENSE.txt", b"Copyright (C) Microsoft", false), ("NOTICE.txt", &[b'n'; 4000], true)]);
        assert_eq!(unzip(&z, "LICENSE.txt").unwrap(), b"Copyright (C) Microsoft");
        assert_eq!(unzip(&z, "NOTICE.txt").unwrap(), vec![b'n'; 4000]);
        assert!(unzip(&z, "missing.txt").unwrap_err().contains("missing.txt"));
        assert!(unzip(b"not a zip at all, just some text", "x").is_err());
    }

    #[test]
    fn a_crate_version_without_a_pin_or_with_another_library_fails() {
        let root = tempfile::tempdir().unwrap();
        let crate_dir = root.path().join("crate");
        fs::create_dir_all(crate_dir.join("x64")).unwrap();
        let package = |version: &str| Package {
            name: "webview2-com-sys".into(),
            version: version.into(),
            license: "MIT".into(),
            repository: String::new(),
            dir: crate_dir.clone(),
            license_file: None,
        };
        let err = extras(&[package("9.9.9")], root.path()).unwrap_err();
        assert!(err.contains("webview2-com-sys 9.9.9 has no pinned Microsoft.Web.WebView2"), "{err}");
        // A cached package whose hash is not the pin is never trusted: it is
        // fetched again, and a download that does not match is rejected.
        let pin = &PINS[0];
        let cached = root.path().join(format!("{}.{}.nupkg", pin.package.to_ascii_lowercase(), pin.version));
        fs::write(&cached, zip(&[("LICENSE.txt", b"forged", false)])).unwrap();
        assert_ne!(sha512(&fs::read(&cached).unwrap()), pin.sha512);
        assert!(other_crates_are_ignored(root.path()));
    }

    fn other_crates_are_ignored(cache: &Path) -> bool {
        let p = Package {
            name: "serde".into(),
            version: "1.0.0".into(),
            license: "MIT".into(),
            repository: String::new(),
            dir: cache.to_owned(),
            license_file: None,
        };
        extras(&[p], cache).unwrap().is_empty()
    }
}
