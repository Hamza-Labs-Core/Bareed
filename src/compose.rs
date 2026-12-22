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
    selection: Option<(i32, i32)>,
    legacy: bool,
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
            selection: None,
            legacy: draft["id"].is_string() && !draft["editorText"].is_string(),
        }
    }
    pub fn save(&self, draft: &mut Value) {
        if self.legacy {
            return;
        }
        draft["editorText"] = json!(self.text);
        draft["formats"] = json!(self.spans);
    }
    pub fn edited(&mut self, text: &str) {
        if self.text == text {
            return;
        }
        // Slint reports the resulting string. Find the replacement between
        // the common prefix and suffix, rounding to code point boundaries.
        self.legacy = false;
        self.selection = None;
        let old = &self.text;
        let mut left = old
            .bytes()
            .zip(text.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        while !text.is_char_boundary(left) {
            left -= 1
        }
        // An inserted '[' can look like the first byte of a marker.
        if text.len() > old.len() {
            if let Some(pic) = self
                .spans
                .iter()
                .find(|s| s.style == "Picture" && s.start < left && left < s.end)
            {
                let shifted = pic.start + text.len() - old.len();
                if text.get(shifted..) == Some(&old[pic.start..]) {
                    left = pic.start;
                }
            }
        }
        // Deleting a duplicate '[' can likewise consume the marker's first byte.
        if text.len() < old.len() {
            if let Some(pic) = self.spans.iter().find(|s| s.style == "Picture" && s.start <= left && left < s.end) {
                if let Some(shifted) = pic.start.checked_sub(old.len() - text.len()) {
                    if text.get(shifted..) == Some(&old[pic.start..]) {
                        left = shifted;
                    }
                }
            }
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
    pub fn selected(&mut self, a: i32, b: i32) {
        if a != b {
            self.selection = Some((a, b));
        }
    }
    pub fn pictures(&self) -> Vec<String> {
        self.spans
            .iter()
            .filter(|s| s.style == "Picture")
            .map(|s| s.value.clone())
            .collect()
    }
    pub fn format(&mut self, style: &str, a: i32, b: i32, value: &str) -> Result<()> {
        self.selected(a, b);
        let (a, b) = if matches!(style, "Bullets" | "Numbers") {
            (a, b)
        } else {
            self.selection.unwrap_or((a, b))
        };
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
        let link = if style == "Link" {
            // A typed space or quote is encoded, as in a message; then the
            // same check as a click: a link that would not open is not written.
            let typed = value.trim();
            Some(
                (!typed.chars().any(char::is_control))
                    .then(|| crate::rich::url(typed))
                    .flatten()
                    .and_then(|link| crate::provider::net::clean_link(&link).ok())
                    .ok_or("Enter an https://, http:// or mailto: link.")?,
            )
        } else {
            None
        };
        let value = link.as_deref().unwrap_or("");
        let mut next = Vec::new();
        let mut toggle = false;
        for s in &self.spans {
            let affected = style == "Clear"
                || style == s.style
                || matches!(style, "Small" | "Large")
                    && matches!(s.style.as_str(), "Small" | "Large")
                || matches!(style, "Numbers" | "Bullets")
                    && matches!(s.style.as_str(), "Numbers" | "Bullets");
            if !affected || s.end <= start || s.start >= end || s.style == "Picture" {
                next.push(s.clone());
                continue;
            }
            toggle |= s.style == style && s.start <= start && s.end >= end && s.value == value;
            if s.start < start {
                next.push(Span {
                    end: start,
                    ..s.clone()
                });
            }
            if s.end > end {
                next.push(Span {
                    start: end,
                    ..s.clone()
                });
            }
        }
        if !toggle && style != "Clear" {
            next.push(Span {
                start,
                end,
                style: style.into(),
                value: value.into(),
            });
        }
        if next.len() > 256 {
            return Err("Too many formatted selections.".into());
        }
        self.spans = next;
        self.legacy = false;
        Ok(())
    }
    pub fn picture(&mut self, at: usize, id: &str) -> String {
        self.selection = None;
        self.legacy = false;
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
            self.selection = None;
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
                if text.matches('\n').count().saturating_mul(boundary.len())
                    > crate::rich_editor::MAX_HTML_BYTES
                {
                    return Err("Formatted list is too large.".into());
                }
                out.push_str(&text.replace('\n', &boundary));
            }
            out.extend(close.into_iter().rev());
            if out.len() > crate::rich_editor::MAX_HTML_BYTES {
                return Err("Formatted message is too large.".into());
            }
        }
        if !list.is_empty() {
            out.push_str(&format!("</li></{list}>"))
        }
        // Wrap outgoing HTML in dir="auto" when it contains any RTL script so
        // external mail clients align Arabic/Hebrew/Persian/Urdu paragraphs
        // right-to-left while keeping pure-LTR output compact and unchanged.
        let wrapped = if crate::bidi::has_rtl(&self.text) {
            if !out.contains("<ul") && !out.contains("<ol") && out.contains("<br>") {
                out.split("<br>")
                    .map(|p| {
                        if p.is_empty() {
                            "<div dir=\"auto\"><br></div>".to_owned()
                        } else {
                            format!("<div dir=\"auto\">{p}</div>")
                        }
                    })
                    .collect::<String>()
            } else {
                format!("<div dir=\"auto\">{out}</div>")
            }
        } else {
            out
        };
        Ok(mime::outgoing(&wrapped))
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
    if draft["quoted"] == false {
        if let Some(fields) = draft.as_object_mut() {
            fields.remove("quoteHtml");
            fields.remove("quoteText");
        }
    }
    if draft["richDoc"].is_object() {
        // T4: enforce the exact same size + 16 MiB richDoc JSON validation at Save
        // as on Reopen (`reader::Query::EditDraft`).
        crate::rich_editor::RichDocument::validate_draft_for_editor(draft)?;
        let doc = crate::rich_editor::RichDocument::try_open_from_draft(
            draft["editorText"].as_str().unwrap_or(""),
            draft,
        )?;
        let mut plain = doc.to_plain_text();
        if doc.plain_text_mode {
            if let Some(quote_text) = draft["quoteText"].as_str().filter(|s| !s.is_empty()) {
                plain.push_str("\n\n");
                plain.push_str(quote_text);
            }
            // Keep inline pictures intact on the editable draft so saving in plain-text
            // mode or switching back to Rich mode never loses them; outgoing plain-text
            // sends omit inline pictures in jobs/providers.
            for pic_id in doc.pictures() {
                if let Some(file) = draft["attachments"]
                    .as_array_mut()
                    .and_then(|files| files.iter_mut().find(|f| f["fileId"] == pic_id))
                {
                    file["isInline"] = json!(true);
                    file["contentId"] = json!(format!("{pic_id}@bareed"));
                }
            }
            draft["plainTextOnly"] = json!(true);
            draft["html"] = json!("");
            draft["body"] = json!(plain);
            return Ok(());
        }
        let mut html = doc.to_html()?;
        if let Some(quote) = draft["quoteHtml"].as_str().filter(|s| !s.is_empty()) {
            html.push_str(&format!(
                "<br><blockquote>{}</blockquote>",
                mime::outgoing(quote)
            ));
            plain.push_str("\n\n");
            plain.push_str(&val(draft, "/quoteText"));
        }
        for pic_id in doc.pictures() {
            let file = draft["attachments"]
                .as_array_mut()
                .and_then(|files| files.iter_mut().find(|f| f["fileId"] == pic_id))
                .ok_or("An inline picture is missing. Insert it again.")?;
            file["isInline"] = json!(true);
            file["contentId"] = json!(format!("{pic_id}@bareed"));
        }
        let ids = crate::pictures::references(&html);
        if let Some(files) = draft["attachments"].as_array_mut() {
            files.retain(|f| {
                crate::pictures::inline_id(f).is_none_or(|cid| ids.contains(&cid.to_ascii_lowercase()))
            });
        }
        if let Some(fields) = draft.as_object_mut() {
            fields.remove("plainTextOnly");
        }
        draft["html"] = json!(html);
        draft["body"] = json!(plain);
        return Ok(());
    }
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
    let ids = crate::pictures::references(&html);
    if let Some(files) = draft["attachments"].as_array_mut() {
        files.retain(|f| {
            crate::pictures::inline_id(f).is_none_or(|cid| ids.contains(&cid.to_ascii_lowercase()))
        });
    }
    draft["html"] = json!(html);
    draft["body"] = json!(plain);
    Ok(())
}

type Preview = Box<dyn FnOnce() + Send>;
pub struct PreviewWorker {
    pending: std::sync::Arc<std::sync::Mutex<Option<Preview>>>,
    wake: std::sync::mpsc::SyncSender<()>,
}
impl PreviewWorker {
    pub fn new() -> Self {
        let pending = std::sync::Arc::new(std::sync::Mutex::new(None::<Preview>));
        let next = pending.clone();
        let (wake, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                let job = next.lock().unwrap().take();
                if let Some(job) = job {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                }
            }
        });
        Self { pending, wake }
    }
    pub fn request(&self, job: impl FnOnce() + Send + 'static) {
        *self.pending.lock().unwrap() = Some(Box::new(job));
        let _ = self.wake.try_send(());
    }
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
        if !draft["editorText"].is_string() {
            draft["html"] = saved["html"].take();
        }
        if draft["quoted"] == true {
            draft["quoteHtml"] = saved["quoteHtml"].take();
            draft["quoteText"] = saved["quoteText"].take();
        }
        if let Value::Array(saved) = saved["attachments"].take() {
            files = saved
        }
    }
    files.extend(crate::jobs::preview_source(store, account, &mut draft)?);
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

    #[test]
    fn split_styles_normalize_links_and_preserve_picture_boundaries() {
        for style in ["Clear", "Bold"] {
            let mut e = Editor::open("abcd", &Value::Null);
            e.format("Bold", 0, 4, "").unwrap();
            e.format(style, 1, 3, "").unwrap();
            assert_eq!(e.html().unwrap(), "<b>a</b>bc<b>d</b>");
        }
        let mut e = Editor::open("abcd", &Value::Null);
        e.selected(0, 2);
        e.selected(2, 2);
        e.format("Link", 2, 2, " HTTPS://EXAMPLE.TEST/a b ")
            .unwrap();
        assert_eq!(e.spans[0].value, "https://example.test/a%20b");
        // A file a mailto: link names never rides along into the message.
        let mut m = Editor::open("abcd", &Value::Null);
        m.selected(0, 2);
        m.selected(2, 2);
        m.format("Link", 2, 2, "mailto:a@b.test?subject=hi&attach=C:/secret.txt").unwrap();
        assert_eq!(m.spans[0].value, "mailto:a@b.test?subject=hi");
        for bad in [
            "http://exa\nmple.test",
            "file:///bad",
            "data:abc",
            "cid:abc",
            "mailto:a@b.test?subject=x%0d%0aBcc:z@y.test",
            "https://user:pw@a.test/",
        ] {
            assert!(e.format("Link", 0, 2, bad).is_err());
        }
        e.picture(4, "pic");
        e.edited("abcd[[Picture]");
        e.edited("abcd[Picture]");
        assert!(e.html().unwrap().contains("cid:pic@bareed"));
        e.edited("abcd[[Picture]");
        assert!(e.html().unwrap().contains("cid:pic@bareed"));
        let mut d = json!({"attachments":[{"fileId":"pic"}],"quoted":false,"quoteHtml":"gone"});
        e.save(&mut d);
        finish(&mut d).unwrap();
        assert!(!val(&d, "/html").contains("gone"));
        let mut reopened = Editor::open("abcd[[Picture]", &d);
        reopened.edited("abcd[[Picture");
        reopened.save(&mut d);
        finish(&mut d).unwrap();
        assert_eq!(d["attachments"], json!([]));
    }
    #[test]
    fn preview_replaces_pending_work_and_survives_a_panic() {
        let worker = PreviewWorker::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let (gate, wait) = std::sync::mpsc::channel();
        let started = tx.clone();
        worker.request(move || {
            started.send(1).unwrap();
            wait.recv().unwrap();
            panic!("preview failure");
        });
        let receive = || rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(receive(), 1);
        let old = tx.clone();
        worker.request(move || old.send(2).unwrap());
        worker.request(move || tx.send(3).unwrap());
        gate.send(()).unwrap();
        assert_eq!(receive(), 3);
    }
}
