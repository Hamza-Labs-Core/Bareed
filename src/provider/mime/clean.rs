//! Sanitized copies of HTML mail. Nothing here loads or runs anything.
use std::collections::{HashMap, HashSet};

/// Remote images and CSS URLs can identify the reader. Keep typography,
/// tables and links; drop everything that loads or runs.
pub fn safe_html(html: &str) -> String {
    clean(html, false, false)
}

/// Only outbound mail may contain live image tags, and only for local CIDs.
pub fn outgoing(html: &str) -> String {
    clean(html, true, false)
}

/// The reading pane treats sources as data. Never give this copy to an HTML viewer.
pub fn picture_html(html: &str) -> String {
    // A message is long by what is left of it once its crowded tags are cut down.
    let bounded = crate::pictures::uncrowded(html);
    let html: &str = &bounded;
    if html.len() > crate::pictures::HTML_LIMIT {
        return String::new();
    }
    let cleaned = clean(html, true, true);
    // Escaping can grow the copy; past the limit the layout would drop every picture.
    if cleaned.len() > crate::pictures::HTML_LIMIT || !(cleaned.contains("<img ") || crate::pictures::mail::uses_layout(&cleaned)) {
        return String::new();
    }
    cleaned
}

/// Keep the regular sanitized HTML as the single source for a plain
/// table. The reader can reuse it after checking the legacy copy once.
pub(crate) fn stored_html(html: &str) -> (String, String) {
    let safe = safe_html(html);
    let pictures = picture_html(html);
    let extra = if pictures == safe { String::new() } else { pictures };
    (safe, extra)
}

/// The text of a message for rules, search and replies: what the reader shows
/// of the two copies `stored_html` made, without what their styles hide.
pub(crate) fn shown_text(html: &str, pictures: &str) -> String {
    let shown = if pictures.is_empty() { None } else { crate::pictures::mail::tree::shown(pictures) };
    crate::rich::plain(shown.as_deref().unwrap_or(html))
}

/// Extracts the document-level `dir` attribute from `<body>` (preferred) or
/// `<html>` before `ammonia` strips those wrapper tags, so inherited document
/// direction (`<body dir="rtl">`, `<html dir="rtl">`) survives sanitization.
/// Properly switches the html5ever tokenizer into raw/script/rcdata states for
/// `<script>`, `<style>`, `<title>`, etc., so `<head><script>...</script></head><body dir="rtl">`
/// is parsed accurately.
pub(crate) fn document_dir(html: &str) -> Option<&'static str> {
    use html5ever::tokenizer::states::{RawKind, Rawtext, Rcdata, ScriptData};
    use html5ever::tokenizer::{
        BufferQueue, EndTag, StartTag, Token, TokenSink, TokenSinkResult, Tokenizer,
    };
    struct DirSink {
        html_dir: std::cell::Cell<Option<&'static str>>,
        body_dir: std::cell::Cell<Option<&'static str>>,
        in_head: std::cell::Cell<bool>,
        done: std::cell::Cell<bool>,
    }
    impl TokenSink for DirSink {
        type Handle = ();
        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            if self.done.get() {
                return TokenSinkResult::Continue;
            }
            if let Token::TagToken(tag) = token {
                let name = &*tag.name;
                if tag.kind == EndTag {
                    if name == "head" {
                        self.in_head.set(false);
                    }
                    return TokenSinkResult::Continue;
                }
                if tag.kind == StartTag {
                    if name == "html" || name == "body" {
                        let css_dir = tag
                            .attrs
                            .iter()
                            .find(|a| &*a.name.local == "style")
                            .and_then(|a| crate::bidi::parse_css_direction(&a.value));
                        let dir = css_dir.or_else(|| {
                            tag.attrs
                                .iter()
                                .find(|a| &*a.name.local == "dir")
                                .and_then(|a| crate::bidi::parse_html_dir(&a.value))
                        });
                        if name == "body" {
                            if dir.is_some() {
                                self.body_dir.set(dir);
                            }
                            self.done.set(true);
                        } else if self.html_dir.get().is_none() {
                            self.html_dir.set(dir);
                        }
                    } else if name == "head" {
                        self.in_head.set(true);
                    } else if name == "script" {
                        return TokenSinkResult::RawData(RawKind::ScriptData);
                    } else if matches!(name, "style" | "noscript" | "noembed" | "noframes" | "iframe" | "xmp") {
                        return TokenSinkResult::RawData(RawKind::Rawtext);
                    } else if matches!(name, "title" | "textarea") {
                        return TokenSinkResult::RawData(RawKind::Rcdata);
                    } else if !self.in_head.get()
                        && !matches!(name, "meta" | "link" | "base" | "template")
                    {
                        self.done.set(true);
                    }
                }
            }
            let _ = (Rawtext, Rcdata, ScriptData);
            TokenSinkResult::Continue
        }
    }
    let sink = DirSink {
        html_dir: std::cell::Cell::new(None),
        body_dir: std::cell::Cell::new(None),
        in_head: std::cell::Cell::new(false),
        done: std::cell::Cell::new(false),
    };
    let input = BufferQueue::default();
    input.push_back(html.into());
    let parser = Tokenizer::new(sink, Default::default());
    let _ = parser.feed(&input);
    parser.end();
    parser.sink.body_dir.get().or_else(|| parser.sink.html_dir.get())
}

pub(super) fn clean(html: &str, images: bool, remote: bool) -> String {
    // A tag of very many attributes costs every reader of tags the square
    // of their number. Such a tag is cut down to its name here, once,
    // before anything reads the copy: what is stored has no such tag in it.
    let bounded = crate::pictures::uncrowded(html);
    let html: &str = &bounded;
    let doc_dir = document_dir(html);
    let mut tags: HashSet<&str> = [
        "a", "b", "bdi", "blockquote", "br", "code", "dd", "div", "dl", "dt", "em", "h1", "h2", "h3",
        "h4", "h5", "h6", "hr", "i", "li", "ol", "p", "pre", "s", "small", "span", "strong",
        "sub", "sup", "table", "tbody", "td", "th", "thead", "tr", "u", "ul",
    ]
    .into();
    let mut attrs: HashMap<&str, HashSet<&str>> = [
        ("a", ["href", "title"].into()),
        ("ol", ["start"].into()),
        ("td", ["colspan", "rowspan"].into()),
        ("th", ["colspan", "rowspan"].into()),
    ]
    .into();
    let generic_attrs: HashSet<&str> = ["dir"].into();
    let outgoing_mode = images && !remote;
    if images {
        tags.extend(["img", "font"]);
        attrs.insert(
            "img",
            if outgoing_mode {
                ["src", "alt"].into()
            } else {
                ["src"].into()
            },
        );
        attrs.insert(
            "font",
            if outgoing_mode {
                ["size", "color", "face"].into()
            } else {
                ["size"].into()
            },
        );
        if outgoing_mode {
            for styled_tag in [
                "span",
                "p",
                "div",
                "li",
                "ol",
                "ul",
                "blockquote",
                "h1",
                "h2",
                "h3",
                "h4",
                "h5",
                "h6",
                "code",
                "pre",
                "hr",
                "table",
                "td",
                "th",
            ] {
                attrs.entry(styled_tag).or_default().insert("style");
            }
        }
    }
    if remote {
        tags.insert("center");
        attrs.insert("font", ["size", "color", "face"].into());
    }
    let classes = remote.then(|| crate::pictures::mail::classes(html));
    let mut elements: Vec<_> = classes.iter().flat_map(|sheet| sheet.iter())
        .filter_map(|(k,v)| Some((k.strip_prefix('@')?.to_owned(), v.clone())))
        .collect();
    // Store each validated element rule once. Repeating it on every span
    // could multiply the message past the reader's byte budget.
    elements.sort_unstable();
    let mut copy = String::new();
    // The body element does not survive sanitization. Its presentation does.
    if let Some(sheet) = &classes {
        let mut rule = elements
            .iter()
            .position(|(tag, _)| tag == "body")
            .map(|i| elements.remove(i).1)
            .unwrap_or_default();
        let own = crate::pictures::mail::body(sheet, html);
        if !own.is_empty() {
            if !rule.is_empty() {
                rule.push(';');
            }
            rule.push_str(&own);
        }
        if !rule.is_empty() && rule.len() <= 2048 {
            elements.push(("body".into(), rule));
        }
    }
    // A rule is stored under the name of an element, and a name is
    // letters and digits: nothing a sender writes is stored under another
    // key, such as the one the doctype is stored under below.
    elements.retain(|(tag, _)| !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric()));
    // A value is made of words, numbers and a picture's encoded address.
    // Nothing that could end the attribute it is written into goes past here.
    elements.retain(|(_, value)| {
        let plain = !value.contains(['"', '<', '>', '&']) && !value.chars().any(char::is_control);
        debug_assert!(plain, "a rule that isn't from the closed vocabulary: {value}");
        plain
    });
    for (tag, value) in &elements {
        copy.push_str(&format!(r#"<span data-reader="{tag}:{value}"></span>"#));
    }
    // The doctype does not survive sanitization. What it says about how
    // tables take their text does: it is one more rule ahead of the copy.
    if remote && crate::pictures::mail::quirky(html) {
        copy.push_str(r#"<span data-reader="!quirks:1"></span>"#);
    }
    let cleaned = ammonia::Builder::new()
        .attribute_filter(move |tag, attr, value| {
            if let Some(classes) = &classes {
                if matches!(attr, "style" | "class" | "align" | "bgcolor" | "width" | "height" | "background" | "valign" | "alt" | "cellpadding" | "cellspacing")
                    || tag == "font" && matches!(attr, "size" | "color" | "face")
                {
                    return crate::pictures::mail::attribute(classes, tag, attr, value).map(Into::into);
                }
            }
            if tag == "img" && attr == "src" {
                let ordinary = value.len() <= 4096 && (value.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("cid:"))
                    || remote && crate::pictures::https(value));
                if !(ordinary || remote && crate::pictures::data_image(value).is_some())
                    || value.contains(['<', '>']) || value.chars().any(char::is_control) {
                    return None;
                }
            }
            if tag == "img" && attr == "alt" && outgoing_mode {
                let clean: String = value
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control() && !crate::bidi::is_bidi_control(*c))
                    .take(512)
                    .collect();
                return (!clean.is_empty()).then(|| clean.into());
            }
            if tag == "font" {
                if outgoing_mode {
                    return match attr {
                        "size" if matches!(value, "1" | "2" | "3" | "4" | "5" | "6" | "7") => {
                            Some(value.into())
                        }
                        "color" => clean_hex_color(value).map(Into::into),
                        "face" => crate::rich_editor::sanitize_font_family(value).map(Into::into),
                        _ => None,
                    };
                }
                if !matches!(value, "1" | "2" | "3" | "4" | "5" | "6" | "7") {
                    return None;
                }
            }
            if attr == "style" && outgoing_mode {
                return clean_outgoing_style(value).map(Into::into);
            }
            if tag == "ol" && attr == "start" {
                let trimmed = value.trim();
                let n: i64 = trimmed.parse().ok()?;
                return (-1_000_000_000..=1_000_000_000)
                    .contains(&n)
                    .then(|| n.to_string().into());
            }
            if attr == "dir" {
                return crate::bidi::parse_html_dir(value).map(Into::into);
            }
            if tag == "a" && attr == "href" && !["https://", "http://", "mailto:"].iter().any(|prefix| value.to_ascii_lowercase().starts_with(prefix)) {
                return None;
            }
            Some(value.into())
        })
        .tags(tags)
        // The reader shows the body. A document title is not part of it.
        .clean_content_tags(if remote { ["script", "style", "title"].into() } else { ["script", "style"].into() })
        .tag_attributes(attrs)
        .generic_attributes(if remote {
            ["style", "class", "align", "bgcolor", "width", "height", "background", "valign", "alt", "cellpadding", "cellspacing", "dir"].into()
        } else {
            generic_attrs
        })
        .set_tag_attribute_value("a", "target", "_blank")
        .url_schemes(if remote { ["http", "https", "mailto", "cid", "data"].into() } else { ["http", "https", "mailto", "cid"].into() })
        .url_relative(ammonia::UrlRelative::Deny)
        .clean(html)
        .to_string();
    let cleaned = match doc_dir {
        Some(dir) if !cleaned.trim().is_empty() => format!("<div dir=\"{dir}\">{cleaned}</div>"),
        _ => cleaned,
    };
    if copy.is_empty() { return cleaned; }
    copy.push_str(&cleaned);
    copy
}

fn clean_hex_color(value: &str) -> Option<String> {
    let hex = value.trim().strip_prefix('#')?;
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("#{}", hex.to_ascii_lowercase()))
    } else {
        None
    }
}

/// Strictly allowlists safe CSS declarations emitted by Bareed's rich compose editor.
/// Never allows `url(...)`, `expression(...)`, `@import`, CSS comments/escapes,
/// `!important`, layout/hiding properties, duplicates, or unknown properties.
fn clean_outgoing_style(style: &str) -> Option<String> {
    if style.len() > 512
        || style.chars().any(|c| c.is_control() || crate::bidi::is_bidi_control(c))
        || style.contains("/*")
        || style.contains("*/")
        || style.contains(['\\', '"', '\'', '<', '>', '@', '!'])
    {
        return None;
    }
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for decl in style.split(';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_k, raw_v)) = trimmed.split_once(':') else {
            continue;
        };
        let key = raw_k.trim().to_ascii_lowercase();
        let val = raw_v.trim();
        let lower = val.to_ascii_lowercase();
        if lower.contains("url(")
            || lower.contains("expression(")
            || lower.contains("import")
            || !seen.insert(key.clone())
        {
            continue;
        }
        let cleaned = match key.as_str() {
            "color" | "background-color" => clean_hex_color(val),
            "font-family" => crate::rich_editor::sanitize_font_family(val),
            "font-size" => {
                if let Some(n) = lower.strip_suffix("px").and_then(|s| s.trim().parse::<u16>().ok()) {
                    (8..=72).contains(&n).then(|| format!("{n}px"))
                } else if let Some(n) = lower.strip_suffix("pt").and_then(|s| s.trim().parse::<u16>().ok()) {
                    (6..=54).contains(&n).then(|| format!("{n}pt"))
                } else {
                    None
                }
            }
            "text-align" => matches!(
                lower.as_str(),
                "left" | "center" | "right" | "justify" | "start" | "end"
            )
            .then(|| lower.clone()),
            "margin-left" | "margin-right" | "padding-left" | "padding-right" => lower
                .strip_suffix("px")
                .and_then(|s| s.trim().parse::<u16>().ok())
                .filter(|&n| n <= 320)
                .map(|n| format!("{n}px")),
            // What tables written in Bareed need, and nothing that hides or moves text.
            "border" => match lower.as_str() {
                "none" | "0" | "0px" => Some("none".to_owned()),
                "1px solid #dddddd" => Some(lower.clone()),
                _ => None,
            },
            "border-collapse" => (lower == "collapse").then(|| lower.clone()),
            "padding" => lower
                .strip_suffix("px")
                .and_then(|s| s.trim().parse::<u16>().ok())
                .filter(|&n| n <= 40)
                .map(|n| format!("{n}px")),
            "width" => match lower.strip_suffix('%') {
                Some(n) => n
                    .trim()
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (1..=100).contains(n))
                    .map(|n| format!("{n}%")),
                None => lower
                    .strip_suffix("px")
                    .and_then(|s| s.trim().parse::<u16>().ok())
                    .filter(|n| (1..=2000).contains(n))
                    .map(|n| format!("{n}px")),
            },
            "font-weight" => (matches!(lower.as_str(), "bold" | "normal")
                || lower.parse::<u16>().is_ok_and(|n| (100..=900).contains(&n)))
            .then(|| lower.clone()),
            "font-style" => matches!(lower.as_str(), "italic" | "normal").then(|| lower.clone()),
            "text-decoration" => matches!(
                lower.as_str(),
                "underline" | "line-through" | "underline line-through"
            )
            .then(|| lower.clone()),
            _ => None,
        };
        if let Some(v) = cleaned {
            kept.push(format!("{key}:{v}"));
        }
    }
    (!kept.is_empty()).then(|| kept.join(";"))
}
