//! What Word and Excel put on the clipboard (`CF_HTML`), brought to the plain
//! inline styles the editor reads. Nothing here is trusted: what comes out still
//! goes through `mime::outgoing`.

use regex::{Captures, Regex};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

/// Style sheets longer than this are left out.
const MAX_SHEET: usize = 256 * 1024;

type Sheet = HashMap<String, String>;

static STYLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<style[^>]*>(.*?)</style>").unwrap());
static RULE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)([^{}]+)\{([^{}]*)\}").unwrap());
static CLASS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.([A-Za-z][\w-]*)\s*$").unwrap());
static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<(td|th|p|div|span|font)\b((?:[^>"']|"[^"]*"|'[^']*')*)>"#).unwrap()
});
static ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)([a-z][\w:-]*)\s*=\s*("[^"]*"|'[^']*'|[^\s"'>]+)"#).unwrap()
});

static TABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)<table\b((?:[^>"']|"[^"]*"|'[^']*')*)>"#).unwrap());

/// How cells with lines are written; every other look of a line becomes this.
const LINES: &str = "1px solid #dddddd";

/// The direction and the lines a table gives its cells, in the one form the
/// editor reads. The rest of what is on the tag says nothing about them.
fn table_tag(attributes: &str) -> String {
    let (mut dir, mut attribute, mut style) = (None, None, None);
    for attr in ATTR.captures_iter(attributes) {
        let value = attr[2]
            .trim_matches(['"', '\''])
            .trim()
            .to_ascii_lowercase();
        match attr[1].to_ascii_lowercase().as_str() {
            "dir" => dir = crate::bidi::parse_html_dir(&value).or(dir),
            "border" => attribute = Some(value != "0" && value != "0px"),
            "style" => {
                for (key, value) in value.split(';').filter_map(|d| d.split_once(':')) {
                    match (key.trim(), value.trim()) {
                        // The attribute is what tells a table's own direction.
                        ("direction", side @ ("ltr" | "rtl")) if dir.is_none() => {
                            dir = crate::bidi::parse_html_dir(side);
                        }
                        ("border", value) => style = lines(value),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let mut tag = String::from("<table");
    if let Some(dir) = dir {
        tag.push_str(&format!(" dir=\"{dir}\""));
    }
    // Word writes `border:none` on tables whose cells have lines, and says so
    // in the attribute.
    match attribute.or(style) {
        Some(true) => tag.push_str(&format!(" style=\"border:{LINES}\"")),
        Some(false) => tag.push_str(" style=\"border:none\""),
        None => {}
    }
    tag.push('>');
    tag
}

/// Whether a border has lines; `None` when it doesn't say.
fn lines(value: &str) -> Option<bool> {
    let words = || value.split_whitespace();
    let zero = |w: &str| {
        w.trim_end_matches(|c: char| c.is_ascii_alphabetic())
            .parse::<f32>()
            .is_ok_and(|n| n == 0.0)
    };
    if words().any(|w| matches!(w, "none" | "hidden") || zero(w)) {
        return Some(false);
    }
    words()
        .any(|w| {
            matches!(
                w,
                "solid" | "double" | "dashed" | "dotted" | "groove" | "ridge" | "inset" | "outset"
            )
        })
        .then_some(true)
}

fn is_table(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("<td") || lower.contains("<th")
}

/// The rules of the classes in the style sheets of `raw`: Excel writes the look
/// of its cells there and not on the cells.
pub(super) fn styles(raw: &str) -> Sheet {
    let mut sheet = Sheet::new();
    if !is_table(raw) {
        return sheet;
    }
    for style in STYLE.captures_iter(raw) {
        let css = style[1].replace("<!--", "").replace("-->", "");
        if css.len() > MAX_SHEET {
            continue;
        }
        for rule in RULE.captures_iter(&css) {
            let Some(kept) = declarations(&rule[2]) else {
                continue;
            };
            for selector in rule[1].split(',') {
                if let Some(class) = CLASS.captures(selector.trim()) {
                    let all = sheet.entry(class[1].to_owned()).or_default();
                    if !all.is_empty() {
                        all.push(';');
                    }
                    all.push_str(&kept);
                }
            }
        }
    }
    sheet
}

/// Writes the look of each cell and the text in it as one inline style.
pub(super) fn inline(fragment: &str, sheet: &Sheet) -> String {
    if !is_table(fragment) {
        return fragment.to_owned();
    }
    TAG.replace_all(fragment, |tag: &Captures<'_>| {
        let mut rest = String::new();
        let mut css: Vec<String> = Vec::new();
        let mut own = None;
        let cell = matches!(tag[1].to_ascii_lowercase().as_str(), "td" | "th");
        for attr in ATTR.captures_iter(&tag[2]) {
            let value = attr[2].trim_matches(['"', '\'']);
            match attr[1].to_ascii_lowercase().as_str() {
                "class" => css.extend(
                    value
                        .split_whitespace()
                        .filter_map(|c| sheet.get(c))
                        .cloned(),
                ),
                "style" => own = declarations(value),
                "align" => css.extend(declarations(&format!("text-align:{value}"))),
                "bgcolor" if cell => css.extend(declarations(&format!("background-color:{value}"))),
                "width" if cell => {
                    let unit = if value.ends_with(|c: char| c.is_ascii_digit()) {
                        "px"
                    } else {
                        ""
                    };
                    css.extend(declarations(&format!("width:{value}{unit}")));
                }
                _ => rest.push_str(&format!(" {}={}", &attr[1], &attr[2])),
            }
        }
        // What is written on the element itself comes last and wins.
        css.extend(own);
        let css = last_of_each(&css.join(";"));
        if css.is_empty() {
            format!("<{}{rest}>", &tag[1])
        } else {
            format!("<{}{rest} style=\"{css}\">", &tag[1])
        }
    })
    .into_owned()
}

/// Rows copied from Excel with the tag of the table they are from: it stands
/// before the copied part and holds the table's direction and its lines.
pub(super) fn with_table<'a>(raw: &str, fragment: &'a str) -> Cow<'a, str> {
    let start = fragment.trim_start().to_ascii_lowercase();
    // The columns can come before the rows.
    if !["<tr", "<td", "<col"].iter().any(|t| start.starts_with(t)) {
        return Cow::Borrowed(fragment);
    }
    let before = raw.find("<!--StartFragment-->").unwrap_or(0);
    match TABLE.find_iter(&raw[..before]).last() {
        Some(tag) => Cow::Owned(format!("{}{fragment}</table>", tag.as_str())),
        None => Cow::Borrowed(fragment),
    }
}

/// Excel marks the rows as the copied part and leaves the `<table>` around them
/// out. Rows without a table are no HTML, so they get one.
pub(super) fn prepare(html: &str) -> Cow<'_, str> {
    if TABLE.is_match(html) {
        let tags = TABLE.replace_all(html, |tag: &Captures<'_>| table_tag(&tag[1]));
        return Cow::Owned(rows_in_table(&tags).into_owned());
    }
    rows_in_table(html)
}

fn rows_in_table(html: &str) -> Cow<'_, str> {
    let lower = html.to_ascii_lowercase();
    let row = [lower.find("<tr"), lower.find("<td")]
        .into_iter()
        .flatten()
        .min();
    match row {
        Some(row) if lower.find("<table").is_none_or(|table| table > row) => {
            Cow::Owned(format!("<table>{html}</table>"))
        }
        _ => Cow::Borrowed(html),
    }
}

/// The declarations the editor keeps, in the form it reads them.
fn declarations(css: &str) -> Option<String> {
    let css = css.replace("&quot;", "'");
    let mut out = Vec::new();
    for declaration in css.split(';') {
        let Some((key, value)) = declaration.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().to_ascii_lowercase();
        let kept = match key.as_str() {
            "color" => color(&value).map(|c| ("color", c)),
            "background" | "background-color" => value
                .split_whitespace()
                .find_map(color)
                .map(|c| ("background-color", c)),
            "font-weight" => {
                (value == "bold" || value.parse::<u16>().is_ok()).then_some(("font-weight", value))
            }
            "font-style" => (value == "italic").then_some(("font-style", value)),
            "font-size" => length(&value).map(|px| ("font-size", format!("{px}px"))),
            "width" if value.ends_with('%') => Some(("width", value)),
            "width" => length(&value).map(|px| ("width", format!("{px}px"))),
            "border" => lines(&value).map(|on| ("border", drawn(on))),
            // Excel writes each side by itself: a cell with one line has lines.
            "border-top" | "border-right" | "border-bottom" | "border-left" => lines(&value)
                .filter(|on| *on)
                .map(|on| ("border", drawn(on))),
            "text-align" => matches!(value.as_str(), "left" | "right" | "center" | "justify")
                .then_some(("text-align", value)),
            "text-decoration" => {
                let lines: Vec<&str> = ["underline", "line-through"]
                    .into_iter()
                    .filter(|line| value.contains(line))
                    .collect();
                (!lines.is_empty()).then(|| ("text-decoration", lines.join(" ")))
            }
            _ => None,
        };
        out.extend(kept.map(|(key, value)| format!("{key}:{value}")));
    }
    (!out.is_empty()).then(|| out.join(";"))
}

fn drawn(on: bool) -> String {
    if on { LINES } else { "none" }.to_owned()
}

/// A property written twice counts as it was written last.
fn last_of_each(css: &str) -> String {
    let mut kept: Vec<(&str, &str)> = Vec::new();
    for (key, value) in css.split(';').filter_map(|d| d.split_once(':')) {
        kept.retain(|(k, _)| *k != key);
        kept.push((key, value));
    }
    kept.iter()
        .map(|(key, value)| format!("{key}:{value}"))
        .collect::<Vec<_>>()
        .join(";")
}

/// A length in whole pixels, from pixels or points.
fn length(value: &str) -> Option<u16> {
    let (number, scale) = match value.strip_suffix("pt") {
        Some(number) => (number, 4.0 / 3.0),
        None => (value.strip_suffix("px")?, 1.0),
    };
    let px = number.trim().parse::<f32>().ok()? * scale;
    (1.0..=2000.0).contains(&px).then(|| px.round() as u16)
}

/// `#rrggbb` for the ways Office writes a color. The colors of the window
/// (`windowtext`) are left to the reader's own.
fn color(value: &str) -> Option<String> {
    if let Some(hex) = value.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return match hex.len() {
            6 => Some(value.to_owned()),
            3 => Some(format!(
                "#{}",
                hex.chars().flat_map(|c| [c, c]).collect::<String>()
            )),
            _ => None,
        };
    }
    if let Some(parts) = value.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) {
        let parts: Vec<u8> = parts
            .split(',')
            .map(|p| p.trim().parse().ok())
            .collect::<Option<_>>()?;
        let [r, g, b] = parts[..] else {
            return None;
        };
        return Some(format!("#{r:02x}{g:02x}{b:02x}"));
    }
    let hex = match value {
        "white" => "#ffffff",
        "red" => "#ff0000",
        "yellow" => "#ffff00",
        "green" => "#008000",
        "blue" => "#0000ff",
        "gray" | "grey" => "#808080",
        "silver" => "#c0c0c0",
        "orange" => "#ffa500",
        "purple" => "#800080",
        _ => return None,
    };
    Some(hex.to_owned())
}
