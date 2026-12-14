//! Reduce untrusted email CSS to bounded reader-only declarations.
use super::{tokens, StartTag, Token};
use std::collections::HashMap;

pub(super) fn color(value: &str) -> Option<u32> {
    match value {
        "white" => Some(0xffffff),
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
            || src.starts_with("cid:")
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
        "border" => {
            let width = v.split_ascii_whitespace().find_map(number)?.min(8);
            let rgb = v.split_ascii_whitespace().find_map(color)?;
            Some(format!("{width} #{rgb:06x}"))
        }
        "display" if matches!(v, "none" | "inline-block") => Some(value),
        "visibility" if v == "hidden" => Some(value),
        "mso-hide" if v == "all" => Some(value),
        "overflow" if v == "hidden" => Some(value),
        "line-height" | "max-height" if number(v) == Some(0) => Some("0".into()),
        "font-weight"
            if matches!(v, "bold" | "bolder" | "normal")
                || number(v).is_some_and(|n| (100..=900).contains(&n)) =>
        {
            Some(value)
        }
        "text-decoration" if matches!(v, "none" | "underline") => Some(value),
        "valign" | "vertical-align" if matches!(v, "top" | "middle" | "bottom") => Some(value),
        "margin" if matches!(v, "auto" | "0 auto" | "0px auto" | "0 auto 0") => Some("auto".into()),
        "background-repeat" if matches!(v, "repeat" | "repeat-x" | "repeat-y" | "no-repeat") => {
            Some(value)
        }
        "color" | "bgcolor" | "background" | "background-color" => {
            Some(format!("#{:06x}", color(v)?))
        }
        "align" | "text-align" if matches!(v, "left" | "right" | "center") => Some(value),
        "padding-left" => Some(format!("{}px", number(v)?.min(48))),
        "padding" => {
            let mut sizes = v.split_ascii_whitespace();
            let vertical = number(sizes.next()?)?.min(32);
            let horizontal = sizes.next().and_then(number).unwrap_or(vertical).min(40);
            Some(format!("{vertical}px {horizontal}px"))
        }
        "width" if v.ends_with('%') => Some(format!("{}%", number(v.strip_suffix('%')?)?.min(100))),
        "max-width" | "width" | "height" => Some(number(v)?.min(1200).to_string()),
        "font-size" if number(v) == Some(0) => Some("0".into()),
        "font-size" => Some(format!("{}px", number(v)?.clamp(11, 32))),
        _ => None,
    }
}

fn declarations(css: &str) -> String {
    let mut out = Vec::new();
    let mut start = 0;
    let mut parens = false;
    for (end, ch) in css.char_indices().chain(std::iter::once((css.len(), ';'))) {
        match ch {
            '(' => parens = true,
            ')' => parens = false,
            ';' if !parens => {
                let rule = &css[start..end];
                start = end + 1;
                let Some((key, value)) = rule.split_once(':') else {
                    continue;
                };
                let key = key.trim().to_ascii_lowercase();
                let value = value
                    .trim()
                    .strip_suffix("!important")
                    .unwrap_or(value)
                    .trim();
                if matches!(key.as_str(), "background" | "background-image") {
                    let mut rest = value.to_owned();
                    if let Some(i) = value.to_ascii_lowercase().find("url(") {
                        let Some((src, tail)) = value[i + 4..].split_once(')') else {
                            continue;
                        };
                        if let Some(id) = picture_id(src.trim().trim_matches(['\'', '"'])) {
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
                if out.len() >= 24 {
                    break;
                }
            }
            _ => {}
        }
    }
    out.join(";")
}

// Keep the desktop variant stable while the pane resizes. Narrow panes
// shrink the desktop column. Do not leak nested mobile overrides.
fn rules(css: &str, result: &mut HashMap<String, String>, media: bool) {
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
        let selector = selector.trim();
        let body = &body[..end];
        if selector.starts_with("@media") {
            let query = selector.to_ascii_lowercase().replace(' ', "");
            if !media
                && !query.contains("print")
                && !query.contains("max-width")
                && !query.contains("max-device-width")
            {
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
            let style = result.entry(key).or_default();
            if style.len() + supported.len() < 384 {
                if !style.is_empty() {
                    style.push(';')
                }
                style.push_str(&supported);
            }
        }
    }
}

pub(crate) fn classes(html: &str) -> HashMap<String, String> {
    const CSS_LIMIT: usize = 32 * 1024;
    let mut css = String::new();
    let mut inside = false;
    let mut remaining = CSS_LIMIT;
    tokens(html, |t| match t {
        Token::TagToken(t) if &*t.name == "style" => inside = t.kind == StartTag,
        Token::CharacterTokens(t) if inside && remaining > 0 => {
            css.push_str(&t[..t.floor_char_boundary(remaining)]);
            remaining = remaining.saturating_sub(t.len());
        }
        _ => (),
    });
    let mut result = HashMap::new();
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

pub(crate) fn attribute(
    classes: &HashMap<String, String>,
    name: &str,
    value: &str,
) -> Option<String> {
    let attr = match name {
        "background" => picture_id(value)?,
        "alt" => value.chars().take(160).collect(),
        "style" => declarations(value),
        "class" => value
            .split_ascii_whitespace()
            .take(8)
            .filter_map(|c| classes.get(c))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(";"),
        _ => property(name, value)?,
    };
    (!attr.is_empty() && attr.len() <= 6144).then_some(attr)
}

pub(crate) fn background(tag: &html5ever::tokenizer::Tag) -> Option<String> {
    use base64::Engine;
    if tag.kind != StartTag || !matches!(&*tag.name, "table" | "td" | "div" | "th") {
        return None;
    }
    let mut encoded = None;
    for key in ["background", "data-reader", "class", "style"] {
        if let Some(a) = tag.attrs.iter().find(|a| &*a.name.local == key) {
            if key == "background" {
                encoded = Some(a.value.as_ref())
            } else if let Some(id) = a
                .value
                .split(';')
                .find_map(|rule| rule.strip_prefix("picture:"))
            {
                encoded = Some(id)
            }
        }
    }
    let src = String::from_utf8(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded?)
            .ok()?,
    )
    .ok()?;
    picture_id(&src)?;
    Some(src)
}
