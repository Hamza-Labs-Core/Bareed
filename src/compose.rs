//! Compose keeps formatting on UTF-8 ranges, separate from user text. Only
//! the worker serializes those ranges as HTML. No typed markup is trusted.
use crate::{provider::mime, store::val, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Serialize, Deserialize, Debug)]
struct Span {
    start: usize,
    end: usize,
    style: String,
    value: String,
}

#[derive(Default, Clone)]
pub struct Editor {
    text: String,
    spans: Vec<Span>,
}
impl Editor {
    pub fn open(text: &str, draft: &Value) -> Self {
        let mut spans: Vec<Span> =
            serde_json::from_value(draft["formats"].clone()).unwrap_or_default();
        spans.retain(|s| {
            s.start < s.end && text.is_char_boundary(s.start) && text.is_char_boundary(s.end)
        });
        Self {
            text: text.into(),
            spans,
        }
    }
    pub fn save(&self, draft: &mut Value) {
        draft["editorText"] = json!(self.text);
        draft["formats"] = json!(self.spans);
    }
    pub fn edited(&mut self, text: &str) {
        if self.text == text {
            return;
        }
        // Slint reports the resulting string. Find the replacement between
        // the common prefix and suffix, rounding to code point boundaries.
        let old = &self.text;
        let mut left = old
            .bytes()
            .zip(text.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        while !text.is_char_boundary(left) {
            left -= 1
        }
        let mut tail = old[left..]
            .bytes()
            .rev()
            .zip(text[left..].bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        while !text.is_char_boundary(text.len() - tail) {
            tail -= 1
        }
        let right = old.len() - tail;
        let after = text.len() - tail;
        self.spans.retain_mut(|s| {
            if s.end <= left {
                return true;
            }
            if s.start >= right {
                s.start = s.start - right + after;
                s.end = s.end - right + after;
                return true;
            }
            if s.style == "Picture" {
                return false;
            }
            if s.start > left {
                s.start = left
            }
            s.end = if s.end >= right {
                s.end - right + after
            } else {
                after
            };
            s.start < s.end
        });
        self.text = text.into();
    }
    pub fn format(&mut self, style: &str, a: i32, b: i32, value: &str) -> Result<()> {
        let mut start = a.min(b).max(0) as usize;
        let mut end = a.max(b).max(0) as usize;
        if !self.text.is_char_boundary(start) || !self.text.is_char_boundary(end) {
            return Err("Select the text again.".into());
        }
        if matches!(style, "Bullets" | "Numbers") {
            start = self.text[..start].rfind('\n').map_or(0, |n| n + 1);
            if end > start && self.text[..end].ends_with('\n') {
                end -= 1
            }
            end += self.text[end..].find('\n').unwrap_or(self.text.len() - end);
        }
        if start == end {
            return Err("Select text to format first.".into());
        }
        if style == "Link"
            && (value.len() > 2048
                || !url::Url::parse(value)
                    .is_ok_and(|url| matches!(url.scheme(), "https" | "http" | "mailto")))
        {
            return Err("Enter an https://, http:// or mailto: link.".into());
        }
        let value = if style == "Link" { value } else { "" };
        let mut toggle = false;
        self.spans.retain(|s| {
            if s.end <= start || s.start >= end || s.style == "Picture" {
                return true;
            }
            if style == "Clear" {
                return false;
            }
            if s.style == style
                || matches!(style, "Small" | "Large")
                    && matches!(s.style.as_str(), "Small" | "Large")
                || matches!(style, "Bullets" | "Numbers")
                    && matches!(s.style.as_str(), "Bullets" | "Numbers")
            {
                toggle |= s.style == style && s.start == start && s.end == end && s.value == value;
                return false;
            }
            true
        });
        if !toggle && style != "Clear" {
            if self.spans.len() >= 256 {
                return Err("Too many formatted selections.".into());
            }
            self.spans.push(Span {
                start,
                end,
                style: style.into(),
                value: value.into(),
            });
        }
        Ok(())
    }
    pub fn picture(&mut self, at: usize, id: &str) -> String {
        let start = if self.text.is_char_boundary(at) {
            self.spans
                .iter()
                .find(|s| s.style == "Picture" && s.start < at && at < s.end)
                .map_or(at, |s| s.end)
        } else {
            self.text.len()
        };
        let mut text = self.text.clone();
        text.insert_str(start, "[Picture]");
        // Repeated identical markers make a prefix/suffix diff ambiguous.
        // Shift the actual insertion point explicitly.
        for span in &mut self.spans {
            if span.start >= start {
                span.start += 9;
            }
            if span.end > start {
                span.end += 9;
            }
        }
        self.text.clone_from(&text);
        self.spans.push(Span {
            start,
            end: start + 9,
            style: "Picture".into(),
            value: id.into(),
        });
        text
    }
    pub fn remove(&mut self, id: &str) -> String {
        if let Some(s) = self
            .spans
            .iter()
            .find(|s| s.style == "Picture" && s.value == id)
        {
            let (start, end) = (s.start, s.end);
            self.text.replace_range(start..end, "");
            let shift = |n: usize| n.min(start) + n.saturating_sub(end);
            self.spans.retain_mut(|s| {
                s.start = shift(s.start);
                s.end = shift(s.end);
                s.start < s.end
            });
        }
        self.text.clone()
    }
    fn html(&self) -> Result<String> {
        let mut cuts = vec![0, self.text.len()];
        for s in &self.spans {
            cuts.extend([s.start, s.end])
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut out = String::new();
        let mut list = "";
        for pair in cuts.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let active = || {
                self.spans
                    .iter()
                    .filter(|s| s.start <= start && s.end >= end)
            };
            let next = active()
                .find_map(|s| match s.style.as_str() {
                    "Bullets" => Some("ul"),
                    "Numbers" => Some("ol"),
                    _ => None,
                })
                .unwrap_or("");
            if next != list {
                if !list.is_empty() {
                    out.push_str(&format!("</li></{list}>"))
                }
                if !next.is_empty() {
                    out.push_str(&format!("<{next}><li>"))
                }
                list = next;
            }
            if let Some(img) = active().find(|s| s.style == "Picture") {
                if img.start == start {
                    out.push_str(&format!("<img src=\"cid:{}@bareed\">", escape(&img.value)))
                }
                continue;
            }
            let open_start = out.len();
            let mut close = vec![];
            for span in active() {
                let (open, tag) = match span.style.as_str() {
                    "Bold" => ("<b>".into(), "</b>"),
                    "Italic" => ("<i>".into(), "</i>"),
                    "Underline" => ("<u>".into(), "</u>"),
                    "Small" => ("<font size=\"2\">".into(), "</font>"),
                    "Large" => ("<font size=\"5\">".into(), "</font>"),
                    "Link" => (format!("<a href=\"{}\">", escape(&span.value)), "</a>"),
                    _ => continue,
                };
                out.push_str(&open);
                close.push(tag)
            }
            let text = escape(&self.text[start..end]);
            if list.is_empty() {
                out.push_str(&text.replace('\n', "<br>"))
            } else {
                let ending = close.iter().rev().copied().collect::<String>();
                let opening = &out[open_start..];
                let boundary = format!("{ending}</li><li>{opening}");
                if text.matches('\n').count().saturating_mul(boundary.len()) > 2 << 20 {
                    return Err("Formatted list is too large.".into());
                }
                out.push_str(&text.replace('\n', &boundary));
            }
            out.extend(close.into_iter().rev());
            if out.len() > 2 << 20 {
                return Err("Formatted message is too large.".into());
            }
        }
        if !list.is_empty() {
            out.push_str(&format!("</li></{list}>"))
        }
        Ok(mime::outgoing(&out))
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn quote(draft: &mut Value, original: &Value) {
    let text = val(original, "/body/content");
    let html = if draft["forwardSource"].is_string()
        && original["attachments"].is_array()
        && original["pictureHtml"]
            .as_str()
            .is_some_and(|html| !html.is_empty())
    {
        mime::outgoing(&val(original, "/pictureHtml"))
    } else {
        mime::safe_html(&val(original, "/html"))
    };
    draft["quoteText"] = json!(text);
    draft["quoteHtml"] = json!(if html.trim().is_empty() {
        escape(&text).replace('\n', "<br>")
    } else {
        html
    });
}

pub fn finish(draft: &mut Value) -> Result<()> {
    let Some(text) = draft["editorText"].as_str() else {
        return Ok(());
    };
    let editor = Editor::open(text, draft);
    let mut html = editor.html()?;
    let mut plain = editor.text.clone();
    if let Some(quote) = draft["quoteHtml"].as_str().filter(|s| !s.is_empty()) {
        html.push_str(&format!(
            "<br><blockquote>{}</blockquote>",
            mime::outgoing(quote)
        ));
        plain.push_str("\n\n");
        plain.push_str(&val(draft, "/quoteText"));
    }
    for span in editor.spans.iter().filter(|s| s.style == "Picture") {
        let file = draft["attachments"]
            .as_array_mut()
            .and_then(|files| files.iter_mut().find(|f| f["fileId"] == span.value))
            .ok_or("An inline picture is missing. Insert it again.")?;
        file["isInline"] = json!(true);
        file["contentId"] = json!(format!("{}@bareed", span.value));
    }
    draft["html"] = json!(html);
    draft["body"] = json!(plain);
    Ok(())
}

pub fn preview(
    store: &crate::store::Store,
    account: &str,
    mut draft: Value,
    picked: Vec<std::sync::Arc<crate::attachments::Picked>>,
) -> Result<Vec<crate::pictures::Block>> {
    use base64::Engine;
    let mut files = vec![];
    if let Some(id) = draft["id"].as_str() {
        let mut saved = store.record(account, "drafts", id)?;
        if draft["quoted"] == true {
            draft["quoteHtml"] = saved["quoteHtml"].take();
            draft["quoteText"] = saved["quoteText"].take();
        }
        if let Value::Array(saved) = saved["attachments"].take() {
            files = saved
        }
    }
    if draft["quoted"] == true {
        if let Some(source) = draft["quoteSource"].as_str() {
            let original = store.record(account, "Mail", source)?;
            quote(&mut draft, &original);
        }
    }
    for file in picked {
        if draft["formats"].as_array().is_some_and(|spans| {
            spans
                .iter()
                .any(|s| s["style"] == "Picture" && s["value"] == file.id)
        }) {
            files.push(json!({"fileId":file.id,"contentBytes":base64::engine::general_purpose::STANDARD.encode(&file.bytes)}));
        }
    }
    draft["attachments"] = Value::Array(files);
    finish(&mut draft)?;
    Ok(crate::pictures::preview(
        draft["html"].as_str().unwrap_or(""),
        &draft["attachments"],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_edits_preserve_formatting_and_never_interpret_user_tags() {
        let mut e = Editor::open("Hi <script>\nOne\nTwo", &Value::Null);
        e.format("Bold", 0, 2, "").unwrap();
        e.format("Italic", 0, 2, "").unwrap();
        e.format("Underline", 0, 2, "").unwrap();
        e.format("Large", 0, 2, "").unwrap();
        e.format("Link", 0, 2, "https://example.test").unwrap();
        assert!(e.format("Link", 0, 2, "javascript:bad").is_err());
        e.format("Numbers", 12, 19, "").unwrap();
        e.edited("\u{2709} Hi <script>\nOne\nTwo");
        let html = e.html().unwrap();
        for token in [
            "<b>",
            "<i>",
            "<u>",
            "size=\"5\"",
            "https://example.test",
            "&lt;script&gt;",
            "<ol><li>One</li><li>Two</li></ol>",
        ] {
            assert!(html.contains(token), "{html}");
        }
        assert!(!html.contains("<script>"));
    }
    #[test]
    fn picture_round_trips_and_quote_is_sanitized_once() {
        let mut e = Editor::open("Hi\n\n-- \nPat", &Value::Null);
        e.picture(2, "abc");
        let mut d = json!({"attachments":[{"fileId":"abc"}]});
        e.save(&mut d);
        quote(
            &mut d,
            &json!({"html":"<script>evil</script><b>Original</b><img src='https://spy.test/x'>","body":{"content":"Original"}}),
        );
        finish(&mut d).unwrap();
        finish(&mut d).unwrap();
        let html = val(&d, "/html");
        assert!(html.contains("cid:abc@bareed"));
        assert_eq!(d["attachments"][0]["contentId"], "abc@bareed");
        assert_eq!(html.matches("Pat").count(), 1);
        assert_eq!(html.matches("<blockquote><b>Original</b>").count(), 1);
        assert!(!html.contains("evil") && !html.contains("spy.test"));
        assert_eq!(d["body"], "Hi[Picture]\n\n-- \nPat\n\nOriginal");
        assert_eq!(e.remove("abc"), "Hi\n\n-- \nPat");
    }
}
