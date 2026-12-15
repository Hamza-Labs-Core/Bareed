//! Reduce untrusted email CSS to bounded reader-only declarations.
use super::{tokens, StartTag, Token};
use std::collections::HashMap;

pub(super) fn color(value: &str) -> Option<u32> {
    match value {
        "white" => Some(0xffffff),
        "red" => Some(0xff0000),
        "blue" => Some(0x0000ff),
        "black" => Some(0),
        s => {
            let hex = s.strip_prefix('#')?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            match hex.len() {
                6 => u32::from_str_radix(hex, 16).ok(),
                3 => u32::from_str_radix(&hex.chars().flat_map(|c| [c, c]).collect::<String>(), 16)
                    .ok(),
                _ => None,
            }
        }
    }
}

pub(super) fn number(value: &str) -> Option<i32> {
    value
        .strip_suffix("px")
        .unwrap_or(value)
        .parse::<u16>()
        .ok()
        .map(i32::from)
}

// The reader copy carries inert image identifiers. Only the picture worker
// may resolve them. Never retain a CSS url() or an active background attribute.
fn picture_id(src: &str) -> Option<String> {
    use base64::Engine;
    if src.len() > 4096
        || src.chars().any(char::is_control)
        || !(super::super::https(src)
            || src.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("cid:"))
            || super::super::data_image(src).is_some())
    {
        return None;
    }
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(src))
}

fn property(name: &str, value: &str) -> Option<String> {
    let value = value.trim();
    if name == "font-family" {
        let family = value.split(',').next()?.trim().trim_matches(['\'', '"']);
        return (!family.is_empty()
            && family.len() <= 64
            && family
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-')))
        .then(|| family.to_string());
    }
    let value = value.to_ascii_lowercase();
    let v = value.as_str();
    match name {
        "border-radius" => Some(
            number(v.split_ascii_whitespace().next()?)?
                .min(120)
                .to_string(),
        ),
        "border" if v == "none" || number(v) == Some(0) => Some("0".into()),
        "border" => {
            let width = v.split_ascii_whitespace().find_map(number)?.min(8);
            let rgb = v.split_ascii_whitespace().find_map(color)?;
            Some(format!("{width} #{rgb:06x}"))
        }
        "display"
            if matches!(
                v,
                "none" | "inline-block" | "block" | "inline" | "table" | "table-cell" | "table-row"
            ) =>
        {
            Some(value)
        }
        "visibility" if v == "hidden" => Some(value),
        "overflow" if v == "hidden" => Some(value),
        "dir" | "direction" if matches!(v, "ltr" | "rtl") => Some(value),
        "line-height" if v.ends_with("px") || v == "0" => Some(number(v)?.min(160).to_string()),
        "line-height" => {
            let factor = if let Some(pct) = v.strip_suffix('%') {
                pct.parse::<f32>().ok()? / 100.
            } else {
                v.parse::<f32>().ok()?
            };
            (factor.is_finite() && (0.0..=8.0).contains(&factor))
                .then(|| format!("{}%", (factor * 100.).round() as i32))
        }
        "max-height" if number(v) == Some(0) => Some("0".into()),
        "margin-left" | "margin-right" if v == "auto" => Some(value),
        "cellpadding" | "cellspacing" | "margin-top" | "margin-bottom" | "margin-left"
        | "margin-right" | "padding-top" | "padding-bottom" | "padding-right" => {
            Some(number(v)?.min(96).to_string())
        }
        "font-weight"
            if matches!(v, "bold" | "bolder" | "normal")
                || number(v).is_some_and(|n| (100..=900).contains(&n)) =>
        {
            Some(value)
        }
        "text-decoration" if matches!(v, "none" | "underline") => Some(value),
        "valign" | "vertical-align" if matches!(v, "top" | "middle" | "bottom") => Some(value),
        "margin" => {
            let parts = v
                .split_ascii_whitespace()
                .take(4)
                .map(|part| {
                    if part == "auto" {
                        Some(part.to_owned())
                    } else {
                        number(part).map(|n| n.min(96).to_string())
                    }
                })
                .collect::<Option<Vec<_>>>()?;
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        "background-repeat" if matches!(v, "repeat" | "repeat-x" | "repeat-y" | "no-repeat") => {
            Some(value)
        }
        "color" | "bgcolor" | "background" | "background-color" => {
            Some(format!("#{:06x}", color(v)?))
        }
        "align" | "text-align" if matches!(v, "left" | "right" | "center") => Some(value),
        "padding-left" => Some(format!("{}px", number(v)?.min(48))),
        "padding" => {
            let sizes = v
                .split_ascii_whitespace()
                .take(4)
                .enumerate()
                .map(|(i, part)| {
                    Some(format!(
                        "{}px",
                        number(part)?.min(if i % 2 == 0 { 32 } else { 40 })
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            (!sizes.is_empty()).then(|| sizes.join(" "))
        }
        "width" if v.ends_with('%') => Some(format!("{}%", number(v.strip_suffix('%')?)?.min(100))),
        "max-width" | "width" | "height" => Some(number(v)?.min(1200).to_string()),
        "font-size" if number(v) == Some(0) => Some("0".into()),
        "font-size" => Some(format!("{}px", number(v)?.clamp(11, 32))),
        _ => None,
    }
}

fn declarations(css: &str) -> String {
    parse_declarations(css, false)
}

fn parse_declarations(css: &str, recover: bool) -> String {
    let mut out = Vec::new();
    let mut start = 0;
    let mut parens = 0usize;
    let mut quote = None;
    let mut escaped = false;
    for (end, ch) in css.char_indices().chain(std::iter::once((css.len(), ';'))) {
        // Only retry the malformed tail. Valid quoted strings and data URIs
        // retain all of their semicolons during the normal pass.
        if recover && ch == ';' {
            quote = None;
            escaped = false;
            parens = 0;
        }
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(delimiter) = quote {
            if delimiter == ch {
                quote = None
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' => parens += 1,
            ')' => parens = parens.saturating_sub(1),
            ';' if parens == 0 => {
                let rule = &css[start..end];
                start = end + 1;
                let Some((key, value)) = rule.split_once(':') else {
                    continue;
                };
                let key = key.trim().to_ascii_lowercase();
                let (value, important) = match value.rsplit_once('!') {
                    Some((val, suffix)) if suffix.trim().eq_ignore_ascii_case("important") => {
                        (val.trim(), true)
                    }
                    _ => (value.trim(), false),
                };
                let start_rule = out.len();
                if matches!(key.as_str(), "background" | "background-image") {
                    let mut rest = value.to_owned();
                    if let Some(i) = value.to_ascii_lowercase().find("url(") {
                        let Some((src, tail)) = value[i + 4..].split_once(')') else {
                            continue;
                        };
                        if let Some(id) = picture_id(src.trim().trim_matches(['\'', '"'])) {
                            if key == "background" {
                                out.push("background-repeat:repeat".to_owned());
                            }
                            out.push(format!("picture:{id}"));
                        }
                        rest = format!("{} {tail}", &value[..i]);
                    }
                    for part in rest.split_ascii_whitespace().take(8) {
                        for k in ["background-color", "background-repeat"] {
                            if let Some(v) = property(k, part) {
                                out.push(format!("{k}:{v}"))
                            }
                        }
                    }
                } else if let Some(v) = property(&key, value) {
                    out.push(format!("{key}:{v}"));
                }
                if important {
                    for rule in &mut out[start_rule..] {
                        rule.push_str("!important");
                    }
                }
                if out.len() >= 24 {
                    break;
                }
            }
            _ => {}
        }
    }
    if !recover && start < css.len() && out.len() < 24 {
        if let Some((_, tail)) = css[start..].split_once(';') {
            let rest = parse_declarations(tail, true);
            out.extend(
                rest.split(';')
                    .take(24 - out.len())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    out.join(";")
}

// Reader copies are cached before the pane and theme are known. Keep a
// stable desktop variant and ignore queries we can't evaluate.
fn desktop_media(query: &str) -> bool {
    const DESKTOP_WIDTH: i32 = 1024;
    query.split(',').any(|branch| {
        let branch = branch.trim().strip_prefix("only ").unwrap_or(branch.trim());
        let mut valid = false;
        for (index, term) in branch.split("and").enumerate() {
            let term = term.trim();
            if index == 0 && matches!(term, "screen" | "all") {
                valid = true;
                continue;
            }
            let Some((name, value)) = term
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.split_once(':'))
            else {
                return false;
            };
            if name.trim() != "min-width"
                || !number(value.trim()).is_some_and(|n| n <= DESKTOP_WIDTH)
            {
                return false;
            }
            valid = true;
        }
        valid
    })
}

#[derive(Default, Debug, PartialEq)]
pub(crate) struct Stylesheet {
    // The merged values enforce the per-selector byte budget. Ranges
    // preserve the order of interleaved rules for multi-class elements.
    values: HashMap<String, String>,
    order: HashMap<String, Vec<(usize, std::ops::Range<usize>)>>,
    sequence: usize,
}

impl std::ops::Deref for Stylesheet {
    type Target = HashMap<String, String>;
    fn deref(&self) -> &Self::Target {
        &self.values
    }
}

impl Stylesheet {
    fn matching(&self, names: &str) -> String {
        let mut parts = Vec::new();
        for name in names.split_ascii_whitespace().take(8) {
            if let Some(ranges) = self.order.get(name) {
                let value = &self.values[name];
                for (order, range) in ranges {
                    parts.push((*order, &value[range.clone()]));
                }
            }
        }
        parts.sort_unstable_by_key(|p| p.0);
        parts.dedup_by_key(|p| p.0);
        parts
            .into_iter()
            .map(|(_, s)| s)
            .collect::<Vec<_>>()
            .join(";")
    }
}

// Keep the desktop variant stable while the pane resizes. Narrow panes
// shrink the desktop column. Do not leak nested mobile overrides.
fn rules(css: &str, result: &mut Stylesheet, media: bool) {
    let mut rest = css;
    while let Some((selector, body)) = rest.split_once('{') {
        let mut depth = 1;
        let Some(end) = body.find(|ch| {
            match ch {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            depth == 0
        }) else {
            break;
        };
        rest = &body[end + 1..];
        // Ignore statement at-rules without interpreting any import URL.
        let selector = selector.rsplit(';').next().unwrap_or("").trim();
        let body = &body[..end];
        if let Some(query) = selector.to_ascii_lowercase().strip_prefix("@media") {
            if !media && desktop_media(query) {
                rules(body, result, true);
            }
            continue;
        }
        let supported = declarations(body);
        if supported.is_empty() || supported.len() > 384 {
            continue;
        }
        for s in selector.split(',').take(16) {
            if result.len() >= 128 {
                return;
            }
            let s = s.trim();
            let name = s.strip_prefix('.').unwrap_or(s);
            if name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                continue;
            }
            let key = if s.starts_with('.') {
                name.to_string()
            } else {
                format!("@{}", name.to_ascii_lowercase())
            };
            let style = result.values.entry(key.clone()).or_default();
            if style.len() + supported.len() + usize::from(!style.is_empty()) <= 384 {
                if !style.is_empty() {
                    style.push(';')
                }
                let start = style.len();
                style.push_str(&supported);
                if s.starts_with('.') {
                    result
                        .order
                        .entry(key)
                        .or_default()
                        .push((result.sequence, start..style.len()));
                    result.sequence += 1;
                }
            }
        }
    }
}

pub(crate) fn classes(html: &str) -> Stylesheet {
    const CSS_LIMIT: usize = 32 * 1024;
    let mut css = String::new();
    let mut inside = false;
    let mut remaining = CSS_LIMIT;
    tokens(html, |t| match t {
        Token::TagToken(t) if &*t.name == "style" => inside = t.kind == StartTag,
        Token::CharacterTokens(t) | Token::CommentToken(t) if inside && remaining > 0 => {
            css.push_str(&t[..t.floor_char_boundary(remaining)]);
            remaining = remaining.saturating_sub(t.len());
        }
        _ => (),
    });
    let mut result = Stylesheet::default();
    let mut clean = String::new();
    let mut rest = css.as_str();
    while let Some((prefix, comment)) = rest.split_once("/*") {
        clean.push_str(prefix);
        rest = comment.split_once("*/").map(|(_, tail)| tail).unwrap_or("");
    }
    clean.push_str(rest);
    rules(&clean, &mut result, false);
    result
}

pub(crate) fn attribute(classes: &Stylesheet, name: &str, value: &str) -> Option<String> {
    let attr = match name {
        "background" => picture_id(value)?,
        "alt" => value.chars().take(160).collect(),
        "style" => declarations(value),
        "class" => classes.matching(value),
        _ => property(name, value)?,
    };
    (!attr.is_empty() && attr.len() <= 6144).then_some(attr)
}

/// Apply reader declarations in increasing precedence. Matching class rules
/// have already been sorted by stylesheet order during sanitization.
pub(super) fn cascade<'a>(
    tag: &'a html5ever::tokenizer::Tag,
    mut set: impl FnMut(&'a str, &'a str),
) {
    for important in [false, true] {
        for key in ["data-reader", "class", "style"] {
            if let Some(a) = tag.attrs.iter().find(|a| &*a.name.local == key) {
                for rule in a.value.split(';') {
                    if let Some((k, v)) = rule.split_once(':') {
                        if important == v.ends_with("!important") {
                            set(k, v.trim_end_matches("!important"));
                        }
                    }
                }
            }
        }
    }
}

pub(crate) fn background(tag: &html5ever::tokenizer::Tag) -> Option<String> {
    use base64::Engine;
    if tag.kind != StartTag || !matches!(&*tag.name, "table" | "td" | "div" | "th") {
        return None;
    }
    let mut encoded = tag
        .attrs
        .iter()
        .find(|a| &*a.name.local == "background")
        .map(|a| a.value.as_ref());
    cascade(tag, |k, v| {
        if k == "picture" {
            encoded = Some(v)
        }
    });
    let src = String::from_utf8(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded?)
            .ok()?,
    )
    .ok()?;
    picture_id(&src)?;
    Some(src)
}
