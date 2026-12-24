//! THIRD-PARTY-NOTICES.txt: the licence texts of every crate that ships in
//! Bareed, read from `cargo metadata` and the crates' own source folders.
//!
//! `cargo xtask notices` writes the file; `cargo xtask notices --check` fails
//! when it is stale or when a dependency's licence is not on the allowlist.

use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub const FILE: &str = "THIRD-PARTY-NOTICES.txt";

/// Licences that may be combined with Bareed's MPL-2.0 and shipped in a binary.
/// No GPL, AGPL or LGPL: a crate offering one of those must also offer one of these.
pub const ALLOWED: &[&str] = &[
    "0BSD",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "bzip2-1.0.6",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "MIT",
    "MIT-0",
    "MPL-2.0",
    "OFL-1.1",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "Unlicense",
    "Zlib",
];

/// Slint is tri-licensed; Bareed takes its royalty-free licence, which only Slint's own crates offer.
pub const SLINT_ROYALTY_FREE: &str = "LicenseRef-Slint-Royalty-free-2.0";

#[derive(Debug, Clone)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub license: String,
    pub repository: String,
    pub dir: PathBuf,
    pub license_file: Option<PathBuf>,
}

/// Slint's own crates, from github.com/slint-ui/slint: only these may use
/// Slint's royalty-free licence. A Slint upgrade that adds a crate fails the
/// licence check until it is added here.
pub const SLINT_CRATES: &[&str] = &[
    "slint",
    "slint-build",
    "slint-interpreter",
    "slint-macros",
    "i-slint-backend-android-activity",
    "i-slint-backend-linuxkms",
    "i-slint-backend-qt",
    "i-slint-backend-selector",
    "i-slint-backend-testing",
    "i-slint-backend-winit",
    "i-slint-common",
    "i-slint-compiler",
    "i-slint-core",
    "i-slint-core-macros",
    "i-slint-renderer-femtovg",
    "i-slint-renderer-skia",
    "i-slint-renderer-software",
];

pub fn is_slint(name: &str) -> bool {
    SLINT_CRATES.contains(&name)
}

/// Whether an SPDX expression leaves Bareed a licence it may use.
pub fn allowed(name: &str, expression: &str) -> bool {
    let tokens = tokenize(expression);
    let mut at = 0;
    let ok = or_expr(name, &tokens, &mut at);
    ok == Some(true) && at == tokens.len()
}

fn tokenize(expression: &str) -> Vec<String> {
    // Old crates write "MIT/Apache-2.0" for "MIT OR Apache-2.0".
    let spaced = expression.replace('(', " ( ").replace(')', " ) ").replace('/', " OR ");
    spaced.split_whitespace().map(str::to_owned).collect()
}

fn or_expr(name: &str, t: &[String], at: &mut usize) -> Option<bool> {
    let mut any = and_expr(name, t, at)?;
    while t.get(*at).is_some_and(|w| w == "OR") {
        *at += 1;
        any |= and_expr(name, t, at)?;
    }
    Some(any)
}

fn and_expr(name: &str, t: &[String], at: &mut usize) -> Option<bool> {
    let mut all = atom(name, t, at)?;
    while t.get(*at).is_some_and(|w| w == "AND") {
        *at += 1;
        all &= atom(name, t, at)?;
    }
    Some(all)
}

fn atom(name: &str, t: &[String], at: &mut usize) -> Option<bool> {
    let word = t.get(*at)?.clone();
    *at += 1;
    if word == "(" {
        let inner = or_expr(name, t, at)?;
        (t.get(*at)? == ")").then(|| *at += 1)?;
        return Some(inner);
    }
    if word == ")" || word == "OR" || word == "AND" || word == "WITH" {
        return None;
    }
    let mut id = word.trim_end_matches('+').to_owned();
    if t.get(*at).is_some_and(|w| w == "WITH") {
        id = format!("{id} WITH {}", t.get(*at + 1)?);
        *at += 2;
    }
    Some(ALLOWED.contains(&id.as_str()) || (id == SLINT_ROYALTY_FREE && is_slint(name)))
}

/// The platforms Bareed ships for, as Rust target triples.
pub const PLATFORMS: [&str; 3] = ["x86_64-pc-windows-msvc", "aarch64-apple-darwin", "x86_64-unknown-linux-gnu"];

fn cargo(args: &[&str]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = crate::helper(cargo).args(args).output()?;
    if !out.status.success() {
        return Err(format!("cargo {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(out.stdout)
}

/// Package details (licence, source folder) for every package in Cargo.lock.
pub fn metadata() -> Result<Value, Box<dyn std::error::Error>> {
    Ok(serde_json::from_slice(&cargo(&["metadata", "--format-version", "1", "--locked", "--all-features"])?)?)
}

/// The (name, version) of every package that ships in `root`'s programs on
/// one platform: normal dependencies with every feature on. Build and dev
/// dependencies and procedural macros run only while compiling, so they do not ship.
pub fn tree(root: &str, platform: &str) -> Result<BTreeSet<(String, String)>, Box<dyn std::error::Error>> {
    let out = cargo(&[
        "tree", "--locked", "-p", root, "--all-features", "-e", "normal,no-proc-macro",
        "--target", platform, "--prefix", "none", "--format", "{p}",
    ])?;
    Ok(String::from_utf8(out)?
        .lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let name = words.next()?;
            let version = words.next()?.strip_prefix('v')?;
            (name != root).then(|| (name.to_owned(), version.to_owned()))
        })
        .collect())
}

/// The details of each named package, sorted by name and version.
pub fn shipped(meta: &Value, names: &BTreeSet<(String, String)>) -> Result<Vec<Package>, String> {
    let mut out = Vec::new();
    for (name, version) in names {
        let p = meta["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["name"] == name.as_str() && p["version"] == version.as_str())
            .ok_or_else(|| format!("{name} {version} is not in cargo metadata"))?;
        let manifest = PathBuf::from(p["manifest_path"].as_str().unwrap_or_default());
        let dir = manifest.parent().unwrap_or(Path::new("")).to_owned();
        out.push(Package {
            name: name.clone(),
            version: version.clone(),
            license: p["license"].as_str().unwrap_or_default().to_owned(),
            repository: p["repository"].as_str().unwrap_or_default().to_owned(),
            license_file: p["license_file"].as_str().map(|f| dir.join(f)),
            dir,
        });
    }
    out.sort_by(order);
    Ok(out)
}

/// By name, then by version number.
pub fn order(a: &Package, b: &Package) -> std::cmp::Ordering {
    (a.name.as_str(), semver_key(&a.version)).cmp(&(b.name.as_str(), semver_key(&b.version)))
}

fn semver_key(v: &str) -> Vec<u64> {
    v.split(['.', '-', '+']).map(|p| p.parse().unwrap_or(0)).collect()
}

/// Every package whose licence is not allowed, with the reason.
pub fn violations(packages: &[Package]) -> Vec<String> {
    packages
        .iter()
        .filter_map(|p| {
            if p.license.is_empty() {
                Some(format!("{} {} has no SPDX licence in its Cargo.toml", p.name, p.version))
            } else if !allowed(&p.name, &p.license) {
                Some(format!("{} {} is licensed {}, which is not on the allowlist", p.name, p.version, p.license))
            } else {
                None
            }
        })
        .collect()
}

/// Crates that compile C or C++ libraries they carry in subfolders, and the
/// licences of those libraries. RocksDB is dual-licensed GPL-2.0 or Apache-2.0;
/// Bareed takes Apache-2.0, so RocksDB's COPYING (the GPL) is left out.
pub const BUNDLED: &[(&str, &[&str])] = &[
    ("librocksdb-sys", &["rocksdb/LICENSE.Apache", "rocksdb/LICENSE.leveldb", "snappy/COPYING"]),
    ("lz4-sys", &["liblz4/LICENSE", "liblz4/lib/LICENSE"]),
    ("aws-lc-sys", &["aws-lc/LICENSE"]),
    // winit uses KDE's blur.xml on Linux; the bindings are generated from it.
    ("wayland-protocols-plasma", &["plasma-wayland-protocols/LICENSES/LGPL-2.1-or-later.txt"]),
];

/// Licence texts for the crates whose published package has none: the crates (a
/// `*` at the end stands for the rest of the name), the files in
/// `xtask/licenses`, and where the texts come from. The first entry that fits is used.
pub const BY_HAND: &[(&[&str], &[&str], &str)] = &[
    (&["accesskit_winit"], &["accesskit-APACHE.txt"], "https://github.com/AccessKit/accesskit"),
    (&["accesskit", "accesskit_*"], &["accesskit-MIT.txt", "accesskit-chromium.txt"], "https://github.com/AccessKit/accesskit"),
    (&["alloc-stdlib"], &["alloc-stdlib.txt"], "https://github.com/dropbox/rust-alloc-no-stdlib"),
    (&["betteroffice-*"], &["betteroffice.txt"], "https://github.com/openooxml/betteroffice"),
    (&["block2", "dispatch2", "objc-sys", "objc2", "objc2-*"], &["objc2.txt"], "https://github.com/madsmtm/objc2"),
    (&["clipboard-win"], &["clipboard-win.txt"], "https://github.com/DoumanAsh/clipboard-win"),
    (&["dispatch"], &["dispatch.txt"], "no licence file upstream; Cargo.toml names MIT and the author"),
    (&["dlopen2"], &["dlopen2.txt"], "https://github.com/OpenByteDev/dlopen2"),
    (&["hyphenation_commons"], &["hyphenation.txt"], "https://github.com/tapeinosyne/hyphenation"),
    (&["libappindicator-sys"], &["libappindicator.txt"], "https://github.com/tauri-apps/libappindicator-rs"),
    (&["lyon_*"], &["lyon.txt"], "https://github.com/nical/lyon"),
    (&["mac-notification-sys"], &["mac-notification-sys.txt"], "https://github.com/h4llow3En/mac-notification-sys"),
    (&["taffy"], &["taffy.txt"], "https://github.com/DioxusLabs/taffy"),
    (&["unicode-casefold"], &["unicode-casefold.txt"], "no licence file upstream; Cargo.toml names MIT and the author"),
    (&["webview2-com", "webview2-com-sys"], &["webview2.txt"], "https://github.com/wravery/webview2-rs"),
    // The viewers' engines, under the same MPL-2.0 as Bareed.
    (
        &["jadawel-*", "nosos-*", "rosoom-*", "shara2e7-*", "wathaeq-*"],
        &["../../LICENSE"],
        "https://github.com/Hamza-Labs-Core",
    ),
];

/// The texts in `BY_HAND` for a crate.
fn by_hand(name: &str) -> Vec<PathBuf> {
    let fits = |pattern: &&str| pattern.strip_suffix('*').map_or(*pattern == name, |start| name.starts_with(start));
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("licenses");
    BY_HAND
        .iter()
        .find(|(crates, ..)| crates.iter().any(fits))
        .map(|(_, files, _)| files.iter().map(|f| folder.join(f)).collect())
        .unwrap_or_default()
}

/// The licence files to print for a package: its own, or the ones added by hand.
/// A file that only names a licence, or a broken link to one, is no text.
fn texts(p: &Package) -> Vec<PathBuf> {
    let mut files = licence_files(p);
    let length: usize = files.iter().filter_map(|f| fs::read(f).ok()).map(|t| t.trim_ascii().len()).sum();
    if length < 400 {
        files.extend(by_hand(&p.name));
    }
    files
}

/// Every package without a licence text.
pub fn missing_texts(packages: &[Package]) -> Vec<String> {
    packages
        .iter()
        .filter(|p| {
            let length: usize = texts(p).iter().filter_map(|f| fs::read(f).ok()).map(|t| t.trim_ascii().len()).sum();
            length < 400
        })
        .map(|p| {
            format!(
                "{} {} ({}) has no licence text: add it from {} to xtask/licenses and to BY_HAND in xtask/src/notices.rs",
                p.name, p.version, p.license, p.repository
            )
        })
        .collect()
}

/// Notices that bundled C and C++ code carries only in a source file's header
/// comment, not in a licence file: (crate, file, first line, last line). The
/// lines between the two markers, inclusive, are copied with the comment
/// markers taken off. Found by searching librocksdb-sys's compiled sources
/// for copyright lines other than Facebook's, Meta's, Google's and LevelDB's
/// (all covered by the licence files above); code it does not compile for
/// Bareed's platforms (PowerPC CRC, the Java bindings, the PerconaFT lock
/// tree) is left out.
pub const EXCERPTS: &[(&str, &str, &str, &str)] = &[
    ("librocksdb-sys", "rocksdb/util/xxhash.h", "Copyright (C) 2012-2021 Yann Collet", "xxHash source repository"),
    ("librocksdb-sys", "rocksdb/util/xxhash.cc", "Copyright (C) 2012-2020 Yann Collet", "POSSIBILITY OF SUCH DAMAGE"),
    ("librocksdb-sys", "rocksdb/util/xxph3.h", "Copyright (C) 2012-2016, Yann Collet.", "POSSIBILITY OF SUCH DAMAGE"),
    ("librocksdb-sys", "rocksdb/util/xxph3.h", "Copyright (C) 2019-present, Yann Collet.", "POSSIBILITY OF SUCH DAMAGE"),
    ("librocksdb-sys", "rocksdb/util/crc32c.cc", "Copyright 2016 Ferry Toth", "<davejwatson@fb.com>"),
    ("wayland-protocols-plasma", "plasma-wayland-protocols/src/protocols/blur.xml", "2015 Martin Gr", "LGPL-2.1-or-later"),
    ("librocksdb-sys", "snappy/snappy-c.cc", "Copyright 2011 Martin Gieseking", "POSSIBILITY OF SUCH DAMAGE"),
];

/// The notice between `first` and `last` in a source file, without comment markers.
pub fn excerpt(text: &str, first: &str, last: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|l| l.contains(first))?;
    let end = start + lines[start..].iter().position(|l| l.contains(last))?;
    let strip = |l: &str| {
        let l = l.trim();
        let l = l.strip_prefix("//").or_else(|| l.strip_prefix("/*")).or_else(|| l.strip_prefix('*')).unwrap_or(l);
        l.strip_suffix("*/").unwrap_or(l).trim().to_owned()
    };
    Some(lines[start..=end].iter().copied().map(strip).collect::<Vec<_>>().join("\n"))
}

fn excerpts(p: &Package) -> Vec<(String, std::result::Result<String, String>)> {
    EXCERPTS
        .iter()
        .filter(|(name, ..)| *name == p.name)
        .map(|(_, file, first, last)| {
            let text = fs::read(p.dir.join(file))
                .map_err(|e| e.to_string())
                .and_then(|raw| excerpt(&String::from_utf8_lossy(&raw), first, last).ok_or_else(|| format!("no notice from {first:?} to {last:?}")));
            (format!("{file} (notice in the source)"), text)
        })
        .collect()
}

/// Bundled licence files and source notices a crate is listed with that are missing from it.
pub fn missing_bundled(packages: &[Package]) -> Vec<String> {
    let mut out = Vec::new();
    for p in packages {
        for (_, files) in BUNDLED.iter().filter(|(name, _)| *name == p.name) {
            for f in files.iter().filter(|f| !p.dir.join(f).is_file()) {
                out.push(format!("{} {} no longer has {f}: update BUNDLED in xtask/src/notices.rs", p.name, p.version));
            }
        }
        for (name, text) in excerpts(p) {
            if let Err(e) = text {
                out.push(format!("{} {} {name}: {e}: update EXCERPTS in xtask/src/notices.rs", p.name, p.version));
            }
        }
    }
    out
}

/// The licence and notice files a package ships, in a stable order.
fn licence_files(p: &Package) -> Vec<PathBuf> {
    if is_slint(&p.name) {
        // Only the licence Bareed uses Slint under.
        let file = p.dir.join("LICENSES").join(format!("{SLINT_ROYALTY_FREE}.md"));
        return if file.is_file() { vec![file] } else { Vec::new() };
    }
    let mut files = BTreeSet::new();
    let wanted = |name: &str| {
        let upper = name.to_ascii_uppercase();
        ["LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE", "AUTHORS"]
            .iter()
            .any(|w| upper.starts_with(w))
    };
    // The licence folder under the name the crate gives it: on Windows and
    // macOS "LICENSES" and "licenses" are the same folder, on Linux they are
    // not, and the file must come out the same everywhere.
    let mut dirs = vec![p.dir.clone()];
    if let Ok(entries) = fs::read_dir(&p.dir) {
        dirs.extend(
            entries
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case("LICENSES") && e.path().is_dir())
                .map(|e| e.path()),
        );
    }
    for dir in &dirs {
        let Ok(entries) = fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if path.is_file() && (*dir != p.dir || wanted(&name)) && !name.ends_with(".rs") {
                files.insert(path);
            }
        }
    }
    // Cargo.toml's license-file, unless it is one of those under another spelling.
    if let Some(f) = p.license_file.as_ref().filter(|f| f.is_file()) {
        let key = |f: &Path| f.strip_prefix(&p.dir).unwrap_or(f).to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        if !files.iter().any(|g| key(g) == key(f)) {
            files.insert(f.clone());
        }
    }
    let mut files: Vec<PathBuf> = files.into_iter().collect();
    for (_, bundled) in BUNDLED.iter().filter(|(name, _)| *name == p.name) {
        files.extend(bundled.iter().map(|f| p.dir.join(f)).filter(|f| f.is_file()));
    }
    files
}

fn clean(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.join("\n").trim().to_owned()
}

/// The full notices text. `extra` holds (title, licence, text) for bundled non-crate parts such as fonts.
pub fn render(packages: &[Package], extra: &[(String, String, String)]) -> Result<String, String> {
    let mut out = String::new();
    out.push_str("THIRD-PARTY SOFTWARE NOTICES FOR BAREED\n");
    out.push_str("=======================================\n\n");
    out.push_str(
        "Bareed is licensed under the Mozilla Public License 2.0 (see LICENSE).\n\
         It includes the open-source components listed below. Each is used under\n\
         the licence shown with it, and its licence text or notice follows.\n\n\
         Slint is used under the Slint Royalty-free Desktop, Mobile, and Web\n\
         Applications License 2.0.\n\n\
         This file is generated by `cargo xtask notices` from Cargo.lock.\n\
         Do not edit it by hand.\n\n",
    );
    out.push_str("COMPONENTS\n----------\n\n");
    for (title, licence, _) in extra {
        out.push_str(&format!("{title} ({licence})\n"));
    }
    for p in packages {
        out.push_str(&format!("{} {} ({})\n", p.name, p.version, p.license));
    }
    // Identical texts (one per repository, mostly) are printed once.
    let mut printed: BTreeMap<String, String> = BTreeMap::new();
    for (title, licence, text) in extra {
        out.push_str(&format!("\n\n================================================================\n{title}\nLicense: {licence}\n================================================================\n\n"));
        out.push_str(&clean(text));
        out.push('\n');
    }
    for p in packages {
        let label = format!("{} {}", p.name, p.version);
        out.push_str(&format!("\n\n================================================================\n{label}\nLicense: {}\n", p.license));
        if !p.repository.is_empty() {
            out.push_str(&format!("Source: {}\n", p.repository));
        }
        out.push_str("================================================================\n");
        let files = texts(p);
        let notes = excerpts(p);
        for f in files {
            let raw = fs::read(&f).map_err(|e| format!("{}: {e}", f.display()))?;
            let text = clean(&String::from_utf8_lossy(&raw));
            if text.is_empty() {
                continue;
            }
            let name = match f.strip_prefix(&p.dir) {
                Ok(inside) => inside.to_string_lossy().replace('\\', "/"),
                // Added by hand: the package has none.
                Err(_) => "License".to_owned(),
            };
            match printed.get(&text) {
                Some(first) => out.push_str(&format!("\n{name}: the same text as {first} above.\n")),
                None => {
                    out.push_str(&format!("\n--- {name} ---\n\n{text}\n"));
                    printed.insert(text, label.clone());
                }
            }
        }
        for (name, text) in notes {
            out.push_str(&format!("\n--- {name} ---\n\n{}\n", clean(&text?)));
        }
    }
    Ok(out)
}

/// Normalise line endings so a checkout with CRLF still compares equal.
pub fn same(a: &str, b: &str) -> bool {
    a.replace("\r\n", "\n") == b.replace("\r\n", "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(dir: &Path, name: &str, license: &str) -> Package {
        Package {
            name: name.into(),
            version: "1.0.0".into(),
            license: license.into(),
            repository: format!("https://example.test/{name}"),
            dir: dir.to_owned(),
            license_file: None,
        }
    }

    #[test]
    fn allowlist_reads_spdx_expressions() {
        for ok in [
            "MIT",
            "MIT OR Apache-2.0",
            "MIT/Apache-2.0",
            "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
            "MIT OR Apache-2.0 OR LGPL-2.1-or-later",
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "MPL-2.0",
            "BSL-1.0",
            "CDLA-Permissive-2.0",
            "bzip2-1.0.6",
            "Zlib OR Apache-2.0 OR MIT",
            "ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0)",
        ] {
            assert!(allowed("some-crate", ok), "{ok} should be allowed");
        }
        for bad in [
            "GPL-3.0-only",
            "GPL-2.0-or-later",
            "AGPL-3.0-only",
            "LGPL-2.1-or-later",
            "MIT AND GPL-3.0-only",
            "(MIT OR Apache-2.0) AND LGPL-3.0-only",
            "SSPL-1.0",
            "MIT OR",
            "(MIT",
            "",
        ] {
            assert!(!allowed("some-crate", bad), "{bad:?} should not be allowed");
        }
        // Slint's tri-licence is fine for Slint's crates, under its royalty-free option only.
        let slint = "GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0";
        assert!(allowed("slint", slint) && allowed("i-slint-core", slint) && allowed("slint-macros", slint));
        assert!(!allowed("not-slint", slint), "another crate cannot borrow Slint's licence");
        for lookalike in ["slint-evil", "i-slint-anything", "slint_macros", "Slint"] {
            assert!(!allowed(lookalike, slint), "{lookalike} is not one of Slint's crates");
        }
        assert!(!allowed("slint", "GPL-3.0-only OR LicenseRef-Slint-Software-3.0"));
    }

    #[test]
    fn an_injected_gpl_crate_fails_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let mut packages = vec![
            package(dir.path(), "serde", "MIT OR Apache-2.0"),
            package(dir.path(), "i-slint-core", "GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0"),
            package(dir.path(), "webpki-roots", "CDLA-Permissive-2.0"),
        ];
        assert_eq!(violations(&packages), Vec::<String>::new());
        packages.push(package(dir.path(), "readline-clone", "GPL-3.0-or-later"));
        packages.push(package(dir.path(), "no-licence", ""));
        let bad = violations(&packages);
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert!(bad[0].contains("readline-clone") && bad[0].contains("GPL-3.0-or-later"));
        assert!(bad[1].contains("no-licence"));
    }

    #[test]
    fn a_package_without_a_licence_text_fails_unless_it_was_added_by_hand() {
        let root = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let dir = root.path().join(name);
            fs::create_dir_all(&dir).unwrap();
            dir
        };
        let (none, link, own) = (folder("none"), folder("link"), folder("own"));
        // What a broken link to the licence looks like in a package.
        fs::write(link.join("LICENSE"), "../LICENSE").unwrap();
        fs::write(own.join("LICENSE"), "Permission is granted. ".repeat(30)).unwrap();
        let packages = [
            package(&none, "gamma", "Zlib"),
            package(&link, "delta", "MIT"),
            package(&own, "alpha", "MIT"),
            package(&none, "accesskit_unix", "MIT OR Apache-2.0"),
            package(&none, "accesskit_winit", "Apache-2.0"),
            package(&none, "nosos-core", "MPL-2.0"),
        ];
        let bad = missing_texts(&packages);
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert!(bad[0].starts_with("gamma 1.0.0 (Zlib)") && bad[1].starts_with("delta 1.0.0 (MIT)"));
        let text = render(&packages[3..], &[]).unwrap();
        assert!(text.contains("the AccessKit authors") && text.contains("The Chromium Authors"));
        assert!(text.contains("Apache License") && text.contains("Mozilla Public License Version 2.0"));
        // Every file named by hand is there and is a whole text.
        for (crates, files, _) in BY_HAND {
            for f in *files {
                let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("licenses").join(f);
                assert!(fs::read(&path).unwrap().len() >= 400, "{crates:?}: {f}");
            }
        }
    }

    #[test]
    fn source_notices_are_copied_without_comment_markers() {
        let source = "// Copyright (c) Facebook\n/*\n * xxHash\n * Copyright (C) 2012-2021 Yann Collet\n *\n * BSD 2-Clause License\n *    * Redistributions ...\n *   - xxHash source repository: https://github.com/Cyan4973/xxHash\n */\nint x;\n";
        let got = excerpt(source, "Copyright (C) 2012-2021 Yann Collet", "xxHash source repository").unwrap();
        assert_eq!(
            got,
            "Copyright (C) 2012-2021 Yann Collet\n\nBSD 2-Clause License\n* Redistributions ...\n- xxHash source repository: https://github.com/Cyan4973/xxHash"
        );
        assert_eq!(excerpt(source, "Nobody", "xxHash"), None);
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("rocksdb/util")).unwrap();
        fs::write(root.path().join("rocksdb/util/xxhash.h"), source).unwrap();
        let p = package(root.path(), "librocksdb-sys", "Apache-2.0");
        let missing = missing_bundled(&[p]);
        // The other listed files and the other notices are missing; the xxHash header's is found.
        assert!(missing.iter().any(|m| m.contains("rocksdb/LICENSE.Apache")), "{missing:?}");
        assert!(missing.iter().any(|m| m.contains("snappy/snappy-c.cc")), "{missing:?}");
        assert!(!missing.iter().any(|m| m.contains("xxhash.h")), "{missing:?}");
    }

    #[test]
    fn a_lowercase_licences_folder_is_read_once_under_its_own_name() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("licenses")).unwrap();
        fs::write(root.path().join("licenses").join("MIT.txt"), "MIT text").unwrap();
        fs::write(root.path().join("LICENSE"), "Root text").unwrap();
        let mut p = package(root.path(), "crc-catalog", "MIT");
        // Cargo.toml naming the same file with another case is not a second file.
        p.license_file = Some(root.path().join("LICENSES").join("MIT.txt"));
        let names: Vec<String> = licence_files(&p)
            .iter()
            .map(|f| f.strip_prefix(root.path()).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(names, ["LICENSE", "licenses/MIT.txt"]);
    }

    #[test]
    fn notices_carry_each_licence_text_once_and_only_slints_royalty_free_licence() {
        let root = tempfile::tempdir().unwrap();
        let (a, b, slint) = (root.path().join("a"), root.path().join("b"), root.path().join("slint"));
        for d in [&a, &b, &slint.join("LICENSES")] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(a.join("LICENSE-MIT"), "MIT text\r\nCopyright A\r\n").unwrap();
        fs::write(b.join("LICENSE-MIT"), "MIT text\nCopyright A\n").unwrap();
        fs::write(b.join("build.rs"), "fn main() {}").unwrap();
        fs::write(slint.join("LICENSES").join("GPL-3.0-only.txt"), "GPL text").unwrap();
        fs::write(slint.join("LICENSES").join(format!("{SLINT_ROYALTY_FREE}.md")), "Royalty-free text").unwrap();
        let packages = vec![
            package(&a, "alpha", "MIT"),
            package(&b, "beta", "MIT"),
            package(&slint, "slint", "GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0"),
        ];
        let font = ("A font".to_owned(), "OFL-1.1".to_owned(), "Font licence".to_owned());
        let text = render(&packages, &[font]).unwrap();
        assert!(text.contains("alpha 1.0.0 (MIT)\nbeta 1.0.0 (MIT)"));
        assert_eq!(text.matches("MIT text\nCopyright A").count(), 1, "{text}");
        assert!(text.contains("LICENSE-MIT: the same text as alpha 1.0.0 above."));
        assert!(text.contains("Royalty-free text") && !text.contains("GPL text"));
        assert!(text.contains("A font\nLicense: OFL-1.1") && text.contains("Font licence"));
        assert!(!text.contains('\r') && !text.contains("fn main"));
        assert!(same(&text, &text.replace('\n', "\r\n")));
    }
}
