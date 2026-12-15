//! Reduce untrusted email CSS to bounded reader-only declarations.
//!
//! Every value that reaches the reader copy is rewritten into a small
//! canonical form: a bare number is CSS pixels, `N%` a percentage, `Nem` a
//! multiple of the element's font size, `#rrggbb` a colour. Nothing else
//! from the message survives: no selectors, URLs, strings or functions.
use super::{tokens, StartTag, Token};
use std::collections::HashMap;

const NAMED: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff), ("antiquewhite", 0xfaebd7), ("aqua", 0x00ffff), ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff), ("beige", 0xf5f5dc), ("bisque", 0xffe4c4), ("black", 0x000000),
    ("blanchedalmond", 0xffebcd), ("blue", 0x0000ff), ("blueviolet", 0x8a2be2), ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887), ("cadetblue", 0x5f9ea0), ("chartreuse", 0x7fff00), ("chocolate", 0xd2691e),
    ("coral", 0xff7f50), ("cornflowerblue", 0x6495ed), ("cornsilk", 0xfff8dc), ("crimson", 0xdc143c),
    ("cyan", 0x00ffff), ("darkblue", 0x00008b), ("darkcyan", 0x008b8b), ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9), ("darkgreen", 0x006400), ("darkgrey", 0xa9a9a9), ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b), ("darkolivegreen", 0x556b2f), ("darkorange", 0xff8c00), ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000), ("darksalmon", 0xe9967a), ("darkseagreen", 0x8fbc8f), ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f), ("darkslategrey", 0x2f4f4f), ("darkturquoise", 0x00ced1), ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493), ("deepskyblue", 0x00bfff), ("dimgray", 0x696969), ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff), ("firebrick", 0xb22222), ("floralwhite", 0xfffaf0), ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff), ("gainsboro", 0xdcdcdc), ("ghostwhite", 0xf8f8ff), ("gold", 0xffd700),
    ("goldenrod", 0xdaa520), ("gray", 0x808080), ("green", 0x008000), ("greenyellow", 0xadff2f),
    ("grey", 0x808080), ("honeydew", 0xf0fff0), ("hotpink", 0xff69b4), ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082), ("ivory", 0xfffff0), ("khaki", 0xf0e68c), ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5), ("lawngreen", 0x7cfc00), ("lemonchiffon", 0xfffacd), ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080), ("lightcyan", 0xe0ffff), ("lightgoldenrodyellow", 0xfafad2), ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90), ("lightgrey", 0xd3d3d3), ("lightpink", 0xffb6c1), ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa), ("lightskyblue", 0x87cefa), ("lightslategray", 0x778899), ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de), ("lightyellow", 0xffffe0), ("lime", 0x00ff00), ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6), ("magenta", 0xff00ff), ("maroon", 0x800000), ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd), ("mediumorchid", 0xba55d3), ("mediumpurple", 0x9370db), ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee), ("mediumspringgreen", 0x00fa9a), ("mediumturquoise", 0x48d1cc), ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970), ("mintcream", 0xf5fffa), ("mistyrose", 0xffe4e1), ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead), ("navy", 0x000080), ("oldlace", 0xfdf5e6), ("olive", 0x808000),
    ("olivedrab", 0x6b8e23), ("orange", 0xffa500), ("orangered", 0xff4500), ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa), ("palegreen", 0x98fb98), ("paleturquoise", 0xafeeee), ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5), ("peachpuff", 0xffdab9), ("peru", 0xcd853f), ("pink", 0xffc0cb),
    ("plum", 0xdda0dd), ("powderblue", 0xb0e0e6), ("purple", 0x800080), ("rebeccapurple", 0x663399),
    ("red", 0xff0000), ("rosybrown", 0xbc8f8f), ("royalblue", 0x4169e1), ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072), ("sandybrown", 0xf4a460), ("seagreen", 0x2e8b57), ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d), ("silver", 0xc0c0c0), ("skyblue", 0x87ceeb), ("slateblue", 0x6a5acd),
    ("slategray", 0x708090), ("slategrey", 0x708090), ("snow", 0xfffafa), ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4), ("tan", 0xd2b48c), ("teal", 0x008080), ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347), ("turquoise", 0x40e0d0), ("violet", 0xee82ee), ("wheat", 0xf5deb3),
    ("white", 0xffffff), ("whitesmoke", 0xf5f5f5), ("yellow", 0xffff00), ("yellowgreen", 0x9acd32),
];

/// An opaque sRGB colour. Fully transparent values are no colour at all.
pub(super) fn color(value: &str) -> Option<u32> {
    let v = value.trim();
    if let Some(hex) = v.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let wide = |s: &str| u32::from_str_radix(&s.chars().flat_map(|c| [c, c]).collect::<String>(), 16).ok();
        return match hex.len() {
            6 => u32::from_str_radix(hex, 16).ok(),
            8 if &hex[6..] != "00" => u32::from_str_radix(&hex[..6], 16).ok(),
            3 => wide(hex),
            4 if &hex[3..] != "0" => wide(&hex[..3]),
            _ => None,
        };
    }
    if let Some(args) = v
        .strip_prefix("rgba(")
        .or_else(|| v.strip_prefix("rgb("))
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = args.split([',', '/', ' ']).filter(|s| !s.is_empty()).collect();
        if !(3..=4).contains(&parts.len()) {
            return None;
        }
        if let Some(alpha) = parts.get(3) {
            let a = match alpha.strip_suffix('%') {
                Some(p) => p.parse::<f32>().ok()? / 100.,
                None => alpha.parse::<f32>().ok()?,
            };
            if !(a > 0.02) {
                return None;
            }
        }
        let mut rgb = 0;
        for part in &parts[..3] {
            let n = match part.strip_suffix('%') {
                Some(p) => p.parse::<f32>().ok()? * 2.55,
                None => part.parse::<f32>().ok()?,
            };
            if !n.is_finite() {
                return None;
            }
            rgb = rgb << 8 | n.round().clamp(0., 255.) as u32;
        }
        return Some(rgb);
    }
    NAMED
        .binary_search_by_key(&v, |(name, _)| name)
        .ok()
        .map(|i| NAMED[i].1)
}

/// A CSS length in one of the three forms the reader understands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Unit {
    Px(f32),
    Pct(f32),
    Em(f32),
}

impl Unit {
    fn text(self) -> String {
        let short = |n: f32| {
            let n = (n * 100.).round() / 100.;
            if n.fract() == 0. {
                format!("{}", n as i32)
            } else {
                format!("{n}")
            }
        };
        match self {
            Unit::Px(n) => short(n),
            Unit::Pct(n) => format!("{}%", short(n)),
            Unit::Em(n) => format!("{}em", short(n)),
        }
    }
}

/// Parse a length. Absolute units become pixels; anything unbounded is cut.
pub(super) fn unit(value: &str) -> Option<Unit> {
    let v = value.trim();
    let split = v
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+')))
        .unwrap_or(v.len());
    let n: f32 = v[..split].parse().ok()?;
    if !n.is_finite() {
        return None;
    }
    let n = n.clamp(-4096., 4096.);
    Some(match &v[split..] {
        "" | "px" => Unit::Px(n),
        "pt" => Unit::Px(n * 4. / 3.),
        "pc" => Unit::Px(n * 16.),
        "in" => Unit::Px((n * 96.).clamp(-4096., 4096.)),
        "cm" => Unit::Px((n * 37.795).clamp(-4096., 4096.)),
        "mm" => Unit::Px(n * 3.7795),
        "rem" => Unit::Px((n * 16.).clamp(-4096., 4096.)),
        "%" => Unit::Pct(n.clamp(-1000., 1000.)),
        "em" => Unit::Em(n.clamp(-100., 100.)),
        "ex" => Unit::Em((n / 2.).clamp(-100., 100.)),
        _ => return None,
    })
}

/// Legacy callers and HTML attributes: whole pixels only.
pub(super) fn number(value: &str) -> Option<i32> {
    value
        .strip_suffix("px")
        .unwrap_or(value)
        .parse::<u16>()
        .ok()
        .map(i32::from)
}

fn non_negative(u: Unit) -> Unit {
    match u {
        Unit::Px(n) => Unit::Px(n.max(0.)),
        Unit::Pct(n) => Unit::Pct(n.max(0.)),
        Unit::Em(n) => Unit::Em(n.max(0.)),
    }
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

/// `1px solid #ccc` in any order. A border without a visible style is none.
fn border(v: &str) -> Option<String> {
    let mut width = None;
    let mut rgb = None;
    let mut visible = false;
    let mut hidden = false;
    for part in v.split_ascii_whitespace().take(4) {
        match part {
            "none" | "hidden" => hidden = true,
            "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset" => visible = true,
            "thin" => width = Some(1.),
            "medium" => width = Some(3.),
            "thick" => width = Some(5.),
            _ => {
                if let Some(Unit::Px(n)) = unit(part) {
                    width = Some(n.clamp(0., 32.));
                } else if let Some(c) = color(part) {
                    rgb = Some(c);
                }
            }
        }
    }
    if hidden || !visible || width == Some(0.) {
        return Some("0".into());
    }
    let width = Unit::Px(width.unwrap_or(3.)).text();
    Some(match rgb {
        Some(c) => format!("{width} #{c:06x}"),
        None => format!("{width} cur"),
    })
}

fn sides(v: &str, each: impl Fn(&str) -> Option<String>) -> Option<String> {
    let parts = v
        .split_ascii_whitespace()
        .take(4)
        .map(each)
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn property(name: &str, value: &str) -> Option<String> {
    let value = value.trim();
    if matches!(name, "font-family" | "face") {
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
    let length = |v: &str| unit(v).map(|u| non_negative(u).text());
    let pixels = |v: &str| match unit(v)? {
        Unit::Px(n) => Some(Unit::Px(n.max(0.)).text()),
        Unit::Em(n) => Some(Unit::Em(n.max(0.)).text()),
        Unit::Pct(_) => Some("0".into()),
    };
    match name {
        "border-radius" => {
            let first = v.split_ascii_whitespace().next()?;
            match unit(first)? {
                Unit::Px(n) => Some(Unit::Px(n.clamp(0., 999.)).text()),
                Unit::Pct(n) if n >= 50. => Some("999".into()),
                Unit::Pct(_) => Some("0".into()),
                Unit::Em(n) => Some(Unit::Px((n * 16.).clamp(0., 999.)).text()),
            }
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => border(v),
        "border-width" => sides(v, |p| match p {
            "thin" => Some("1".into()),
            "medium" => Some("3".into()),
            "thick" => Some("5".into()),
            _ => match unit(p)? {
                Unit::Px(n) => Some(Unit::Px(n.clamp(0., 32.)).text()),
                _ => None,
            },
        }),
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            match unit(v)? {
                Unit::Px(n) => Some(Unit::Px(n.clamp(0., 32.)).text()),
                _ => None,
            }
        }
        "border-color" => sides(v, |p| color(p).map(|c| format!("#{c:06x}"))),
        "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            Some(format!("#{:06x}", color(v)?))
        }
        "border-style" => sides(v, |p| {
            Some(if matches!(p, "none" | "hidden") { "none" } else { "solid" }.into())
        }),
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            Some(if matches!(v, "none" | "hidden") { "none" } else { "solid" }.into())
        }
        "border-collapse" if matches!(v, "collapse" | "separate") => Some(value),
        "border-spacing" => pixels(v.split_ascii_whitespace().next()?),
        "display" => match v {
            "none" | "inline-block" | "block" | "inline" | "table" | "table-cell" | "table-row" => Some(value),
            "inline-table" | "inline-flex" => Some("inline-block".into()),
            "flex" | "grid" | "list-item" | "flow-root" => Some("block".into()),
            _ => None,
        },
        "visibility" if matches!(v, "hidden" | "collapse") => Some("hidden".into()),
        "visibility" if v == "visible" => Some(value),
        "opacity" => (v.parse::<f32>().ok()? <= 0.02).then(|| "0".into()),
        "overflow" | "overflow-x" | "overflow-y" if v == "hidden" => Some(value),
        "float" if matches!(v, "left" | "right" | "none") => Some(value),
        "box-sizing" if matches!(v, "border-box" | "content-box") => Some(value),
        "table-layout" if matches!(v, "fixed" | "auto") => Some(value),
        "white-space" => Some(
            match v {
                "nowrap" => "nowrap",
                "pre" => "pre",
                "pre-wrap" | "pre-line" | "break-spaces" => "pre-wrap",
                _ => "normal",
            }
            .into(),
        ),
        "word-break" => Some(if v == "break-all" { "break-all" } else { "normal" }.into()),
        "text-transform" if matches!(v, "uppercase" | "none" | "lowercase" | "capitalize") => Some(value),
        "font-style" => Some(if matches!(v, "italic" | "oblique") { "italic" } else { "normal" }.into()),
        "dir" | "direction" if matches!(v, "ltr" | "rtl") => Some(value),
        "line-height" if v == "normal" => Some(value),
        "line-height" => match unit(v)? {
            // A bare number is a factor of the font size, as is a percentage.
            Unit::Px(n) if v.bytes().all(|b| b.is_ascii_digit() || b == b'.') => {
                (n <= 8.).then(|| Unit::Pct((n * 100.).round()).text())
            }
            Unit::Px(n) => Some(Unit::Px(n.clamp(0., 400.)).text()),
            Unit::Pct(n) => Some(Unit::Pct(n.clamp(0., 800.).round()).text()),
            Unit::Em(n) => Some(Unit::Pct((n.clamp(0., 8.) * 100.).round()).text()),
        },
        "letter-spacing" => match unit(v)? {
            Unit::Px(n) => Some(Unit::Px(n.clamp(-4., 32.)).text()),
            Unit::Em(n) => Some(Unit::Em(n.clamp(-0.2, 2.)).text()),
            Unit::Pct(_) => None,
        },
        "max-height" => pixels(v),
        "width" | "height" | "min-width" | "max-width" | "min-height" => match v {
            "auto" | "none" | "initial" | "unset" | "fit-content" | "max-content" | "min-content" => {
                Some("auto".into())
            }
            _ => length(v),
        },
        "margin-top" | "margin-bottom" | "margin-left" | "margin-right" if v == "auto" => Some(value),
        "margin-top" | "margin-bottom" | "margin-left" | "margin-right" => pixels(v),
        "cellpadding" | "cellspacing" | "padding-top" | "padding-bottom" | "padding-right" | "padding-left" => {
            pixels(v)
        }
        "colspan" | "rowspan" => Some(v.parse::<u16>().ok()?.clamp(1, 64).to_string()),
        "font-weight"
            if matches!(v, "bold" | "bolder" | "normal" | "lighter")
                || number(v).is_some_and(|n| (100..=900).contains(&n)) =>
        {
            Some(value)
        }
        "text-decoration" | "text-decoration-line" => v
            .split_ascii_whitespace()
            .find(|p| matches!(*p, "none" | "underline" | "line-through"))
            .map(str::to_owned),
        "valign" | "vertical-align" => Some(
            match v {
                "top" | "text-top" => "top",
                "middle" => "middle",
                "bottom" | "text-bottom" => "bottom",
                "baseline" | "sub" | "super" => "baseline",
                _ => return None,
            }
            .into(),
        ),
        "margin" => sides(v, |part| if part == "auto" { Some(part.into()) } else { pixels(part) }),
        "padding" => sides(v, pixels),
        "background-repeat" if matches!(v, "repeat" | "repeat-x" | "repeat-y" | "no-repeat") => {
            Some(value)
        }
        "background" | "background-color" | "bgcolor" if matches!(v, "transparent" | "none") => {
            Some("none".into())
        }
        "color" | "bgcolor" | "background" | "background-color" | "text" => {
            Some(format!("#{:06x}", color(v)?))
        }
        "align" | "text-align" => Some(
            match v {
                "left" | "right" | "center" => v,
                "justify" | "start" => "start",
                "end" => "end",
                "middle" | "-webkit-center" | "-moz-center" => "center",
                _ => return None,
            }
            .into(),
        ),
        "font-size" => {
            let named = match v {
                "xx-small" => Some(9.),
                "x-small" => Some(10.),
                "small" => Some(13.),
                "medium" => Some(16.),
                "large" => Some(18.),
                "x-large" => Some(24.),
                "xx-large" => Some(32.),
                _ => None,
            };
            match (named, v) {
                (Some(n), _) => Some(Unit::Px(n).text()),
                (_, "smaller") => Some("0.83em".into()),
                (_, "larger") => Some("1.2em".into()),
                _ => match unit(v)? {
                    Unit::Px(n) => Some(Unit::Px(n.clamp(0., 160.)).text()),
                    Unit::Pct(n) => Some(Unit::Em(n.clamp(0., 1000.) / 100.).text()),
                    Unit::Em(n) => Some(Unit::Em(n.clamp(0., 10.)).text()),
                },
            }
        }
        "size" => Some(
            match v.trim_start_matches('+') {
                "1" => "10",
                "2" => "13",
                "3" => "16",
                "4" => "18",
                "5" => "24",
                "6" => "32",
                "7" => "48",
                _ => return None,
            }
            .into(),
        ),
        _ => None,
    }
}

/// The `font` shorthand: style and weight, then the size with an optional
/// line height, then the families. What it leaves out goes back to normal.
fn font(value: &str) -> Vec<String> {
    let (mut style, mut weight, mut size, mut leading) = ("normal", "normal".to_string(), None, "normal".to_string());
    let mut words = value.split_ascii_whitespace();
    for word in words.by_ref() {
        let lower = word.to_ascii_lowercase();
        let (first, second) = lower.split_once('/').unwrap_or((lower.as_str(), ""));
        match first {
            "italic" | "oblique" => style = "italic",
            "bold" | "bolder" | "lighter" => weight = first.to_string(),
            "normal" | "small-caps" => {}
            // A bare hundred before the size is a weight.
            _ if second.is_empty() && weight == "normal" && number(first).is_some_and(|n| (100..=900).contains(&n) && n % 100 == 0) => {
                weight = first.to_string()
            }
            _ => {
                if property("font-size", first).is_some() {
                    size = Some(first.to_string());
                    if !second.is_empty() {
                        leading = second.to_string();
                    }
                }
                break;
            }
        }
    }
    // Without a size and a family the declaration is not valid.
    let family = words.collect::<Vec<_>>().join(" ");
    let (Some(size), Some(family)) = (size, property("font-family", &family)) else {
        return Vec::new();
    };
    [("font-style", style), ("font-weight", &weight), ("font-size", &size), ("line-height", &leading), ("font-family", &family)]
        .into_iter()
        .filter_map(|(k, v)| property(k, v).map(|v| format!("{k}:{v}")))
        .collect()
}

fn declarations(css: &str) -> String {
    parse_declarations(css, false)
}

const DECLARATIONS: usize = 40;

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
                    // Colour functions contain spaces. Keep each one whole.
                    let mut parts = vec![];
                    let mut depth = 0;
                    let mut word = String::new();
                    for c in rest.chars() {
                        match c {
                            '(' => depth += 1,
                            ')' => depth -= 1,
                            _ => {}
                        }
                        if c.is_ascii_whitespace() && depth <= 0 {
                            if !word.is_empty() {
                                parts.push(std::mem::take(&mut word));
                            }
                        } else {
                            word.push(c);
                        }
                    }
                    if !word.is_empty() {
                        parts.push(word);
                    }
                    for part in parts.iter().take(8) {
                        for k in ["background-color", "background-repeat"] {
                            if let Some(v) = property(k, part) {
                                out.push(format!("{k}:{v}"))
                            }
                        }
                    }
                } else if key == "font" {
                    out.extend(font(value));
                } else if let Some(v) = property(&key, value) {
                    out.push(format!("{key}:{v}"));
                }
                if important {
                    for rule in &mut out[start_rule..] {
                        rule.push_str("!important");
                    }
                }
                if out.len() >= DECLARATIONS {
                    break;
                }
            }
            _ => {}
        }
    }
    if !recover && start < css.len() && out.len() < DECLARATIONS {
        if let Some((_, tail)) = css[start..].split_once(';') {
            let rest = parse_declarations(tail, true);
            out.extend(
                rest.split(';')
                    .take(DECLARATIONS - out.len())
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

const RULE_BYTES: usize = 768;

/// `td.name` or `.one.two`: every part must match the same element.
#[derive(Debug, PartialEq)]
struct Compound {
    tag: Option<String>,
    classes: Vec<String>,
    style: String,
    order: usize,
}

#[derive(Default, Debug, PartialEq)]
pub(crate) struct Stylesheet {
    // The merged values enforce the per-selector byte budget. Ranges
    // preserve the order of interleaved rules for multi-class elements.
    values: HashMap<String, String>,
    order: HashMap<String, Vec<(usize, std::ops::Range<usize>)>>,
    compound: Vec<Compound>,
    sequence: usize,
}

impl std::ops::Deref for Stylesheet {
    type Target = HashMap<String, String>;
    fn deref(&self) -> &Self::Target {
        &self.values
    }
}

impl Stylesheet {
    fn matching(&self, tag: &str, names: &str) -> String {
        let mut parts = Vec::new();
        let names: Vec<&str> = names.split_ascii_whitespace().take(12).collect();
        for name in &names {
            if let Some(ranges) = self.order.get(*name) {
                let value = &self.values[*name];
                for (order, range) in ranges {
                    parts.push((*order, &value[range.clone()]));
                }
            }
        }
        for rule in &self.compound {
            if rule.tag.as_deref().is_none_or(|t| t == tag)
                && rule.classes.iter().all(|c| names.contains(&c.as_str()))
            {
                parts.push((rule.order, rule.style.as_str()));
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

fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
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
        if supported.is_empty() || supported.len() > RULE_BYTES {
            continue;
        }
        for s in selector.split(',').take(16) {
            if result.len() + result.compound.len() >= 192 {
                return;
            }
            let s = s.trim();
            let mut pieces = s.split('.');
            let tag = pieces.next().unwrap_or("");
            let names: Vec<&str> = pieces.collect();
            if (!tag.is_empty() && !identifier(tag)) || names.iter().any(|n| !identifier(n)) {
                continue;
            }
            if tag.is_empty() && names.is_empty() {
                continue;
            }
            if !tag.is_empty() && !names.is_empty() || names.len() > 1 {
                if names.len() <= 4 {
                    result.compound.push(Compound {
                        tag: (!tag.is_empty()).then(|| tag.to_ascii_lowercase()),
                        classes: names.iter().map(|n| n.to_string()).collect(),
                        style: supported.clone(),
                        order: result.sequence,
                    });
                    result.sequence += 1;
                }
                continue;
            }
            let class = names.first().copied();
            let key = match class {
                Some(name) => name.to_string(),
                None => format!("@{}", tag.to_ascii_lowercase()),
            };
            let style = result.values.entry(key.clone()).or_default();
            if style.len() + supported.len() + usize::from(!style.is_empty()) <= RULE_BYTES {
                if !style.is_empty() {
                    style.push(';')
                }
                let start = style.len();
                style.push_str(&supported);
                if class.is_some() {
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
    const CSS_LIMIT: usize = 64 * 1024;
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

pub(crate) fn attribute(classes: &Stylesheet, tag: &str, name: &str, value: &str) -> Option<String> {
    let attr = match name {
        "background" => picture_id(value)?,
        "alt" => value.chars().take(160).collect(),
        "style" => declarations(value),
        "class" => classes.matching(tag, value),
        // HTML ignores trailing garbage after a dimension: width="600px".
        "width" | "height" => {
            let v = value.trim();
            let end = v
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(v.len());
            let n: f32 = v[..end].parse().ok()?;
            if v[end..].starts_with('%') {
                Unit::Pct(n.clamp(0., 1000.)).text()
            } else {
                Unit::Px(n.clamp(0., 4096.)).text()
            }
        }
        _ => property(name, value)?,
    };
    (!attr.is_empty() && attr.len() <= 6144).then_some(attr)
}

/// The document body is not part of the sanitized fragment. Its presentation
/// travels as one more element rule.
pub(crate) fn body(classes: &Stylesheet, html: &str) -> String {
    let mut out = vec![];
    let mut seen = false;
    tokens(html, |t| {
        if let Token::TagToken(tag) = t {
            if !seen && tag.kind == StartTag && &*tag.name == "body" {
                seen = true;
                for (name, key) in [("bgcolor", "background-color"), ("text", "color")] {
                    if let Some(v) = tag
                        .attrs
                        .iter()
                        .find(|a| &*a.name.local == name)
                        .and_then(|a| property(name, &a.value))
                    {
                        out.push(format!("{key}:{v}"));
                    }
                }
                for name in ["class", "style"] {
                    if let Some(v) = tag
                        .attrs
                        .iter()
                        .find(|a| &*a.name.local == name)
                        .and_then(|a| attribute(classes, "body", name, &a.value))
                    {
                        out.push(v);
                    }
                }
            }
        }
    });
    out.join(";")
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
    if tag.kind != StartTag || !matches!(&*tag.name, "table" | "td" | "div" | "th" | "body") {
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
