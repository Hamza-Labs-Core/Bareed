use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

fn main() {
    // Release manifests are signed after packaging. An older publication
    // cannot describe an update to this build, even on a fresh profile.
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let floor = env::var("SOURCE_DATE_EPOCH").map_or_else(
        |_| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
        |value| value.parse::<u64>().expect("invalid SOURCE_DATE_EPOCH"),
    );
    println!("cargo:rustc-env=BAREED_RELEASE_FLOOR={floor}");

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());

    // 1. Compile Slint UI with bundled gettext (.po) translations.
    let translations_dir = manifest_dir.join("assets/translations");
    let ar_po = translations_dir.join("ar/LC_MESSAGES/bareed-desktop.po");
    println!("cargo:rerun-if-changed=src/ui/desktop.slint");
    println!("cargo:rerun-if-changed=src/ui/compose.slint");
    println!("cargo:rerun-if-changed=src/ui/widgets.slint");
    println!("cargo:rerun-if-changed=assets/translations/ar/LC_MESSAGES/bareed-desktop.po");
    println!("cargo:rerun-if-changed=assets/fonts/NotoSansArabic-Variable.ttf");

    // Maktab-Kit's .slint folder, which its build script hands over. The UI
    // imports it as "@maktab_kit"; the Alexandria font is read from it too.
    let kit = PathBuf::from(env::var_os("DEP_MAKTAB_KIT_UI_DIR").expect("maktab-kit is a dependency"));
    println!("cargo:rustc-env=MAKTAB_KIT_UI_DIR={}", kit.display());
    // The `slint!` macro of the tests takes a library path only as a literal,
    // and Cargo's checkout of the kit is somewhere else on every machine: the
    // tests read this copy, at a path that is always the same.
    let kit_copy = manifest_dir.join("target").join("maktab-kit-ui");
    let _ = fs::remove_dir_all(&kit_copy);
    copy_dir(&kit, &kit_copy);

    let config = slint_build::CompilerConfiguration::new()
        .with_edition((1, 19))
        .with_library_paths(std::collections::HashMap::from([("maktab_kit".to_string(), kit)]))
        .with_bundled_translations(&translations_dir)
        .with_default_translation_context(slint_build::DefaultTranslationContext::None)
        .with_debug_info(true);
    std::thread::Builder::new()
        .name("slint-build".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            slint_build::compile_with_config("src/ui/app.slint", config)
                .expect("Unable to compile src/ui/desktop.slint");
        })
        .expect("Unable to spawn slint-build thread")
        .join()
        .expect("slint-build thread panicked");

    // 2. Generate Rust-side translation catalog from the exact same .po file.
    generate_rust_catalog(&ar_po, &out_dir.join("i18n_catalog.rs"));

    // 3. Embed Windows application icon resource.
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    // Libraries the setup names in its own file are loaded before its first
    // line runs. 0x800 is LOAD_LIBRARY_SEARCH_SYSTEM32: not from Downloads.
    if env::var_os("CARGO_FEATURE_INSTALLER").is_some() && env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc") {
        println!("cargo:rustc-link-arg-bin=bareed-setup=/DEPENDENTLOADFLAG:0x800");
    }
    // Resource 101 is the app icon: the executable, the window and the tray use it.
    println!("cargo:rerun-if-changed=website/bareed.ico");
    let icon = manifest_dir.join("website/bareed.ico");
    let script = out_dir.join("bareed.rc");
    let quoted = icon.display().to_string().replace('\\', "\\\\");
    println!("cargo:rerun-if-changed=packaging/bareed.manifest");
    let manifest = manifest_dir.join("packaging/bareed.manifest").display().to_string().replace('\\', "\\\\");
    fs::write(&script, format!("101 ICON \"{quoted}\"\n1 24 \"{manifest}\"\n")).unwrap();
    embed_resource::compile_for(&script, ["bareed-desktop", "bareed-setup"], embed_resource::NONE)
        .manifest_required()
        .expect("Unable to compile the Windows icon resource");
    // The uninstaller's task dialogs need Common Controls 6, which its own
    // manifest asks for; the app and setup keep theirs unchanged.
    println!("cargo:rerun-if-changed=packaging/uninstall.manifest");
    let manifest = manifest_dir.join("packaging/uninstall.manifest").display().to_string().replace('\\', "\\\\");
    let script = out_dir.join("uninstall.rc");
    fs::write(&script, format!("101 ICON \"{quoted}\"\n1 24 \"{manifest}\"\n")).unwrap();
    embed_resource::compile_for(&script, ["bareed-uninstall"], embed_resource::NONE)
        .manifest_required()
        .expect("Unable to compile the uninstaller's Windows resource");
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap_or_else(|e| panic!("Unable to create {}: {e}", to.display()));
    for entry in fs::read_dir(from).unwrap_or_else(|e| panic!("Unable to read {}: {e}", from.display())) {
        let entry = entry.unwrap();
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        if source.is_dir() {
            copy_dir(&source, &target);
        } else {
            fs::copy(&source, &target).unwrap_or_else(|e| panic!("Unable to copy {}: {e}", source.display()));
        }
    }
}

#[derive(Default)]
struct PoEntry {
    msgctxt: Option<String>,
    msgid: String,
    msgid_plural: Option<String>,
    msgstr: String,
    msgstr_plural: Vec<(usize, String)>,
}

fn unescape_po_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn extract_quoted(line: &str) -> Option<String> {
    let start = line.find('"')?;
    let end = line.rfind('"')?;
    if end <= start {
        return None;
    }
    Some(unescape_po_string(&line[start + 1..end]))
}

fn parse_po(content: &str) -> Vec<PoEntry> {
    enum Field {
        None,
        MsgCtxt,
        MsgId,
        MsgIdPlural,
        MsgStr,
        MsgStrPlural(usize),
    }

    let mut entries = Vec::new();
    let mut current = PoEntry::default();
    let mut has_data = false;
    let mut field = Field::None;

    let flush = |entries: &mut Vec<PoEntry>, current: &mut PoEntry, has_data: &mut bool| {
        if *has_data {
            let entry = std::mem::take(current);
            if !entry.msgid.is_empty() {
                entries.push(entry);
            }
            *has_data = false;
        }
    };

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            flush(&mut entries, &mut current, &mut has_data);
            field = Field::None;
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("msgctxt ") {
            flush(&mut entries, &mut current, &mut has_data);
            has_data = true;
            field = Field::MsgCtxt;
            if let Some(s) = extract_quoted(rest) {
                current.msgctxt.get_or_insert_with(String::new).push_str(&s);
            }
        } else if let Some(rest) = line.strip_prefix("msgid_plural ") {
            has_data = true;
            field = Field::MsgIdPlural;
            if let Some(s) = extract_quoted(rest) {
                current.msgid_plural.get_or_insert_with(String::new).push_str(&s);
            }
        } else if let Some(rest) = line.strip_prefix("msgid ") {
            if !current.msgid.is_empty() || !current.msgstr.is_empty() || !current.msgstr_plural.is_empty() {
                flush(&mut entries, &mut current, &mut has_data);
            }
            has_data = true;
            field = Field::MsgId;
            if let Some(s) = extract_quoted(rest) {
                current.msgid.push_str(&s);
            }
        } else if let Some(rest) = line.strip_prefix("msgstr[") {
            if let Some((idx_str, after)) = rest.split_once(']') {
                if let Ok(idx) = idx_str.parse::<usize>() {
                    has_data = true;
                    field = Field::MsgStrPlural(idx);
                    if let Some(s) = extract_quoted(after) {
                        if let Some(slot) = current.msgstr_plural.iter_mut().find(|(i, _)| *i == idx) {
                            slot.1.push_str(&s);
                        } else {
                            current.msgstr_plural.push((idx, s));
                        }
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            has_data = true;
            field = Field::MsgStr;
            if let Some(s) = extract_quoted(rest) {
                current.msgstr.push_str(&s);
            }
        } else if line.starts_with('"') {
            if let Some(s) = extract_quoted(line) {
                match field {
                    Field::MsgCtxt => {
                        current.msgctxt.get_or_insert_with(String::new).push_str(&s);
                    }
                    Field::MsgId => current.msgid.push_str(&s),
                    Field::MsgIdPlural => {
                        current.msgid_plural.get_or_insert_with(String::new).push_str(&s);
                    }
                    Field::MsgStr => current.msgstr.push_str(&s),
                    Field::MsgStrPlural(idx) => {
                        if let Some(slot) = current.msgstr_plural.iter_mut().find(|(i, _)| *i == idx) {
                            slot.1.push_str(&s);
                        } else {
                            current.msgstr_plural.push((idx, s));
                        }
                    }
                    Field::None => {}
                }
            }
        }
    }
    flush(&mut entries, &mut current, &mut has_data);
    entries
}

fn generate_rust_catalog(po_path: &Path, out_path: &Path) {
    let content = fs::read_to_string(po_path)
        .unwrap_or_else(|e| panic!("Failed to read {}: {e}", po_path.display()));
    let entries = parse_po(&content);

    let mut code = String::new();
    code.push_str("// Auto-generated by build.rs from assets/translations/ar/LC_MESSAGES/bareed.po\n");
    code.push_str("pub fn lookup_ar(msgid: &str) -> Option<&'static str> {\n");
    code.push_str("    match msgid {\n");
    for e in &entries {
        if e.msgctxt.is_none() && e.msgid_plural.is_none() && !e.msgstr.is_empty() {
            let _ = writeln!(code, "        {:?} => Some({:?}),", e.msgid, e.msgstr);
        }
    }
    code.push_str("        _ => None,\n    }\n}\n\n");

    code.push_str("pub fn lookup_ar_plural(msgid: &str, idx: usize) -> Option<&'static str> {\n");
    code.push_str("    let forms: &[&str] = match msgid {\n");
    for e in &entries {
        if e.msgctxt.is_none() && e.msgid_plural.is_some() && !e.msgstr_plural.is_empty() {
            let mut sorted = e.msgstr_plural.clone();
            sorted.sort_by_key(|(i, _)| *i);
            let _ = write!(code, "        {:?} => &[", e.msgid);
            for (pos, (_, form)) in sorted.iter().enumerate() {
                if pos > 0 {
                    code.push_str(", ");
                }
                let _ = write!(code, "{:?}", form);
            }
            code.push_str("],\n");
        }
    }
    code.push_str("        _ => return None,\n    };\n");
    code.push_str("    forms.get(idx).copied().or_else(|| forms.last().copied())\n}\n");

    fs::write(out_path, code).expect("Unable to write generated i18n_catalog.rs");
}
