//! Comprehensive i18n, translation coverage, headless RTL layout, bidi, and
//! Arabic search normalization tests.
use crate::{
    bidi, categories, compose, i18n, pictures, print, provider::mime, search, store, timed,
    workspace, BodyBlock, Desktop, Nav, Row,
};
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Minimal PO parser (mirrors build.rs) for coverage & placeholder validation
// ---------------------------------------------------------------------------

#[derive(Default, Debug)]
struct PoEntry {
    msgctxt: Option<String>,
    msgid: String,
    msgid_plural: Option<String>,
    msgstr: String,
    plurals: BTreeMap<usize, String>,
}

fn unescape_po(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_quoted_line(s: &str) -> Option<String> {
    let s = s.trim();
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        Some(unescape_po(&s[1..s.len() - 1]))
    } else {
        None
    }
}

fn parse_po_file(path: &Path) -> Vec<PoEntry> {
    let text = std::fs::read_to_string(path).expect("read .po catalog");
    let mut entries = Vec::new();
    let mut cur = PoEntry::default();
    let mut has_any = false;
    enum Field {
        None,
        Ctx,
        Id,
        IdPlural,
        Str,
        Plural(usize),
    }
    let mut field = Field::None;

    let flush = |cur: &mut PoEntry, has_any: &mut bool, entries: &mut Vec<PoEntry>| {
        if *has_any {
            let e = std::mem::take(cur);
            if !e.msgid.is_empty() {
                entries.push(e);
            }
            *has_any = false;
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            flush(&mut cur, &mut has_any, &mut entries);
            field = Field::None;
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("msgctxt ") {
            flush(&mut cur, &mut has_any, &mut entries);
            has_any = true;
            cur.msgctxt = Some(parse_quoted_line(rest).unwrap_or_default());
            field = Field::Ctx;
        } else if let Some(rest) = line.strip_prefix("msgid_plural ") {
            has_any = true;
            cur.msgid_plural = Some(parse_quoted_line(rest).unwrap_or_default());
            field = Field::IdPlural;
        } else if let Some(rest) = line.strip_prefix("msgid ") {
            if !cur.msgid.is_empty() || cur.msgid_plural.is_some() || !cur.msgstr.is_empty() {
                flush(&mut cur, &mut has_any, &mut entries);
            }
            has_any = true;
            cur.msgid = parse_quoted_line(rest).unwrap_or_default();
            field = Field::Id;
        } else if let Some(rest) = line.strip_prefix("msgstr[") {
            if let Some((idx_s, val_s)) = rest.split_once(']') {
                if let Ok(idx) = idx_s.parse::<usize>() {
                    has_any = true;
                    cur.plurals
                        .insert(idx, parse_quoted_line(val_s.trim()).unwrap_or_default());
                    field = Field::Plural(idx);
                }
            }
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            has_any = true;
            cur.msgstr = parse_quoted_line(rest).unwrap_or_default();
            field = Field::Str;
        } else if let Some(part) = parse_quoted_line(line) {
            match field {
                Field::Ctx => cur.msgctxt.get_or_insert_with(String::new).push_str(&part),
                Field::Id => cur.msgid.push_str(&part),
                Field::IdPlural => cur
                    .msgid_plural
                    .get_or_insert_with(String::new)
                    .push_str(&part),
                Field::Str => cur.msgstr.push_str(&part),
                Field::Plural(i) => cur.plurals.entry(i).or_default().push_str(&part),
                Field::None => {}
            }
        }
    }
    flush(&mut cur, &mut has_any, &mut entries);
    entries
}

/// Parses a string literal starting at `bytes[start] == b'"'`, returning `(unescaped, end_index_exclusive)`.
fn parse_code_string(src: &str, start: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        let ch = src[i..].chars().next()?;
        if ch == '"' {
            return Some((out, i + 1));
        }
        if ch == '\\' {
            i += 1;
            let esc = src[i..].chars().next()?;
            match esc {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '{' => out.push('{'),
                '}' => out.push('}'),
                'u' => {
                    // Skip \u{XXXX} escape cleanly
                    if src[i + 1..].starts_with('{') {
                        if let Some(close) = src[i + 2..].find('}') {
                            let hex = &src[i + 2..i + 2 + close];
                            if let Ok(code) = u32::from_str_radix(hex, 16) {
                                if let Some(u) = char::from_u32(code) {
                                    out.push(u);
                                }
                            }
                            i += 2 + close + 1;
                            continue;
                        }
                    }
                    out.push('u');
                }
                other => out.push(other),
            }
            i += esc.len_utf8();
        } else {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

fn skip_ws(src: &str, mut i: usize) -> usize {
    let bytes = src.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TrKey {
    ctx: Option<String>,
    msgid: String,
    plural: bool,
}

/// Extracts every `@tr(...)` invocation from a `.slint` source file.
fn extract_slint_tr_keys(src: &str) -> Vec<TrKey> {
    let mut keys = Vec::new();
    let mut pos = 0;
    while let Some(rel) = src[pos..].find("@tr(") {
        let mut i = skip_ws(src, pos + rel + 4);
        let Some((first, after_first)) = parse_code_string(src, i) else {
            pos = pos + rel + 4;
            continue;
        };
        i = skip_ws(src, after_first);
        let (ctx, msgid, after_id) = if src[i..].starts_with("=>") {
            let j = skip_ws(src, i + 2);
            let Some((id, end)) = parse_code_string(src, j) else {
                pos = j;
                continue;
            };
            (Some(first), id, end)
        } else {
            (None, first, after_first)
        };
        let j = skip_ws(src, after_id);
        let plural = src[j..].starts_with('|');
        keys.push(TrKey { ctx, msgid, plural });
        pos = after_id;
    }
    keys
}

/// Extracts all `{...}` placeholders from a translation string.
fn extract_placeholders(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if bytes.get(i + 1) == Some(&b'{') {
                i += 2;
                continue;
            }
            if let Some(close) = s[i + 1..].find('}') {
                out.push(s[i..=i + 1 + close].to_owned());
                i += close + 2;
                continue;
            }
        }
        i += 1;
    }
    out.sort();
    out
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Extracts static `i18n::tr*("...")` calls from non-test Rust source code.
fn extract_rust_tr_keys(src: &str) -> Vec<(String, bool)> {
    // Exclude inline `#[cfg(test)]` sections at the bottom of modules so test
    // fixtures don't pollute production translation key extraction.
    let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
    let mut out = Vec::new();
    for (pat, is_plural) in [
        ("i18n::tr(", false),
        ("i18n::tr1(", false),
        ("i18n::tr2(", false),
        ("i18n::tr_fmt(", false),
        ("i18n::tr_n(", true),
    ] {
        let mut pos = 0;
        while let Some(rel) = prod[pos..].find(pat) {
            let start = skip_ws(prod, pos + rel + pat.len());
            if let Some((msgid, end)) = parse_code_string(prod, start) {
                out.push((msgid, is_plural));
                pos = end;
            } else {
                pos = pos + rel + pat.len();
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 1. Translation coverage & untranslated-string tests
// ---------------------------------------------------------------------------

#[test]
fn po_covers_all_slint_and_rust_keys_with_valid_placeholders() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let po_path = root.join("assets/translations/ar/LC_MESSAGES/bareed-desktop.po");
    let entries = parse_po_file(&po_path);
    assert!(!entries.is_empty(), "Arabic .po catalog must not be empty");

    let mut map: BTreeMap<(Option<String>, String), &PoEntry> = BTreeMap::new();
    for e in &entries {
        let key = (e.msgctxt.clone(), e.msgid.clone());
        assert!(
            map.insert(key.clone(), e).is_none(),
            "Duplicate PO entry for {key:?}"
        );
    }

    // 1a. Verify every Slint @tr(...) call is present and translated.
    let slint_src =
        std::fs::read_to_string(root.join("src/ui/desktop.slint")).expect("read desktop.slint");
    let slint_keys = extract_slint_tr_keys(&slint_src);
    assert!(
        slint_keys.len() >= 100,
        "expected >=100 @tr() calls in desktop.slint, found {}",
        slint_keys.len()
    );
    let mut missing = Vec::new();
    let mut bad_placeholders = Vec::new();
    for k in &slint_keys {
        let Some(entry) = map.get(&(k.ctx.clone(), k.msgid.clone())) else {
            missing.push(format!("slint {:?} => {:?}", k.ctx, k.msgid));
            continue;
        };
        if k.plural {
            for form in 0..6 {
                let s = entry.plurals.get(&form).map(String::as_str).unwrap_or("");
                if s.trim().is_empty() {
                    missing.push(format!("slint plural[{form}] for {:?}", k.msgid));
                }
            }
            let allowed = extract_placeholders(entry.msgid_plural.as_deref().unwrap_or(&k.msgid));
            for (form, s) in &entry.plurals {
                let got = extract_placeholders(s);
                for ph in &got {
                    if !allowed.contains(ph) {
                        bad_placeholders.push(format!(
                            "plural[{form}] {:?}: unexpected {ph}",
                            k.msgid
                        ));
                    }
                }
                if *form >= 3 && !allowed.is_empty() && got != allowed {
                    bad_placeholders.push(format!(
                        "plural[{form}] {:?}: expected {allowed:?}, got {got:?}",
                        k.msgid
                    ));
                }
            }
        } else {
            if entry.msgstr.trim().is_empty() {
                missing.push(format!("slint empty msgstr for {:?} => {:?}", k.ctx, k.msgid));
            }
            let expected = extract_placeholders(&k.msgid);
            let got = extract_placeholders(&entry.msgstr);
            if expected != got {
                bad_placeholders.push(format!(
                    "slint {:?}: expected {expected:?}, got {got:?} (msgstr={:?})",
                    k.msgid, entry.msgstr
                ));
            }
        }
    }

    // 1b. Verify every Rust i18n::tr*("...") call across src/ is present and translated.
    let mut rs_files = Vec::new();
    collect_rs_files(&root.join("src"), &mut rs_files);
    let mut rust_keys = BTreeSet::new();
    for file in &rs_files {
        let name = file.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name == "i18n_tests.rs" || name == "tests.rs" || name == "search_tests.rs" {
            continue;
        }
        let src = std::fs::read_to_string(file).unwrap();
        for (msgid, is_plural) in extract_rust_tr_keys(&src) {
            rust_keys.insert((msgid, is_plural));
        }
    }
    assert!(
        rust_keys.len() >= 80,
        "expected >=80 Rust i18n::tr* keys, found {}",
        rust_keys.len()
    );
    for (msgid, is_plural) in &rust_keys {
        let Some(entry) = map.get(&(None, msgid.clone())) else {
            missing.push(format!("rust {:?}", msgid));
            continue;
        };
        if *is_plural {
            for form in 0..6 {
                let s = entry.plurals.get(&form).map(String::as_str).unwrap_or("");
                if s.trim().is_empty() {
                    missing.push(format!("rust plural[{form}] for {:?}", msgid));
                }
            }
        } else {
            if entry.msgstr.trim().is_empty() {
                missing.push(format!("rust empty msgstr for {:?}", msgid));
            }
            let expected = extract_placeholders(msgid);
            let got = extract_placeholders(&entry.msgstr);
            if expected != got {
                bad_placeholders.push(format!(
                    "rust {:?}: expected {expected:?}, got {got:?} (msgstr={:?})",
                    msgid, entry.msgstr
                ));
            }
        }
    }

    // 1c. Verify every Outlook category preset, built-in folder, and search choice translates.
    {
        let _guard = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        for preset in categories::PRESETS {
            let ar = i18n::tr_str(preset.label);
            assert_ne!(
                ar, preset.label,
                "category preset {:?} missing Arabic translation",
                preset.label
            );
        }
        for folder in ["Inbox", "Starred", "Sent", "Drafts", "Archive", "Trash", "Junk Email", "Snoozed"] {
            let ar = i18n::format_folder_name(folder, "");
            assert_ne!(ar, folder, "folder {folder:?} missing Arabic translation");
        }
        for choice in [
            "This folder",
            "All folders",
            "Any time",
            "Today",
            "Last 7 days",
            "Last 30 days",
            "This year",
            "Unread",
            "Flagged",
            "Attachments",
            "From",
            "To",
            "Subject",
        ] {
            let ar = i18n::tr(choice);
            assert_ne!(ar, choice, "search choice {choice:?} missing Arabic translation");
            assert_eq!(i18n::canonical_search_choice(ar), choice);
        }
        assert_ne!(
            timed::schedule_label(&json!({"recovering": true})),
            "Checking delivery..."
        );
    }

    assert!(missing.is_empty(), "Missing Arabic translations:\n{}", missing.join("\n"));
    assert!(
        bad_placeholders.is_empty(),
        "Placeholder mismatches:\n{}",
        bad_placeholders.join("\n")
    );
}

#[test]
fn no_untranslated_user_visible_literals_in_slint() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let slint_src =
        std::fs::read_to_string(root.join("src/ui/desktop.slint")).expect("read desktop.slint");

    // Non-translatable symbols, brand name, formatting marks, and technical placeholders.
    let allowlist: BTreeSet<&str> = [
        "",
        " ",
        "Bareed",
        "×",
        "+",
        "↻",
        "·",
        "—",
        "?",
        "‹",
        "›",
        "▸",
        "◂",
        "▾",
        "✓",
        "★",
        "☆",
        "B",
        "I",
        "U",
        "A-",
        "A+",
        "•",
        "1.",
        "Tx",
        "https://",
        "https://example.com",
        "Ctrl+B",
        "Ctrl+I",
        "Ctrl+U",
        "Ctrl+K",
        "Ctrl+Z",
        "Ctrl+Y",
        "Mail",
        "Calendar",
        "People",
        "Tasks",
        "Rules",
        "Accounts",
        "Settings",
    ]
    .into_iter()
    .collect();

    let mut offenders = Vec::new();
    for (line_no, raw_line) in slint_src.lines().enumerate() {
        let line = raw_line.split("//").next().unwrap_or(raw_line);
        for prop in [
            "text:",
            "hint:",
            "placeholder-text:",
            "accessible-label:",
            "title:",
            "note:",
        ] {
            let mut pos = 0;
            while let Some(rel) = line[pos..].find(prop) {
                // Skip property declarations like `in property <string> text: "";`
                let before = &line[..pos + rel];
                if before.trim_end().ends_with('>') {
                    pos += rel + prop.len();
                    continue;
                }
                let val_start = skip_ws(line, pos + rel + prop.len());
                if line.as_bytes().get(val_start) == Some(&b'"') {
                    if let Some((lit, end)) = parse_code_string(line, val_start) {
                        // Ignore pure string-interpolation like `"{x}"` or `" - "`
                        let has_alpha = lit.chars().any(|c| c.is_ascii_alphabetic());
                        let is_pure_interp = lit.starts_with("\\{") && lit.ends_with('}');
                        if has_alpha && !is_pure_interp && !allowlist.contains(lit.as_str()) {
                            offenders.push(format!(
                                "desktop.slint:{}: {prop} {:?}",
                                line_no + 1,
                                lit
                            ));
                        }
                        pos = end;
                        continue;
                    }
                }
                pos += rel + prop.len();
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "Found untranslated user-visible literals in desktop.slint:\n{}",
        offenders.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 2. Headless RTL layout & live bundled translation tests
// ---------------------------------------------------------------------------

#[test]
fn headless_rtl_mirrors_shell_titlebar_and_calendar_and_preserves_english_settings() {
    use i_slint_backend_testing::ElementHandle;

    let _guard = i18n::test_support::ScopedLang::new(i18n::Lang::En);
    i_slint_backend_testing::init_no_event_loop();
    i18n::register_bundled_fonts();

    let ui = Desktop::new().unwrap();
    ui.global::<crate::Toolbar>().set_mac(cfg!(target_os = "macos"));
    i18n::apply_ui_lang(&ui);
    ui.set_mode("Mail".into());
    ui.set_theme_mode("Light".into());
    ui.set_has_account(true);
    ui.set_search("report".into());
    ui.set_tools(workspace::model(vec![slint::SharedString::from("Reply")]));
    ui.set_folders(workspace::model(vec![Nav {
        name: "Inbox".into(),
        icon_index: 0,
    }]));
    ui.set_rows(workspace::model(vec![Row {
        title: "Quarterly report".into(),
        subtitle: "Alice".into(),
        preview: "See attached".into(),
        meta: "10:00".into(),
        unread: true,
        ..Default::default()
    }]));
    ui.set_subject("Quarterly report".into());
    ui.set_body_blocks(workspace::model(vec![
        BodyBlock {
            text: slint::StyledText::from_plain_text("Hello team"),
            has_text: true,
            font_px: 14,
            rtl: false,
            ..Default::default()
        },
        BodyBlock {
            text: slint::StyledText::from_plain_text("مرحبا بالفريق"),
            has_text: true,
            font_px: 14,
            rtl: true,
            ..Default::default()
        },
    ]));

    ui.show().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1280., 820.));

    let find_one = |label: &str| -> ElementHandle {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap_or_else(|| {
                let seen: Vec<String> = ElementHandle::find_by_element_id(&ui, "Action::root")
                    .filter_map(|e| e.accessible_label().map(|s| format!("{s}@{:?}", e.absolute_position())))
                    .collect();
                panic!("expected accessible element {label:?}; actions={seen:?}")
            })
    };

    // --- English (LTR) assertions ---
    assert!(!ui.get_rtl());
    let en_close = find_one("Close");
    let en_sync = find_one(if cfg!(target_os = "macos") {
        "Sync this mailbox now (Cmd+K)"
    } else {
        "Sync this mailbox now (F9)"
    });
    let en_settings = find_one("Settings");
    let en_folder = find_one("Inbox");
    let en_search_in = find_one("Search in");
    let en_reply = find_one(if cfg!(target_os = "macos") {
        "Reply (Cmd+R)"
    } else {
        "Reply (Ctrl+R)"
    });

    assert!(
        en_sync.absolute_position().x < 400.0,
        "LTR Sync should be on left side, got x={}",
        en_sync.absolute_position().x
    );
    assert!(
        en_close.absolute_position().x > 1200.0,
        "LTR Close should be on far right, got x={}",
        en_close.absolute_position().x
    );
    assert!(
        en_settings.absolute_position().x < 56.0,
        "LTR Settings rail icon should be on far left, got x={}",
        en_settings.absolute_position().x
    );
    // Native Windows test clicks (25, bottom - 24) to open Settings:
    let sp = en_settings.absolute_position();
    let ss = en_settings.size();
    assert!(
        sp.x <= 25.0 && 25.0 <= sp.x + ss.width && sp.y <= 796.0 && 796.0 <= sp.y + ss.height,
        "LTR Settings button bounds ({sp:?}, {ss:?}) must still cover native test click (25, 796)"
    );
    // Full 4-pane LTR ordering: rail < folders < list < reading pane
    assert!(
        en_settings.absolute_position().x < en_folder.absolute_position().x
            && en_folder.absolute_position().x < en_search_in.absolute_position().x
            && en_search_in.absolute_position().x < en_reply.absolute_position().x,
        "LTR 4-pane order failed: rail={} folder={} list={} reading={}",
        en_settings.absolute_position().x,
        en_folder.absolute_position().x,
        en_search_in.absolute_position().x,
        en_reply.absolute_position().x
    );

    // Check English Calendar navigation order (Previous left of Next):
    ui.set_mode("Calendar".into());
    let en_prev = find_one("Previous period (PgUp)");
    let en_next = find_one("Next period (PgDn)");
    assert!(
        en_prev.absolute_position().x < en_next.absolute_position().x,
        "LTR Previous ({}) must be left of Next ({})",
        en_prev.absolute_position().x,
        en_next.absolute_position().x
    );

    // Check English Settings → Appearance → Dark button keeps native test coordinate (272, 362):
    ui.set_mode("Settings".into());
    ui.set_show_folders(false);
    ui.set_account_names(workspace::model(vec![slint::SharedString::from("fixture@example.test")]));
    let en_dark = find_one("Dark");
    let dp = en_dark.absolute_position();
    let ds = en_dark.size();
    assert!(
        dp.x <= 272.0 && 272.0 <= dp.x + ds.width && dp.y <= 362.0 && 362.0 <= dp.y + ds.height,
        "LTR Settings Dark button bounds ({dp:?}, {ds:?}) must still cover native test click (272, 362)"
    );
    let en_keys = find_one("Show keyboard shortcuts (F1 or ?)");
    assert!(
        en_keys.size().width < 220.0,
        "Keyboard shortcuts Action button must stay compact, got width={}",
        en_keys.size().width
    );

    // --- Switch to Arabic (RTL) at runtime ---
    i18n::set_lang(i18n::Lang::Ar);
    i18n::apply_ui_lang(&ui);
    ui.set_mode("Mail".into());
    ui.set_show_folders(true);
    ui.set_folders(workspace::model(vec![Nav {
        name: i18n::tr("Inbox").into(),
        icon_index: 0,
    }]));
    assert!(ui.get_rtl());

    // Bundled Arabic translations are live on Slint elements AND mirrored:
    let ar_close = find_one("إغلاق");
    let ar_sync = find_one(if cfg!(target_os = "macos") {
        "مزامنة صندوق البريد الآن (Cmd+K)"
    } else {
        "مزامنة صندوق البريد الآن (F9)"
    });
    let ar_settings = find_one("الإعدادات");
    let ar_folder = find_one("البريد الوارد");
    let ar_search_in = find_one("البحث في");
    let ar_reply = find_one(if cfg!(target_os = "macos") {
        "رد (Cmd+R)"
    } else {
        "رد (Ctrl+R)"
    });

    assert!(
        ar_sync.absolute_position().x > 850.0,
        "RTL Sync should mirror to right side, got x={}",
        ar_sync.absolute_position().x
    );
    assert!(
        ar_close.absolute_position().x < 56.0,
        "RTL Close should mirror to far left, got x={}",
        ar_close.absolute_position().x
    );
    assert!(
        ar_settings.absolute_position().x > 1220.0,
        "RTL Settings rail icon should mirror to far right, got x={}",
        ar_settings.absolute_position().x
    );
    // Full 4-pane RTL ordering: reading pane < list < folders < rail
    assert!(
        ar_reply.absolute_position().x < ar_search_in.absolute_position().x
            && ar_search_in.absolute_position().x < ar_folder.absolute_position().x
            && ar_folder.absolute_position().x < ar_settings.absolute_position().x,
        "RTL 4-pane order failed: reading={} list={} folder={} rail={}",
        ar_reply.absolute_position().x,
        ar_search_in.absolute_position().x,
        ar_folder.absolute_position().x,
        ar_settings.absolute_position().x
    );

    // Long account switcher button in the 216px folder pane must stay clipped inside the pane width.
    ui.set_account_names(workspace::model(vec![
        slint::SharedString::from("very.long.arabic.account.email.address@bareed.example"),
    ]));
    let acct_btn = find_one("التبديل إلى very.long.arabic.account.email.address@bareed.example");
    assert!(
        acct_btn.size().width <= 204.0,
        "Account switcher button must fit inside 216px folder pane, got width={}",
        acct_btn.size().width
    );

    // Settings Language section renders Follow system / English / العربية and Hijri toggle.
    ui.window().set_size(slint::LogicalSize::new(1280., 980.));
    ui.set_mode("Settings".into());
    ui.set_language_mode("ar".into());
    ui.set_hijri_dates(true);
    let _ar_choice = find_one("العربية");
    let _en_choice = find_one("English");
    let _hijri_on = find_one("تشغيل");
    let _hijri_off = find_one("إيقاف");
    ui.window().set_size(slint::LogicalSize::new(1280., 820.));

    // Arabic Calendar navigation order (Previous right of Next):
    ui.set_mode("Calendar".into());
    let ar_prev = find_one("الفترة السابقة (PgUp)");
    let ar_next = find_one("الفترة التالية (PgDn)");
    assert!(
        ar_prev.absolute_position().x > ar_next.absolute_position().x,
        "RTL Previous ({}) must be right of Next ({})",
        ar_prev.absolute_position().x,
        ar_next.absolute_position().x
    );

    // Regression check: empty tools toolbar must NEVER collapse the reading pane width
    // (Slint 1.19 FlexboxLayout returns max = padding when it has 0 children).
    ui.set_mode("Mail".into());
    ui.set_has_account(false);
    ui.set_show_folders(false);
    ui.set_tools(workspace::model(Vec::<slint::SharedString>::new()));
    let ar_rail_empty = find_one("الإعدادات");
    assert!(
        ar_rail_empty.absolute_position().x > 1220.0,
        "RTL rail must stay pinned to right edge even with empty tools, got x={}",
        ar_rail_empty.absolute_position().x
    );
    let ar_add = find_one("إضافة حساب");
    assert!(
        ar_add.absolute_position().x > 900.0,
        "RTL empty-state Add account button should align on right of stretched reading pane, got x={}",
        ar_add.absolute_position().x
    );

    ui.hide().unwrap();
}

// ---------------------------------------------------------------------------
// 3. Bidi, mixed-direction content, HTML sanitization, compose & print tests
// ---------------------------------------------------------------------------

#[test]
fn bidi_mixed_subjects_addresses_paragraphs_html_compose_and_print() {
    // Subjects with LTR / Arabic reply prefixes
    assert!(bidi::is_rtl_subject("Re: اجتماع الفريق Q4", false));
    assert!(bidi::is_rtl_subject("Fwd: موعد تسليم المشروع", false));
    assert!(!bidi::is_rtl_subject("رد: Quarterly Report", true));
    assert!(!bidi::is_rtl_subject("Re: Budget Review 2026", false));
    // Neutral-only subject falls back to UI direction
    assert!(!bidi::is_rtl_subject("2026-12-13 #42", false));
    assert!(bidi::is_rtl_subject("2026-12-13 #42", true));

    // Sender + address isolation: always strips untrusted bidi controls and
    // isolates display name (FSI..PDI) and email address (LRI..PDI) separately.
    let ltr_in_en = bidi::format_person("Alice Smith", "alice@example.com", false);
    assert_eq!(ltr_in_en, "\u{2068}Alice Smith\u{2069} <\u{2066}alice@example.com\u{2069}>");
    let ar_in_en = bidi::format_person("أحمد المنصور", "ahmed@example.com", false);
    assert_eq!(ar_in_en, "\u{2068}أحمد المنصور\u{2069} <\u{2066}ahmed@example.com\u{2069}>");
    let en_in_ar = bidi::format_person("Alice Smith", "alice@example.com", true);
    assert_eq!(en_in_ar, "\u{2068}Alice Smith\u{2069} <\u{2066}alice@example.com\u{2069}>");

    // Spoofing attacks: RLO, unmatched PDI, and nested overrides are stripped in both UI languages.
    for ui_rtl in [false, true] {
        for malicious in [
            "Alice\u{202E}evil",
            "Alice\u{2069}breakout\u{202E}",
            "\u{202B}\u{202E}Bob\u{202C}\u{2066}\u{2069}",
        ] {
            let formatted = bidi::format_person(malicious, "victim@example.com", ui_rtl);
            assert!(!formatted.contains('\u{202E}'), "RLO leaked: {formatted:?}");
            assert!(!formatted.contains('\u{202B}'), "RLE leaked: {formatted:?}");
            assert!(!formatted.contains('\u{202C}'), "PDF leaked: {formatted:?}");
            assert_eq!(formatted.matches('\u{2069}').count(), 2, "must have exactly 2 PDIs: {formatted:?}");
            assert!(formatted.ends_with("<\u{2066}victim@example.com\u{2069}>"), "{formatted:?}");
        }
    }

    // Multi-script paragraph splitting: Arabic, English, Hebrew, Persian, Urdu, CJK, emoji
    assert_eq!(bidi::first_strong_dir("مرحباً بالفريق،"), bidi::TextDir::Rtl);
    assert_eq!(bidi::first_strong_dir("שלום לכולם"), bidi::TextDir::Rtl);
    assert_eq!(bidi::first_strong_dir("گزارش فارسی آماده است"), bidi::TextDir::Rtl);
    assert_eq!(bidi::first_strong_dir("یہ اردو پیغام ہے"), bidi::TextDir::Rtl);
    assert_eq!(bidi::first_strong_dir("Please review Q4"), bidi::TextDir::Ltr);
    assert_eq!(bidi::first_strong_dir("日本語のテスト 🚀"), bidi::TextDir::Ltr);

    let mixed = "مرحباً بالفريق،\n\nPlease review the Q4 numbers.\n\nשלום לכולם\n\nگزارش فارسی آماده است\n\nیہ اردو پیغام ہے\n\n日本語のテスト 🚀";
    let chunks = bidi::split_paragraphs_by_dir(mixed, false);
    // Consecutive same-direction paragraphs coalesce cleanly:
    // [RTL Arabic, LTR English, RTL Hebrew+Persian+Urdu, LTR CJK+emoji]
    assert_eq!(chunks.len(), 4, "{chunks:?}");
    assert!(chunks[0].0, "Arabic paragraph must be RTL");
    assert!(!chunks[1].0, "English paragraph must be LTR");
    assert!(chunks[2].0, "Hebrew/Persian/Urdu block must be RTL");
    assert!(
        chunks[2].1.contains("שלום")
            && chunks[2].1.contains("فارسی")
            && chunks[2].1.contains("اردو")
    );
    assert!(!chunks[3].0, "CJK+emoji paragraph must be LTR");

    // HTML sanitization preserves valid dir + <bdi> and rejects invalid dir values
    let cleaned = mime::safe_html(
        r#"<div dir="RTL"><p dir="auto">مرحبا <bdi>Alice</bdi></p><span dir="ltr">OK</span><p dir="javascript:evil">safe</p></div>"#,
    );
    assert!(cleaned.contains(r#"dir="rtl""#), "{cleaned}");
    assert!(cleaned.contains(r#"dir="auto""#), "{cleaned}");
    assert!(cleaned.contains(r#"dir="ltr""#), "{cleaned}");
    assert!(cleaned.contains("<bdi>Alice</bdi>"), "{cleaned}");
    assert!(!cleaned.contains("javascript:evil"), "{cleaned}");

    // HTML picture/block preview splits mixed-direction paragraphs and respects inherited dir
    let html_blocks = pictures::preview(
        r#"<div dir="rtl">تقرير المبيعات</div><div dir="ltr">Sales report</div>"#,
        &json!([]),
    );
    assert_eq!(html_blocks.len(), 2, "expected 2 direction-split blocks");
    assert!(html_blocks[0].is_rtl(), "first block must be RTL");
    assert!(!html_blocks[1].is_rtl(), "second block must be LTR");

    let mixed_p = pictures::bidi_blocks(r#"<p dir="ltr">Hello</p><p dir="rtl">مرحبا</p>"#).unwrap();
    assert_eq!(mixed_p.len(), 2);
    assert!(!mixed_p[0].is_rtl());
    assert!(mixed_p[1].is_rtl());

    let inherited = pictures::bidi_blocks(r#"<div dir="rtl"><p>Hello</p><p dir="ltr">World</p></div>"#).unwrap();
    assert_eq!(inherited.len(), 2);
    assert!(inherited[0].is_rtl(), "first <p> inherits dir=rtl from ancestor <div>");
    assert!(!inherited[1].is_rtl(), "second <p dir=ltr> overrides ancestor dir=rtl");

    let single_rtl_en = pictures::bidi_blocks(r#"<p dir="rtl">Hello</p>"#).unwrap();
    assert_eq!(single_rtl_en.len(), 1);
    assert!(single_rtl_en[0].is_rtl(), "explicit dir=rtl overrides Latin text detection");

    let single_ltr_ar = pictures::bidi_blocks(r#"<p dir="ltr">مرحبا</p>"#).unwrap();
    assert_eq!(single_ltr_ar.len(), 1);
    assert!(!single_ltr_ar[0].is_rtl(), "explicit dir=ltr overrides Arabic text detection");

    // Compose outgoing HTML: dir="auto" for Arabic/mixed, unchanged for pure English
    let mut en_ed = compose::Editor::open("Hello world", &Value::Null);
    en_ed.format("Bold", 0, 5, "").unwrap();
    let mut en_draft = json!({});
    en_ed.save(&mut en_draft);
    compose::finish(&mut en_draft).unwrap();
    assert_eq!(en_draft["html"], "<b>Hello</b> world");

    let ar_ed = compose::Editor::open("مرحبا بالفريق\nSee you tomorrow", &Value::Null);
    let mut ar_draft = json!({});
    ar_ed.save(&mut ar_draft);
    compose::finish(&mut ar_draft).unwrap();
    let ar_html = ar_draft["html"].as_str().unwrap();
    assert!(ar_html.contains(r#"<div dir="auto">مرحبا بالفريق</div>"#), "{ar_html}");
    assert!(ar_html.contains(r#"<div dir="auto">See you tomorrow</div>"#), "{ar_html}");

    // Print HTML under Arabic RTL and English LTR
    let msg = json!({
        "subject": "تقرير الربع الرابع - Q4",
        "from": {"emailAddress": {"name": "سارة", "address": "sara@example.test"}},
        "toRecipients": [{"emailAddress": {"name": "Alice", "address": "alice@example.test"}}],
        "receivedDateTime": "2026-12-10T09:30:00Z",
        "body": {"content": "مرحبا بالجميع"}
    });
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let html = print::render_message(&msg, false);
        assert!(html.contains(r#"<html lang="ar" dir="rtl">"#), "{html}");
        assert!(html.contains("border-inline-start"), "{html}");
        assert!(html.contains("Noto Sans Arabic"), "{html}");
        assert!(html.contains(r#"dir="auto""#), "{html}");
        assert!(html.contains("من:"), "{html}");
        assert!(html.contains("الموضوع:"), "{html}");
    }
    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let html = print::render_message(&msg, false);
        assert!(html.contains(r#"<html lang="en" dir="ltr">"#), "{html}");
        assert!(html.contains("From:"), "{html}");
        assert!(html.contains("Subject:"), "{html}");
    }
}

// ---------------------------------------------------------------------------
// 4. Arabic search normalization & Store end-to-end tests
// ---------------------------------------------------------------------------

#[test]
fn arabic_search_normalization_and_store_queries() {
    // Unit-level normalization invariants
    assert_eq!(search::normalize("أَحْمَدُ إِبْرَاهِيم آمن ٱلله"), "احمد ابراهيم امن الله");
    assert_eq!(search::normalize("مـــدرســـة عَلىٰ"), "مدرسه علي");
    assert_eq!(search::normalize("کتاب فارسی مؤتمر بئر"), "كتاب فارسي موتمر بير");
    assert_eq!(search::normalize("فاتورة ٢٠٢٦-٠٣-١٥ و ۱۴۰۵"), "فاتوره 2026-03-15 و 1405");

    // Date filters accept Arabic-Indic and Persian digits
    let f_ascii = search::parse("after:2026-03-01 before:2026-03-20").unwrap();
    let f_arab = search::parse("after:٢٠٢٦-٠٣-٠١ before:۲۰۲۶-۰۳-۲۰").unwrap();
    assert_eq!(f_ascii.after, f_arab.after);
    assert_eq!(f_ascii.before, f_arab.before);

    // End-to-end Store ingest + search with Arabic diacritics, variants, and digits
    let tmp = tempfile::tempdir().unwrap();
    let s = store::Store::open(tmp.path()).unwrap();
    let messages = [
        (
            "ar1",
            json!({
                "folder": "Inbox",
                "subject": "مُقْتَرَح مَدْرَسَة أَحْمَد والتـقـريـر ومؤتمر ٢٠٢٦",
                "from": {"emailAddress": {"name": "إِبْرَاهِيم العَلِي", "address": "ibrahim@example.test"}},
                "toRecipients": [{"emailAddress": {"name": "سارة المنصور", "address": "sara@example.test"}}],
                "receivedDateTime": "2026-03-10T10:00:00Z",
                "isRead": false,
                "categories": [],
                "body": {"content": "تفاصيل التـقـريـر السنوي ومؤتمر الإدارة"}
            }),
        ),
        (
            "ar2",
            json!({
                "folder": "Archive",
                "subject": "کتاب الميزانية",
                "from": {"emailAddress": {"name": "علی رضا", "address": "ali@example.test"}},
                "toRecipients": [{"emailAddress": {"name": "مريم", "address": "maryam@example.test"}}],
                "receivedDateTime": "2026-02-05T10:00:00Z",
                "isRead": true,
                "categories": [],
                "body": {"content": "ملخص المصروفات"}
            }),
        ),
    ];
    for (id, m) in messages {
        s.ingest("a", id, m, &[]).unwrap();
    }

    let run = |q: &str| -> Vec<String> {
        s.search_mail("a", &store::Scope::All, &search::parse(q).unwrap(), 0, &|| false)
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect()
    };

    // Unvocalized & normalized queries match vocalized stored messages
    assert_eq!(run("احمد"), vec!["ar1"]);
    assert_eq!(run("مدرسه"), vec!["ar1"]);
    assert_eq!(run("تقرير"), vec!["ar1"]);
    assert_eq!(run("موتمر"), vec!["ar1"]);
    assert_eq!(run("2026"), vec!["ar1"]);
    assert_eq!(run("٢٠٢٦"), vec!["ar1"]);
    assert_eq!(run("from:ابراهيم"), vec!["ar1"]);
    assert_eq!(run("from:العلى"), vec!["ar1"]);
    assert_eq!(run("to:ساره"), vec!["ar1"]);
    assert_eq!(run("subject:مقترح"), vec!["ar1"]);
    assert_eq!(run("كتاب"), vec!["ar2"]);
    // `علي` matches both `العَلِي` (ar1) and Persian `علی` (ar2), newest first
    assert_eq!(run("from:علي"), vec!["ar1", "ar2"]);
    assert_eq!(run("from:رضا"), vec!["ar2"]);
    assert_eq!(run("after:٢٠٢٦-٠٣-٠١"), vec!["ar1"]);
    assert_eq!(run("before:٢٠٢٦-٠٣-٠١"), vec!["ar2"]);
}

#[test]
fn search_v2_upgrade_migrates_mixed_ascii_arabic_and_cleans_v1_postings() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store::Store::open(tmp.path()).unwrap();
    // Message starting with ASCII "Report" followed by Arabic "أحمد": under the old
    // unversioned check, probing `rep` would falsely skip this message during v2 backfill.
    s.ingest(
        "a",
        "m1",
        json!({
            "folder": "Inbox",
            "remote": "r1",
            "subject": "Report أحمد السنوي",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "toRecipients": [],
            "receivedDateTime": "2026-03-10T10:00:00Z",
            "isRead": false,
            "categories": ["مدرسة", "Straße"],
            "body": {"content": "Details"}
        }),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m2",
        json!({
            "folder": "Inbox",
            "remote": "r2",
            "subject": "مُقْتَرَح المدرسة",
            "from": {"emailAddress": {"name": "أحمد", "address": "ahmed@example.test"}},
            "toRecipients": [],
            "receivedDateTime": "2026-03-11T10:00:00Z",
            "isRead": true,
            "categories": [],
            "body": {"content": "تفاصيل"}
        }),
        &[],
    )
    .unwrap();

    // Category normalization: Arabic variants and Unicode case-folding both match.
    let run = |q: &str| -> Vec<String> {
        s.search_mail("a", &store::Scope::All, &search::parse(q).unwrap(), 0, &|| false)
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect()
    };
    assert_eq!(run("category:مدرسة"), vec!["m1"]);
    assert_eq!(run("category:مدرسه"), vec!["m1"]);
    assert_eq!(run("category:مَدْرَسَة"), vec!["m1"]);
    assert_eq!(run("category:STRASSE"), vec!["m1"]);

    // Downgrade index to real v1 postings (`"search"` only, no `"search2"`, no v2 marker).
    s.simulate_v1_search_index().unwrap();
    assert!(s.count_search_postings("search").unwrap() > 0, "v1 postings must exist before migration");
    assert_eq!(s.count_search_postings("search2").unwrap(), 0, "v2 postings must be empty before migration");

    // Delete m2 BEFORE backfill: erase_mail -> unlist_inner must clean up its legacy v1 postings too.
    let v1_before = s.count_search_postings("search").unwrap();
    s.erase_mail_for_test("a", "m2").unwrap();
    assert!(
        s.count_search_postings("search").unwrap() < v1_before,
        "deleting a pre-migration message must remove its v1 postings"
    );

    // Run v2 backfill: must migrate m1 ("Report أحمد") AND sweep all remaining v1 postings.
    assert!(s.index_search(&|| false).unwrap());
    assert_eq!(s.count_search_postings("search").unwrap(), 0, "all v1 postings must be removed after v2 migration");
    assert!(s.count_search_postings("search2").unwrap() > 0, "v2 postings must be populated");
    assert_eq!(run("احمد"), vec!["m1"], "normalized Arabic query must find 'Report أحمد' after v2 upgrade");
    assert_eq!(run("report"), vec!["m1"]);
    assert!(!s.index_search(&|| false).unwrap(), "second run is a no-op once v2 marker is set");

    // Deleting m1 must leave zero postings in both namespaces.
    s.erase_mail_for_test("a", "m1").unwrap();
    assert_eq!(s.count_search_postings("search").unwrap(), 0);
    assert_eq!(s.count_search_postings("search2").unwrap(), 0);
}

#[test]
fn rtl_calendar_arrow_keys_week_start_and_settings_persistence() {
    use chrono::NaiveDate;
    use slint::platform::Key;

    let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
    let left = char::from(Key::LeftArrow).to_string();
    let right = char::from(Key::RightArrow).to_string();
    let cal_ctx = crate::shortcuts::Context { mode: "Calendar", ..Default::default() };

    // English LTR: Left = Previous day, Right = Next day; Mon–Sun week, Mon–Fri work week.
    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        assert_eq!(
            crate::shortcuts::command(crate::shortcuts::Press { text: &left, ctrl: false, shift: false, alt: false }, &cal_ctx),
            Some("Previous day")
        );
        assert_eq!(
            crate::shortcuts::command(crate::shortcuts::Press { text: &right, ctrl: false, shift: false, alt: false }, &cal_ctx),
            Some("Next day")
        );
        assert_eq!(crate::calendar::week_start(d(2026, 12, 15)), d(2026, 12, 14)); // Mon
        assert_eq!(
            crate::calendar::CalendarView::WorkWeek.visible_range(d(2026, 12, 15), 30),
            (d(2026, 12, 14), d(2026, 12, 19)) // Mon..Fri
        );
        assert_eq!(crate::calendar::snap_work_week(d(2026, 12, 19)), d(2026, 12, 18)); // Sat -> Fri
        assert_eq!(crate::calendar::snap_work_week(d(2026, 12, 20)), d(2026, 12, 18)); // Sun -> Fri
    }

    // Arabic RTL: Left = Next day, Right = Previous day; Sun–Sat week, Sun–Thu work week.
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        assert_eq!(
            crate::shortcuts::command(crate::shortcuts::Press { text: &left, ctrl: false, shift: false, alt: false }, &cal_ctx),
            Some("Next day")
        );
        assert_eq!(
            crate::shortcuts::command(crate::shortcuts::Press { text: &right, ctrl: false, shift: false, alt: false }, &cal_ctx),
            Some("Previous day")
        );
        let help = crate::shortcuts::help(false);
        assert!(
            help.iter().any(|(k, a)| k.starts_with("→ ←") && a.contains("اليوم السابق")),
            "RTL shortcut help should document swapped calendar arrows: {help:?}"
        );
        assert_eq!(crate::calendar::week_start(d(2026, 12, 15)), d(2026, 12, 13)); // Sun
        assert_eq!(crate::print::week_start(d(2026, 12, 15)), d(2026, 12, 13)); // Sun
        assert_eq!(
            crate::calendar::CalendarView::Week.visible_range(d(2026, 12, 15), 30),
            (d(2026, 12, 13), d(2026, 12, 20)) // Sun..Sat
        );
        assert_eq!(
            crate::calendar::CalendarView::WorkWeek.visible_range(d(2026, 12, 15), 30),
            (d(2026, 12, 13), d(2026, 12, 18)) // Sun..Thu
        );
        assert_eq!(crate::calendar::snap_work_week(d(2026, 12, 18)), d(2026, 12, 17)); // Fri -> Thu
        assert_eq!(crate::calendar::snap_work_week(d(2026, 12, 19)), d(2026, 12, 17)); // Sat -> Thu
        assert_eq!(crate::calendar::CalendarView::WorkWeek.step_day(d(2026, 12, 17), 1), d(2026, 12, 20)); // Thu + 1 -> Sun
        assert_eq!(crate::calendar::CalendarView::WorkWeek.step_day(d(2026, 12, 13), -1), d(2026, 12, 10)); // Sun - 1 -> Thu
    }

    // Settings persistence for language and Hijri dates + CLI precedence.
    let tmp = tempfile::tempdir().unwrap();
    let s = store::Store::open(tmp.path()).unwrap();
    assert_eq!(s.language().unwrap(), "system");
    assert!(!s.hijri_dates().unwrap());
    s.set_language("ar").unwrap();
    s.set_hijri_dates(true).unwrap();
    assert_eq!(s.language().unwrap(), "ar");
    assert!(s.hijri_dates().unwrap());
    assert_eq!(i18n::resolve_lang_with_pref(None, "ar"), i18n::Lang::Ar);
    assert_eq!(i18n::resolve_lang_with_pref(Some("en"), "ar"), i18n::Lang::En, "--lang overrides saved preference");
    assert_eq!(i18n::resolve_lang_with_pref(Some("ar"), "en"), i18n::Lang::Ar, "--lang overrides saved preference");
}

#[test]
fn seed_screenshot_profile_when_requested() {
    let Some(dir) = std::env::var_os("BAREED_SEED_SCREENSHOT_DIR") else {
        return;
    };
    let root = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&root).unwrap();
    let s = store::Store::open(&root).unwrap();
    s.set_theme("Light").unwrap();
    s.set_sync_minutes(0).unwrap();
    s.set_language("system").unwrap();
    s.set_hijri_dates(false).unwrap();
    s.save_config(
        "demo",
        &json!({
            "id": "demo",
            "email": "sara.almansour@bareed.example",
            "provider": "imap",
            "folders": [
                {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                {"id": "Sent", "name": "Sent", "role": "sent"},
                {"id": "Archive", "name": "Archive", "role": "archive"},
                {"id": "Junk", "name": "Junk Email", "role": "junk"},
                {"id": "Trash", "name": "Deleted Items", "role": "trash"}
            ]
        }),
    )
    .unwrap();
    for (id, subj, from_name, from_addr, date, unread, body) in [
        (
            "m1",
            "مراجعة خطة الربع الرابع — Q4 Product Review",
            "أحمد المنصور",
            "ahmed@bareed.example",
            "2026-12-13T10:30:00Z",
            true,
            "مرحباً سارة،\n\nأرسل لكِ ملخص التحديثات النهائية لمشروع بريد قبل اجتماع الغد. تم إكمال دعم اللغة العربية واتجاه العرض من اليمين إلى اليسار.\n\nPlease review the Q4 engineering checklist and share any final notes before 3:00 PM.\n\nتحياتي،\nأحمد",
        ),
        (
            "m2",
            "Quarterly design sign-off & release notes",
            "Claire Bennett",
            "claire@bareed.example",
            "2026-12-13T08:15:00Z",
            false,
            "Hi Sara,\n\nThe release checklist looks great. Ready to ship once the final review passes.",
        ),
        (
            "m3",
            "تأكيد موعد اجتماع الفريق الأسبوعي",
            "نورة العتيبي",
            "noura@bareed.example",
            "2026-12-12T16:45:00Z",
            false,
            "السلام عليكم،\n\nتذكير بموعد اجتماع الفريق يوم الأحد الساعة 10:00 صباحاً في قاعة الاجتماعات الرئيسية.",
        ),
        (
            "m4",
            "Invoice #2026-1248 — Cloud hosting renewal",
            "Billing Team",
            "billing@bareed.example",
            "2026-12-11T14:20:00Z",
            false,
            "Your monthly invoice is ready for review.",
        ),
    ] {
        s.ingest(
            "demo",
            id,
            json!({
                "folder": "INBOX",
                "subject": subj,
                "from": {"emailAddress": {"name": from_name, "address": from_addr}},
                "toRecipients": [{"emailAddress": {"name": "Sara Al-Mansour", "address": "sara.almansour@bareed.example"}}],
                "receivedDateTime": date,
                "isRead": !unread,
                "flagged": id == "m1",
                "hasAttachments": false,
                "categories": [],
                "body": {"content": body}
            }),
            &[],
        )
        .unwrap();
    }
}
