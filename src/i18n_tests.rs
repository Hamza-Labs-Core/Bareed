//! Comprehensive i18n, translation coverage, headless RTL layout, bidi, and
//! Arabic search normalization tests.
use crate::{
    bidi, categories, compose, i18n, pictures, print, provider::mime, search, store, timed,
    workspace, Desktop, Nav, Row,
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

/// Advances past a Rust comment (`//...` or nested `/*...*/`) starting at `i`.
fn skip_rust_comment(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i..i + 2) == Some(b"//") {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            j += 1;
        }
        return Some(j);
    }
    if bytes.get(i..i + 2) == Some(b"/*") {
        let mut j = i + 2;
        let mut depth = 1usize;
        while j + 1 < bytes.len() && depth > 0 {
            if bytes[j] == b'/' && bytes[j + 1] == b'*' {
                depth += 1;
                j += 2;
            } else if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                depth -= 1;
                j += 2;
            } else {
                j += 1;
            }
        }
        return Some(j);
    }
    None
}

/// Advances past a Rust string, raw string, byte string, or char literal at `i`.
fn skip_rust_literal(src: &str, i: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    // Raw string: r"...", r#"..."#, br"...", br#"..."#
    let is_ident_before = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
    if !is_ident_before {
        let raw_start = if bytes.get(i..i + 2) == Some(b"br") {
            Some(i + 2)
        } else if bytes.get(i) == Some(&b'r') {
            Some(i + 1)
        } else {
            None
        };
        if let Some(mut j) = raw_start {
            let mut hashes = 0usize;
            while j < bytes.len() && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if bytes.get(j) == Some(&b'"') {
                j += 1;
                while j < bytes.len() {
                    if bytes[j] == b'"' {
                        let mut k = j + 1;
                        let mut matched = 0usize;
                        while matched < hashes && k < bytes.len() && bytes[k] == b'#' {
                            matched += 1;
                            k += 1;
                        }
                        if matched == hashes {
                            return Some(k);
                        }
                    }
                    j += 1;
                }
                return Some(bytes.len());
            }
        }
        // Byte string b"..." or c-string c"..."
        if matches!(bytes.get(i), Some(b'b' | b'c')) && bytes.get(i + 1) == Some(&b'"') {
            let mut j = i + 2;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j = (j + 2).min(bytes.len());
                } else if bytes[j] == b'"' {
                    return Some(j + 1);
                } else {
                    j += 1;
                }
            }
            return Some(bytes.len());
        }
    }
    // Normal string "..."
    if bytes.get(i) == Some(&b'"') {
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j = (j + 2).min(bytes.len());
            } else if bytes[j] == b'"' {
                return Some(j + 1);
            } else {
                j += 1;
            }
        }
        return Some(bytes.len());
    }
    // Char literal (not a lifetime `'a`)
    if bytes.get(i) == Some(&b'\'') {
        if bytes.get(i + 1) == Some(&b'\\') {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'\'' && bytes[j] != b'\n' {
                j += 1;
            }
            if bytes.get(j) == Some(&b'\'') {
                return Some(j + 1);
            }
        } else if let Some(ch) = src[i + 1..].chars().next() {
            let next = i + 1 + ch.len_utf8();
            if ch != '\'' && ch != '\n' && bytes.get(next) == Some(&b'\'') {
                return Some(next + 1);
            }
        }
    }
    None
}

/// Strips comments and every `#[cfg(test)]`-annotated item (whether a single
/// statement/declaration ending in `;`/`,` or a brace-delimited module/fn/block),
/// preserving all surrounding production code.
fn strip_cfg_test_items(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next) = skip_rust_comment(bytes, i) {
            out.push(' ');
            i = next;
            continue;
        }
        if let Some(next) = skip_rust_literal(src, i) {
            out.push_str(&src[i..next]);
            i = next;
            continue;
        }
        if bytes[i..].starts_with(b"#[cfg(test)]") || bytes[i..].starts_with(b"#[test]") {
            i += if bytes[i..].starts_with(b"#[cfg(test)]") {
                "#[cfg(test)]".len()
            } else {
                "#[test]".len()
            };
            let mut paren = 0usize;
            let mut bracket = 0usize;
            let mut brace = 0usize;
            let mut saw_block = false;
            while i < bytes.len() {
                if let Some(next) = skip_rust_comment(bytes, i) {
                    i = next;
                    continue;
                }
                if let Some(next) = skip_rust_literal(src, i) {
                    i = next;
                    continue;
                }
                match bytes[i] {
                    b'(' => {
                        paren += 1;
                        i += 1;
                    }
                    b')' => {
                        paren = paren.saturating_sub(1);
                        i += 1;
                    }
                    b'[' => {
                        bracket += 1;
                        i += 1;
                    }
                    b']' => {
                        bracket = bracket.saturating_sub(1);
                        i += 1;
                    }
                    b'{' => {
                        brace += 1;
                        if paren == 0 && bracket == 0 {
                            saw_block = true;
                        }
                        i += 1;
                    }
                    b'}' => {
                        brace = brace.saturating_sub(1);
                        i += 1;
                        if saw_block && brace == 0 && paren == 0 && bracket == 0 {
                            // Also skip a trailing `else { ... }` / `else if ... { ... }`
                            // or trailing `;` (e.g. `let ... else { ... };`).
                            let mut probe = i;
                            while probe < bytes.len() {
                                if bytes[probe].is_ascii_whitespace() {
                                    probe += 1;
                                } else if let Some(next) = skip_rust_comment(bytes, probe) {
                                    probe = next;
                                } else {
                                    break;
                                }
                            }
                            if bytes.get(probe) == Some(&b';') {
                                i = probe + 1;
                                break;
                            }
                            if bytes[probe..].starts_with(b"else")
                                && !bytes
                                    .get(probe + 4)
                                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                            {
                                saw_block = false;
                                i = probe + 4;
                                continue;
                            }
                            break;
                        }
                    }
                    b';' | b',' if brace == 0 && paren == 0 && bracket == 0 => {
                        i += 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
            out.push('\n');
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Extracts the argument slice inside `(...)` starting right after the opening `(`,
/// balancing nested parentheses and skipping string/char literals and comments.
fn extract_call_arg(src: &str, start: usize) -> String {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        if let Some(next) = skip_rust_comment(bytes, i) {
            i = next;
            continue;
        }
        if let Some(next) = skip_rust_literal(src, i) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return src[start..i].trim().to_owned();
                }
            }
            _ => {}
        }
        i += 1;
    }
    src[start..].trim().to_owned()
}

/// Collects `const NAME: &str = "...";` definitions across production Rust files
/// so dynamic translation paths like `i18n::tr(STALE_DRAFT)` or
/// `i18n::tr(crate::categories::NEEDS_CONSENT)` are resolved and checked.
fn collect_string_consts(files: &[PathBuf]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for file in files {
        let name = file.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name == "i18n_tests.rs"
            || name == "tests.rs"
            || name == "search_tests.rs"
            || name == "avatar_tests.rs"
            || name == "fixtures.rs"
        {
            continue;
        }
        let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let src = strip_cfg_test_items(&std::fs::read_to_string(file).unwrap());
        collect_string_consts_from_src(&src, stem, &mut out);
    }
    out
}

fn collect_string_consts_from_src(src: &str, stem: &str, out: &mut BTreeMap<String, String>) {
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = src[pos..].find("const ") {
        let before = pos + rel;
        let prev_is_ident =
            before > 0 && (bytes[before - 1].is_ascii_alphanumeric() || bytes[before - 1] == b'_');
        pos = before + "const ".len();
        if prev_is_ident {
            continue;
        }
        let ident_start = skip_ws(src, pos);
        let mut ident_end = ident_start;
        while ident_end < bytes.len()
            && (bytes[ident_end].is_ascii_alphanumeric() || bytes[ident_end] == b'_')
        {
            ident_end += 1;
        }
        if ident_end == ident_start {
            continue;
        }
        let ident = &src[ident_start..ident_end];
        let after_ident = skip_ws(src, ident_end);
        if !src[after_ident..].starts_with(':') {
            continue;
        }
        let ty_start = skip_ws(src, after_ident + 1);
        if !src[ty_start..].starts_with("&str") && !src[ty_start..].starts_with("&'static str") {
            continue;
        }
        let Some(eq_rel) = src[ty_start..].find('=') else {
            continue;
        };
        let val_start = skip_ws(src, ty_start + eq_rel + 1);
        if let Some((val, end)) = parse_code_string(src, val_start) {
            out.insert(ident.to_owned(), val.clone());
            if !stem.is_empty() {
                out.insert(format!("{stem}::{ident}"), val);
            }
            pos = end;
        }
    }
}

/// Extracts all string literals inside value branches of an `if ... { ... } else { ... }`
/// or `match ... { ... => ... }` expression (ignoring condition strings).
fn extract_branch_string_literals(expr: &str, consts: &BTreeMap<String, String>) -> Vec<String> {
    let trimmed = expr.trim();
    let mut out = Vec::new();
    if trimmed.starts_with("if ") {
        let mut i = 0usize;
        let bytes = trimmed.as_bytes();
        while i < bytes.len() {
            if let Some(open_rel) = trimmed[i..].find('{') {
                let block_start = i + open_rel + 1;
                let mut depth = 1usize;
                let mut j = block_start;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'"' => {
                            if let Some((_, end)) = parse_code_string(trimmed, j) {
                                j = end;
                                continue;
                            }
                        }
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                let inner = trimmed[block_start..j.saturating_sub(1)].trim();
                if let Some((s, _)) = parse_code_string(inner, 0) {
                    out.push(s);
                } else if let Some(resolved) = resolve_const_expr(inner, consts) {
                    out.push(resolved);
                } else if inner.starts_with("if ") || inner.starts_with("match ") {
                    out.extend(extract_branch_string_literals(inner, consts));
                }
                i = j;
            } else {
                break;
            }
        }
    } else if trimmed.starts_with("match ") {
        let mut i = 0usize;
        while let Some(arrow_rel) = trimmed[i..].find("=>") {
            let val_start = skip_ws(trimmed, i + arrow_rel + 2);
            if let Some((s, end)) = parse_code_string(trimmed, val_start) {
                out.push(s);
                i = end;
            } else {
                let mut end = val_start;
                let bytes = trimmed.as_bytes();
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'_'
                        || bytes[end] == b':')
                {
                    end += 1;
                }
                if end > val_start {
                    if let Some(resolved) = resolve_const_expr(&trimmed[val_start..end], consts) {
                        out.push(resolved);
                    }
                }
                i = (i + arrow_rel + 2).max(end);
            }
        }
    }
    out
}

fn resolve_const_expr(expr: &str, consts: &BTreeMap<String, String>) -> Option<String> {
    let trimmed = expr.trim().trim_start_matches('&');
    if trimmed.is_empty()
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')
    {
        return None;
    }
    let last = trimmed.rsplit("::").next()?;
    if !last
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    if let Some(v) = consts.get(trimmed) {
        return Some(v.clone());
    }
    // Check `<module>::<CONST>` suffix (e.g. `crate::categories::NEEDS_CONSENT` -> `categories::NEEDS_CONSENT`).
    let parts: Vec<&str> = trimmed.split("::").collect();
    if parts.len() >= 2 {
        let mod_key = format!("{}::{}", parts[parts.len() - 2], parts[parts.len() - 1]);
        if let Some(v) = consts.get(&mod_key) {
            return Some(v.clone());
        }
    }
    consts.get(last).cloned()
}

/// Extracts static and dynamic (`const` / `if` / `match`) `i18n::tr*` calls from
/// non-test Rust source code.
fn extract_rust_tr_keys_with_consts(
    src: &str,
    consts: &BTreeMap<String, String>,
) -> Vec<(String, bool)> {
    let prod = strip_cfg_test_items(src);
    let mut out = Vec::new();
    for (pat, is_plural) in [
        ("i18n::tr(", false),
        ("i18n::tr1(", false),
        ("i18n::tr2(", false),
        ("i18n::tr_fmt(", false),
        ("i18n::tr_n(", true),
        ("i18n::tr_n_fmt(", true),
        ("i18n::tr_str(", false),
    ] {
        let mut pos = 0;
        while let Some(rel) = prod[pos..].find(pat) {
            let start = skip_ws(&prod, pos + rel + pat.len());
            if let Some((msgid, end)) = parse_code_string(&prod, start) {
                out.push((msgid, is_plural));
                pos = end;
            } else {
                let first_arg = extract_first_arg(&prod, start);
                if let Some(resolved) = resolve_const_expr(&first_arg, consts) {
                    out.push((resolved, is_plural));
                } else if first_arg.starts_with("if ") || first_arg.starts_with("match ") {
                    for s in extract_branch_string_literals(&first_arg, consts) {
                        out.push((s, is_plural));
                    }
                }
                pos = pos + rel + pat.len();
            }
        }
    }
    out
}

/// Extracts the first comma-separated argument (stopping at top-level `,` or `)`).
fn extract_first_arg(src: &str, start: usize) -> String {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut paren = 0usize;
    let mut brace = 0usize;
    let mut bracket = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                if let Some((_, end)) = parse_code_string(src, i) {
                    i = end;
                    continue;
                }
            }
            b'(' => paren += 1,
            b')' => {
                if paren == 0 && brace == 0 && bracket == 0 {
                    return src[start..i].trim().to_owned();
                }
                paren = paren.saturating_sub(1);
            }
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b',' if paren == 0 && brace == 0 && bracket == 0 => {
                return src[start..i].trim().to_owned();
            }
            _ => {}
        }
        i += 1;
    }
    src[start..].trim().to_owned()
}

/// Unwraps a leading closure (`|...|` or `move |...|`) and outer `{ ... }` block
/// so formatted/string errors inside closures are inspected identically to direct calls.
fn unwrap_closure_body(expr: &str) -> &str {
    let mut s = expr.trim();
    if let Some(rest) = s.strip_prefix("move") {
        if rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '|') {
            s = rest.trim_start();
        }
    }
    if let Some(rest) = s.strip_prefix('|') {
        if let Some(close) = rest.find('|') {
            s = rest[close + 1..].trim();
        }
    }
    if let Some(inner) = s.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
        s = inner.trim();
    }
    s
}

/// Inspects a local variable's `let <var> = ...` / `let (<var>, ...) = ...`
/// assignment in `window` (preceding a sink such as `set_status(var)`, `Err(var)`,
/// or `"note": var`) for untranslated string literals or `format!(...)` calls.
fn check_intermediate_var_binding(
    rel: &str,
    sink: &str,
    var: &str,
    window: &str,
    is_allowed: &dyn Fn(&str) -> bool,
    violations: &mut Vec<String>,
) {
    let bind_a = format!("let {var} =");
    let bind_b = format!("let ({var},");
    let bind_c = format!("let mut {var} =");
    let bind_pos = [
        window.rfind(&bind_a).map(|p| (p, bind_a.len())),
        window.rfind(&bind_b).map(|p| (p, bind_b.len())),
        window.rfind(&bind_c).map(|p| (p, bind_c.len())),
    ]
    .into_iter()
    .flatten()
    .max_by_key(|(p, _)| *p);
    let Some((bp, blen)) = bind_pos else { return };
    // Limit inspection to the statement itself (up to the terminating `;` at depth 0).
    let rhs_start = bp + blen;
    let tail = &window[rhs_start..];
    let bytes = tail.as_bytes();
    let mut i = 0usize;
    let mut paren = 0usize;
    let mut brace = 0usize;
    let mut stmt_end = tail.len();
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                if let Some((_, end)) = parse_code_string(tail, i) {
                    i = end;
                    continue;
                }
            }
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b';' if paren == 0 && brace == 0 => {
                stmt_end = i;
                break;
            }
            _ => {}
        }
        i += 1;
    }
    let rhs = tail[..stmt_end].trim();
    if rhs.is_empty() || is_allowed(rhs) {
        return;
    }
    // Check direct string literal assignment: `let note = "English...";`
    if let Some((lit, _)) = parse_code_string(rhs, 0) {
        let quoted = format!("\"{lit}\"");
        if !lit.is_empty() && !is_allowed(&quoted) {
            violations.push(format!(
                "{rel}: intermediate variable `{var}` passed to {sink} holds untranslated literal {lit:?}"
            ));
        }
        return;
    }
    // Check `format!("...")` inside the assignment whose template has English words.
    let mut fp = 0usize;
    while let Some(fr) = rhs[fp..].find("format!(") {
        let farg = extract_first_arg(rhs, fp + fr + "format!(".len());
        fp += fr + "format!(".len();
        if let Some((fmt, _)) = parse_code_string(&farg, 0) {
            let stripped = fmt.replace("{}", "");
            if stripped.chars().any(|c| c.is_ascii_alphabetic()) {
                violations.push(format!(
                    "{rel}: intermediate variable `{var}` passed to {sink} uses untranslated format!({fmt:?})"
                ));
            }
        }
    }
    // Check `if ... { "..." } else { "..." }` literal branches assigned to `var` without `i18n::tr`.
    if rhs.starts_with("if ") && !rhs.contains("i18n::tr") {
        let empty = BTreeMap::new();
        for branch in extract_branch_string_literals(rhs, &empty) {
            let quoted = format!("\"{branch}\"");
            if !branch.is_empty() && branch.contains(' ') && !is_allowed(&quoted) {
                violations.push(format!(
                    "{rel}: intermediate variable `{var}` passed to {sink} has untranslated branch literal {branch:?}"
                ));
            }
        }
    }
}

fn looks_like_user_sentence(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Skip technical tokens (paths, protocols, single identifiers, JSON pointers).
    if trimmed.starts_with('/') || trimmed.starts_with("http") || trimmed.starts_with('<') {
        return false;
    }
    trimmed.contains(' ') || trimmed.ends_with('.')
}

/// Scans a production Rust source string for untranslated user-visible messages across:
/// 1. Direct & closure-wrapped error/status/collection calls (`Err`, `ok_or`, `set_status`,
///    `map_err`, `ok_or_else`, `lines.push`, `problems.push`, `notices.push`, `skipped.push`,
///    `first_error.get_or_insert_with`), including `if ... { ... } else { ... }` arms;
/// 2. `.unwrap_or("...")` and `.unwrap_or(if ... { "..." })` user-facing fallbacks;
/// 3. JSON result messages (`"message":`, `"note":`, `"error":`, `["note"] = json!(...)`),
///    including intermediate variables (`"note": var`);
/// 4. Error struct `message: format!(...)` fields and intermediate variables (including
///    `status`, `msg`, `message`, `text`, `note`) feeding `set_status(var)` or `Err(var)`.
fn scan_untranslated_user_strings(rel: &str, src: &str, allowlist: &[&str]) -> Vec<String> {
    let mut violations = Vec::new();
    let is_allowed = |expr: &str| {
        let t = expr.trim();
        let bare = t.strip_suffix(".into()").unwrap_or(t).trim();
        allowlist.iter().any(|&a| a == t || a == bare)
    };
    let check_expr = |pat: &str, raw: &str, violations: &mut Vec<String>| {
        let body = unwrap_closure_body(raw);
        if pat == "set_status(" && (body == "\"\".into()" || body == "\"\"") {
            return;
        }
        if is_allowed(raw) || is_allowed(body) {
            return;
        }
        if body.starts_with('"') || body.starts_with("format!(") {
            violations.push(format!(
                "{rel}: {pat}...) untranslated literal/format: {body:?}"
            ));
            return;
        }
        if body.starts_with("if ") {
            let empty = BTreeMap::new();
            for branch in extract_branch_string_literals(body, &empty) {
                let quoted = format!("\"{branch}\"");
                if !branch.is_empty() && !is_allowed(&quoted) {
                    violations.push(format!(
                        "{rel}: {pat}if ...) untranslated branch literal: {branch:?}"
                    ));
                }
            }
            if body.contains("format!(") && !body.contains("i18n::tr") {
                violations.push(format!(
                    "{rel}: {pat}if ...) untranslated format!: {body:?}"
                ));
            }
        }
    };

    // Pattern 1: direct + closure-wrapped errors, status setters, and user-facing collections.
    for pat in [
        "Err(",
        "ok_or(",
        "ok_or_else(",
        "map_err(",
        "set_status(",
        "lines.push(",
        "problems.push(",
        "notices.push(",
        "skipped.push(",
        "first_error.get_or_insert_with(",
    ] {
        let mut pos = 0usize;
        while let Some(rel_pos) = src[pos..].find(pat) {
            let before = pos + rel_pos;
            let prev_is_ident = before > 0
                && (src.as_bytes()[before - 1].is_ascii_alphanumeric()
                    || src.as_bytes()[before - 1] == b'_');
            let arg_start = before + pat.len();
            pos = arg_start;
            if prev_is_ident {
                continue;
            }
            let arg = extract_call_arg(src, arg_start);
            check_expr(pat, &arg, &mut violations);

            // Trace intermediate variable bindings for `set_status(var)` and `Err(var.into())`.
            if matches!(pat, "set_status(" | "Err(") {
                let trimmed = arg.trim();
                let var = trimmed.strip_suffix(".into()").unwrap_or(trimmed).trim();
                let var = var.strip_suffix(".as_str()").unwrap_or(var).trim();
                if !var.is_empty()
                    && var.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && !matches!(var, "e" | "err")
                {
                    let win_start = (arg_start.saturating_sub(1600)..arg_start)
                        .find(|&idx| src.is_char_boundary(idx))
                        .unwrap_or(0);
                    check_intermediate_var_binding(
                        rel,
                        pat,
                        var,
                        &src[win_start..arg_start],
                        &is_allowed,
                        &mut violations,
                    );
                }
            }
        }
    }

    // Pattern 1b: `.unwrap_or("...")` and `.unwrap_or(if ... { "..." } else { "..." })`
    // fallbacks holding user-facing sentences.
    {
        let mut pos = 0usize;
        while let Some(rel_pos) = src[pos..].find(".unwrap_or(") {
            let arg_start = pos + rel_pos + ".unwrap_or(".len();
            pos = arg_start;
            let arg = extract_call_arg(src, arg_start);
            let trimmed = arg.trim();
            if is_allowed(trimmed) {
                continue;
            }
            if let Some((lit, _)) = parse_code_string(trimmed, 0) {
                let quoted = format!("\"{lit}\"");
                if looks_like_user_sentence(&lit) && !is_allowed(&quoted) {
                    violations.push(format!(
                        "{rel}: .unwrap_or(...) untranslated literal: {lit:?}"
                    ));
                }
            } else if trimmed.starts_with("if ") {
                let empty = BTreeMap::new();
                for branch in extract_branch_string_literals(trimmed, &empty) {
                    let quoted = format!("\"{branch}\"");
                    if looks_like_user_sentence(&branch) && !is_allowed(&quoted) {
                        violations.push(format!(
                            "{rel}: .unwrap_or(if ...) untranslated branch: {branch:?}"
                        ));
                    }
                }
            }
        }
    }

    // Pattern 2: JSON result messages (`"message": "..."` / `format!(...)` / `var`,
    // `"note": ...`, `"status": ...`, `"error": ...`, and `["note"|"message"|"status"] = json!(...)`).
    for key in ["\"message\":", "\"note\":", "\"status\":", "\"error\":"] {
        let mut pos = 0usize;
        while let Some(rel_pos) = src[pos..].find(key) {
            let val_start = skip_ws(src, pos + rel_pos + key.len());
            pos = val_start;
            if src[val_start..].starts_with("format!(") {
                let end = (val_start + 80).min(src.len());
                violations.push(format!(
                    "{rel}: JSON {key} must route through i18n::tr*: {:?}",
                    &src[val_start..end]
                ));
            } else if let Some((lit, _)) = parse_code_string(src, val_start) {
                let quoted = format!("\"{lit}\"");
                if lit.contains(' ') && !is_allowed(&quoted) {
                    violations.push(format!(
                        "{rel}: JSON {key} must route through i18n::tr*: {lit:?}"
                    ));
                }
            } else if matches!(key, "\"note\":" | "\"message\":" | "\"status\":") {
                // Inspect `"note": var` / `"message": var` by tracing `let var = ...`.
                let mut end = val_start;
                let bytes = src.as_bytes();
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                let next_ch = bytes.get(skip_ws(src, end)).copied();
                if end > val_start && matches!(next_ch, Some(b',' | b'}')) {
                    let var = &src[val_start..end];
                    let win_start = (val_start.saturating_sub(1600)..val_start)
                        .find(|&idx| src.is_char_boundary(idx))
                        .unwrap_or(0);
                    check_intermediate_var_binding(
                        rel,
                        key,
                        var,
                        &src[win_start..val_start],
                        &is_allowed,
                        &mut violations,
                    );
                }
            }
        }
    }
    for pat in [
        "[\"note\"] = json!(",
        "[\"note\"] = serde_json::json!(",
        "[\"message\"] = json!(",
        "[\"message\"] = serde_json::json!(",
        "[\"status\"] = json!(",
        "[\"status\"] = serde_json::json!(",
    ] {
        let mut pos = 0usize;
        while let Some(rel_pos) = src[pos..].find(pat) {
            let arg_start = pos + rel_pos + pat.len();
            pos = arg_start;
            let arg = extract_call_arg(src, arg_start);
            if (arg.starts_with('"') || arg.starts_with("format!(")) && !is_allowed(&arg) {
                violations.push(format!(
                    "{rel}: {pat}...) must route through i18n::tr*: {arg:?}"
                ));
            }
        }
    }

    // Pattern 3: error struct `message: format!(...)` fields.
    {
        let mut pos = 0usize;
        while let Some(rel_pos) = src[pos..].find("message:") {
            let before = pos + rel_pos;
            let prev_is_ident = before > 0
                && (src.as_bytes()[before - 1].is_ascii_alphanumeric()
                    || src.as_bytes()[before - 1] == b'_');
            let val_start = skip_ws(src, before + "message:".len());
            pos = val_start;
            if prev_is_ident {
                continue;
            }
            if src[val_start..].starts_with("format!(") {
                let end = (val_start + 80).min(src.len());
                violations.push(format!(
                    "{rel}: struct `message: format!(...)` must route through i18n::tr*: {:?}",
                    &src[val_start..end]
                ));
            }
        }
    }

    // Pattern 4: Display `f.write_str("...")` returning user-visible sentences
    // (such as typed error structs whose Display text surfaces in `set_status`).
    {
        let mut pos = 0usize;
        while let Some(rel_pos) = src[pos..].find("f.write_str(") {
            let arg_start = pos + rel_pos + "f.write_str(".len();
            pos = arg_start;
            let arg = extract_call_arg(src, arg_start);
            let trimmed = arg.trim();
            if let Some((lit, _)) = parse_code_string(trimmed, 0) {
                let quoted = format!("\"{lit}\"");
                if looks_like_user_sentence(&lit) && !is_allowed(&quoted) {
                    violations.push(format!(
                        "{rel}: Display f.write_str(...) must route through i18n::tr*: {lit:?}"
                    ));
                }
            }
        }
    }

    violations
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
    let slint_src = [
        "desktop.slint",
        "widgets.slint",
        "compose.slint",
        "meeting_card.slint",
        "leave_question.slint",
        "shortcut_controls.slint",
        "account_switcher.slint",
        "offline_sync.slint",
        "compose_identity.slint",
        "compose_drawers.slint",
        "security_parts.slint",
    ]
    .map(|file| std::fs::read_to_string(root.join("src/ui").join(file)).unwrap())
    .join("\n");
    let slint_keys = extract_slint_tr_keys(&slint_src);
    assert!(
        slint_keys.len() >= 100,
        "expected >=100 @tr() calls in desktop.slint, found {}",
        slint_keys.len()
    );
    // 1a-bis. Every InfoBar user-facing string property in desktop.slint must use @tr(...)
    // rather than a bare non-empty string literal.
    {
        let mut slint_literal_violations = Vec::new();
        for prop in [
            "message:",
            "action1-text:",
            "action1-hint:",
            "action2-text:",
            "action2-hint:",
        ] {
            let mut pos = 0usize;
            while let Some(rel_pos) = slint_src[pos..].find(prop) {
                let before = pos + rel_pos;
                let prev_is_ident = before > 0
                    && (slint_src.as_bytes()[before - 1].is_ascii_alphanumeric()
                        || matches!(slint_src.as_bytes()[before - 1], b'_' | b'-'));
                let val_start = skip_ws(&slint_src, before + prop.len());
                pos = val_start;
                if prev_is_ident {
                    continue;
                }
                if let Some((lit, _)) = parse_code_string(&slint_src, val_start) {
                    if !lit.is_empty() {
                        slint_literal_violations.push(format!(
                            "src/ui/desktop.slint: InfoBar `{prop}` bare literal must use @tr(...): {lit:?}"
                        ));
                    }
                }
            }
        }
        assert!(
            slint_literal_violations.is_empty(),
            "Untranslated InfoBar literals in desktop.slint:\n{}",
            slint_literal_violations.join("\n")
        );
    }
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
                        bad_placeholders
                            .push(format!("plural[{form}] {:?}: unexpected {ph}", k.msgid));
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
                missing.push(format!(
                    "slint empty msgstr for {:?} => {:?}",
                    k.ctx, k.msgid
                ));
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

    // 1b. Verify every Rust i18n::tr* call (static + dynamic const/branch paths)
    // across src/ is present and translated.
    let mut rs_files = Vec::new();
    collect_rs_files(&root.join("src"), &mut rs_files);
    let string_consts = collect_string_consts(&rs_files);
    let mut rust_keys = BTreeSet::new();
    let mut main_keys_count = 0usize;
    let mut workspace_keys_count = 0usize;
    let mut jobs_keys_count = 0usize;
    for file in &rs_files {
        let name = file.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name == "i18n_tests.rs"
            || name == "tests.rs"
            || name == "search_tests.rs"
            || name == "avatar_tests.rs"
        {
            continue;
        }
        let src = std::fs::read_to_string(file).unwrap();
        let file_keys = extract_rust_tr_keys_with_consts(&src, &string_consts);
        if name == "main.rs" {
            main_keys_count = file_keys.len();
        } else if name == "workspace.rs" {
            workspace_keys_count = file_keys.len();
        } else if name == "jobs.rs" {
            jobs_keys_count = file_keys.len();
        }
        for (msgid, is_plural) in file_keys {
            rust_keys.insert((msgid, is_plural));
        }
    }
    assert!(
        main_keys_count >= 40,
        "expected >=40 Rust i18n::tr* keys in main.rs (must not stop at early #[cfg(test)] mod), found {main_keys_count}"
    );
    assert!(
        workspace_keys_count >= 100,
        "expected >=100 Rust i18n::tr* keys in workspace.rs, found {workspace_keys_count}"
    );
    assert!(
        jobs_keys_count >= 50,
        "expected >=50 Rust i18n::tr* keys in jobs.rs (must not stop at early #[cfg(test)] item), found {jobs_keys_count}"
    );
    assert!(
        rust_keys.len() >= 200,
        "expected >=200 Rust i18n::tr* keys total, found {}",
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

    // 1b-bis. Guard sign-in status (strict allowlist) and OAuth error/page call sites
    // against bypassing `i18n::tr*`, handling multiline calls and early `#[cfg(test)]` items.
    for (rel, min_sites) in [("src/main.rs", 2usize), ("src/workspace.rs", 4usize)] {
        let src = strip_cfg_test_items(&std::fs::read_to_string(root.join(rel)).unwrap());
        let mut pos = 0usize;
        let mut found = 0usize;
        while let Some(rel_pos) = src[pos..].find("set_sign_in_status(") {
            let arg_start = pos + rel_pos + "set_sign_in_status(".len();
            let arg = extract_call_arg(&src, arg_start);
            found += 1;
            let allowed = arg == "\"\".into()"
                || arg.starts_with("i18n::tr")
                || arg.starts_with("crate::i18n::tr");
            assert!(
                allowed,
                "{rel}: set_sign_in_status must use i18n::tr*, crate::i18n::tr*, or \"\".into(), got: {arg:?}"
            );
            pos = arg_start;
        }
        assert!(
            found >= min_sites,
            "{rel}: expected >= {min_sites} set_sign_in_status sites, found {found}"
        );
    }
    {
        let oauth_src = strip_cfg_test_items(
            &std::fs::read_to_string(root.join("src/provider/oauth.rs")).unwrap(),
        );
        let mut pos = 0usize;
        while let Some(rel_pos) = oauth_src[pos..].find("Err(") {
            let arg_start = pos + rel_pos + "Err(".len();
            let arg = extract_call_arg(&oauth_src, arg_start);
            assert!(
                !arg.starts_with('"') && !arg.starts_with("format!("),
                "src/provider/oauth.rs: Err(...) must route user-facing text through i18n::tr*: {arg:?}"
            );
            pos = arg_start;
        }
    }
    // 1b-ter. Guard user-visible Err("..."), ok_or("..."), map_err(|...| format!(...)),
    // ok_or_else, set_status, JSON result messages, and intermediate status variables
    // across UI and core app modules (including src/store.rs and src/store/ribbon.rs).
    let cli_startup_allowlist = [
        "\"Missing profile directory\"",
        "\"Missing Windows profile\"",
        "\"Missing language code after --lang\"",
        "\"Usage: bareed-desktop [--data-dir DIRECTORY] [--lang en|ar|system]\"",
        "\"Cannot initialize display\"",
        "\"Profile directory is required\"",
    ];
    let internal_err_allowlist = ["\"Expected an absolute file path.\""];
    let store_internal_err_allowlist = [
        "\"Cannot open search key\"",
        "\"Invalid credentials\"",
        "\"Unexpected credential field\"",
        "\"Provider did not identify this account\"",
        "\"Account missing\"",
        "\"Invalid folders\"",
        "\"No such message\"",
        "\"simulated lock conflict\"",
        "\"Invalid queue sequence\"",
        "\"Queue sequence overflow\"",
        "\"Invalid queue count\"",
        "\"Bad list entry\"",
        "\"Unsupported sync interval\"",
        "\"Message disappeared\"",
        "\"Folder receipt required\"",
        "\"Malformed message\"",
        "\"Incorrect queue receipt\"",
        "\"Invalid purge receipt\"",
        "\"Invalid message\"",
        "\"Malformed provider message\"",
        "\"Missing Bridge label keys\"",
        "\"Missing Bridge digest\"",
        "\"Missing retry time\"",
        "\"Unsupported folder data version\"",
        "\"Folder list changed\"",
        "\"Folder missing\"",
        "\"No adjacent folder\"",
        "\"Unknown layout action\"",
        "\"Missing account\"",
        "\"Missing folders\"",
        "\"Folder job missing\"",
        "\"Invalid folder job\"",
        "\"Folder manifest too large\"",
        "\"Cancelled\"",
        "\"Folder check exceeded its limit\"",
        "\"Invalid list key\"",
        "\"Missing listed message\"",
        "\"Message exceeds folder operation limit\"",
        "\"Folder changed\"",
        "\"Folder checkpoint changed repeatedly\"",
        "\"Confirm Keep server version first\"",
        "\"Missing chunk\"",
        "\"Missing folder targets\"",
        "\"Invalid folder targets\"",
        "\"Duplicate folder target\"",
        "\"Invalid folder checkpoint\"",
        "\"Missing folder intent\"",
        "\"Missing queue sequence\"",
        "\"Invalid sequence\"",
        "\"Invalid sealed folder count\"",
        "\"Missing slot\"",
        "\"Missing job\"",
        "\"Missing target\"",
        "\"Invalid folder receipt\"",
        "\"Unknown folder operation\"",
        "\"Invalid folder intent\"",
        "\"Mixed folder checkpoint\"",
        "\"Missing sequence\"",
        "\"Pending action changed\"",
        "\"Missing pending message\"",
        "\"Pending identity changed\"",
        "\"Missing dirty count\"",
        "\"Invalid dirty count\"",
        "\"Missing pending index\"",
        "\"Missing pending edit\"",
        "\"Invalid pending edit\"",
        "\"Incomplete pending index\"",
        "\"Missing deletion evidence\"",
        "\"Missing remote evidence\"",
        "\"Ambiguous remote identity\"",
        "\"Dirty count changed\"",
        "\"Missing discard confirmation\"",
        "\"Invalid job count\"",
        "\"Missing archive destination\"",
        "\"Remote mapping changed\"",
        "\"Folder job changed\"",
    ];
    let workspace_key_allowlist = [
        // Canonical option key passed to `choose_value`, which translates it for display.
        "\"Mark read\"",
    ];
    let mut scan_violations = Vec::new();
    for rel in [
        "src/workspace.rs",
        "src/jobs.rs",
        "src/main.rs",
        "src/mail_files.rs",
        "src/store.rs",
        "src/store/ribbon.rs",
        "src/timed.rs",
        "src/autoreply.rs",
        "src/update.rs",
        "src/categories.rs",
        "src/attachments.rs",
        "src/pictures.rs",
        "src/provider/proton/mail.rs",
    ] {
        let src = strip_cfg_test_items(&std::fs::read_to_string(root.join(rel)).unwrap());
        let allow: &[&str] = match rel {
            "src/workspace.rs" => &workspace_key_allowlist,
            "src/main.rs" => &cli_startup_allowlist,
            "src/attachments.rs" => &internal_err_allowlist,
            "src/store.rs" => &store_internal_err_allowlist,
            _ => &[],
        };
        scan_violations.extend(scan_untranslated_user_strings(rel, &src, allow));
    }
    assert!(
        scan_violations.is_empty(),
        "Untranslated user-visible strings found:\n{}",
        scan_violations.join("\n")
    );
    // 1b-quater. Repo-wide scan across all of `src/` for untranslated `is_empty() { "..." }`
    // UI fallbacks (such as "(No title)") and user-facing `format!` notices/errors.
    for file in &rs_files {
        let name = file.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name == "i18n_tests.rs"
            || name == "tests.rs"
            || name == "search_tests.rs"
            || name == "avatar_tests.rs"
            || name == "fixtures.rs"
        {
            continue;
        }
        let rel = file
            .strip_prefix(root)
            .unwrap_or(file)
            .display()
            .to_string();
        let src = strip_cfg_test_items(&std::fs::read_to_string(file).unwrap());
        for pat in [
            "notices.push(format!(",
            "skipped.push(format!(",
            "first_error.get_or_insert_with(|| format!(",
            "first_error.get_or_insert_with(|| \"",
        ] {
            assert!(
                !src.contains(pat),
                "{rel}: user-visible message `{pat}...` must route through i18n::tr*"
            );
        }
        let mut pos = 0usize;
        while let Some(rel_pos) = src[pos..].find("is_empty()") {
            let after_empty = skip_ws(&src, pos + rel_pos + "is_empty()".len());
            pos = after_empty;
            if src.as_bytes().get(after_empty) == Some(&b'{') {
                let inside = skip_ws(&src, after_empty + 1);
                if let Some((lit, _)) = parse_code_string(&src, inside) {
                    let looks_like_ui_fallback = !lit.starts_with('<')
                        && (lit.starts_with('(')
                            || (lit.contains(' ')
                                && lit != "Junk Email"
                                && lit != "Signature could not be verified"));
                    assert!(
                        !looks_like_ui_fallback,
                        "{rel}: `is_empty() {{ {lit:?} }}` fallback must route through i18n::tr"
                    );
                }
            }
        }
    }

    // 1c. Verify every Outlook category preset, built-in folder (by role or reserved id),
    // roleless custom folder preservation, and search choice translates.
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
        for (id, name, role) in [
            ("INBOX", "Inbox", "inbox"),
            ("@star", "Starred", "starred"),
            ("sent-1", "Sent Items", "sent"),
            ("@draft", "Drafts", "draft"),
            ("srv-drafts", "Server drafts", "drafts"),
            ("@scheduled", "Scheduled", "draft"),
            ("@snoozed", "Snoozed", ""),
            ("arch-1", "Archive", "archive"),
            ("trash-1", "Deleted Items", "trash"),
            ("junk-1", "Junk Email", "junk"),
        ] {
            let ar = i18n::format_folder_name(id, name, role);
            assert_ne!(
                ar, name,
                "system folder ({id:?}, {name:?}, {role:?}) missing Arabic translation"
            );
        }
        // Roleless custom user folders named like system folders MUST stay verbatim.
        for custom in [
            "Archive",
            "Sent",
            "Scheduled",
            "Inbox",
            "Snoozed",
            "Trash",
            "Drafts",
        ] {
            assert_eq!(
                i18n::format_folder_name("custom-folder-id", custom, ""),
                custom,
                "roleless user folder {custom:?} must never be translated"
            );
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
            assert_ne!(
                ar, choice,
                "search choice {choice:?} missing Arabic translation"
            );
        }
        assert_ne!(
            timed::schedule_label(&json!({"recovering": true})),
            "Checking delivery..."
        );
    }

    assert!(
        missing.is_empty(),
        "Missing Arabic translations:\n{}",
        missing.join("\n")
    );
    assert!(
        bad_placeholders.is_empty(),
        "Placeholder mismatches:\n{}",
        bad_placeholders.join("\n")
    );
}

#[test]
fn no_untranslated_user_visible_literals_in_slint() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let slint_src = [
        "desktop.slint",
        "widgets.slint",
        "compose.slint",
        "account_switcher.slint",
        "offline_sync.slint",
        "compose_identity.slint",
        "compose_drawers.slint",
        "security_parts.slint",
    ]
    .map(|file| std::fs::read_to_string(root.join("src/ui").join(file)).unwrap())
    .join("\n");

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
        "A",
        "ab",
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
fn auto_reply_bar_stays_inside_its_fixed_row() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    for (lang, note) in [
        (i18n::Lang::En, "Automatic replies are on for me@sender-example.test until Thursday, 31 December 2026 at 11:59 PM, for everyone inside and outside the organization"),
        (i18n::Lang::Ar, "الردود التلقائية مفعّلة للحساب me@sender-example.test حتى يوم الخميس 31 ديسمبر 2026 الساعة 11:59 مساءً، لجميع المرسِلين داخل المؤسسة وخارجها"),
    ] {
        let _guard = i18n::test_support::ScopedLang::new(lang);
        i18n::register_bundled_fonts();
        let ui = Desktop::new().unwrap();
        i18n::apply_ui_lang(&ui);
        ui.set_mode("Mail".into());
        ui.set_has_account(true);
        ui.set_auto_reply_note(note.into());
        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(870., 600.));
        let tallest = ElementHandle::find_by_accessible_label(&ui, note)
            .map(|bar| bar.size().height)
            .fold(0f32, f32::max);
        assert!(tallest > 0., "{lang:?}: the automatic-replies bar is not shown");
        assert!(
            tallest <= 30.5,
            "{lang:?}: the automatic-replies bar is {tallest}px tall inside its 32px row"
        );
    }
}

#[test]
fn headless_rtl_mirrors_shell_titlebar_and_calendar_and_preserves_english_settings() {
    use i_slint_backend_testing::ElementHandle;

    let _guard = i18n::test_support::ScopedLang::new(i18n::Lang::En);
    i_slint_backend_testing::init_no_event_loop();
    i18n::register_bundled_fonts();

    let ui = Desktop::new().unwrap();
    ui.set_profile_loaded(true);
    ui.set_show_folders(true);
    ui.global::<crate::Toolbar>()
        .set_mac(cfg!(target_os = "macos"));
    i18n::apply_ui_lang(&ui);
    ui.set_mode("Mail".into());
    ui.set_theme_mode("Light".into());
    ui.set_has_account(true);
    ui.set_search("report".into());
    ui.set_tools(workspace::model(vec![slint::SharedString::from("Reply")]));
    ui.set_folders(workspace::model(vec![Nav {
        id: "INBOX".into(),
        name: "Inbox".into(),
        icon_index: 0,
        unread: 0,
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
    ui.set_body_blocks(workspace::model(pictures::mail::rows(vec![
        pictures::Block::plain_with_rtl("Hello team".into(), false),
        pictures::Block::plain_with_rtl("مرحبا بالفريق".into(), true),
    ])));

    ui.show().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1280., 820.));

    let find_one = |label: &str| -> ElementHandle {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap_or_else(|| {
                let seen: Vec<String> = ElementHandle::find_by_element_id(&ui, "Action::root")
                    .filter_map(|e| {
                        e.accessible_label()
                            .map(|s| format!("{s}@{:?}", e.absolute_position()))
                    })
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
    ui.set_account_names(workspace::model(vec![slint::SharedString::from(
        "fixture@example.test",
    )]));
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
        id: "INBOX".into(),
        name: i18n::tr("Inbox").into(),
        icon_index: 0,
        unread: 0,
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
    ui.set_account_names(workspace::model(vec![slint::SharedString::from(
        "very.long.arabic.account.email.address@bareed.example",
    )]));
    let acct_btn = find_one("التبديل إلى very.long.arabic.account.email.address@bareed.example");
    assert!(
        acct_btn.size().width <= 204.0,
        "Account switcher button must fit inside 216px folder pane, got width={}",
        acct_btn.size().width
    );

    // The action stays on the trailing side of the switcher in RTL.
    let name = "\u{2068}فريق Work 42\u{2069} (\u{2066}team42@example.test\u{2069})";
    ui.set_account_names(workspace::model(vec![slint::SharedString::from(name)]));
    let more = find_one(&i18n::tr1("Account actions for {}", &name));
    let switch = find_one(&i18n::tr1("Switch to {}", &name));
    assert!(more.absolute_position().x + more.size().width <= switch.absolute_position().x + 1.);
    ui.set_mode("Settings".into());
    ui.set_manage_mailboxes(true);
    let rename = find_one(&i18n::tr1("Rename {}", &name));
    let sender = find_one(&i18n::tr1("Use {} as default sender", &name));
    assert!(rename.absolute_position().x > sender.absolute_position().x);
    for control in [rename, sender] {
        let x = control.absolute_position().x;
        assert!(x >= 0. && x + control.size().width <= ui.window().size().width as f32);
        assert!(control.size().height >= 24.);
    }
    ui.set_manage_mailboxes(false);

    // Settings Privacy, Language, and Hijri sections render cleanly in Arabic.
    ui.set_mode("Settings".into());
    ui.set_language_mode("ar".into());
    ui.set_hijri_dates(true);
    // Slint only exposes visible controls. Scroll in steps smaller than the
    // viewport and finish each wheel animation before querying the next frame.
    let scroll_to = |label: &str| {
        use slint::{platform::WindowEvent, LogicalPosition};
        let position = LogicalPosition::new(720., 450.);
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        for _ in 0..20 {
            if let Some(element) = ElementHandle::find_by_accessible_label(&ui, label).next() {
                return element;
            }
            ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position,
                delta_x: 0.,
                delta_y: -240.,
            });
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
        }
        find_one(label)
    };
    let _privacy_toggle = scroll_to("السؤال قبل تنزيل الصور");
    let _hijri_label = scroll_to(i18n::tr("Hijri dates (Umm al-Qura)"));
    let _ar_choice = find_one("العربية");
    let _en_choice = find_one("English");
    let _hijri_on = find_one("تشغيل");
    let _hijri_off = find_one("إيقاف");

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
    assert_eq!(
        ltr_in_en,
        "\u{2068}Alice Smith\u{2069} <\u{2066}alice@example.com\u{2069}>"
    );
    let ar_in_en = bidi::format_person("أحمد المنصور", "ahmed@example.com", false);
    assert_eq!(
        ar_in_en,
        "\u{2068}أحمد المنصور\u{2069} <\u{2066}ahmed@example.com\u{2069}>"
    );
    let en_in_ar = bidi::format_person("Alice Smith", "alice@example.com", true);
    assert_eq!(
        en_in_ar,
        "\u{2068}Alice Smith\u{2069} <\u{2066}alice@example.com\u{2069}>"
    );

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
            assert_eq!(
                formatted.matches('\u{2069}').count(),
                2,
                "must have exactly 2 PDIs: {formatted:?}"
            );
            assert!(
                formatted.ends_with("<\u{2066}victim@example.com\u{2069}>"),
                "{formatted:?}"
            );
        }
    }

    // Multi-script paragraph splitting: Arabic, English, Hebrew, Persian, Urdu, CJK, emoji
    assert_eq!(bidi::first_strong_dir("مرحباً بالفريق،"), bidi::TextDir::Rtl);
    assert_eq!(bidi::first_strong_dir("שלום לכולם"), bidi::TextDir::Rtl);
    assert_eq!(
        bidi::first_strong_dir("گزارش فارسی آماده است"),
        bidi::TextDir::Rtl
    );
    assert_eq!(
        bidi::first_strong_dir("یہ اردو پیغام ہے"),
        bidi::TextDir::Rtl
    );
    assert_eq!(
        bidi::first_strong_dir("Please review Q4"),
        bidi::TextDir::Ltr
    );
    assert_eq!(
        bidi::first_strong_dir("日本語のテスト 🚀"),
        bidi::TextDir::Ltr
    );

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

    let inherited =
        pictures::bidi_blocks(r#"<div dir="rtl"><p>Hello</p><p dir="ltr">World</p></div>"#)
            .unwrap();
    assert_eq!(inherited.len(), 2);
    assert!(
        inherited[0].is_rtl(),
        "first <p> inherits dir=rtl from ancestor <div>"
    );
    assert!(
        !inherited[1].is_rtl(),
        "second <p dir=ltr> overrides ancestor dir=rtl"
    );

    let single_rtl_en = pictures::bidi_blocks(r#"<p dir="rtl">Hello</p>"#).unwrap();
    assert_eq!(single_rtl_en.len(), 1);
    assert!(
        single_rtl_en[0].is_rtl(),
        "explicit dir=rtl overrides Latin text detection"
    );

    let single_ltr_ar = pictures::bidi_blocks(r#"<p dir="ltr">مرحبا</p>"#).unwrap();
    assert_eq!(single_ltr_ar.len(), 1);
    assert!(
        !single_ltr_ar[0].is_rtl(),
        "explicit dir=ltr overrides Arabic text detection"
    );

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
    assert!(
        ar_html.contains(r#"<div dir="auto">مرحبا بالفريق</div>"#),
        "{ar_html}"
    );
    assert!(
        ar_html.contains(r#"<div dir="auto">See you tomorrow</div>"#),
        "{ar_html}"
    );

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
    assert_eq!(
        search::normalize("أَحْمَدُ إِبْرَاهِيم آمن ٱلله"),
        "احمد ابراهيم امن الله"
    );
    assert_eq!(search::normalize("مـــدرســـة عَلىٰ"), "مدرسه علي");
    assert_eq!(
        search::normalize("کتاب فارسی مؤتمر بئر"),
        "كتاب فارسي موتمر بير"
    );
    assert_eq!(
        search::normalize("فاتورة ٢٠٢٦-٠٣-١٥ و ۱۴۰۵"),
        "فاتوره 2026-03-15 و 1405"
    );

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
        s.search_mail(
            "a",
            &store::Scope::All,
            &search::parse(q).unwrap(),
            0,
            &|| false,
        )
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
        s.search_mail(
            "a",
            &store::Scope::All,
            &search::parse(q).unwrap(),
            0,
            &|| false,
        )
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
    assert!(
        s.count_search_postings("search").unwrap() > 0,
        "v1 postings must exist before migration"
    );
    assert_eq!(
        s.count_search_postings("search2").unwrap(),
        0,
        "v2 postings must be empty before migration"
    );

    // Delete m2 BEFORE backfill: erase_mail -> unlist_inner must clean up its legacy v1 postings too.
    let v1_before = s.count_search_postings("search").unwrap();
    s.erase_mail_for_test("a", "m2").unwrap();
    assert!(
        s.count_search_postings("search").unwrap() < v1_before,
        "deleting a pre-migration message must remove its v1 postings"
    );

    // Run v2 backfill: must migrate m1 ("Report أحمد") AND sweep all remaining v1 postings.
    assert!(s.index_search(&|| false).unwrap());
    assert_eq!(
        s.count_search_postings("search").unwrap(),
        0,
        "all v1 postings must be removed after v2 migration"
    );
    assert!(
        s.count_search_postings("search2").unwrap() > 0,
        "v2 postings must be populated"
    );
    assert_eq!(
        run("احمد"),
        vec!["m1"],
        "normalized Arabic query must find 'Report أحمد' after v2 upgrade"
    );
    assert_eq!(run("report"), vec!["m1"]);
    assert!(
        !s.index_search(&|| false).unwrap(),
        "second run is a no-op once v2 marker is set"
    );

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
    let cal_ctx = crate::shortcuts::Context {
        mode: "Calendar",
        ..Default::default()
    };

    // English LTR: Left = Previous day, Right = Next day; Mon–Sun week, Mon–Fri work week.
    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        assert_eq!(
            crate::shortcuts::command(
                crate::shortcuts::Press {
                    text: &left,
                    ctrl: false,
                    shift: false,
                    alt: false
                },
                &cal_ctx
            ),
            Some("Previous day")
        );
        assert_eq!(
            crate::shortcuts::command(
                crate::shortcuts::Press {
                    text: &right,
                    ctrl: false,
                    shift: false,
                    alt: false
                },
                &cal_ctx
            ),
            Some("Next day")
        );
        assert_eq!(
            crate::calendar::week_start(d(2026, 12, 15)),
            d(2026, 12, 14)
        ); // Mon
        assert_eq!(
            crate::calendar::CalendarView::WorkWeek.visible_range(d(2026, 12, 15), 30),
            (d(2026, 12, 14), d(2026, 12, 19)) // Mon..Fri
        );
        assert_eq!(
            crate::calendar::snap_work_week(d(2026, 12, 19)),
            d(2026, 12, 18)
        ); // Sat -> Fri
        assert_eq!(
            crate::calendar::snap_work_week(d(2026, 12, 20)),
            d(2026, 12, 18)
        ); // Sun -> Fri
    }

    // Arabic RTL: Left = Next day, Right = Previous day; Sun–Sat week, Sun–Thu work week.
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        assert_eq!(
            crate::shortcuts::command(
                crate::shortcuts::Press {
                    text: &left,
                    ctrl: false,
                    shift: false,
                    alt: false
                },
                &cal_ctx
            ),
            Some("Next day")
        );
        assert_eq!(
            crate::shortcuts::command(
                crate::shortcuts::Press {
                    text: &right,
                    ctrl: false,
                    shift: false,
                    alt: false
                },
                &cal_ctx
            ),
            Some("Previous day")
        );
        let help = crate::shortcuts::help(false);
        assert!(
            help.iter()
                .any(|(k, a)| k.starts_with("→ ←") && a.contains("اليوم السابق")),
            "RTL shortcut help should document swapped calendar arrows: {help:?}"
        );
        assert_eq!(
            crate::calendar::week_start(d(2026, 12, 15)),
            d(2026, 12, 13)
        ); // Sun
        assert_eq!(crate::print::week_start(d(2026, 12, 15)), d(2026, 12, 13)); // Sun
        assert_eq!(
            crate::calendar::CalendarView::Week.visible_range(d(2026, 12, 15), 30),
            (d(2026, 12, 13), d(2026, 12, 20)) // Sun..Sat
        );
        assert_eq!(
            crate::calendar::CalendarView::WorkWeek.visible_range(d(2026, 12, 15), 30),
            (d(2026, 12, 13), d(2026, 12, 18)) // Sun..Thu
        );
        assert_eq!(
            crate::calendar::snap_work_week(d(2026, 12, 18)),
            d(2026, 12, 17)
        ); // Fri -> Thu
        assert_eq!(
            crate::calendar::snap_work_week(d(2026, 12, 19)),
            d(2026, 12, 17)
        ); // Sat -> Thu
        assert_eq!(
            crate::calendar::CalendarView::WorkWeek.step_day(d(2026, 12, 17), 1),
            d(2026, 12, 20)
        ); // Thu + 1 -> Sun
        assert_eq!(
            crate::calendar::CalendarView::WorkWeek.step_day(d(2026, 12, 13), -1),
            d(2026, 12, 10)
        ); // Sun - 1 -> Thu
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
    assert_eq!(
        i18n::resolve_lang_with_pref(Some("en"), "ar"),
        i18n::Lang::En,
        "--lang overrides saved preference"
    );
    assert_eq!(
        i18n::resolve_lang_with_pref(Some("ar"), "en"),
        i18n::Lang::Ar,
        "--lang overrides saved preference"
    );
}

#[test]
fn identity_display_builders_strip_and_isolate_everywhere() {
    use chrono::Utc;
    use slint::Model;

    let evil_name = "Alice\u{202E}evil\u{2069}\u{202B}override\u{202C}";
    let evil_addr = "spoof\u{202E}@example.test";
    let assert_clean_isolated = |s: &str, ctx: &str| {
        assert!(!s.contains('\u{202E}'), "{ctx}: RLO leaked into {s:?}");
        assert!(!s.contains('\u{202B}'), "{ctx}: RLE leaked into {s:?}");
        assert!(!s.contains('\u{202C}'), "{ctx}: PDF leaked into {s:?}");
        assert!(
            s.contains('\u{2068}') || s.contains('\u{2066}'),
            "{ctx}: missing isolate wrapper in {s:?}"
        );
        assert!(
            s.contains('\u{2069}'),
            "{ctx}: missing closing PDI in {s:?}"
        );
    };

    for lang in [i18n::Lang::En, i18n::Lang::Ar] {
        let _guard = i18n::test_support::ScopedLang::new(lang);

        // 1. Conversation sender list, single identity, address, recipient list
        let senders = bidi::safe_sender_list(&format!("{evil_name}; Bob\u{202E}"));
        assert_clean_isolated(&senders, "safe_sender_list");
        let recips = bidi::safe_recipient_list(&format!(
            "{evil_name} <{evil_addr}>, Carol <carol@example.test>"
        ));
        assert_clean_isolated(&recips, "safe_recipient_list");

        // 2. Reminders & notification text (in-app banner + OS notifications)
        let due = crate::reminders::Due {
            key: "k1".into(),
            event_id: "e1".into(),
            link: String::new(),
            account: "a".into(),
            at: Utc::now(),
            start: Utc::now(),
            end: Utc::now() + chrono::Duration::minutes(30),
            subject: evil_name.into(),
            location: format!("Room\u{202E} 5\u{2069}"),
            all_day: false,
        };
        let (rem_title, rem_body) = crate::reminders::text(&Utc, &due, Utc::now());
        assert_clean_isolated(&rem_title, "reminders::text title");
        assert_clean_isolated(&rem_body, "reminders::text body");

        // 3. Calendar details & editable attendee line
        let ev = json!({
            "calendarName": format!("Work\u{202E}Cal"),
            "organizer": {"emailAddress": {"name": evil_name, "address": evil_addr}},
            "isOrganizer": false,
            "responseStatus": {"response": "accepted"},
            "attendees": [{"emailAddress": {"name": evil_name, "address": evil_addr}, "status": {"response": "accepted"}}]
        });
        let cal_details = crate::calendar::details(&ev);
        assert_clean_isolated(&cal_details, "calendar::details");
        let attendee_line = crate::calendar::attendee_group(&ev, false);
        assert!(
            !attendee_line.contains('\u{202E}') && !attendee_line.contains('\u{2069}'),
            "{attendee_line:?}"
        );

        // 4. Print HTML for both Mail and Drafts (From/To/Cc/Bcc/Subject) + Calendar event location/calendarName
        let mail_msg = json!({
            "subject": format!("Subject\u{202E}test"),
            "from": {"emailAddress": {"name": evil_name, "address": evil_addr}},
            "toRecipients": [{"emailAddress": {"name": evil_name, "address": evil_addr}}],
            "ccRecipients": [{"emailAddress": {"name": "Bob\u{202E}", "address": "bob@example.test"}}],
            "receivedDateTime": "2026-12-10T09:30:00Z",
            "body": {"content": "Hello"}
        });
        let mail_html = print::render_message(&mail_msg, false);
        assert!(
            !mail_html.contains('\u{202E}') && !mail_html.contains('\u{202B}'),
            "{mail_html}"
        );
        assert!(
            mail_html.contains('\u{2068}') && mail_html.contains('\u{2066}'),
            "{mail_html}"
        );

        let draft_msg = json!({
            "subject": format!("Draft\u{202E}"),
            "from": format!("{evil_name} <{evil_addr}>"),
            "to": format!("{evil_name} <{evil_addr}>"),
            "cc": format!("Bob\u{202E} <bob@example.test>"),
            "bcc": format!("Bcc\u{202E} <bcc@example.test>"),
            "body": "Body"
        });
        let draft_html = print::render_message(&draft_msg, true);
        assert!(
            !draft_html.contains('\u{202E}') && !draft_html.contains('\u{202B}'),
            "{draft_html}"
        );
        assert!(
            draft_html.contains('\u{2068}') && draft_html.contains('\u{2066}'),
            "{draft_html}"
        );

        // Autoreply banner strips RLO/PDI and isolates email in both UI languages
        let ar_banner =
            crate::autoreply::banner(evil_addr, &json!({"status":"alwaysEnabled"}), Utc::now());
        assert_clean_isolated(&ar_banner, "autoreply::banner");

        // Print calendar strips bidi controls from event subject, location, and calendarName
        let cal_ev = crate::calendar::Event {
            id: "ev1".into(),
            subject: format!("Meeting\u{202E}"),
            location: format!("Room\u{202E} 4\u{2069}"),
            start: chrono::NaiveDate::from_ymd_opt(2026, 12, 16)
                .unwrap()
                .and_hms_opt(10, 0, 0)
                .unwrap(),
            end: chrono::NaiveDate::from_ymd_opt(2026, 12, 16)
                .unwrap()
                .and_hms_opt(11, 0, 0)
                .unwrap(),
            calendar: "cal1".into(),
            categories: vec![],
            raw: json!({
                "calendarName": format!("Work\u{202E}Cal"),
                "organizer": {"emailAddress": {"name": evil_name, "address": evil_addr}}
            }),
        };
        let cal_html = print::render_calendar(
            chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap(),
            false,
            evil_addr,
            &[cal_ev],
        );
        assert!(
            !cal_html.contains('\u{202E}') && !cal_html.contains('\u{202B}'),
            "{cal_html}"
        );
    }

    // 5. Headless Workspace list rows, reading header, conversation headers, and contacts
    i_slint_backend_testing::init_no_event_loop();
    let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
    let tmp = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    let ui = Desktop::new().unwrap();
    let reader = crate::reader::Reader::new(store.clone(), ui.as_weak());
    let accounts = vec![store::Account {
        id: "a".into(),
        email: "me@example.test".into(),
        provider: "fixture".into(),
        folders: vec![("Inbox".into(), "Inbox".into(), "inbox".into(), false)],
        ..Default::default()
    }];
    let mut w = workspace::Workspace::new(reader, accounts.clone()).unwrap();
    // Mail list row + reading header + conversation thread card
    w.section = "Mail".into();
    w.present(
        vec![store::Entry {
            id: "m1".into(),
            title: format!("Subj\u{202E}"),
            subtitle: format!("{evil_name}; Bob\u{202E}"),
            meta: "Today".into(),
            preview: format!("Preview\u{202E}"),
            conversation: "c1".into(),
            ..Default::default()
        }],
        accounts.clone(),
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    let row0 = ui.get_rows().row_data(0).unwrap();
    assert!(!row0.title.contains('\u{202E}'));
    assert_clean_isolated(row0.subtitle.as_str(), "Mail list row subtitle");

    let detail = json!({
        "id": "m1",
        "subject": format!("Subj\u{202E}"),
        "from": {"emailAddress": {"name": evil_name, "address": evil_addr}},
        "receivedDateTime": "2026-12-10T09:30:00Z",
        "body": {"content": "Hello"},
        "thread": [
            {"id": "m0", "sender": evil_name, "date": "2026-12-09T09:00:00Z", "folder": "Inbox", "text": "Hi", "read": true},
            {"id": "m1", "sender": evil_name, "date": "2026-12-10T09:30:00Z", "folder": "Inbox", "text": "Hello", "read": false}
        ]
    });
    w.show_detail(0, detail, &ui).unwrap();
    assert_clean_isolated(ui.get_sender().as_str(), "Reading pane sender (EN)");
    assert_clean_isolated(ui.get_info().as_str(), "Reading pane info address (EN)");
    let card0 = ui.get_thread_before().row_data(0).unwrap();
    assert_clean_isolated(card0.sender.as_str(), "Conversation thread card sender");

    // Contacts (People) list row + reading pane
    w.section = "People".into();
    w.present(
        vec![store::Entry {
            id: "p1".into(),
            title: evil_name.into(),
            subtitle: evil_addr.into(),
            ..Default::default()
        }],
        accounts,
        vec![],
        (0, 0),
        &ui,
    )
    .unwrap();
    let prow = ui.get_rows().row_data(0).unwrap();
    assert_clean_isolated(prow.title.as_str(), "People list row name");
    assert_clean_isolated(prow.subtitle.as_str(), "People list row email");
    w.show_detail(0, json!({"id": "p1", "companyName": "Acme\u{202E}"}), &ui)
        .unwrap();
    assert_clean_isolated(ui.get_subject().as_str(), "People reading pane name");
    assert_clean_isolated(ui.get_sender().as_str(), "People reading pane email");
    assert!(!ui.get_body().contains('\u{202E}'));

    // Sync state re-translates live on language switch + mini_pick_month accepts Arabic-Indic digits
    w.sync_finished("a", Some(true), &ui);
    assert!(
        ui.get_sync_state().starts_with("Synced "),
        "EN sync state: {}",
        ui.get_sync_state()
    );
    i18n::set_lang(i18n::Lang::Ar);
    w.retranslate(&ui).unwrap();
    assert!(
        ui.get_sync_state().starts_with("تمت المزامنة "),
        "AR sync state: {}",
        ui.get_sync_state()
    );
    w.sync_offline("a", &ui);
    assert_eq!(ui.get_sync_state().as_str(), "غير متصل");
    assert!(ui.get_connection_lost());
    assert!(ui.get_status().contains("إعادة الاتصال"));
    ui.set_status(i18n::tr("Working offline").into());
    w.sync_offline("a", &ui);
    assert_eq!(ui.get_status().as_str(), i18n::tr("Working offline"));
    w.sync_finished("a", Some(false), &ui);
    assert!(!ui.get_connection_lost());
    assert_eq!(ui.get_sync_state().as_str(), "فشلت المزامنة");
    i18n::set_lang(i18n::Lang::En);
    w.retranslate(&ui).unwrap();
    assert_eq!(ui.get_sync_state().as_str(), "Sync failed");

    ui.set_mini_picker_year("٢٠٣٢".into());
    w.mini_pick_month(5, &ui).unwrap();
    assert_eq!(ui.get_mini_picker_year().as_str(), "2032");
}

#[test]
fn search_v2_deferred_reindex_preserves_v1_and_remains_searchable() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store::Store::open(tmp.path()).unwrap();
    s.ingest(
        "a",
        "m1",
        json!({
            "folder": "Inbox",
            "subject": "Report أحمد السنوي",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "toRecipients": [],
            "receivedDateTime": "2026-03-10T10:00:00Z",
            "isRead": false,
            "categories": [],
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
            "subject": "Quarterly budget review",
            "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
            "toRecipients": [],
            "receivedDateTime": "2026-03-11T10:00:00Z",
            "isRead": true,
            "categories": [],
            "body": {"content": "Numbers"}
        }),
        &[],
    )
    .unwrap();

    // Simulate real v1 postings on disk before v2 backfill, and force m1 to exhaust retries.
    s.simulate_v1_search_index().unwrap();
    *s.fail_index_id.lock().unwrap() = Some("m1".into());

    let _ = s.index_search(&|| false).unwrap();
    assert!(
        !s.search_v2_ready(),
        "v2 must NOT be marked complete while deferred reindex items remain"
    );
    assert!(
        s.count_search_postings("search").unwrap() > 0,
        "v1 postings must NOT be swept while deferred items remain"
    );

    let run = |q: &str| -> Vec<String> {
        s.search_mail(
            "a",
            &store::Scope::All,
            &search::parse(q).unwrap(),
            0,
            &|| false,
        )
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect()
    };
    assert_eq!(
        run("احمد"),
        vec!["m1"],
        "deferred message must stay searchable even for normalized Arabic queries"
    );
    assert_eq!(
        run("report"),
        vec!["m1"],
        "deferred message must stay searchable for ASCII queries"
    );
    assert_eq!(
        run("quarterly"),
        vec!["m2"],
        "already-migrated message remains searchable"
    );

    // Once the lock conflict clears, the next backfill indexes m1, sweeps v1, and marks v2 ready.
    *s.fail_index_id.lock().unwrap() = None;
    assert!(s.index_search(&|| false).unwrap());
    assert!(
        s.search_v2_ready(),
        "v2 must be marked complete once all deferred items are indexed"
    );
    assert_eq!(
        s.count_search_postings("search").unwrap(),
        0,
        "all v1 postings swept once v2 completes"
    );
    assert_eq!(run("احمد"), vec!["m1"]);
    assert_eq!(run("quarterly"), vec!["m2"]);
}

#[test]
fn settings_language_override_precedence_and_update_status_refresh() {
    // When --lang is active, selecting a different preference in Settings saves the
    // preference but respects the active --lang override for the current session.
    let (pref, effective, src) = i18n::select_language_pref(Some("ar"), "en");
    assert_eq!(pref, "en");
    assert_eq!(effective, i18n::Lang::Ar);
    assert_eq!(src, Some("--lang"));
    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let note = i18n::override_note(Some("ar"));
        assert!(note.contains("--lang"), "{note}");
    }
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let note = i18n::override_note(Some("ar"));
        assert!(note.contains("--lang"), "{note}");
    }

    // Update status re-translates cleanly across live language switches.
    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        assert_eq!(
            crate::update::format_status(&crate::update::StatusState::Latest),
            "You have the latest version."
        );
        assert_eq!(
            crate::update::format_status(&crate::update::StatusState::Available("0.6.18".into())),
            "Bareed 0.6.18 is available."
        );
    }
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        assert_eq!(
            crate::update::format_status(&crate::update::StatusState::Latest),
            "لديك أحدث إصدار."
        );
        assert!(
            crate::update::format_status(&crate::update::StatusState::Available("0.6.18".into()))
                .contains("0.6.18")
        );
    }
}

#[test]
fn mime_preserves_html_and_body_dir_and_pictures_bounds_split_allocation() {
    // <body dir="rtl"> and <html dir="rtl"> survive sanitization as inherited wrapper dir.
    let from_body = mime::safe_html(
        r#"<html dir="ltr"><body dir="rtl"><p>Hello</p><p dir="ltr">World</p></body></html>"#,
    );
    let blocks = pictures::bidi_blocks(&from_body).unwrap();
    assert_eq!(blocks.len(), 2);
    assert!(
        blocks[0].is_rtl(),
        "<body dir=rtl> must override <html dir=ltr> and inherit to <p>Hello</p>"
    );
    assert!(
        !blocks[1].is_rtl(),
        "explicit <p dir=ltr> overrides inherited body dir"
    );

    let from_html = mime::safe_html(r#"<html dir="rtl"><body><p>Hello</p></body></html>"#);
    let blocks = pictures::bidi_blocks(&from_html).unwrap();
    assert_eq!(blocks.len(), 1);
    assert!(
        blocks[0].is_rtl(),
        "<html dir=rtl> must survive sanitization"
    );

    // Ordinary HTML without document dir is not wrapped in an extra <div>.
    let plain_html = mime::safe_html(r#"<html><body><p>Plain</p></body></html>"#);
    assert_eq!(plain_html, "<p>Plain</p>");

    // Adversarial large open ancestor wrapping many short paragraphs hits SPLIT_ALLOC_LIMIT
    // and falls back safely to a single block without quadratic memory blowup.
    let huge_href = format!("https://example.test/{}", "a".repeat(4096));
    let mut hostile = format!("<a href=\"{huge_href}\">");
    for _ in 0..400 {
        hostile.push_str("<p>x</p>");
    }
    hostile.push_str("</a>");
    assert!(
        hostile.len() < pictures::HTML_LIMIT,
        "input fits well under 512 KiB"
    );
    assert!(
        pictures::bidi_blocks(&hostile).is_none(),
        "split_blocks must abort when fragment copies exceed allocation bound"
    );
    let preview = pictures::preview(&hostile, &json!([]));
    assert_eq!(
        preview.len(),
        1,
        "preview must fall back to a single block when split bound is exceeded"
    );

    // Mixed-direction ordered lists preserve continuous numbering via `<ol start="N">`.
    let ol_html = mime::safe_html(
        r#"<ol><li dir="ltr">First</li><li dir="rtl">الثاني</li><li dir="ltr">Third</li></ol>"#,
    );
    let ol_blocks = pictures::bidi_blocks(&ol_html).unwrap();
    assert_eq!(ol_blocks.len(), 3, "3 alternating-direction list items");
    assert!(
        !ol_blocks[0].is_rtl()
            && ol_blocks[0].to_json()["text"]
                .as_str()
                .unwrap()
                .contains("1. First")
    );
    assert!(
        ol_blocks[1].is_rtl()
            && ol_blocks[1].to_json()["text"]
                .as_str()
                .unwrap()
                .contains("2. الثاني")
    );
    assert!(
        !ol_blocks[2].is_rtl()
            && ol_blocks[2].to_json()["text"]
                .as_str()
                .unwrap()
                .contains("3. Third")
    );

    // `<head><script>` and `<head><noscript>` containing misleading `<body dir="ltr">` strings
    // must not hide `<body dir="rtl">`.
    let script_head = r#"<html><head><script>var fake = "<body dir='ltr'>";</script><noscript><body dir="ltr"></noscript><style>body{color:red}</style></head><body dir="rtl"><p>Hello</p></body></html>"#;
    let cleaned_script_head = mime::safe_html(script_head);
    assert!(
        cleaned_script_head.starts_with(r#"<div dir="rtl">"#),
        "body dir must survive <head><script>: {cleaned_script_head}"
    );
    let script_blocks = pictures::bidi_blocks(&cleaned_script_head).unwrap();
    assert!(
        script_blocks[0].is_rtl(),
        "inherited rtl dir must reach block after <head><script>"
    );

    // Valid 0 and negative `<ol start>` values survive sanitization, split_blocks (even crossing 1), and rich rendering.
    let zero_ol = mime::safe_html(
        r#"<ol start="0"><li dir="ltr">Zero</li><li dir="rtl">واحد</li><li dir="ltr">Two</li></ol>"#,
    );
    assert!(
        zero_ol.contains(r#"start="0""#),
        "start=0 must be preserved: {zero_ol}"
    );
    let zero_blocks = pictures::bidi_blocks(&zero_ol).unwrap();
    assert_eq!(zero_blocks.len(), 3);
    assert!(zero_blocks[0].to_json()["text"]
        .as_str()
        .unwrap()
        .contains("0. Zero"));
    assert!(zero_blocks[1].to_json()["text"]
        .as_str()
        .unwrap()
        .contains("1. واحد"));
    assert!(zero_blocks[2].to_json()["text"]
        .as_str()
        .unwrap()
        .contains("2. Two"));

    let neg_ol = mime::safe_html(
        r#"<ol start="-2"><li dir="ltr">A</li><li dir="rtl">ب</li><li dir="ltr">C</li><li dir="rtl">د</li><li dir="ltr">E</li></ol>"#,
    );
    assert!(
        neg_ol.contains(r#"start="-2""#),
        "negative start must be preserved: {neg_ol}"
    );
    let neg_blocks = pictures::bidi_blocks(&neg_ol).unwrap();
    assert_eq!(neg_blocks.len(), 5);
    assert!(neg_blocks[0].to_json()["text"]
        .as_str()
        .unwrap()
        .contains("-2. A"));
    assert!(neg_blocks[1].to_json()["text"]
        .as_str()
        .unwrap()
        .contains("-1. ب"));
    assert!(neg_blocks[2].to_json()["text"]
        .as_str()
        .unwrap()
        .contains("0. C"));
    assert!(neg_blocks[3].to_json()["text"]
        .as_str()
        .unwrap()
        .contains("1. د"));
    assert!(neg_blocks[4].to_json()["text"]
        .as_str()
        .unwrap()
        .contains("2. E"));

    // Bounded `rich::plain` and `pictures::preview`: a huge link around thousands of paragraphs must stay bounded and fast.
    let t0 = std::time::Instant::now();
    let giant_link = format!(
        r#"<a href="https://example.test/{}">{}</a>"#,
        "a".repeat(20_000),
        "<p>x</p>".repeat(20_000)
    );
    let plain = crate::rich::plain(&giant_link);
    assert!(
        plain.ends_with("[…]"),
        "oversized plain text must truncate with ellipsis"
    );
    assert!(
        plain.len() <= 1024 * 1024 + 16,
        "plain text length must stay bounded: {}",
        plain.len()
    );
    let prev = pictures::preview(&giant_link, &json!([]));
    assert_eq!(prev.len(), 1);
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "bounded render took {:?}",
        t0.elapsed()
    );
}

#[test]
fn notifications_and_account_addresses_strip_isolate_and_translate() {
    let spoof_from = "Alice\u{202E}evil\u{2069}";
    let spoof_subj = "Invoice\u{202E}fdp.exe";
    let spoof_acct = "user\u{202E}spoof@example.test";
    let m = |from: &str, subject: &str| json!({"from": from, "subject": subject});

    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let (title, body) = crate::new_mail_text(&[m(spoof_from, spoof_subj)], spoof_acct);
        assert!(!title.contains('\u{202E}') && !body.contains('\u{202E}'));
        assert!(
            title.starts_with('\u{2068}') && title.ends_with('\u{2069}'),
            "{title:?}"
        );
        assert!(
            body.starts_with('\u{2068}') && body.ends_with('\u{2069}'),
            "{body:?}"
        );

        let (mtitle, mbody) =
            crate::new_mail_text(&[m(spoof_from, "a"), m("Bob\u{2069}X", "b")], spoof_acct);
        assert!(!mtitle.contains('\u{202E}') && !mbody.contains('\u{202E}'));
        assert!(
            mtitle.contains("\u{2066}userspoof@example.test\u{2069}"),
            "{mtitle:?}"
        );
        assert!(mbody.contains("\u{2068}Aliceevil\u{2069}"), "{mbody:?}");
        assert!(mbody.contains("\u{2068}BobX\u{2069}"), "{mbody:?}");
    }

    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let (t1, b1) = crate::new_mail_text(&[m("", " ")], "");
        assert_eq!(t1, "مرسل غير معروف");
        assert_eq!(b1, "(بلا موضوع)");

        let (t2, b2) = crate::new_mail_text(&[m(spoof_from, "a"), m("سارة", "b")], spoof_acct);
        assert!(
            t2.contains("رسالتان جديدتان"),
            "Arabic dual plural expected: {t2}"
        );
        assert!(
            t2.contains("\u{2066}userspoof@example.test\u{2069}"),
            "{t2:?}"
        );
        assert!(b2.starts_with("من "), "{b2}");
        assert!(!b2.contains('\u{202E}'));
        assert!(b2.contains("، "), "Arabic comma separator expected: {b2}");

        // Proper Arabic plural forms for "and N more" (1 = singular, 2 = dual, never "و1 آخرين").
        let (_, b4) = crate::new_mail_text(
            &[
                m("أحمد", "1"),
                m("سارة", "2"),
                m("خالد", "3"),
                m("نورة", "4"),
            ],
            spoof_acct,
        );
        assert!(
            b4.contains("ومرسل آخر واحد"),
            "Arabic singular plural expected: {b4}"
        );
        assert!(!b4.contains("و1 آخرين"), "{b4}");
        let (_, b5) = crate::new_mail_text(
            &[
                m("أحمد", "1"),
                m("سارة", "2"),
                m("خالد", "3"),
                m("نورة", "4"),
                m("علي", "5"),
            ],
            spoof_acct,
        );
        assert!(
            b5.contains("ومرسلين آخرين"),
            "Arabic dual plural expected: {b5}"
        );
    }

    // Account addresses in navigation, Settings, account-switch tooltips, and category dialog
    // must all strip bidi controls and isolate LTR.
    {
        use slint::Model;
        i_slint_backend_testing::init_no_event_loop();
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let ui = Desktop::new().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
        let reader = crate::reader::Reader::new(store, ui.as_weak());
        let accounts = vec![store::Account {
            id: "a1".into(),
            email: spoof_acct.into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        }];
        let mut w = workspace::Workspace::new(reader, accounts).unwrap();
        w.refresh(&ui).unwrap();
        let shown_name = ui.get_account_name().to_string();
        assert_eq!(shown_name, "\u{2066}userspoof@example.test\u{2069}");
        let names = ui.get_account_names();
        assert_eq!(
            names.row_data(0).unwrap().to_string(),
            "\u{2066}userspoof@example.test\u{2069}"
        );

        w.open_category_dialog(false, &ui);
        assert_eq!(
            ui.get_cat_manage_account().to_string(),
            "\u{2066}userspoof@example.test\u{2069}"
        );

        // Setup instructions translate under Arabic (rendered in the scrollable form message).
        w.autoconfig_done(Err("not found".into()), &ui);
        let setup_note = ui.get_form_message().to_string();
        assert!(
            setup_note.contains("تعذّر العثور على إعدادات هذا العنوان"),
            "Expected translated setup note, got: {setup_note}"
        );
    }
}

#[test]
fn search_v1_index_fallback_and_deferred_merge_avoid_folder_scan() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store::Store::open(tmp.path()).unwrap();
    let msg = |subj: &str, date: &str| {
        json!({
            "folder": "Inbox",
            "subject": subj,
            "from": {"emailAddress": {"name": "Sender", "address": "s@example.test"}},
            "receivedDateTime": date,
            "isRead": false,
            "categories": [],
            "body": {"content": subj}
        })
    };
    s.ingest(
        "a",
        "m_ahmed",
        msg("تقرير أحمد", "2026-03-10T10:00:00Z"),
        &[],
    )
    .unwrap();
    s.ingest("a", "m_short", msg("أحم", "2026-03-09T10:00:00Z"), &[])
        .unwrap();
    s.ingest("a", "m_ayah", msg("آية", "2026-03-08T12:00:00Z"), &[])
        .unwrap();
    s.ingest(
        "a",
        "m_school",
        msg("مدرسة النور", "2026-03-08T10:00:00Z"),
        &[],
    )
    .unwrap();
    s.ingest("a", "m_tashkeel", msg("مُحَمَّد", "2026-03-07T10:00:00Z"), &[])
        .unwrap();
    s.ingest(
        "a",
        "m_digits_ar",
        msg("فاتورة ٢٠٢٦", "2026-03-06T10:00:00Z"),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m_digits_en",
        msg("Invoice 2026", "2026-03-05T10:00:00Z"),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m_hamza",
        msg("مؤتمر بئر بڑے", "2026-03-04T12:00:00Z"),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m_greek",
        msg("ΟΔΟΣ Athens", "2026-03-04T10:00:00Z"),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m_unique_ascii",
        msg("Quarterly roadmap review", "2026-03-03T10:00:00Z"),
        &[],
    )
    .unwrap();
    for i in 0..20 {
        s.ingest(
            "a",
            &format!("noise{i:02}"),
            msg(&format!("Unrelated bulletin {i}"), "2026-03-01T10:00:00Z"),
            &[],
        )
        .unwrap();
    }

    // Greek final sigma lowercasing must be identical in `search::normalize` and `str::to_lowercase`.
    assert_eq!(search::normalize("ΟΔΟΣ"), "ΟΔΟΣ".to_lowercase());
    assert_eq!(search::normalize("ΟΔΟΣ"), "οδος");

    // Simulate a pre-v2 database: only v1 `"search"` postings exist, no `"search2"`, no `"reindex"`.
    s.simulate_v1_search_index().unwrap();
    assert!(!s.search_v2_ready());
    assert_eq!(s.count_search_postings("search2").unwrap(), 0);
    assert!(s.count_search_postings("search").unwrap() > 0);

    let run = |q: &str| -> (Vec<String>, bool) {
        let f = search::parse(q).unwrap();
        let nss = s.search_candidate_namespaces("a", "Inbox", &f);
        assert!(
            !nss.iter().any(|ns| ns == "list"),
            "v1 fallback for {q:?} must use index postings, not a folder scan: {nss:?}"
        );
        assert!(
            nss.iter().any(|ns| ns == "search"),
            "v1 fallback for {q:?} must probe v1 'search' index: {nss:?}"
        );
        let (rows, incomplete) = s
            .search_mail_checked("a", &store::Scope::Folder("Inbox".into()), &f, 0, &|| false)
            .unwrap();
        (rows.into_iter().map(|e| e.id).collect(), incomplete)
    };

    // During backfill, normalized Arabic queries (including `آية` matched by `ايه`,
    // which has 30 trigram variants) and Arabic-Indic digits (`٢٠٢٦`) all match
    // via the bounded unmigrated-remainder scan without any variant enumeration.
    assert_eq!(run("احمد"), (vec!["m_ahmed".into()], false));
    assert_eq!(run("أحمد"), (vec!["m_ahmed".into()], false));
    assert_eq!(
        run("احم"),
        (vec!["m_ahmed".into(), "m_short".into()], false)
    );
    assert_eq!(run("ايه"), (vec!["m_ayah".into()], false));
    assert_eq!(run("مدرسه"), (vec!["m_school".into()], false));
    assert_eq!(run("مُحَمَّد"), (vec!["m_tashkeel".into()], false));
    assert_eq!(run("محمد"), (vec!["m_tashkeel".into()], false));
    assert_eq!(
        run("٢٠٢٦"),
        (vec!["m_digits_ar".into(), "m_digits_en".into()], false)
    );
    assert_eq!(
        run("2026"),
        (vec!["m_digits_ar".into(), "m_digits_en".into()], false)
    );
    assert_eq!(run("فاتورة 2026"), (vec!["m_digits_ar".into()], false));
    assert_eq!(run("موتمر"), (vec!["m_hamza".into()], false));
    assert_eq!(run("بير"), (vec!["m_hamza".into()], false));
    assert_eq!(run("بڑي"), (vec!["m_hamza".into()], false));
    assert_eq!(run("οδος"), (vec!["m_greek".into()], false));
    assert_eq!(run("ΟΔΟΣ"), (vec!["m_greek".into()], false));

    // Advance v2 backfill halfway (checkpoint saved mid-account): messages before
    // the checkpoint match via `search2` and messages after it still match via
    // the unmigrated-remainder scan.
    s.index_search_batches(4, 1, &|| false).unwrap();
    assert!(!s.search_v2_ready());
    assert_eq!(run("ايه"), (vec!["m_ayah".into()], false));
    assert_eq!(
        run("٢٠٢٦"),
        (vec!["m_digits_ar".into(), "m_digits_en".into()], false)
    );

    // When the remaining unmigrated scan exceeds its cap, Arabic/digit queries
    // report `incomplete = true` ("Results may be incomplete while indexing"),
    // while pure alphabetic ASCII queries stay on the fast v1 index path (`incomplete = false`).
    s.unmigrated_scan_cap
        .store(2, std::sync::atomic::Ordering::Relaxed);
    let (_, inc_ar) = run("ايه");
    assert!(
        inc_ar,
        "truncated unmigrated scan must flag results as incomplete"
    );
    let (hits_ascii, inc_ascii) = run("roadmap");
    assert!(
        !inc_ascii,
        "pure ASCII query must stay on fast v1 index path without remainder scan"
    );
    assert_eq!(hits_ascii, vec!["m_unique_ascii".to_owned()]);
    s.unmigrated_scan_cap
        .store(2_000, std::sync::atomic::Ordering::Relaxed);

    // Now defer one message during v2 backfill: search must NOT fall back to a `list` folder scan,
    // yet must still find BOTH the deferred message and already-migrated messages.
    *s.fail_index_id.lock().unwrap() = Some("m_tashkeel".into());
    s.index_search_in(4, &|| false).unwrap();
    assert!(!s.search_v2_ready());

    let f_def = search::parse("محمد").unwrap();
    let nss_def = s.search_candidate_namespaces("a", "Inbox", &f_def);
    assert!(
        !nss_def.iter().any(|ns| ns == "list"),
        "a single deferred message must not trigger a folder scan: {nss_def:?}"
    );
    let hits_def: Vec<String> = s
        .search_mail(
            "a",
            &store::Scope::Folder("Inbox".into()),
            &f_def,
            0,
            &|| false,
        )
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(
        hits_def,
        vec!["m_tashkeel"],
        "deferred message must be merged into search results"
    );

    let hits_ok: Vec<String> = s
        .search_mail(
            "a",
            &store::Scope::Folder("Inbox".into()),
            &search::parse("ايه").unwrap(),
            0,
            &|| false,
        )
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(hits_ok, vec!["m_ayah"]);
}

#[test]
fn corrupt_record_in_reindex_never_fails_search_and_eventually_quarantines() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store::Store::open(tmp.path()).unwrap();
    let msg = |subj: &str, date: &str| {
        json!({
            "folder": "Inbox",
            "subject": subj,
            "from": {"emailAddress": {"name": "Sender", "address": "s@example.test"}},
            "receivedDateTime": date,
            "isRead": false,
            "categories": [],
            "body": {"content": subj}
        })
    };
    s.ingest(
        "a",
        "m1",
        msg("Project alpha report", "2026-03-10T10:00:00Z"),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m2",
        msg("Project alpha corrupt", "2026-03-09T10:00:00Z"),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m3",
        msg("Project alpha summary", "2026-03-08T10:00:00Z"),
        &[],
    )
    .unwrap();

    // Simulate v1 index and corrupt one full Mail record.
    s.simulate_v1_search_index().unwrap();
    s.corrupt_mail_record_for_test("a", "m2").unwrap();

    // First indexing pass sets aside m2 (2 attempts < MAX_REINDEX_ATTEMPTS) so v2 is not ready yet.
    s.index_search_in(4, &|| false).unwrap();
    assert!(
        !s.search_v2_ready(),
        "v2 must wait while corrupt record is still under retry cap"
    );

    // Searching must return Ok (never fail with "Cannot authenticate cached record")
    // and return the readable matching messages.
    let f = search::parse("alpha").unwrap();
    let hits: Vec<String> = s
        .search_mail("a", &store::Scope::Folder("Inbox".into()), &f, 0, &|| false)
        .expect("corrupt deferred record must not fail search")
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert!(
        hits.contains(&"m1".to_owned()) && hits.contains(&"m3".to_owned()),
        "readable matches missing: {hits:?}"
    );

    // Subsequent passes reach MAX_REINDEX_ATTEMPTS, quarantine m2 as unindexable,
    // and allow v2 migration to finish cleanly so the account is not stuck forever.
    for _ in 0..3 {
        s.index_search_in(4, &|| false).unwrap();
    }
    assert!(
        s.search_v2_ready(),
        "v2 must complete once permanently corrupt record is quarantined"
    );
    assert!(
        s.is_unindexable_for_test("a", "m2").unwrap(),
        "m2 must be recorded as unindexable"
    );
    assert_eq!(
        s.count_search_postings("search").unwrap(),
        0,
        "v1 postings must be swept once v2 finishes"
    );
    let after: Vec<String> = s
        .search_mail("a", &store::Scope::Folder("Inbox".into()), &f, 0, &|| false)
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(after, vec!["m1", "m3"]);

    // Rewriting a quarantined record via `write_mail_with` heals it and clears `unindexable`.
    s.ingest_many(
        "a",
        vec![(
            "m2".into(),
            msg("Project alpha healed", "2026-03-09T10:00:00Z"),
        )],
    )
    .unwrap();
    assert!(
        !s.is_unindexable_for_test("a", "m2").unwrap(),
        "rewriting m2 must clear unindexable marker"
    );
    let healed: Vec<String> = s
        .search_mail(
            "a",
            &store::Scope::Folder("Inbox".into()),
            &search::parse("healed").unwrap(),
            0,
            &|| false,
        )
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(healed, vec!["m2"]);
}

#[test]
fn transient_lock_contention_never_quarantines_readable_record() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store::Store::open(tmp.path()).unwrap();
    s.ingest(
        "a",
        "m1",
        json!({
            "folder": "Inbox",
            "subject": "تقرير أحمد",
            "from": {"emailAddress": {"name": "Sender", "address": "s@example.test"}},
            "receivedDateTime": "2026-03-10T10:00:00Z",
            "isRead": false,
            "categories": [],
            "body": {"content": "details"}
        }),
        &[],
    )
    .unwrap();
    s.simulate_v1_search_index().unwrap();

    // Simulate sustained lock contention across many indexing passes (> MAX_REINDEX_ATTEMPTS).
    *s.fail_index_id.lock().unwrap() = Some("m1".into());
    for _ in 0..8 {
        s.index_search_in(4, &|| false).unwrap();
    }
    assert!(
        !s.search_v2_ready(),
        "readable message under contention must not let v2 complete without it"
    );
    assert!(
        !s.is_unindexable_for_test("a", "m1").unwrap(),
        "transient lock contention must never quarantine a readable record"
    );
    let hits: Vec<String> = s
        .search_mail(
            "a",
            &store::Scope::Folder("Inbox".into()),
            &search::parse("احمد").unwrap(),
            0,
            &|| false,
        )
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(hits, vec!["m1"]);

    // Once contention clears, the record indexes cleanly and v2 completes.
    *s.fail_index_id.lock().unwrap() = None;
    s.index_search_in(4, &|| false).unwrap();
    assert!(s.search_v2_ready());
    assert!(!s.is_unindexable_for_test("a", "m1").unwrap());
    let hits_after: Vec<String> = s
        .search_mail(
            "a",
            &store::Scope::Folder("Inbox".into()),
            &search::parse("احمد").unwrap(),
            0,
            &|| false,
        )
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(hits_after, vec!["m1"]);
}

#[test]
fn woken_message_dedups_across_v1_and_remainder_and_legacy_corrupt_merge_skips_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store::Store::open(tmp.path()).unwrap();

    // 1. Woken message: arrived Mar 01, woke Mar 20 (sorts ahead of Mar 10 message).
    let woke_at = chrono::DateTime::parse_from_rfc3339("2026-03-20T10:00:00Z")
        .unwrap()
        .timestamp_micros();
    s.ingest(
        "a",
        "m_woke",
        json!({
            "folder": "Inbox",
            "subject": "تقرير أحمد",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "toRecipients": [{"emailAddress": {"name": "Bob", "address": "bob@example.test"}}],
            "receivedDateTime": "2026-03-01T10:00:00Z",
            "wokeAt": woke_at,
            "isRead": false,
            "hasAttachments": true,
            "categories": [],
            "body": {"content": "woken mail"},
            "internetMessageId": "<woke@example.test>",
            "inReplyTo": "<missing-parent@example.test>"
        }),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m_mid",
        json!({
            "folder": "Inbox",
            "subject": "تقرير عام",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "toRecipients": [{"emailAddress": {"name": "Bob", "address": "bob@example.test"}}],
            "receivedDateTime": "2026-03-10T10:00:00Z",
            "isRead": false,
            "hasAttachments": true,
            "categories": [],
            "body": {"content": "mid mail"}
        }),
        &[],
    )
    .unwrap();
    // Strip `wokeAt` from `brief` to simulate a legacy summary that predates `brief["wokeAt"]`.
    s.strip_brief_fields_for_test("a", "m_woke", &["wokeAt"])
        .unwrap();
    s.simulate_v1_search_index().unwrap();

    // Query matches BOTH the v1 posting (`تقرير`) AND the unmigrated remainder scan (`تقرير`).
    let f = search::parse("تقرير").unwrap();
    let page1 = s
        .search_mail("a", &store::Scope::Folder("Inbox".into()), &f, 0, &|| false)
        .unwrap();
    let ids1: Vec<&str> = page1.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids1,
        vec!["m_woke", "m_mid"],
        "woken message must appear once at its wokeAt position"
    );
    // Resuming after `m_woke`'s cursor must never show `m_woke` again on a subsequent page.
    let cursor = page1[0].cursor.as_ref().unwrap();
    let after = s
        .search_mail(
            "a",
            &store::Scope::Folder("Inbox".into()),
            &f,
            cursor,
            &|| false,
        )
        .unwrap();
    let ids_after: Vec<&str> = after.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids_after,
        vec!["m_mid"],
        "woken message must not duplicate past its cursor"
    );

    // 2. Legacy brief missing `to` and `attach` + corrupt full Mail record must not fail
    // `to:` or `has:attachment` searches during the final merge.
    s.ingest(
        "a",
        "m_corrupt",
        json!({
            "folder": "Inbox",
            "subject": "تقرير تالف",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "toRecipients": [{"emailAddress": {"name": "Bob", "address": "bob@example.test"}}],
            "receivedDateTime": "2026-03-15T10:00:00Z",
            "isRead": false,
            "hasAttachments": true,
            "categories": [],
            "body": {"content": "corrupt"}
        }),
        &[],
    )
    .unwrap();
    s.strip_brief_fields_for_test("a", "m_corrupt", &["to", "attach"])
        .unwrap();
    s.corrupt_mail_record_for_test("a", "m_corrupt").unwrap();

    let to_hits: Vec<String> = s
        .search_mail(
            "a",
            &store::Scope::Folder("Inbox".into()),
            &search::parse("to:bob").unwrap(),
            0,
            &|| false,
        )
        .expect("to: search must skip corrupt legacy record instead of failing")
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(to_hits, vec!["m_woke", "m_mid"]);

    let att_hits: Vec<String> = s
        .search_mail(
            "a",
            &store::Scope::Folder("Inbox".into()),
            &search::parse("has:attachment").unwrap(),
            0,
            &|| false,
        )
        .expect("has:attachment search must skip corrupt legacy record instead of failing")
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(att_hits, vec!["m_woke", "m_mid"]);

    // 3. Real alias merge (missing-parent bridge) involving a woken member whose
    // ordinary thread key is absent: `m_other_conv` has 2 messages vs `m_woke`'s 1,
    // so `merge_conversation` is guaranteed to move `m_woke` via the promoted-
    // timestamp path without taking a late record(Mail) lock.
    s.ingest(
        "a",
        "m_other_1",
        json!({
            "folder": "Inbox",
            "subject": "Unrelated thread start",
            "from": {"emailAddress": {"name": "Carol", "address": "carol@example.test"}},
            "receivedDateTime": "2026-03-02T10:00:00Z",
            "isRead": false,
            "categories": [],
            "body": {"content": "other thread 1"},
            "internetMessageId": "<other1@example.test>"
        }),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m_other_2",
        json!({
            "folder": "Inbox",
            "subject": "Re: Unrelated thread start",
            "from": {"emailAddress": {"name": "Dan", "address": "dan@example.test"}},
            "receivedDateTime": "2026-03-03T10:00:00Z",
            "isRead": false,
            "categories": [],
            "body": {"content": "other thread 2"},
            "internetMessageId": "<other2@example.test>",
            "inReplyTo": "<other1@example.test>"
        }),
        &[],
    )
    .unwrap();
    let moved_before = s.moved.load(std::sync::atomic::Ordering::Relaxed);
    // Ingesting the missing parent `<missing-parent@example.test>` as a reply to
    // `<other2@example.test>` triggers `reconcile` -> `merge_conversation`, moving
    // `m_woke` (the smaller 1-msg conversation) via its promoted `wokeAt` thread key.
    s.ingest(
        "a",
        "m_parent",
        json!({
            "folder": "Inbox",
            "subject": "Re: تقرير أحمد",
            "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
            "receivedDateTime": "2026-03-04T10:00:00Z",
            "isRead": false,
            "categories": [],
            "body": {"content": "missing parent arriving late"},
            "internetMessageId": "<missing-parent@example.test>",
            "inReplyTo": "<other2@example.test>"
        }),
        &[],
    )
    .unwrap();
    assert!(
        s.moved.load(std::sync::atomic::Ordering::Relaxed) > moved_before,
        "bridge reply must trigger an actual alias merge moving m_woke"
    );
    let convs = s.conversations("a", "Inbox", 0, "", &|| false).unwrap();
    assert!(
        convs.iter().any(|c| c.count == 4),
        "bridging reply must alias-merge the woken conversation and 2-msg thread into 4 messages: {convs:?}"
    );
    // The merged conversation must keep `m_woke`'s promoted `wokeAt` position (Mar 20),
    // sorting first in Inbox ahead of `m_mid` (Mar 10).
    assert_eq!(
        convs[0].count, 4,
        "merged conversation containing m_woke must sort first at its promoted wokeAt position: {convs:?}"
    );

    // 4. Indexing batch and every single-account multi-record Mail lock site order
    // records by encoded length-prefixed `record_key` (`"z"` before `"aa"`), matching
    // folder jobs so different-length IDs never deadlock.
    let ordered = store::Store::ordered_index_ids_for_test(&[
        ("a".into(), "aa".into()),
        ("a".into(), "z".into()),
        ("a".into(), "bbb".into()),
        ("a".into(), "a".into()),
    ]);
    assert_eq!(ordered, vec!["a", "z", "aa", "bbb"]);
    assert_eq!(
        store::Store::sort_mail_ids_for_test("a", &["aa", "z", "bbb", "a", "z"]),
        vec!["a", "z", "aa", "bbb"]
    );
}

#[test]
fn bidi_overrides_stripped_at_all_display_boundaries_while_storage_stays_intact() {
    use slint::Model;
    i_slint_backend_testing::init_no_event_loop();
    let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    s.save_config(
        "a",
        &json!({
            "id": "a",
            "email": "me@example.test",
            "provider": "imap",
            "folders": [{"id": "Inbox", "name": "Inbox", "role": "inbox"}]
        }),
    )
    .unwrap();
    let rlo = "\u{202E}";
    let raw_subj = format!("Invoice {rlo}fdp.exe");
    let raw_body = format!("Open {rlo}cod.exe now");
    let raw_html = format!("<p>Click <b>{rlo}fdp.exe</b></p><pre>{rlo}pre.exe</pre>");
    let raw_sender = format!("Evil {rlo}nimda");
    s.ingest(
        "a",
        "m1",
        json!({
            "folder": "Inbox",
            "subject": raw_subj,
            "from": {"emailAddress": {"name": raw_sender, "address": "evil@example.test"}},
            "receivedDateTime": "2026-04-01T10:00:00Z",
            "isRead": false,
            "categories": [],
            "body": {"content": raw_body},
            "html": raw_html,
            "internetMessageId": "<m1@t>"
        }),
        &[],
    )
    .unwrap();
    s.ingest(
        "a",
        "m2",
        json!({
            "folder": "Inbox",
            "subject": format!("Re: {raw_subj}"),
            "from": {"emailAddress": {"name": raw_sender, "address": "evil@example.test"}},
            "receivedDateTime": "2026-04-02T10:00:00Z",
            "isRead": false,
            "categories": [],
            "body": {"content": format!("Reply {rlo}exe.txt")},
            "internetMessageId": "<m2@t>",
            "inReplyTo": "<m1@t>"
        }),
        &[],
    )
    .unwrap();

    // Stored original record keeps its exact raw bytes unchanged.
    let stored = s.record("a", "Mail", "m1").unwrap();
    assert!(stored["subject"].as_str().unwrap().contains('\u{202E}'));
    assert!(stored["body"]["content"]
        .as_str()
        .unwrap()
        .contains('\u{202E}'));

    // Rich-text rendering strips bidi controls in both normal and <pre> text.
    let md = crate::rich::markdown(&raw_html).unwrap();
    assert!(
        !md.contains('\u{202E}'),
        "rich::markdown leaked RLO: {md:?}"
    );
    let pl = crate::rich::plain(&raw_html);
    assert!(!pl.contains('\u{202E}'), "rich::plain leaked RLO: {pl:?}");

    // Workspace reading pane, expanded conversation card, and Reply/Forward subjects strip RLO.
    let ui = Desktop::new().unwrap();
    let reader = crate::reader::Reader::new(s.clone(), ui.as_weak());
    let accounts = s.accounts().unwrap();
    let mut w = workspace::Workspace::new(reader, accounts.clone()).unwrap();
    w.refresh(&ui).unwrap();
    let rows = s.conversations("a", "Inbox", 0, "", &|| false).unwrap();
    let mut detail = s.record("a", "Mail", "m2").unwrap();
    detail["id"] = json!("m2");
    detail["thread"] = json!(s.thread("a", &rows[0].conversation).unwrap());
    w.present(rows, accounts, vec![], (0, 0), &ui).unwrap();
    w.show_detail(0, detail, &ui).unwrap();
    w.settle_loading_for_test();

    assert!(!ui.get_subject().as_str().contains('\u{202E}'));
    assert!(!ui.get_sender().as_str().contains('\u{202E}'));
    assert!(!ui.get_body().as_str().contains('\u{202E}'));
    let after = ui.get_thread_after();
    assert!(after.row_count() >= 1);
    let card = after.row_data(0).unwrap();
    assert!(!card.sender.as_str().contains('\u{202E}'));
    assert!(!card.preview.as_str().contains('\u{202E}'));
    assert!(
        !card.text.as_str().contains('\u{202E}'),
        "expanded card leaked RLO: {:?}",
        card.text
    );

    // Reply and Forward subjects must strip RLO from the quoted message subject.
    w.command("Reply", &ui).unwrap();
    assert!(!w.fields[3].value.as_str().contains('\u{202E}'));
    w.close_form(&ui);
    w.command("Forward", &ui).unwrap();
    assert!(!w.fields[3].value.as_str().contains('\u{202E}'));
    w.close_form(&ui);

    // Claude C: live retranslate keeps the open message selected instead of clearing selected_id.
    assert_eq!(w.selected_id(), "m2");
    drop(_en);
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        w.retranslate(&ui).unwrap();
        assert_eq!(
            w.selected_id(),
            "m2",
            "retranslate must keep open message selected"
        );
    }
}

#[test]
fn dialog_choices_translate_system_presets_only_and_preserve_canonical_values() {
    use slint::Model;
    i_slint_backend_testing::init_no_event_loop();
    let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    s.save_config(
        "a",
        &json!({
            "id": "a",
            "email": "me@example.test",
            "provider": "imap",
            "folders": [
                {"id": "Inbox", "name": "Inbox", "role": "inbox"},
                {"id": "CustomDir", "name": "Yes", "role": ""}
            ]
        }),
    )
    .unwrap();
    s.ingest(
        "a",
        "m1",
        json!({
            "folder": "Inbox",
            "subject": "Test",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "receivedDateTime": "2026-04-01T10:00:00Z",
            "isRead": false,
            "categories": [],
            "body": {"content": "hello"},
            "internetMessageId": "<m1@t>"
        }),
        &[],
    )
    .unwrap();

    let ui = Desktop::new().unwrap();
    let reader = crate::reader::Reader::new(s.clone(), ui.as_weak());
    let accounts = s.accounts().unwrap();
    let mut w = workspace::Workspace::new(reader, accounts.clone()).unwrap();
    let rows = s.conversations("a", "Inbox", 0, "", &|| false).unwrap();
    let mut detail = s.record("a", "Mail", "m1").unwrap();
    detail["id"] = json!("m1");
    w.present(rows, accounts, vec![], (0, 0), &ui).unwrap();
    w.show_detail(0, detail, &ui).unwrap();
    w.settle_loading_for_test();

    // Print calendar dialog: "Selected week" / "Selected day" translate in Arabic,
    // and submitting returns canonical "week" / "day".
    w.section = "Calendar".into();
    w.command("Print", &ui).unwrap();
    let range_choices: Vec<String> = w.fields[0].choices.iter().map(|c| c.to_string()).collect();
    assert_eq!(range_choices, vec!["الأسبوع المحدد", "اليوم المحدد"]);
    w.fields[0].value = "اليوم المحدد".into();
    let job = w.submit("Print", &ui).unwrap().unwrap();
    assert_eq!(
        job["body"]["week"], false,
        "Arabic 'اليوم المحدد' must resolve to canonical 'Selected day'"
    );

    // Move dialog: user-defined folder literally named "Yes" must NOT be translated to "نعم"!
    w.section = "Mail".into();
    w.command("Move", &ui).unwrap();
    let folder_choices: Vec<String> = w.fields[0].choices.iter().map(|c| c.to_string()).collect();
    assert!(
        folder_choices.contains(&"Yes".to_string()),
        "user-defined folder named 'Yes' must never be translated: {folder_choices:?}"
    );
    w.close_form(&ui);

    // v0.6.22 Junk email UI strings translate cleanly in Arabic.
    assert!(workspace::sync_status(&json!({"unplaced": 2})).contains("اكتملت المزامنة"));
    assert!(
        workspace::unplaced_note(&json!({"unplaced": {"attempts": 1, "why": ""}}))
            .contains("المزيد")
    );
    assert!(crate::junk::PagedSenders::label(
        "Blocked senders (one per line or comma-separated)",
        150,
        0,
        2
    )
    .contains("الصفحة"));
}

#[test]
fn html_tables_preserve_explicit_left_align_and_reverse_rtl_columns_and_align_images() {
    i_slint_backend_testing::init_no_event_loop();
    let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
    let html = r#"<table dir="rtl"><tr><td align="left">Left cell</td><td>Auto Arabic مرحبا</td></tr></table>"#;
    let blocks = pictures::mail::layout(html).expect("structured table layout");
    let rows = pictures::mail::rows(blocks);
    assert_eq!(rows.len(), 1);
    let cells = pictures::mail::texts(&rows[0]);
    assert_eq!(cells.len(), 2, "2 visible text cells in reversed RTL row");
    assert!(
        cells[0].label.as_str().contains("مرحبا"),
        "RTL table must put second DOM cell on the visual left: {:?}",
        cells[0].label
    );
    assert!(rows[0].rtl, "a message inside dir=rtl must be rtl=true");
    assert!(
        cells[1].label.as_str().contains("Left cell"),
        "RTL table must put first DOM cell on the visual right: {:?}",
        cells[1].label
    );
    let explicit = pictures::mail::layout(html).unwrap();
    assert_eq!(
        explicit
            .iter()
            .find(|b| !b.is_rtl() || b.align() == 3)
            .map(|b| b.align()),
        Some(3),
        "explicit align=\"left\" must map to 3 (distinct from auto=0) even in Arabic"
    );

    // Image-only cell inside `<table dir="rtl">` gets `rtl=true` and `align=0` so desktop.slint aligns it right.
    let img_html =
        r#"<table dir="rtl"><tr><td><img src="https://example.test/a.png"></td></tr></table>"#;
    let img_blocks = pictures::mail::layout(img_html).expect("image table layout");
    let img_block = img_blocks
        .iter()
        .find(|b| !b.src_str().is_empty())
        .expect("image block");
    assert!(
        img_block.is_rtl(),
        "image-only cell inside dir=rtl must have rtl=true"
    );
    assert_eq!(
        img_block.align(),
        0,
        "unspecified image cell align must be auto (0)"
    );
}

#[test]
fn v0623_uses_layout_interim_bidi_stripping_and_retranslate_clear_structured_text() {
    use crate::{provider, reader};
    use slint::Model;
    i_slint_backend_testing::init_no_event_loop();

    // 1. uses_layout recognizes explicit align="left" (align=3) and RTL tables,
    //    while rejecting decorative width-only divs even with document dir="ltr".
    let left_p = provider::mime::picture_html(r#"<p align="left">Explicit left</p>"#);
    assert!(
        !left_p.is_empty() && pictures::mail::uses_layout(&left_p),
        "explicit align=left must use layout"
    );
    let left_ar =
        provider::mime::picture_html(r#"<div dir="rtl" style="text-align:left">مرحبا</div>"#);
    assert!(
        !left_ar.is_empty() && pictures::mail::uses_layout(&left_ar),
        "explicit text-align:left in RTL must use layout"
    );
    let rtl_table =
        provider::mime::picture_html(r#"<table dir="rtl"><tr><td>أ</td><td>ب</td></tr></table>"#);
    assert!(
        !rtl_table.is_empty() && pictures::mail::uses_layout(&rtl_table),
        "RTL table must use layout"
    );
    assert!(
        provider::mime::picture_html(r#"<body dir="ltr"><div width="600">Hello</div></body>"#)
            .is_empty(),
        "plain width-only div with inherited dir=ltr needs no second copy"
    );

    // 2. Interim blocks strip bidi controls (U+202E RLO) and preserve RTL column order & explicit left align.
    let hostile_html = provider::mime::picture_html(
        "<table dir=\"rtl\"><tr><td align=\"left\">Left \u{202E}evil</td><td>12345</td></tr></table><img src=\"https://example.test/hero\">",
    );
    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    s.save_config(
        "a",
        &json!({
            "id": "a",
            "email": "me@example.test",
            "provider": "imap",
            "folders": [{"id": "Inbox", "name": "Inbox", "role": "inbox"}]
        }),
    )
    .unwrap();
    s.ingest(
        "a",
        "m1",
        json!({
            "folder": "Inbox",
            "subject": "RTL Interim",
            "from": {"emailAddress": {"name": "Sender", "address": "s@example.test"}},
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "html": provider::mime::safe_html(&hostile_html),
            "pictureHtml": hostile_html,
            "body": {"content": "fallback"}
        }),
        &[],
    )
    .unwrap();
    let ui = crate::Desktop::new().unwrap();
    let mut w = workspace::Workspace::new(reader::Reader::manual(), s.accounts().unwrap()).unwrap();
    let neutral_table = provider::mime::picture_html("<table><tr><td>12345</td></tr></table>");

    // Start in English: install interim blocks from reader::read, verify RLO stripped + RTL columns reversed.
    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let entries = s
            .mail_from(
                "a",
                "Inbox",
                "",
                store::Start::Page(0),
                false,
                false,
                None,
                &|| false,
            )
            .unwrap();
        w.present(entries, s.accounts().unwrap(), vec![], (0, 0), &ui)
            .unwrap();
        let mut job = None;
        let data = reader::read(
            &s,
            reader::Query::Detail {
                account: "a".into(),
                kind: "Mail".into(),
                id: "m1".into(),
                index: 0,
                part: 0,
                consent: None,
                selection: 0,
                thread: String::new(),
            },
            1,
            &mut job,
            || false,
        )
        .unwrap();
        let reader::Data::Detail(idx, rec, interim) = data else {
            panic!("expected detail")
        };
        let interim = interim.expect("structured table must produce interim blocks");
        w.show_detail(idx, rec, &ui).unwrap();
        w.install_interim(&ui, interim);
        assert!(
            w.structured_text.is_some(),
            "install_interim must populate structured_text"
        );
        let rows = ui.get_body_blocks();
        assert_eq!(rows.row_count(), 1);
        let row0 = rows.row_data(0).unwrap();
        let cells = pictures::mail::texts(&row0);
        assert_eq!(cells.len(), 2);
        let (c0, c1) = (&cells[0], &cells[1]);
        assert_eq!(
            c0.label.as_str(),
            "12345",
            "RTL interim row must reverse columns"
        );
        assert!(
            c1.label.as_str().contains("Left"),
            "first DOM cell must appear on visual right"
        );
        assert!(
            !c1.label.as_str().contains('\u{202E}'),
            "interim block must strip RLO"
        );

        // Defense-in-depth: direct Block::display also strips RLO.
        let direct = pictures::Block::plain_with_rtl("Hi\u{202E}there".into(), false).display();
        assert!(!direct.label.as_str().contains('\u{202E}'));

        // Install a neutral-digits interim table in English -> rtl == false.
        w.structured_text = None;
        let en_neutral = pictures::layout(&neutral_table).unwrap().interim().unwrap();
        w.install_interim(&ui, en_neutral);
        assert!(!ui.get_body_blocks().row_data(0).unwrap().rtl);
    }

    // 3. Switching to Arabic and calling retranslate clears structured_text while keeping selected_id,
    //    so newly installed interim blocks reflect Arabic RTL direction.
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        assert_eq!(w.selected_id(), "m1");
        w.retranslate(&ui).unwrap();
        assert_eq!(
            w.selected_id(),
            "m1",
            "retranslate must keep open message selected"
        );
        assert!(
            w.structured_text.is_none(),
            "retranslate must clear cached structured_text"
        );
        let ar_neutral = pictures::layout(&neutral_table).unwrap().interim().unwrap();
        w.install_interim(&ui, ar_neutral);
        assert!(
            ui.get_body_blocks().row_data(0).unwrap().rtl,
            "neutral interim block re-rendered after Arabic switch must adopt rtl=true"
        );
    }
}

#[test]
fn review_round_c30c45a2_fixes_sync_busy_all_day_bidi_dir_auto_retranslate_toolbar_and_wording() {
    use crate::{attachments, calendar, jobs, print, reader};
    use chrono::NaiveDate;
    use slint::Model;
    i_slint_backend_testing::init_no_event_loop();

    // 1. Typed SyncBusy error works in Arabic without English substring matching.
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let tmp = tempfile::tempdir().unwrap();
        let s = store::Store::open(tmp.path()).unwrap();
        let _first = jobs::AccountSync::claim(&s, "acct-1").unwrap();
        let err = jobs::AccountSync::claim(&s, "acct-1")
            .err()
            .expect("second sync claim must fail");
        assert!(
            err.downcast_ref::<jobs::SyncBusy>().is_some(),
            "second sync claim must return typed SyncBusy"
        );
        let msg = err.to_string();
        assert!(
            !msg.contains("already has a sync in progress"),
            "Arabic SyncBusy display must be translated, got {msg:?}"
        );
    }

    // 2, 5, 7. All-day events, calendar bidi stripping, and untitled events in Arabic.
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let all_day_raw = json!({
            "id": "ev-allday",
            "subject": "Holiday \u{202E}gpj.exe",
            "location": {"displayName": "Hall \u{202E}A"},
            "start": {"dateTime": "2026-12-15T00:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-16T00:00:00", "timeZone": "UTC"},
            "calendarId": "c1"
        });
        let untitled_raw = json!({
            "id": "ev-untitled",
            "subject": "",
            "start": {"dateTime": "2026-12-15T00:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-16T00:00:00", "timeZone": "UTC"},
            "calendarId": "c1"
        });
        let ev = calendar::event_in(&chrono::Utc, all_day_raw.clone()).unwrap();
        assert!(
            calendar::is_all_day(&ev),
            "all-day helper must detect midnight-to-midnight event in Arabic"
        );
        assert!(
            !ev.subject.contains('\u{202E}'),
            "Event.subject must strip RLO"
        );
        assert!(
            !ev.location.contains('\u{202E}'),
            "Event.location must strip RLO"
        );
        assert!(
            ev.raw["subject"].as_str().unwrap().contains('\u{202E}'),
            "raw storage must stay untouched"
        );

        let month = calendar::month_in(
            &chrono::Utc,
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            "",
            [Ok(all_day_raw.clone()), Ok(untitled_raw)].into_iter(),
        )
        .unwrap();
        let (bars, _) = calendar::layout(&month);
        let hol = bars.iter().find(|b| b.id == "ev-allday").unwrap();
        assert!(
            !hol.text.starts_with("00:00"),
            "all-day month bar in Arabic must not gain a 00:00 prefix: {:?}",
            hol.text
        );
        assert!(!hol.text.contains('\u{202E}'));
        let unt = bars.iter().find(|b| b.id == "ev-untitled").unwrap();
        assert_eq!(unt.text, i18n::tr("(No title)"));

        // Edit flow on an all-day event in Arabic must keep All day = "Yes" and inclusive end date.
        let tmp = tempfile::tempdir().unwrap();
        let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
        let today = chrono::Local::now().date_naive();
        let tomorrow = today + chrono::Duration::days(1);
        let local_all_day = json!({
            "id": "ev-local-allday",
            "subject": "Day Off",
            "start": {"dateTime": format!("{}T00:00:00", today.format("%Y-%m-%d")), "timeZone": ""},
            "end": {"dateTime": format!("{}T00:00:00", tomorrow.format("%Y-%m-%d")), "timeZone": ""},
            "isAllDay": true,
            "calendarId": "local"
        });
        s.save_item(calendar::LOCAL, "calendar", local_all_day)
            .unwrap();
        let ui = crate::Desktop::new().unwrap();
        let mut w =
            workspace::Workspace::new(reader::Reader::manual(), s.accounts().unwrap()).unwrap();
        w.navigate("Calendar", &ui).unwrap();
        let (list_token, q) = w.reader.take(reader::Lane::List).unwrap();
        let data = reader::read(&s, q, list_token, &mut None, || false).unwrap();
        reader::answer(&mut w, &ui, reader::Lane::List, list_token, Ok(data));
        w.pick_event(0, &ui).unwrap();
        w.command("Edit", &ui).unwrap();
        let end_date_field = w
            .fields
            .iter()
            .find(|f| f.label == i18n::tr("End date"))
            .unwrap();
        let all_day_field = w
            .fields
            .iter()
            .find(|f| f.label == i18n::tr("All day"))
            .unwrap();
        assert_eq!(
            all_day_field.value,
            i18n::tr("Yes"),
            "Edit in Arabic must keep All day = Yes"
        );
        assert_eq!(
            end_date_field.value,
            today.format("%Y-%m-%d").to_string(),
            "Edit in Arabic must keep inclusive end date"
        );
        w.close_form(&ui);
    }

    // 3. Attachment-name bidi gaps: ALM (U+061C) in safe_name, print.rs, and attachment_note.
    {
        let clean_disk = attachments::safe_name("report\u{061C}fdp.exe");
        assert!(
            !clean_disk.contains('\u{061C}'),
            "safe_name must neutralize ALM U+061C: {clean_disk:?}"
        );
        let html = print::render_message(
            &json!({
                "subject": "Files",
                "from": {"emailAddress": {"name": "A", "address": "a@example.test"}},
                "attachments": [{"name": "invoice\u{202E}\u{061C}fdp.exe", "contentBytes": "AQID"}],
                "body": {"content": "hello"}
            }),
            false,
        );
        assert!(
            !html.contains('\u{202E}') && !html.contains('\u{061C}'),
            "print HTML must strip bidi from attachment names"
        );
    }

    // 7. Runtime strings translate in Arabic (timed, jobs download plural, store snoozed preview).
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let err = crate::timed::future(&json!(0), chrono::Utc::now())
            .unwrap_err()
            .to_string();
        assert_ne!(err, "Choose a time in the future.");
        assert_eq!(
            i18n::tr_n("Downloaded {} attachment.", "Downloaded {} attachments.", 1),
            "تم تنزيل مرفق واحد."
        );
        assert_eq!(
            i18n::tr_n("Downloaded {} attachment.", "Downloaded {} attachments.", 2),
            "تم تنزيل مرفقَين."
        );
        assert_eq!(
            i18n::tr_n("Downloaded {} attachment.", "Downloaded {} attachments.", 5),
            "تم تنزيل 5 مرفقات."
        );
        assert_ne!(
            i18n::tr("The incoming mail server refused the connection."),
            "The incoming mail server refused the connection."
        );
        assert!(i18n::tr2("Wakes {} - {}", &"2026-12-15 08:00", &"hi").contains("يستيقظ"));
    }

    // 8 & 11. `dir="auto"` resolves from first strong char in both EN and AR,
    // and pictures in English mail align left even in Arabic UI.
    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let en_auto =
            pictures::mail::layout(r#"<div dir="ltr"><p dir="auto">مرحبا بالعالم</p></div>"#)
                .unwrap();
        assert!(
            en_auto[0].is_rtl(),
            "dir=auto with Arabic text inside dir=ltr must resolve to RTL in EN UI"
        );
        let en_pic_ar =
            pictures::mail::layout(r#"<p>مرحبا</p><img src="https://example.test/a.png">"#)
                .unwrap();
        let img = en_pic_ar.iter().find(|b| !b.src_str().is_empty()).unwrap();
        assert!(
            img.is_rtl(),
            "image following Arabic text in EN UI must inherit RTL"
        );
    }
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let ar_auto =
            pictures::mail::layout(r#"<div dir="rtl"><p dir="auto">Hello world</p></div>"#)
                .unwrap();
        assert!(
            !ar_auto[0].is_rtl(),
            "dir=auto with Latin text inside dir=rtl must resolve to LTR in AR UI"
        );
        let ar_pic_en =
            pictures::mail::layout(r#"<p>Hello world</p><img src="https://example.test/a.png">"#)
                .unwrap();
        let img_after = ar_pic_en.iter().find(|b| !b.src_str().is_empty()).unwrap();
        assert!(
            !img_after.is_rtl(),
            "image following English text in AR UI must align left (rtl=false)"
        );
        let ar_logo_en = pictures::mail::layout(
            r#"<img src="https://example.test/logo.png"><p>Hello world</p>"#,
        )
        .unwrap();
        let img_before = ar_logo_en.iter().find(|b| !b.src_str().is_empty()).unwrap();
        assert!(
            !img_before.is_rtl(),
            "header logo before English text in AR UI must align left (rtl=false)"
        );
    }

    // 9. Toolbar must NOT disappear between list and detail deliveries during `retranslate`.
    {
        let tmp = tempfile::tempdir().unwrap();
        let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
        s.save_config(
            "a",
            &json!({
                "id": "a",
                "email": "me@example.test",
                "provider": "imap",
                "folders": [{"id": "Inbox", "name": "Inbox", "role": "inbox"}]
            }),
        )
        .unwrap();
        s.ingest(
            "a",
            "m1",
            json!({
                "folder": "Inbox",
                "subject": "No Flicker",
                "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
                "receivedDateTime": "2026-12-10T10:00:00Z",
                "body": {"content": "Hello"},
                "attachmentsSkipped": ["bad\u{202E}file skipped"]
            }),
            &[],
        )
        .unwrap();
        let ui = crate::Desktop::new().unwrap();
        let mut w =
            workspace::Workspace::new(reader::Reader::manual(), s.accounts().unwrap()).unwrap();
        {
            let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
            w.refresh(&ui).unwrap();
            let (lg, lq) = w.reader.take(reader::Lane::List).unwrap();
            let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
            reader::answer(&mut w, &ui, reader::Lane::List, lg, Ok(ld));
            let (dg, dq) = w.reader.take(reader::Lane::Detail).unwrap();
            let dd = reader::read(&s, dq, dg, &mut None, || false).unwrap();
            reader::answer(&mut w, &ui, reader::Lane::Detail, dg, Ok(dd));
            assert!(
                ui.get_tools().row_count() > 0,
                "toolbar must be populated when mail is open"
            );
            assert!(
                !ui.get_attachment_note().as_str().contains('\u{202E}'),
                "attachment_note must strip RLO"
            );
        }
        {
            let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
            w.retranslate(&ui).unwrap();
            assert!(
                ui.get_tools().row_count() > 0,
                "retranslate must keep toolbar immediately"
            );
            // Deliver List ONLY — before Detail arrives!
            let (lg, lq) = w.reader.take(reader::Lane::List).unwrap();
            let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
            reader::answer(&mut w, &ui, reader::Lane::List, lg, Ok(ld));
            assert!(
                ui.get_tools().row_count() > 0,
                "toolbar must NOT flicker away between list and detail deliveries during retranslate"
            );
            // Now deliver Detail and verify it re-renders cleanly.
            let (dg, dq) = w.reader.take(reader::Lane::Detail).unwrap();
            let dd = reader::read(&s, dq, dg, &mut None, || false).unwrap();
            reader::answer(&mut w, &ui, reader::Lane::Detail, dg, Ok(dd));
            assert!(ui.get_tools().row_count() > 0);
        }
    }

    // 10. Wording checks: Focused -> المركَّز, action context Archive/Trash, dual افتحهما.
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        assert_eq!(i18n::tr("Focused"), "المركَّز");
        assert_eq!(i18n::tr("Move to Focused"), "نقل إلى المركَّز");
        assert_eq!(i18n::tr("Archive"), "الأرشيف");
        assert_eq!(i18n::tr("Trash"), "العناصر المحذوفة");
        assert!(i18n::tr_n(
            "Sync complete. {} message couldn't be found on the server for certain; its changes wait. Open it, then More, to retry or discard them.",
            "Sync complete. {} messages couldn't be found on the server for certain; its changes wait. Open it, then More, to retry or discard them.",
            2
        ).contains("افتحهما"));
        assert!(i18n::tr_n(
            "{} message couldn't be found on the server for certain; its changes wait. Open it, then More, to retry or discard them.",
            "{} messages couldn't be found on the server for certain; its changes wait. Open it, then More, to retry or discard them.",
            2
        ).contains("افتحهما"));
    }
}

#[test]
fn v0625_arabic_rtl_ribbon_mirroring_flyouts_measured_overflow_and_dialogs() {
    use crate::reader;
    use slint::{ComponentHandle, Model};
    i_slint_backend_testing::init_no_event_loop();
    let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);

    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    s.save_config(
        "a",
        &json!({
            "id": "a",
            "email": "me@example.test",
            "provider": "outlook",
            "folders": [
                {"id": "Inbox", "name": "Inbox", "role": "inbox"},
                {"id": "Archive", "name": "Archive", "role": "archive"},
                {"id": "Trash", "name": "Deleted Items", "role": "trash"},
                {"id": "Junk", "name": "Junk Email", "role": "junk"}
            ]
        }),
    )
    .unwrap();
    s.ingest(
        "a",
        "m1",
        json!({
            "folder": "Inbox",
            "subject": "Ribbon \u{202E}Test",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "toRecipients": [{"emailAddress": {"name": "Me", "address": "me@example.test"}}],
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "body": {"content": "Hello"}
        }),
        &[],
    )
    .unwrap();

    let ui = crate::Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    // Verify Slint actually switched its bundled translation to Arabic before
    // measuring ribbon widths and thresholds (not measuring English captions).
    let compose_caption = ui.invoke_caption("Compose".into());
    assert!(
        bidi::has_rtl(compose_caption.as_str()),
        "Slint must render Arabic captions after apply_ui_lang: got {compose_caption:?}"
    );
    assert_ne!(compose_caption.as_str(), "New mail");
    let sweep_caption = ui.invoke_caption("Sweep".into());
    assert!(
        bidi::has_rtl(sweep_caption.as_str()),
        "Sweep caption must be Arabic: got {sweep_caption:?}"
    );
    let mut w = workspace::Workspace::new(reader::Reader::manual(), s.accounts().unwrap()).unwrap();
    w.refresh(&ui).unwrap();
    let (lg, lq) = w.reader.take(reader::Lane::List).unwrap();
    let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
    reader::answer(&mut w, &ui, reader::Lane::List, lg, Ok(ld));
    let (dg, dq) = w.reader.take(reader::Lane::Detail).unwrap();
    let dd = reader::read(&s, dq, dg, &mut None, || false).unwrap();
    reader::answer(&mut w, &ui, reader::Lane::Detail, dg, Ok(dd));

    // 1. RTL flyout anchor aligns menu right edge to button right edge (`x + width - menu_width`).
    assert!(ui.get_rtl());
    let anchored_rtl = ui.invoke_menu_start(900.0, 80.0);
    assert!(
        (anchored_rtl - (900.0 + 80.0 - 216.0)).abs() < 0.01,
        "RTL menu_start must right-align flyout to button: got {anchored_rtl}"
    );
    ui.set_rtl(false);
    assert!(
        (ui.invoke_menu_start(900.0, 80.0) - 900.0).abs() < 0.01,
        "LTR menu_start must left-align flyout to button"
    );
    ui.set_rtl(true);

    // 2. Measured-label overflow at narrow (870px), medium (1180px), and wide (2400px) widths
    //    must keep thresholds strictly monotonic, never exceed ribbon_count, and keep More unclipped.
    for width in [870u32, 1180u32, 1440u32, 2400u32] {
        ui.window().set_size(slint::PhysicalSize::new(width, 740));
        let count = ui.get_ribbon_count();
        let labels = ui.get_ribbon_labels();
        let total = ui.get_ribbon_commands().row_count() as i32;
        assert!(
            count >= 1 && count <= total,
            "width={width}: count={count} out of 1..={total}"
        );
        assert!(
            labels >= 1 && labels <= count,
            "width={width}: labels={labels} out of 1..={count}"
        );
        let thresholds: Vec<f32> = ui.get_ribbon_thresholds().iter().collect();
        assert_eq!(thresholds.len(), 17);
        for pair in thresholds.windows(2) {
            assert!(
                pair[1] >= pair[0],
                "width={width}: ribbon thresholds must be monotonic: {thresholds:?}"
            );
        }
        if labels > 1 {
            let needed = thresholds[(labels - 2) as usize];
            assert!(
                needed <= width as f32,
                "width={width}: {labels} Arabic ribbon labels require {needed}px (> {width}px, would clip More)"
            );
        }
    }

    // 3. New 0.6.25 dialogs work cleanly in Arabic (Sweep, Reply with meeting, Report phishing, Ignore).
    w.command("Sweep", &ui).unwrap();
    assert!(
        ui.get_form_title().as_str().contains("تنظيف"),
        "Sweep title must be Arabic: {:?}",
        ui.get_form_title()
    );
    assert!(ui.get_form_title().as_str().contains("alice@example.test"));
    w.close_form(&ui);

    w.command("Report phishing", &ui).unwrap();
    assert!(ui.get_status().as_str().contains("Microsoft"));
    assert_ne!(
        ui.get_status().as_str(),
        "Report this message to Microsoft as phishing? It will stay in this folder. Reports cannot be undone."
    );
    w.close_form(&ui);

    w.command("Ignore conversation", &ui).unwrap();
    assert_ne!(
        ui.get_status().as_str(),
        "Move this conversation in this folder and future Inbox replies to Trash? You can disable the rule in Rules."
    );
    w.close_form(&ui);

    w.command("Reply with meeting", &ui).unwrap();
    assert!(
        !w.fields[0].value.as_str().contains('\u{202E}'),
        "Reply with meeting must strip RLO from subject"
    );
    let invite_field = w
        .fields
        .iter()
        .find(|f| f.value.as_str().contains("alice@example.test"));
    assert!(
        invite_field.is_some(),
        "Reply with meeting must prefill invitees even when field labels are translated in Arabic"
    );
    w.close_form(&ui);
}

#[test]
fn oauth_sign_in_page_translates_and_sets_rtl_in_arabic() {
    use crate::provider::oauth::{sign_in_page, Outcome};
    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let ok = sign_in_page("Microsoft", Outcome::Received, "");
        assert!(ok.contains("<html lang=en dir=ltr>"), "{ok}");
        assert!(ok.contains("Sign-in received"));
        assert!(ok.contains("Bareed never sees your Microsoft password."));
    }
    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let ok = sign_in_page("Microsoft", Outcome::Received, "");
        assert!(ok.contains("<html lang=ar dir=rtl>"), "{ok}");
        assert!(ok.contains("تم استلام تسجيل الدخول"), "{ok}");
        assert!(ok.contains("يمكنك إغلاق علامة التبويب هذه"), "{ok}");
        assert!(
            ok.contains("لا يطّلع بريد أبدًا على كلمة مرور Microsoft"),
            "{ok}"
        );

        let stopped = sign_in_page("Google", Outcome::Stopped, "access_\u{202E}denied");
        assert!(stopped.contains("<html lang=ar dir=rtl>"));
        assert!(stopped.contains("لم يكتمل تسجيل الدخول"));
        assert!(
            stopped.contains("أفاد Google: <q dir=auto>access_denied</q>"),
            "{stopped}"
        );
        assert!(!stopped.contains('\u{202E}'), "OAuth reason must strip RLO");

        let unknown = sign_in_page("Google", Outcome::Unknown, "");
        assert!(unknown.contains("<html lang=ar dir=rtl>"));
        assert!(unknown.contains("هذه الصفحة ليست جزءًا من عملية تسجيل الدخول الحالية"));

        // Provider-process sign-in errors mapped via `i18n::tr_str` must have Arabic entries.
        for err in [
            "The provider returned no access token.",
            "The provider did not allow Bareed to stay signed in.",
            "Microsoft sign-in isn't available in this build of Bareed yet.",
            "Microsoft sign-in expired. Reconnect this account.",
            "Microsoft did not identify the account.",
            "Microsoft did not share this account's address.",
            "Sign in with Google isn't available in this build yet. Use an app password.",
            "Google sign-in expired. Sign in again.",
            "Google did not grant Gmail access. Sign in again and allow mail access.",
            "Google did not share a verified email address.",
        ] {
            assert_ne!(
                i18n::tr_str(err),
                err,
                "provider sign-in error missing Arabic catalog entry: {err}"
            );
        }
    }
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

/// Seeds a profile whose three messages show the relay warning, the
/// sending-organization note and the path-only note, for screenshots.
#[test]
fn seed_authorship_profile_when_requested() {
    let Some(dir) = std::env::var_os("BAREED_SEED_AUTHORSHIP_DIR") else {
        return;
    };
    let root = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&root).unwrap();
    let s = store::Store::open(&root).unwrap();
    s.set_theme("Light").unwrap();
    s.set_sync_minutes(0).unwrap();
    s.set_language("system").unwrap();
    s.set_hijri_dates(false).unwrap();
    // Nothing is downloaded: the pictures wait for the reader either way.
    s.set_ask_before_pictures(true).unwrap();
    s.save_config(
        "demo",
        &json!({
            "id": "demo",
            "email": "sara.almansour@bareed.example",
            "provider": "imap",
            "imapHost": "mx.bareed.example",
            "folders": [
                {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                {"id": "Sent", "name": "Sent", "role": "sent"},
                {"id": "Junk", "name": "Junk Email", "role": "junk"},
                {"id": "Trash", "name": "Deleted Items", "role": "trash"}
            ]
        }),
    )
    .unwrap();
    let path_only = "mx.bareed.example; spf=pass smtp.mailfrom=harbor-example.test; dmarc=pass header.from=harbor-example.test";
    for (id, subject, date, hints) in [
        (
            "relayed",
            "Your account needs attention",
            "2026-12-14T10:30:00Z",
            json!({"orgs": ["relay-example.onmicrosoft.com"], "hybrid": true, "sfp1501": true}),
        ),
        (
            "organization",
            "Winter offers from Harbor",
            "2026-12-14T09:15:00Z",
            json!({"orgs": ["parent-example.test"]}),
        ),
        (
            "path",
            "Your monthly statement",
            "2026-12-14T08:00:00Z",
            Value::Null,
        ),
        (
            "servers",
            "Your receipt from Harbor",
            "2026-12-14T07:00:00Z",
            Value::Null,
        ),
    ] {
        let evidence = if id == "servers" {
            "mx.bareed.example; spf=pass smtp.mailfrom=bounce@mailer-example.test; dkim=pass header.d=mailer-example.test; dmarc=none header.from=harbor-example.test"
        } else {
            path_only
        };
        let html = r#"<p>Hello Sara,</p><p>Your Harbor account summary is ready.</p><img src="https://cdn.harbor-example.test/hero.png" width="320" height="80">"#;
        s.ingest(
            "demo",
            id,
            json!({
                "folder": "INBOX",
                "subject": subject,
                "from": {"emailAddress": {"name": "Harbor", "address": "noreply@harbor-example.test"}},
                "toRecipients": [{"emailAddress": {"name": "Sara Al-Mansour", "address": "sara.almansour@bareed.example"}}],
                "receivedDateTime": date,
                "isRead": true,
                "hasAttachments": false,
                "categories": [],
                "bodyPreview": "Hello Sara, your Harbor account summary is ready.",
                "body": {"contentType": "html", "content": html},
                "html": html,
                "pictureHtml": html,
                "authHeaders": [{"kind": "auth", "aboveBoundary": true, "value": evidence}],
                "pathHints": hints,
                "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION,
            }),
            &[],
        )
        .unwrap();
    }
}

#[test]
fn scanner_regression_fixtures_catch_all_four_patterns() {
    // 1. Formatted error inside closures: assert ok_or_else and map_err SEPARATELY
    //    (using a non-literal Err(raw) so Err(...) cannot mask a missed map_err).
    let bad_closure = r#"
        fn f(x: Option<&str>, raw: &str) -> Result<(), String> {
            let _ = x.ok_or_else(|| format!("Bad value {}", 1))?;
            Err(raw).map_err(|e| format!("Failed: {e}"))
        }
    "#;
    let found = scan_untranslated_user_strings("fixture.rs", bad_closure, &[]);
    assert!(
        found.iter().any(|v| v.contains("ok_or_else(")),
        "scanner must catch ok_or_else closure error, got: {found:?}"
    );
    assert!(
        found.iter().any(|v| v.contains("map_err(")),
        "scanner must catch map_err closure error, got: {found:?}"
    );
    let good_closure = r#"
        fn f(x: Option<&str>, raw: &str) -> Result<(), String> {
            let _ = x.ok_or_else(|| crate::i18n::tr1("Bad value {}", &1))?;
            Err(raw).map_err(|e| crate::i18n::tr1("Failed: {}", &e))
        }
    "#;
    assert!(
        scan_untranslated_user_strings("fixture.rs", good_closure, &[]).is_empty(),
        "translated closure errors must pass"
    );

    // 2. JSON result messages: assert `"message": format!`, `["note"] = json!(...)`,
    //    AND `"note": var` separately.
    let bad_json = r#"
        fn g(name: &str) -> serde_json::Value {
            let note = "Could not check the Inbox.";
            let mut out = serde_json::json!({"message": format!("Opened {name}."), "note": note});
            out["note"] = serde_json::json!("Saved locally only: too long.");
            out
        }
    "#;
    let found = scan_untranslated_user_strings("fixture.rs", bad_json, &[]);
    assert!(
        found.iter().any(|v| v.contains("JSON \"message\":")),
        "scanner must catch JSON \"message\": format!(...), got: {found:?}"
    );
    assert!(
        found
            .iter()
            .any(|v| v.contains("[\"note\"] = serde_json::json!(")),
        "scanner must catch out[\"note\"] = json!(\"...\"), got: {found:?}"
    );
    assert!(
        found
            .iter()
            .any(|v| v.contains("`note`") && v.contains("\"note\":")),
        "scanner must catch JSON \"note\": var holding untranslated literal, got: {found:?}"
    );
    let good_json = r#"
        fn g(name: &str) -> serde_json::Value {
            let note = crate::i18n::tr("Could not check the Inbox.");
            let mut out = serde_json::json!({"message": crate::i18n::tr1("Opened {}.", name), "note": note});
            out["note"] = serde_json::json!(crate::i18n::tr("Saved locally only."));
            out
        }
    "#;
    assert!(
        scan_untranslated_user_strings("fixture.rs", good_json, &[]).is_empty(),
        "translated JSON messages must pass"
    );

    // 3. Intermediate variables (including `status`, `msg`, `message`, `text`, `note`),
    //    literal assignments, `let note = "..."; Err(note.into())`, and `.unwrap_or(...)`.
    let bad_status_var = r#"
        fn h(count: u64, ui: &Desktop) {
            let (status, done) = (format!("Category renamed. Updated {count} messages."), true);
            if done {
                ui.set_status(status.into());
            }
        }
    "#;
    let found = scan_untranslated_user_strings("fixture.rs", bad_status_var, &[]);
    assert!(
        found
            .iter()
            .any(|v| v.contains("`status`") && v.contains("set_status(")),
        "scanner must catch formatted intermediate status variable, got: {found:?}"
    );
    for var_name in ["status", "msg", "message", "text", "note", "error"] {
        let lit_src = format!(
            "fn h(ui: &Desktop) {{ let {var_name} = \"Operation finished.\"; ui.set_status({var_name}.into()); }}"
        );
        let found = scan_untranslated_user_strings("fixture.rs", &lit_src, &[]);
        assert!(
            found.iter().any(|v| v.contains(&format!("`{var_name}`"))),
            "scanner must catch literal assignment to `{var_name}` fed to set_status, got: {found:?}"
        );
    }
    let bad_error_fmt = r#"
        fn read_perm(e: &str, ui: &Desktop) {
            let error = format!("Could not read picture permission. {e}");
            ui.set_status(error.into());
        }
    "#;
    let found = scan_untranslated_user_strings("fixture.rs", bad_error_fmt, &[]);
    assert!(
        found.iter().any(|v| v.contains("`error`") && v.contains("set_status(")),
        "scanner must catch locally built `error` format! variable passed to set_status, got: {found:?}"
    );
    let bad_json_status = r#"
        fn unblock(address: &str) -> serde_json::Value {
            let status = format!("Unblocked {address}.");
            serde_json::json!({"ok": true, "status": status})
        }
    "#;
    let found = scan_untranslated_user_strings("fixture.rs", bad_json_status, &[]);
    assert!(
        found
            .iter()
            .any(|v| v.contains("`status`") && v.contains("\"status\":")),
        "scanner must catch JSON \"status\": var holding untranslated format!, got: {found:?}"
    );
    let bad_display = r#"
        impl std::fmt::Display for MyLimit {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("The 1,024-sender picture list limit has been reached.")
            }
        }
    "#;
    let found = scan_untranslated_user_strings("fixture.rs", bad_display, &[]);
    assert!(
        found.iter().any(|v| v.contains("f.write_str(")),
        "scanner must catch untranslated Display f.write_str(...) sentence, got: {found:?}"
    );
    let bad_err_note = r#"
        fn err_note() -> Result<(), Box<dyn std::error::Error>> {
            let note = "Could not check the Inbox.";
            Err(note.into())
        }
    "#;
    let found = scan_untranslated_user_strings("fixture.rs", bad_err_note, &[]);
    assert!(
        found
            .iter()
            .any(|v| v.contains("`note`") && v.contains("Err(")),
        "scanner must catch `let note = \"...\"; Err(note.into())`, got: {found:?}"
    );
    let bad_unwrap_or = r#"
        fn u(x: Option<&str>, cancelled: bool) -> &str {
            let _a = x.unwrap_or("Proton rejected this change.");
            x.unwrap_or(if cancelled { "Returned to Drafts." } else { "Message submitted." })
        }
    "#;
    let found = scan_untranslated_user_strings("fixture.rs", bad_unwrap_or, &[]);
    assert!(
        found
            .iter()
            .any(|v| v.contains(".unwrap_or(...)") && v.contains("Proton rejected")),
        "scanner must catch `.unwrap_or(\"...\")`, got: {found:?}"
    );
    assert!(
        found
            .iter()
            .any(|v| v.contains(".unwrap_or(if ...)") && v.contains("Returned to Drafts.")),
        "scanner must catch `.unwrap_or(if ... {{ \"...\" }})`, got: {found:?}"
    );
    assert!(
        found
            .iter()
            .any(|v| v.contains(".unwrap_or(if ...)") && v.contains("Message submitted.")),
        "scanner must catch else branch in `.unwrap_or(if ...)`, got: {found:?}"
    );
    let good_status_var = r#"
        fn h(count: u64, ui: &Desktop) {
            let (status, done) = (crate::i18n::tr_n("Updated {} message.", "Updated {} messages.", count as i64), true);
            if done {
                ui.set_status(status.into());
            }
            let note = crate::i18n::tr("Done.");
            ui.set_status(note.into());
        }
    "#;
    assert!(
        scan_untranslated_user_strings("fixture.rs", good_status_var, &[]).is_empty(),
        "translated intermediate status variables must pass"
    );

    // 4. Dynamic translation paths (const identifiers + if/match branches) AND negative
    //    catalog fixture proving a dynamic path with no .po entry is flagged as missing.
    let dyn_src = r#"
        const MY_ERR: &str = "Dynamic constant error without catalog entry";
        fn k(flag: bool) -> &'static str {
            let _ = crate::i18n::tr(MY_ERR);
            crate::i18n::tr(if flag { "Branch A" } else { "Branch B" })
        }
    "#;
    let mut consts = BTreeMap::new();
    collect_string_consts_from_src(dyn_src, "fixture", &mut consts);
    let keys: BTreeSet<String> = extract_rust_tr_keys_with_consts(dyn_src, &consts)
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert!(
        keys.contains("Dynamic constant error without catalog entry"),
        "must resolve const path: {keys:?}"
    );
    assert!(
        keys.contains("Branch A"),
        "must extract if-branch literal A: {keys:?}"
    );
    assert!(
        keys.contains("Branch B"),
        "must extract else-branch literal B: {keys:?}"
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let po_entries =
        parse_po_file(&root.join("assets/translations/ar/LC_MESSAGES/bareed-desktop.po"));
    let po_keys: BTreeSet<&str> = po_entries.iter().map(|e| e.msgid.as_str()).collect();
    let missing_dynamic: Vec<&String> = keys
        .iter()
        .filter(|k| !po_keys.contains(k.as_str()))
        .collect();
    assert!(
        missing_dynamic.iter().any(|k| k.as_str() == "Dynamic constant error without catalog entry"),
        "negative dynamic-path fixture must be flagged as missing from .po catalog: {missing_dynamic:?}"
    );
}

#[test]
fn review_round_25aaf61_fixes_all_twelve_items() {
    use crate::reader;
    use slint::{ComponentHandle, Model};
    i_slint_backend_testing::init_no_event_loop();
    let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);

    // LOW 12: Arabic combining marks must NOT count as strong LTR.
    for cp in (0x0610..=0x061A)
        .chain(0x064B..=0x065F)
        .chain(std::iter::once(0x0670))
        .chain(0x06D6..=0x06ED)
    {
        if let Some(c) = char::from_u32(cp) {
            assert!(
                !bidi::is_strong_ltr(c),
                "Arabic combining mark U+{cp:04X} must not be strong LTR"
            );
        }
    }
    assert_eq!(
        bidi::first_strong_dir("\u{0670}\u{064E}مرحبا"),
        bidi::TextDir::Rtl,
        "combining marks before Arabic must resolve RTL, not LTR"
    );
    assert_eq!(
        bidi::first_strong_dir("\u{0670}\u{064E}123"),
        bidi::TextDir::Neutral,
        "combining marks + digits alone must stay neutral"
    );

    // MEDIUM 6: dir="auto" resolved ONCE per enclosing auto element, neutral -> LTR,
    // and CSS `direction: rtl|ltr` honored in pictures.rs, pictures/mail.rs, and mime.rs.
    let auto_html = r#"<div dir="auto"><p>مرحبا بالعالم</p><img src="https://example.test/a.png"><p>Second English paragraph</p></div>"#;
    let blocks = pictures::bidi_blocks(auto_html).expect("auto blocks in pictures.rs");
    assert!(!blocks.is_empty());
    assert!(
        blocks.iter().all(|b| b.is_rtl()),
        "all fragments inside <div dir=auto> starting with Arabic must share RTL: {:?}",
        blocks.iter().map(|b| b.is_rtl()).collect::<Vec<_>>()
    );
    let auto_img_first =
        r#"<div dir="auto"><img src="https://example.test/a.png"><p>مرحبا بالعالم</p></div>"#;
    let blocks = pictures::bidi_blocks(auto_img_first).expect("img-first auto blocks");
    assert!(
        blocks.iter().all(|b| b.is_rtl()),
        "image preceding Arabic text in same <div dir=auto> must inherit resolved RTL"
    );
    let neutral_auto = r#"<div dir="auto"><p>12345 !!!</p></div>"#;
    let blocks = pictures::bidi_blocks(neutral_auto).expect("neutral auto blocks");
    assert!(
        blocks.iter().all(|b| !b.is_rtl()),
        "neutral <div dir=auto> must fall back to LTR per HTML spec even in Arabic UI"
    );
    let css_rtl_html = r#"<div style="color: #222; direction: rtl"><p>Hello world</p></div>"#;
    let blocks = pictures::bidi_blocks(css_rtl_html).expect("css direction rtl");
    assert!(
        blocks[0].is_rtl(),
        "CSS direction:rtl must override English text in pictures.rs"
    );
    assert_eq!(
        crate::provider::mime::document_dir(
            r#"<html style="direction: rtl"><body>Hi</body></html>"#
        ),
        Some("rtl"),
        "mime::document_dir must honor CSS direction:rtl"
    );
    assert_eq!(
        crate::provider::mime::document_dir(
            r#"<body style="direction: ltr !important" dir="rtl">مرحبا</body>"#
        ),
        Some("ltr"),
        "mime::document_dir must let inline CSS direction override dir attribute"
    );
    // Structured table path (pictures/mail.rs): dir="auto" + CSS direction:rtl.
    let mail_auto = r#"<table><tr><td><div dir="auto"><img src="https://example.test/x.png"><p>مرحبا</p><p>Follow-up</p></div></td></tr></table>"#;
    let mail_blocks = pictures::mail::layout(mail_auto).expect("mail::layout auto");
    assert!(
        mail_blocks.iter().all(|b| b.is_rtl()),
        "pictures/mail.rs must resolve dir=auto once per enclosing element for text and images"
    );
    let mail_neutral =
        r#"<table><tr><td><div dir="auto"><p>2026-12-14</p></div></td></tr></table>"#;
    let mail_blocks = pictures::mail::layout(mail_neutral).expect("mail::layout neutral auto");
    assert!(
        mail_blocks.iter().all(|b| !b.is_rtl()),
        "pictures/mail.rs neutral dir=auto must resolve to LTR even in Arabic UI"
    );
    let mail_css_table =
        r#"<table style="direction: rtl"><tr><td>Left</td><td>Right</td></tr></table>"#;
    let mail_blocks = pictures::mail::layout(mail_css_table).expect("mail::layout css table");
    let rows = pictures::mail::rows(mail_blocks);
    assert_eq!(rows.len(), 1);
    let first_cell = &pictures::mail::texts(&rows[0])[0];
    assert_eq!(
        first_cell.label.as_str(),
        "Right",
        "CSS direction:rtl table must reverse column order"
    );

    // LOW 11: Undo icon has an RTL variant in desktop.slint.
    let ui = crate::Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    let undo_rtl = ui.global::<crate::Toolbar>().invoke_lookup("Undo".into());
    ui.global::<crate::Dir>().set_rtl(false);
    let undo_ltr = ui.global::<crate::Toolbar>().invoke_lookup("Undo".into());
    assert_ne!(
        undo_rtl.icon, undo_ltr.icon,
        "Undo icon must switch to undo-rtl.svg in RTL"
    );
    ui.global::<crate::Dir>().set_rtl(true);

    // HIGH 1, HIGH 2, MEDIUM 3, MEDIUM 4, MEDIUM 7, LOW 9 via a live Arabic Workspace.
    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    s.save_config(
        "a",
        &json!({
            "id": "a",
            "email": "me@example.test",
            "provider": "outlook",
            "folders": [
                {"id": "inbox-id", "name": "Inbox", "role": "inbox"},
                {"id": "archive-id", "name": "Archive", "role": "archive"},
                {"id": "trash-id", "name": "Deleted Items", "role": "trash"},
                {"id": "custom-id", "name": "Archive", "role": ""}
            ]
        }),
    )
    .unwrap();
    s.ingest(
        "a",
        "m1",
        json!({
            "folder": "inbox-id",
            "subject": "Project Alpha",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
            "toRecipients": [{"emailAddress": {"name": "Me", "address": "me@example.test"}}],
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "body": {"content": "Hello\nمرحبا"},
            "pendingPurge": "job-1"
        }),
        &[],
    )
    .unwrap();

    // MEDIUM 4: "Waiting to delete" list preview & rule display names & "Folder already exists."
    let list_entries = s
        .mail("a", "inbox-id", "", 0, false, false, &|| false)
        .unwrap();
    assert_eq!(list_entries[0].preview, i18n::tr("Waiting to delete"));
    assert_ne!(list_entries[0].preview, "Waiting to delete");
    let sweep_rule = json!({"name": "Sweep: alice@example.test (Keep latest)", "sweep": {"sender": "alice@example.test", "scope": "Keep latest"}});
    let shown_sweep = store::display_rule_name(&sweep_rule);
    assert!(
        shown_sweep.contains("تنظيف:"),
        "Sweep rule display name must be Arabic: {shown_sweep}"
    );
    assert!(
        shown_sweep.contains(i18n::tr("Keep latest")),
        "Sweep scope must be Arabic: {shown_sweep}"
    );
    let ignore_rule = json!({"name": "Ignore: Hello", "ignore": true});
    let shown_ignore = store::display_rule_name(&ignore_rule);
    assert!(
        shown_ignore.contains("تجاهل:"),
        "Ignore rule display name must be Arabic: {shown_ignore}"
    );
    // "Folder already exists." matches catalog in Arabic.
    let dup_err = s
        .change_folders("a", None, Some("Inbox"))
        .unwrap_err()
        .to_string();
    assert_eq!(dup_err, i18n::tr("Folder already exists."));
    assert_ne!(dup_err, "Folder already exists");

    // MEDIUM 3: Typed TerminalError stops rename_retry in Arabic (no English string matching).
    let missing_err =
        crate::jobs::execute(&s, "missing-acct", json!({"op": "continue-rename"})).unwrap_err();
    assert_ne!(
        missing_err.to_string(),
        "Account not found",
        "error display must be Arabic"
    );
    assert!(
        missing_err.downcast_ref::<store::TerminalError>().is_some(),
        "removed-account error must downcast to store::TerminalError"
    );
    assert!(crate::rename_retry(missing_err.as_ref(), 0).is_none());

    // HIGH 1: search_index_ready reruns active search and keeps search_incomplete until result arrives.
    let mut w = workspace::Workspace::new(reader::Reader::manual(), s.accounts().unwrap()).unwrap();
    ui.set_search("Project".into());
    ui.set_search_incomplete(true);
    w.search_index_ready(&ui);
    assert!(
        ui.get_search_incomplete(),
        "search_incomplete must stay true until the refreshed search response arrives"
    );
    let (lg, lq) = w
        .reader
        .take(reader::Lane::List)
        .expect("search_index_ready must queue a fresh search");
    let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
    reader::answer(&mut w, &ui, reader::Lane::List, lg, Ok(ld));
    assert!(
        !ui.get_search_incomplete(),
        "generation-checked search refresh must clear search_incomplete once v2 is ready"
    );
    ui.set_search("".into());
    w.refresh(&ui).unwrap();
    let (lg, lq) = w.reader.take(reader::Lane::List).unwrap();
    let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
    reader::answer(&mut w, &ui, reader::Lane::List, lg, Ok(ld));
    let (dg, dq) = w.reader.take(reader::Lane::Detail).unwrap();
    let dd = reader::read(&s, dq, dg, &mut None, || false).unwrap();
    reader::answer(&mut w, &ui, reader::Lane::Detail, dg, Ok(dd));

    // LOW 9: retranslate keeps existing body_blocks until new ones replace them (no blank flash).
    ui.set_body_blocks(workspace::model(vec![crate::BodyBlock::default()]));
    w.retranslate(&ui).unwrap();
    assert_eq!(
        ui.get_body_blocks().row_count(),
        1,
        "retranslate must keep body_blocks before detail arrives"
    );
    let (lg, lq) = w.reader.take(reader::Lane::List).unwrap();
    let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
    reader::answer(&mut w, &ui, reader::Lane::List, lg, Ok(ld));
    let (dg, dq) = w.reader.take(reader::Lane::Detail).unwrap();
    let dd = reader::read(&s, dq, dg, &mut None, || false).unwrap();
    reader::answer(&mut w, &ui, reader::Lane::Detail, dg, Ok(dd));
    assert!(
        ui.get_body_blocks().row_count() >= 1,
        "retranslated detail must populate body_blocks cleanly"
    );

    // HIGH 2: search_scope stays canonical ("This folder" / "All folders") while Slint translates it.
    assert_eq!(ui.get_search_scope().as_str(), "This folder");
    ui.set_search_scope("All folders".into());
    w.retranslate(&ui).unwrap();
    assert_eq!(ui.get_search_scope().as_str(), "All folders");
    let (lg, lq) = w.reader.take(reader::Lane::List).unwrap();
    let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
    reader::answer(&mut w, &ui, reader::Lane::List, lg, Ok(ld));
    let (dg, dq) = w.reader.take(reader::Lane::Detail).unwrap();
    let dd = reader::read(&s, dq, dg, &mut None, || false).unwrap();
    reader::answer(&mut w, &ui, reader::Lane::Detail, dg, Ok(dd));

    // MEDIUM 7: Move, Sweep, and Quick step dialogs show localized system folder names,
    // keep custom folder names verbatim, and submit canonical folder IDs.
    w.command("Move", &ui).unwrap();
    let move_choices: Vec<String> = w.fields[0].choices.iter().map(|s| s.to_string()).collect();
    let move_keys: Vec<String> = w.fields[0]
        .choice_keys
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(
        move_choices.contains(&i18n::tr("Archive").to_owned()),
        "system Archive must display Arabic in Move dialog: {move_choices:?}"
    );
    assert!(
        move_choices.contains(&i18n::tr("Trash").to_owned()),
        "system Trash must display Arabic in Move dialog: {move_choices:?}"
    );
    assert!(
        move_choices.contains(&"Archive".to_owned()),
        "custom roleless folder named 'Archive' must stay verbatim in Move dialog: {move_choices:?}"
    );
    assert!(move_keys.contains(&"archive-id".to_owned()));
    assert!(move_keys.contains(&"custom-id".to_owned()));
    workspace::change_field(&mut w.fields, 0, "custom-id".into(), ui.get_fields());
    let job = w.submit("Apply", &ui).unwrap().unwrap();
    assert_eq!(
        job["body"]["value"], "custom-id",
        "Move must submit canonical custom folder ID"
    );
    w.close_form(&ui);

    // Quick step editor shows localized Trash and submits canonical folder ID.
    w.command("Manage quick steps", &ui).unwrap();
    let qs_choices: Vec<String> = w.fields[2].choices.iter().map(|s| s.to_string()).collect();
    assert!(qs_choices.contains(&i18n::tr("Trash").to_owned()));
    assert!(qs_choices.contains(&"Archive".to_owned()));
    workspace::change_field(&mut w.fields, 0, "File it".into(), ui.get_fields());
    workspace::change_field(&mut w.fields, 2, "trash-id".into(), ui.get_fields());
    let qs_job = w.submit("Save", &ui).unwrap().unwrap();
    assert_eq!(qs_job["body"]["destination"], "trash-id");
    w.close_form(&ui);

    // Sweep dialog shows localized Trash and submits canonical folder ID.
    w.command("Sweep", &ui).unwrap();
    let sw_choices: Vec<String> = ui
        .get_sweep_destinations()
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(
        sw_choices.contains(&i18n::tr("Trash").to_owned()),
        "Sweep destinations must show localized Trash: {sw_choices:?}"
    );
    assert!(
        sw_choices.contains(&"Archive".to_owned()),
        "Sweep destinations must show custom Archive: {sw_choices:?}"
    );
    w.sweep_change("server-dest", "archive-id", &ui);
    w.sweep_change("local-dest", "archive-id", &ui);
    let sw_job = w.submit("Sweep", &ui).unwrap().unwrap();
    assert_eq!(sw_job["body"]["destination"], "archive-id");
    w.close_form(&ui);

    // LOW 10: Graph skipped-attachment notes wrap attachment name in FSI..PDI (isolate_auto).
    let isolated = bidi::isolate_auto(
        "invoice\u{202E}fdp.exe"
            .chars()
            .filter(|&c| !c.is_control() && !bidi::is_bidi_control(c))
            .collect::<String>()
            .as_str(),
    );
    let note = i18n::tr1(
        "{} is an attached Outlook item. Open it in Outlook on the web.",
        &isolated,
    );
    assert!(note.contains(bidi::FSI) && note.contains(bidi::PDI));
    assert!(!note.contains('\u{202E}'));
}

#[test]
fn v0627_gmail_archive_arabic_inbox_already_in_all_mail_partial_and_unavailable_lookup() {
    use crate::reader;
    i_slint_backend_testing::init_no_event_loop();
    let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);

    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    s.save_config(
        "g",
        &json!({
            "id": "g",
            "email": "me@gmail.example",
            "provider": "imap",
            "imapHost": "127.0.0.1",
            "imapPort": 1,
            "folders": [
                {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                {"id": "[Gmail]/All Mail", "name": "All Mail", "role": "all"},
                {"id": "Work", "name": "Work", "role": "label", "virtual": true},
                {"id": "[Gmail]/Trash", "name": "Trash", "role": "trash"}
            ]
        }),
    )
    .unwrap();
    s.ingest(
        "g",
        "in1",
        json!({
            "folder": "INBOX",
            "subject": "From Inbox",
            "from": {"emailAddress": {"name": "Ann", "address": "ann@example.test"}},
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "remote": "[\"INBOX\",1,10]",
            "body": {"content": "Hi"}
        }),
        &[],
    )
    .unwrap();
    s.ingest(
        "g",
        "all1",
        json!({
            "folder": "[Gmail]/All Mail",
            "subject": "Already Archived",
            "from": {"emailAddress": {"name": "Bo", "address": "bo@example.test"}},
            "receivedDateTime": "2026-12-10T11:00:00Z",
            "remote": "[\"[Gmail]/All Mail\",1,20]",
            "body": {"content": "Done"}
        }),
        &[],
    )
    .unwrap();
    s.ingest(
        "g",
        "lbl1",
        json!({
            "folder": "Work",
            "subject": "In Label Only",
            "from": {"emailAddress": {"name": "Cy", "address": "cy@example.test"}},
            "receivedDateTime": "2026-12-10T12:00:00Z",
            "remote": "[\"Work\",1,30]",
            "internetMessageId": "<lbl1@example.test>",
            "body": {"content": "Label"}
        }),
        &[],
    )
    .unwrap();

    let ui = crate::Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    let mut w = workspace::Workspace::new(reader::Reader::manual(), s.accounts().unwrap()).unwrap();

    let drain = |w: &mut workspace::Workspace, ui: &crate::Desktop| {
        if let Some((lg, lq)) = w.reader.take(reader::Lane::List) {
            let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
            reader::answer(w, ui, reader::Lane::List, lg, Ok(ld));
        }
        if let Some((dg, dq)) = w.reader.take(reader::Lane::Detail) {
            let dd = reader::read(&s, dq, dg, &mut None, || false).unwrap();
            reader::answer(w, ui, reader::Lane::Detail, dg, Ok(dd));
        }
    };

    // 1. Inbox archive queues an archiveAll move to [Gmail]/All Mail.
    w.refresh(&ui).unwrap();
    drain(&mut w, &ui);
    let job = w
        .command("Archive", &ui)
        .unwrap()
        .expect("Inbox archive produces job");
    assert_eq!(job["body"]["value"], "[Gmail]/All Mail");
    assert_eq!(job["body"]["archiveAll"], true);
    assert_eq!(job["body"]["inbox"], "INBOX");

    // 2. Already in All Mail sets the translated Arabic status and produces no job.
    use slint::Model;
    let all_idx = (0..ui.get_folders().row_count())
        .find(|&idx| {
            ui.get_folders()
                .row_data(idx)
                .is_some_and(|n| n.name.as_str() == i18n::tr("All Mail"))
        })
        .expect("All Mail folder must appear in Arabic folder rail");
    w.pick_folder(all_idx, &ui).unwrap();
    drain(&mut w, &ui);
    let already = w.command("Archive", &ui).unwrap();
    assert!(already.is_none());
    assert_eq!(
        ui.get_status().as_str(),
        i18n::tr("This message is already in All Mail.")
    );
    assert_ne!(
        ui.get_status().as_str(),
        "This message is already in All Mail."
    );

    // 3. Unavailable Inbox lookup (label message only, unreachable IMAP) returns Arabic error.
    let unavail = crate::jobs::execute(
        &s,
        "g",
        json!({"op": "archive-inbox", "messages": ["lbl1"]}),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        unavail,
        i18n::tr("Could not check the Inbox for messages selected outside it. Check your connection and try again.")
    );
    assert_ne!(
        unavail,
        "Could not check the Inbox for messages selected outside it. Check your connection and try again."
    );

    // 4. Partial success (1 Inbox message + 1 label message whose lookup fails) returns Arabic plural + note.
    let partial = crate::jobs::execute(
        &s,
        "g",
        json!({"op": "archive-inbox", "messages": ["in1", "lbl1"]}),
    )
    .unwrap();
    assert_eq!(partial["messages"], 1);
    let note = partial["note"].as_str().unwrap();
    assert!(
        note.contains(i18n::tr("Could not check the Inbox for messages selected outside it. Check your connection and try again.")),
        "partial archive note must include Arabic connection warning: {note}"
    );
    assert!(
        note.contains(&i18n::tr_n(
            "Queued for archive: {}.",
            "Queued for archive: {}.",
            1
        )),
        "partial archive note must use Arabic plural for queued count: {note}"
    );
    assert!(!note.contains("Queued for archive:"));
}

#[test]
fn review_round_972471e_rule_editor_picture_retranslate_css_bdi_marks_upgrade_and_all_mail() {
    use crate::reader;
    use slint::Model;
    i_slint_backend_testing::init_no_event_loop();
    let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);

    // LOW 7: Extended Arabic combining marks (U+0898–089F, U+08CA–08E1, U+08E3–08FF)
    // including U+08F0 must NOT count as strong LTR.
    for cp in (0x0898..=0x089F)
        .chain(0x08CA..=0x08E1)
        .chain(0x08E3..=0x08FF)
    {
        if let Some(c) = char::from_u32(cp) {
            assert!(
                !bidi::is_strong_ltr(c),
                "Extended Arabic combining mark U+{cp:04X} must not be strong LTR"
            );
        }
    }
    assert_eq!(
        bidi::first_strong_dir("\u{08F0}مرحبا"),
        bidi::TextDir::Rtl,
        "U+08F0 before Arabic must resolve RTL"
    );
    assert_eq!(
        bidi::first_strong_dir("\u{08F0}123"),
        bidi::TextDir::Neutral,
        "U+08F0 + digits alone must stay neutral"
    );

    // LOW 9: format_folder_name translates role="all" to Arabic "All Mail".
    assert_eq!(
        i18n::format_folder_name("[Gmail]/All Mail", "All Mail", "all"),
        i18n::tr("All Mail")
    );
    assert_ne!(
        i18n::format_folder_name("[Gmail]/All Mail", "All Mail", "all"),
        "All Mail"
    );

    // MEDIUM 6: Case-insensitive CSS property names in pictures/mail.rs AND
    // explicit `<bdi dir="rtl">` inside RTL content must stay RTL (not become Auto/LTR).
    let css_upper =
        r#"<table style="DIRECTION: RTL"><tr><td>First</td><td>Second</td></tr></table>"#;
    let mail_blocks = pictures::mail::layout(css_upper).expect("uppercase CSS direction table");
    let rows = pictures::mail::rows(mail_blocks);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        pictures::mail::texts(&rows[0])[0].label.as_str(),
        "Second",
        "uppercase CSS `DIRECTION: RTL` must reverse table columns"
    );
    let bdi_explicit =
        r#"<table><tr><td><div dir="rtl"><bdi dir="rtl">Hello world</bdi></div></td></tr></table>"#;
    let bdi_blocks = pictures::mail::layout(bdi_explicit).expect("explicit bdi dir=rtl");
    assert!(
        bdi_blocks.iter().all(|b| b.is_rtl()),
        "explicit <bdi dir=\"rtl\"> inside RTL container must stay RTL, not turn into auto/LTR"
    );

    // LOW 8: Pre-upgrade brief with literal "Waiting to delete" and no pendingPurge marker
    // is migrated on Store::open when its Mail record has pendingPurge.
    let upgrade_dir = tempfile::tempdir().unwrap();
    {
        let s = store::Store::open(upgrade_dir.path()).unwrap();
        s.save_config(
            "u",
            &json!({
                "id": "u",
                "email": "u@example.test",
                "provider": "imap",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }),
        )
        .unwrap();
        for (idx, (id, purging)) in [("p1", true), ("n1", false), ("p2", true), ("p3", true)]
            .into_iter()
            .enumerate()
        {
            let mut msg = json!({
                "folder": "INBOX",
                "subject": format!("Subject {id}"),
                "from": {"emailAddress": {"name": "Ann", "address": "ann@example.test"}},
                "receivedDateTime": format!("2026-12-10T10:0{idx}:00Z"),
                "body": {"content": format!("Body {id}")}
            });
            if purging {
                msg["pendingPurge"] = json!(format!("job-{idx}"));
            }
            s.ingest("u", id, msg, &[]).unwrap();
            if purging {
                // Rewrite the brief to simulate a pre-upgrade cache (no pendingPurge bool, English preview)
                // and remove the one-time migration marker so background maintenance runs the upgrade.
                s.simulate_legacy_pending_purge_brief("u", id).unwrap();
            }
        }
    }
    {
        let reopened = store::Store::open(upgrade_dir.path()).unwrap();
        // Store::open must NOT eagerly scan/migrate briefs on startup.
        assert!(
            !reopened.pending_purge_briefs_migrated().unwrap(),
            "Store::open must defer pending-purge brief migration to background maintenance"
        );
        let before = reopened
            .mail("u", "INBOX", "", 0, false, false, &|| false)
            .unwrap();
        for id in ["p1", "p2", "p3"] {
            let preview = before.iter().find(|e| e.id == id).unwrap().preview.as_str();
            assert_eq!(
                preview, "Waiting to delete",
                "Store::open must return without scanning or rewriting legacy brief {id}"
            );
        }
        // Bounded first batch processes 2 of the 4 briefs without writing the completion marker.
        assert!(
            !reopened
                .migrate_pending_purge_briefs_in(2, 1, &|| false)
                .unwrap(),
            "first bounded batch must pause before reaching the end"
        );
        assert!(
            !reopened.pending_purge_briefs_migrated().unwrap(),
            "completion marker must NOT be written until all batches succeed"
        );
        // Cancelled run must pause cleanly without writing the completion marker.
        assert!(
            !reopened
                .migrate_pending_purge_briefs_in(2, 1, &|| true)
                .unwrap(),
            "cancelled migration must stop without completing"
        );
        assert!(
            !reopened.pending_purge_briefs_migrated().unwrap(),
            "cancelled migration must not write completion marker"
        );
        // Remaining batches finish and write the completion marker.
        assert!(
            reopened.migrate_pending_purge_briefs(&|| false).unwrap(),
            "background migration must finish remaining batches"
        );
        assert!(
            reopened.pending_purge_briefs_migrated().unwrap(),
            "completion marker must be written once all batches succeed"
        );
        let entries = reopened
            .mail("u", "INBOX", "", 0, false, false, &|| false)
            .unwrap();
        let by_id: std::collections::BTreeMap<&str, &str> = entries
            .iter()
            .map(|e| (e.id.as_str(), e.preview.as_str()))
            .collect();
        for id in ["p1", "p2", "p3"] {
            assert_eq!(
                by_id[id],
                i18n::tr("Waiting to delete"),
                "upgraded pending-purge brief {id} must translate dynamically in Arabic"
            );
        }
        assert_eq!(
            by_id["n1"], "Body n1",
            "non-purging brief must keep its preview"
        );
    }

    // HIGH 2: Rule editor uses mapped localized folder choices with canonical IDs for move rules,
    // preserves free text for categorize rules, and passes the ID to move_action (preserving archiveAll).
    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    s.save_config(
        "g",
        &json!({
            "id": "g",
            "email": "me@gmail.example",
            "provider": "imap",
            "folders": [
                {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                {"id": "[Gmail]/All Mail", "name": "All Mail", "role": "all"},
                {"id": "custom-all", "name": "All Mail", "role": ""}
            ]
        }),
    )
    .unwrap();
    let rule_id = s
        .save_item(
            "g",
            "Rules",
            json!({
                "name": "Archive receipts",
                "mode": "all",
                "enabled": true,
                "stop": false,
                "exceptions": [],
                "conditions": [{"field": "subject", "op": "contains", "value": "receipt"}],
                "actions": [{"type": "move", "value": "[Gmail]/All Mail", "archiveAll": true}]
            }),
        )
        .unwrap();
    let html = r#"<table><tr><td><img src="https://example.test/hero.png" width="40" height="20"></td><td><p>12345</p></td></tr></table>"#;
    s.ingest(
        "g",
        "pic1",
        json!({
            "folder": "INBOX",
            "subject": "Newsletter",
            "from": {"emailAddress": {"name": "News", "address": "news@example.test"}},
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "html": html,
            "pictureHtml": html,
            "pictureKey": "pk-1",
            "body": {"content": "12345"}
        }),
        &[],
    )
    .unwrap();

    let ui = crate::Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    let mut w = workspace::Workspace::new(reader::Reader::manual(), s.accounts().unwrap()).unwrap();
    let drain = |w: &mut workspace::Workspace, ui: &crate::Desktop| {
        if let Some((lg, lq)) = w.reader.take(reader::Lane::List) {
            let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
            reader::answer(w, ui, reader::Lane::List, lg, Ok(ld));
        }
        if let Some((dg, dq)) = w.reader.take(reader::Lane::Detail) {
            let dd = reader::read(&s, dq, dg, &mut None, || false).unwrap();
            reader::answer(w, ui, reader::Lane::Detail, dg, Ok(dd));
        }
    };

    // Edit existing move rule: Field 5 shows Arabic "All Mail" for role="all" and verbatim "All Mail" for custom.
    w.command("Rules", &ui).unwrap();
    drain(&mut w, &ui);
    assert_eq!(w.selected_id(), rule_id);
    w.command("Edit", &ui).unwrap();
    let rule_choices: Vec<String> = w.fields[5].choices.iter().map(|s| s.to_string()).collect();
    assert!(
        rule_choices.contains(&i18n::tr("All Mail").to_owned()),
        "Edit move rule must show translated system All Mail: {rule_choices:?}"
    );
    assert!(
        rule_choices.contains(&"All Mail".to_owned()),
        "Edit move rule must keep custom roleless folder verbatim: {rule_choices:?}"
    );
    assert_eq!(w.fields[5].value_key.as_str(), "[Gmail]/All Mail");
    let saved = w.submit("Save", &ui).unwrap().unwrap();
    assert_eq!(
        saved["body"]["actions"][0],
        json!({"type": "move", "value": "[Gmail]/All Mail", "archiveAll": true}),
        "Edit rule must pass canonical folder ID to move_action and preserve archiveAll"
    );
    w.close_form(&ui);

    // New rule: switching Action -> "move" turns Field 5 into mapped folder choices;
    // switching Action -> "categorize" restores free text.
    w.command("New", &ui).unwrap();
    assert_eq!(w.fields[5].choices.row_count(), 0);
    w.edit_field(4, "move".into(), &ui);
    assert!(
        w.fields[5].choices.row_count() >= 3,
        "Action=move must populate mapped folder choices"
    );
    w.edit_field(5, "[Gmail]/All Mail".into(), &ui);
    w.edit_field(0, "Archive newsletters".into(), &ui);
    assert_eq!(
        w.submit("Save", &ui).unwrap_err().to_string(),
        i18n::tr("Enter a value.")
    );
    w.edit_field(3, "*Newsletter*".into(), &ui);
    let created = w.submit("Save", &ui).unwrap().unwrap();
    assert_eq!(
        created["body"]["actions"][0],
        json!({"type": "move", "value": "[Gmail]/All Mail", "archiveAll": true})
    );
    w.edit_field(4, "categorize".into(), &ui);
    assert_eq!(
        w.fields[5].choices.row_count(),
        0,
        "Action=categorize must keep free text"
    );
    w.edit_field(5, "VIP".into(), &ui);
    let cat_rule = w.submit("Save", &ui).unwrap().unwrap();
    assert_eq!(
        cat_rule["body"]["actions"][0],
        json!({"type": "categorize", "value": "VIP"})
    );
    w.close_form(&ui);

    // HIGH 3: Picture flash on retranslate — structured message with decoded images must NOT
    // revert to text-only interim blocks when retranslate runs and Detail arrives before pictures.
    w.command("Mail", &ui).unwrap();
    drain(&mut w, &ui);
    let job = pictures::Request {
        prepared: pictures::layout(html).expect("structured layout"),
        account: "g".into(),
        id: "pic1".into(),
        sender: "news@example.test".into(),
        once: false,
        html: html.into(),
        files: json!([]),
        generation: 1,
        picture_generation: 0,
        selection: 0,
        policy: Default::default(),
    };
    pictures::render_granted_fixture(&mut w, &ui, job);
    let has_decoded_picture = |ui: &crate::Desktop| -> bool {
        let blocks = ui.get_body_blocks();
        (0..blocks.row_count()).any(|r| {
            let b = blocks.row_data(r).unwrap();
            b.picture.size().width > 0
                || pictures::mail::items(&b)
                    .iter()
                    .any(|i| i.picture.size().width > 0)
        })
    };
    assert!(
        has_decoded_picture(&ui),
        "fixture must render a decoded picture"
    );
    assert!(w.picture_version.is_some());

    // Switch language to English and call retranslate; drain List + Detail (which calls install_interim!).
    i18n::set_lang(i18n::Lang::En);
    i18n::apply_ui_lang(&ui);
    w.retranslate(&ui).unwrap();
    assert!(
        has_decoded_picture(&ui),
        "retranslate must keep decoded pictures visible before Detail arrives"
    );
    drain(&mut w, &ui);
    assert!(
        has_decoded_picture(&ui),
        "Detail + install_interim during retranslate must NOT replace decoded pictures with interim text"
    );
    // Delivering the re-rendered pictures updates cleanly (with new English direction on neutral text).
    let job_en = pictures::Request {
        prepared: pictures::layout(html).expect("structured layout in English"),
        account: "g".into(),
        id: "pic1".into(),
        sender: "news@example.test".into(),
        once: false,
        html: html.into(),
        files: json!([]),
        generation: 2,
        picture_generation: 0,
        selection: 0,
        policy: Default::default(),
    };
    pictures::render_granted_fixture(&mut w, &ui, job_en);
    assert!(
        has_decoded_picture(&ui),
        "re-rendered decoded pictures must be installed"
    );
}

#[test]
fn review_round_1cd2a73_retranslate_clears_stale_blocks_on_oversized_html() {
    use crate::reader;
    use slint::Model;
    i_slint_backend_testing::init_no_event_loop();
    let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);

    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    s.save_config(
        "g",
        &json!({
            "id": "g",
            "email": "me@example.test",
            "provider": "imap",
            "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
        }),
    )
    .unwrap();
    let initial_html = r#"<table><tr><td><img src="https://example.test/hero.png" width="40" height="20"></td><td><p>Original structured mail</p></td></tr></table>"#;
    s.merge_remote(
        "g",
        "r1",
        &json!({
            "folder": "INBOX",
            "subject": "Newsletter",
            "from": {"emailAddress": {"name": "News", "address": "news@example.test"}},
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "html": initial_html,
            "pictureHtml": initial_html,
            "body": {"content": "Original structured mail"}
        }),
        &[],
    )
    .unwrap();
    let msg_id = s.remote_id("g", "r1").unwrap().unwrap();

    let ui = crate::Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    let mut w = workspace::Workspace::new(reader::Reader::manual(), s.accounts().unwrap()).unwrap();
    let drain = |w: &mut workspace::Workspace, ui: &crate::Desktop| -> Option<pictures::Request> {
        let mut job = None;
        if let Some((lg, lq)) = w.reader.take(reader::Lane::List) {
            let ld = reader::read(&s, lq, lg, &mut None, || false).unwrap();
            reader::answer(w, ui, reader::Lane::List, lg, Ok(ld));
        }
        if let Some((dg, dq)) = w.reader.take(reader::Lane::Detail) {
            let dd = reader::read(&s, dq, dg, &mut job, || false).unwrap();
            reader::answer(w, ui, reader::Lane::Detail, dg, Ok(dd));
        }
        job
    };

    // Initial open renders decoded structured blocks with picture_version set.
    w.command("Mail", &ui).unwrap();
    let job = drain(&mut w, &ui).expect("initial structured HTML must schedule picture job");
    pictures::render_granted_fixture(&mut w, &ui, job);
    assert!(
        ui.get_body_blocks().row_count() > 0,
        "initial message must display body blocks"
    );
    assert!(w.picture_version.is_some());

    // Update the same message with HTML that exceeds HTML_LIMIT so pictures::layout returns None,
    // no pictureKey is emitted, and the replacement plain body has no bidi blocks.
    let oversized_html = format!(
        "<table><tr><td><img src=\"https://example.test/big.png\"></td><td>{}</td></tr></table>",
        "a".repeat(pictures::HTML_LIMIT + 1024)
    );
    assert!(
        pictures::layout(&oversized_html).is_none(),
        "test fixture HTML must exceed the layout budget"
    );
    s.merge_remote(
        "g",
        "r1",
        &json!({
            "folder": "INBOX",
            "subject": "Newsletter",
            "from": {"emailAddress": {"name": "News", "address": "news@example.test"}},
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "html": oversized_html,
            "pictureHtml": oversized_html,
            "body": {"content": "Oversized fallback plain text"}
        }),
        &[],
    )
    .unwrap();
    assert_eq!(
        s.record("g", "Mail", &msg_id).unwrap()["body"]["content"],
        "Oversized fallback plain text"
    );

    // Switch language and retranslate; old blocks must be cleared instead of staying visible.
    i18n::set_lang(i18n::Lang::En);
    i18n::apply_ui_lang(&ui);
    w.retranslate(&ui).unwrap();
    let job_after = drain(&mut w, &ui);
    assert!(
        job_after.is_none(),
        "oversized HTML must not schedule a picture job"
    );
    assert!(
        w.picture_version.is_none(),
        "picture_version must clear when content changed"
    );
    assert_eq!(
        ui.get_body_blocks().row_count(),
        0,
        "stale body_blocks must be cleared when HTML changes to exceed layout budget"
    );
    assert!(
        ui.get_body()
            .as_str()
            .contains("Oversized fallback plain text"),
        "fallback plain text must replace stale blocks, got: {:?}",
        ui.get_body()
    );

    // Also verify changing only the sender clears keep_blocks/picture_version during retranslate.
    s.merge_remote(
        "g",
        "r1",
        &json!({
            "folder": "INBOX",
            "subject": "Newsletter",
            "from": {"emailAddress": {"name": "News", "address": "news@example.test"}},
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "html": initial_html,
            "pictureHtml": initial_html,
            "body": {"content": "Original structured mail"}
        }),
        &[],
    )
    .unwrap();
    w.refresh(&ui).unwrap();
    let job2 = drain(&mut w, &ui).expect("restored structured HTML must schedule picture job");
    pictures::render_granted_fixture(&mut w, &ui, job2);
    assert!(w.picture_version.is_some());

    s.merge_remote(
        "g",
        "r1",
        &json!({
            "folder": "INBOX",
            "subject": "Newsletter",
            "from": {"emailAddress": {"name": "Other", "address": "other@example.test"}},
            "receivedDateTime": "2026-12-10T10:00:00Z",
            "html": initial_html,
            "pictureHtml": initial_html,
            "body": {"content": "Original structured mail"}
        }),
        &[],
    )
    .unwrap();
    i18n::set_lang(i18n::Lang::Ar);
    i18n::apply_ui_lang(&ui);
    w.retranslate(&ui).unwrap();
    let _job3 = drain(&mut w, &ui);
    assert!(
        w.picture_version.is_none(),
        "changing sender must invalidate picture_version during retranslate"
    );
}

#[test]
fn v0_6_29_picture_policy_i18n_and_unblock_wording() {
    use crate::jobs;
    let tmp = tempfile::tempdir().unwrap();
    let s = store::Store::open(tmp.path()).unwrap();
    let account = s
        .connect_account(json!({
            "provider": "imap",
            "email": "me@example.test",
            "folders": [
                {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                {"id": "Junk", "name": "Junk", "role": "junk"}
            ]
        }))
        .unwrap();

    // Domain-blocked sender: Unblock sender must point to Accounts → Junk email / More → Junk email options…
    // in BOTH English and Arabic (never "Settings → Junk").
    s.change_junk_senders(&account, |list| {
        list.blocked.push("@blocked-domain.test".into());
        list.blocked.push("bob@blocked-domain.test".into());
        Ok(())
    })
    .unwrap();

    {
        let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let res = jobs::execute(
            &s,
            &account,
            json!({
                "op": "sender",
                "body": {
                    "address": "bob@blocked-domain.test",
                    "list": "unblock",
                    "folder": "INBOX",
                    "messages": []
                }
            }),
        )
        .unwrap();
        let status = res["status"].as_str().unwrap();
        assert!(
            status.contains("bob@blocked-domain.test")
                && status.contains("@blocked-domain.test")
                && status.contains("Accounts \u{2192} Junk email")
                && status.contains("More \u{2192} Junk email options\u{2026}"),
            "English domain-blocked unblock message must name the actual Junk email locations: {status}"
        );
        assert!(
            !status.contains("Settings"),
            "English unblock message must not reference nonexistent Settings → Junk: {status}"
        );
    }

    {
        let _ar = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        let res = jobs::execute(
            &s,
            &account,
            json!({
                "op": "sender",
                "body": {
                    "address": "bob@blocked-domain.test",
                    "list": "unblock",
                    "folder": "INBOX",
                    "messages": []
                }
            }),
        )
        .unwrap();
        let status = res["status"].as_str().unwrap();
        assert!(
            status.contains("bob@blocked-domain.test")
                && status.contains("@blocked-domain.test")
                && status.contains("الحسابات \u{2190} البريد العشوائي")
                && status.contains("المزيد \u{2190} خيارات البريد العشوائي\u{2026}"),
            "Arabic domain-blocked unblock message must name the actual Arabic Junk email locations: {status}"
        );
        assert!(
            !status.contains("Settings") && !status.contains("الإعدادات"),
            "Arabic unblock message must not reference Settings: {status}"
        );

        // Plain unblock translates cleanly in Arabic.
        s.change_junk_senders(&account, |list| {
            list.blocked.push("carol@clean.test".into());
            Ok(())
        })
        .unwrap();
        let unblocked = jobs::execute(
            &s,
            &account,
            json!({
                "op": "sender",
                "body": {
                    "address": "carol@clean.test",
                    "list": "unblock",
                    "folder": "INBOX",
                    "messages": []
                }
            }),
        )
        .unwrap();
        let ustatus = unblocked["status"].as_str().unwrap();
        assert!(
            ustatus.contains("أُلغي حظر") && ustatus.contains("carol@clean.test"),
            "Arabic plain unblock status must be localized: {ustatus}"
        );

        // PictureLimitReached Display translates in Arabic.
        let limit_msg = store::PictureLimitReached.to_string();
        assert_ne!(
            limit_msg,
            "The 1,024-sender picture list limit has been reached."
        );
        assert!(
            limit_msg.contains("1,024"),
            "Arabic limit message: {limit_msg}"
        );
    }
}

#[test]
fn mail_panes_and_row_semantics_in_both_directions() {
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};
    i_slint_backend_testing::init_no_event_loop();
    for lang in [i18n::Lang::En, i18n::Lang::Ar] {
        let _guard = i18n::test_support::ScopedLang::new(lang);
        let ui = Desktop::new().unwrap();
        i18n::apply_ui_lang(&ui);
        ui.set_profile_loaded(true);
        ui.set_has_account(true);
        ui.set_show_folders(true);
        ui.set_picked(0);
        ui.set_rows(workspace::model(vec![Row {
            subtitle: "user@example.org".into(),
            title: "Report 42".into(),
            meta: "10:30".into(),
            flagged: true,
            unread: true,
            has_attachments: true,
            ..Default::default()
        }]));
        ui.show().unwrap();
        assert_eq!(ui.get_rtl(), lang.is_rtl());
        let step = |dir, name| {
            ui.invoke_cycle_pane(dir);
            slint::platform::update_timers_and_animations();
            assert_eq!(ui.get_status().as_str(), i18n::tr(name));
        };
        for name in ["Reading pane", "Search", "Folders", "Message list"] {
            step(1, name);
        }
        for name in ["Folders", "Search", "Reading pane", "Message list"] {
            step(-1, name);
        }
        ui.set_show_folders(false);
        step(-1, "Search");
        step(1, "Message list");
        let row = ElementHandle::find_by_element_id(&ui, "Desktop::mailrow")
            .next()
            .unwrap();
        assert_eq!(row.accessible_role(), Some(AccessibleRole::ListItem));
        assert_eq!(row.accessible_item_selected(), Some(true));
        let label = row.accessible_label().unwrap();
        assert!(label.contains("user@example.org") && label.contains("Report 42"));
        let detail = row.accessible_description().unwrap();
        for field in [
            "10:30",
            i18n::tr("Unread"),
            i18n::tr("Flagged"),
            i18n::tr("Has attachments"),
        ] {
            assert!(detail.contains(field));
        }
        ui.set_picked(-1);
        assert_eq!(row.accessible_item_selected(), Some(false));
        ui.set_mode("Calendar".into());
        step(1, "Search");
        step(-1, "Search");
        ui.hide().unwrap();
    }
}

#[test]
fn switching_contrast_restores_the_regular_palette() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = Desktop::new().unwrap();
    let colors = ui.global::<crate::Colors>();
    let original = (colors.get_list(), colors.get_ink(), colors.get_accent());
    let background = slint::Color::from_rgb_u8(4, 8, 12);
    let foreground = slint::Color::from_rgb_u8(255, 255, 255);
    let focus = slint::Color::from_rgb_u8(255, 210, 0);
    colors.set_window(background);
    colors.set_foreground(foreground);
    colors.set_highlight(focus);
    colors.set_high_contrast(true);
    assert_eq!(colors.get_list(), background);
    assert_eq!(colors.get_ink(), foreground);
    assert_eq!(colors.get_accent(), focus);
    colors.set_high_contrast(false);
    assert_eq!(
        (colors.get_list(), colors.get_ink(), colors.get_accent()),
        original
    );
}

#[test]
fn compact_privacy_chips_and_streamlined_thread_cards_render_in_ltr_and_rtl() {
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};
    i_slint_backend_testing::init_no_event_loop();
    i18n::register_bundled_fonts();

    for lang in [i18n::Lang::En, i18n::Lang::Ar] {
        let _guard = i18n::test_support::ScopedLang::new(lang);
        let rtl = lang.is_rtl();
        let ui = Desktop::new().unwrap();
        i18n::apply_ui_lang(&ui);
        ui.set_rtl(rtl);
        ui.global::<crate::Dir>().set_rtl(rtl);
        ui.set_profile_loaded(true);
        ui.set_show_folders(true);
        ui.set_has_account(true);
        ui.set_mode("Mail".into());
        ui.set_dark(true);
        ui.set_adapt_mail(true);
        let mut adapted_block = crate::BodyBlock::default();
        adapted_block.page.adapted = true;
        ui.set_body_blocks(workspace::model(vec![adapted_block]));
        ui.set_tracking_picture(true);
        ui.set_tracking_picture_blocked(true);
        ui.set_tools(workspace::model(vec!["Reply".into()]));
        ui.set_thread_focus(1);
        ui.set_focus_open(true);
        ui.set_subject("Treecko is back!".into());
        ui.set_sender("Pokémon GO".into());
        ui.set_info("email@email.pokemongo.test · Dec 28, 2026".into());
        ui.set_thread_before(workspace::model(vec![crate::ThreadItem {
            sender: "Pokémon GO".into(),
            info: "Dec 28, 2026 · 06:30".into(),
            preview: "Update January Community Day Classic".into(),
            text: "Full earlier message".into(),
            open: false,
            unread: true,
            avatar_initials: "PG".into(),
            ..Default::default()
        }]));

        let picked_card = std::rc::Rc::new(std::cell::Cell::new(None::<i32>));
        let picked_cb = picked_card.clone();
        ui.on_thread_pick(move |idx| picked_cb.set(Some(idx)));

        let toggled_tracking = std::rc::Rc::new(std::cell::Cell::new(None::<bool>));
        let toggled_cb = toggled_tracking.clone();
        ui.on_toggle_block_tracking_pictures(move |on| toggled_cb.set(Some(on)));

        ui.window().set_size(slint::LogicalSize::new(1180., 760.));
        ui.show().unwrap();
        slint::platform::update_timers_and_animations();

        // 1. Both compact StatusChips sit at 22px height with zero horizontal overlap.
        let trk_lbl = i18n::tr("Tracking picture blocked");
        let dark_lbl = i18n::tr("Colors were adapted to the dark theme.");
        let trk_chip = ElementHandle::find_by_accessible_label(&ui, trk_lbl)
            .find(|e| e.accessible_role() == Some(AccessibleRole::Text))
            .expect("tracking blocked chip must render");
        let dark_chip = ElementHandle::find_by_accessible_label(&ui, dark_lbl)
            .find(|e| e.accessible_role() == Some(AccessibleRole::Text))
            .expect("dark theme chip must render");
        assert!(
            (trk_chip.size().height - 22.).abs() < 1.0
                && (dark_chip.size().height - 22.).abs() < 1.0,
            "{lang:?}: chips must be compact 22px pills, got {} and {}",
            trk_chip.size().height,
            dark_chip.size().height
        );
        assert!(
            trk_chip.size().width < 360. && dark_chip.size().width < 420.,
            "{lang:?}: chips must hug content instead of full-width bars"
        );

        // 2. Thread view has exactly 2 per-card "Message actions for ..." buttons
        //    (1 for collapsed card 0, 1 for focused message 1) and NO duplicate reader-more `...`!
        let more_hint = i18n::tr("Message actions");
        let generic_reader_more = ElementHandle::find_by_accessible_label(&ui, more_hint).count();
        assert_eq!(
            generic_reader_more, 0,
            "{lang:?}: focused message inside a thread must not render a duplicate reader-more '...' button"
        );

        // 3. Collapsed ThreadCard is compact (<= 66px tall, no separate full-width Expand button)
        //    and its accessible button expands via thread_pick(0).
        let expand_prefix = format!("{}: Pokémon GO", i18n::tr("Expand message"));
        let card_btn = ElementHandle::find_by_element_type_name(&ui, "FocusScope")
            .find(|e| {
                e.accessible_label()
                    .is_some_and(|l| l.starts_with(&expand_prefix))
            })
            .expect("collapsed ThreadCard must expose accessible expand FocusScope");
        assert!(
            card_btn.size().height <= 68.,
            "{lang:?}: collapsed ThreadCard must be compact, got height {}",
            card_btn.size().height
        );
        card_btn.invoke_accessible_default_action();
        assert_eq!(picked_card.get(), Some(0));

        // 4. Settings > Privacy exposes "Block tracking pictures" checked by default.
        ui.window().set_size(slint::LogicalSize::new(1180., 1800.));
        ui.set_mode("Settings".into());
        slint::platform::update_timers_and_animations();
        let chk = ElementHandle::find_by_accessible_label(&ui, i18n::tr("Block tracking pictures"))
            .find(|e| e.accessible_role() == Some(AccessibleRole::Checkbox))
            .expect("Settings > Privacy must expose Block tracking pictures checkbox");
        assert_eq!(chk.accessible_checked(), Some(true));
        chk.invoke_accessible_default_action();
        assert_eq!(toggled_tracking.get(), Some(false));

        ui.hide().unwrap();
    }
}

#[test]
fn sync_failure_preserves_sync_state_and_exposes_translated_sync_error() {
    i_slint_backend_testing::init_no_event_loop();
    let _en = i18n::test_support::ScopedLang::new(i18n::Lang::En);
    let tmp = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(store::Store::open(tmp.path()).unwrap());
    let ui = Desktop::new().unwrap();
    let reader = crate::reader::Reader::new(store.clone(), ui.as_weak());
    let accounts = vec![store::Account {
        id: "a".into(),
        email: "me@outlook.com".into(),
        provider: "outlook".into(),
        folders: vec![("Inbox".into(), "Inbox".into(), "inbox".into(), false)],
        ..Default::default()
    }];
    let mut w = workspace::Workspace::new(reader, accounts).unwrap();

    w.sync_finished_with_error(
        "a",
        Some(false),
        Some("Microsoft sign-in expired. Reconnect this account."),
        &ui,
    );
    assert_eq!(ui.get_sync_state().as_str(), "Sync failed");
    assert_eq!(
        ui.get_sync_error().as_str(),
        "Microsoft sign-in expired. Reconnect this account."
    );

    i18n::set_lang(i18n::Lang::Ar);
    w.retranslate(&ui).unwrap();
    assert_eq!(ui.get_sync_state().as_str(), "فشلت المزامنة");
    assert!(
        !ui.get_sync_error().is_empty()
            && ui.get_sync_error().as_str() != "Microsoft sign-in expired. Reconnect this account.",
        "sync_error must translate in Arabic: {}",
        ui.get_sync_error()
    );

    i18n::set_lang(i18n::Lang::En);
    w.sync_finished_with_error("a", Some(true), None, &ui);
    assert!(ui.get_sync_state().starts_with("Synced "));
    assert_eq!(ui.get_sync_error().as_str(), "");
}

/// The guide's page of what is missing says the same in both languages, and
/// no longer names what Bareed does by now.
#[test]
fn the_not_supported_page_is_current_and_alike_in_both_languages() {
    let guide = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/guide");
    let page =
        |lang: &str, name: &str| std::fs::read_to_string(guide.join(lang).join(name)).unwrap();
    let missing = "12-not-supported-yet.md";
    let outline = |lang: &str| -> Vec<usize> {
        let text = page(lang, missing);
        text.split("\n## ")
            .map(|part| part.lines().filter(|line| line.starts_with("- ")).count())
            .collect()
    };
    assert_eq!(outline("en"), outline("ar"));
    let (en, ar) = (page("en", missing), page("ar", missing));
    for (old, arabic) in [
        ("One inbox for all accounts", "صندوق وارد واحد لكل الحسابات"),
        ("Opening an `.eml` file", "فتح ملف `.eml`"),
        (
            "Making or changing repeating events",
            "إنشاء الأحداث المتكررة أو تغييرها",
        ),
        ("Importing calendar files", "استيراد ملفات التقويم"),
    ] {
        assert!(!en.contains(old), "{old}");
        assert!(!ar.contains(arabic), "{arabic}");
    }
    // CalDAV events that repeat or have attendees are shown, not made here.
    for (text, shown) in [(&en, "Bareed shows them"), (&ar, "يعرضها بريد")] {
        let line = text.lines().find(|line| line.contains("CalDAV")).unwrap();
        assert!(line.contains(shown), "{line}");
    }
    // Still true, with the reason Exchange gives.
    assert!(en.contains("Message Recall"));
    // Automatic replies are no longer for Microsoft accounts alone.
    for lang in ["en", "ar"] {
        let accounts = page(lang, "02-accounts.md");
        let line = accounts
            .lines()
            .find(|line| {
                line.contains("**Automatic replies**") || line.contains("**الردود التلقائية**")
            })
            .unwrap();
        assert!(line.contains("Gmail"), "{line}");
    }
}
