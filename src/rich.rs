//! Turns a message's sanitized HTML into the markdown subset Slint's
//! `StyledText` renders: paragraphs, bold, italic, strikethrough, underline,
//! links and nested lists. Everything else (headings, quotes, tables, rules,
//! preformatted text) is mapped onto those, because `StyledText` refuses
//! the whole text if it meets anything it does not support.
//!
//! The input is the output of `provider::mime::safe_html`, so tags are
//! well formed, attributes are double quoted and only a known set of tags
//! and attributes is present.

/// Formatted text longer than this, or with more lines than `MAX_LINES`, is
/// shown as plain text instead: StyledText parses and lays out on the UI
/// thread, and a huge or deliberately fragmented message must not stall it.
pub const MAX_LEN: usize = 64 * 1024;
pub const MAX_LINES: usize = 2_000;
/// Plain text is cut off here; it is for search, previews and replies.
const MAX_PLAIN: usize = 1024 * 1024;
/// Deeper inline nesting is flattened, and deeper quotes share one marker.
const MAX_SPANS: usize = 16;
const MAX_QUOTES: usize = 3;

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Strong,
    Emphasis,
    Strike,
    Underline,
    Link,
}

struct Frame {
    style: Style,
    href: String,
    text: String,
}

/// How a block sits next to its neighbours: list items and table rows run
/// on, everything else gets a blank line around it.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Paragraph,
    Item,
    Row,
}

/// A line holding only a no-break space: StyledText has no paragraph
/// spacing, so this is the gap between paragraphs.
const GAP: &str = "\n\n\u{a0}\n\n";

#[derive(Default)]
struct Writer {
    /// Bytes in `blocks` so far, to stop early once the output is too big.
    written: usize,
    /// Plain text instead of markdown: no markers and no escaping.
    plain: bool,
    caption: bool,
    bold: bool,
    blocks: Vec<(Kind, String)>,
    /// What the block being written is.
    row: bool,
    line: String,
    frames: Vec<Frame>,
    /// One entry per open list: Some(next number) for ordered lists.
    lists: Vec<Option<u64>>,
    /// The marker for the next block when a list item just started.
    marker: Option<String>,
    quotes: usize,
    pre: usize,
}

const BLOCKS: &[&str] = &[
    "p", "div", "blockquote", "pre", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "table",
    "thead", "tbody", "tr", "dl", "dt", "dd", "hr",
];

/// Markdown for `StyledText`, or None when the message is too long or too
/// fragmented to show formatted without slowing the window down.
pub fn markdown(html: &str) -> Option<String> {
    weighted_markdown(html, false)
}

pub(crate) fn weighted_markdown(html: &str, bold: bool) -> Option<String> {
    let out = render_text(html, false, false, bold, MAX_LEN)?;
    (!out.is_empty() && out.len() <= MAX_LEN && out.matches('\n').count() < MAX_LINES).then_some(out)
}

/// Readable plain text, for search, previews and quoting in replies. Very
/// long text is cut off.
pub fn plain(html: &str) -> String {
    render(html, true, MAX_PLAIN).unwrap_or_else(|| {
        let mut cut = render_prefix(html, MAX_PLAIN);
        cut.push_str("\n\n[…]");
        cut
    })
}

/// The plain text of as much of `html` as fits in `limit` bytes.
fn render_prefix(html: &str, limit: usize) -> String {
    let mut end = html.len().min(limit);
    while !html.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = render(&html[..end], true, usize::MAX).unwrap_or_default();
    let mut keep = out.len().min(limit);
    while !out.is_char_boundary(keep) {
        keep -= 1;
    }
    out.truncate(keep);
    out
}

/// Converts `html`, or gives up with None as soon as the output passes `limit`.
fn render(html: &str, plain: bool, limit: usize) -> Option<String> {
    render_text(html, plain, false, false, limit)
}

/// Visible link text for the reader. Replies and search retain destinations.
pub(crate) fn caption(html: &str) -> String {
    render_text(html, true, true, false, MAX_PLAIN).unwrap_or_default()
}

fn render_text(html: &str, plain: bool, caption: bool, bold: bool, limit: usize) -> Option<String> {
    let mut w = Writer { plain, caption, bold, ..Writer::default() };
    let mut rest = html;
    while !rest.is_empty() {
        let Some(open) = rest.find('<') else {
            w.text(&decode(rest));
            break;
        };
        w.text(&decode(&rest[..open]));
        rest = &rest[open..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.find("-->").map_or("", |end| &comment[end + 3..]);
            continue;
        }
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[1..close];
        rest = &rest[close + 1..];
        if let Some(name) = tag.strip_prefix('/') {
            w.end(&name.trim().to_ascii_lowercase());
        } else {
            let tag = tag.trim_end_matches('/');
            let (name, attrs) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
            w.start(&name.to_ascii_lowercase(), attrs);
        }
        if w.size() > limit {
            return None;
        }
    }
    w.flush();
    if w.size() > limit {
        return None;
    }
    let mut out = String::new();
    let mut previous: Option<Kind> = None;
    for (kind, block) in w.blocks {
        if let Some(p) = previous {
            out.push_str(match (p == kind && kind != Kind::Paragraph, plain) {
                (true, _) => "\n",
                (false, true) => "\n\n",
                (false, false) => GAP,
            });
        }
        out.push_str(&block);
        previous = Some(kind);
    }
    Some(out)
}

impl Writer {
    fn start(&mut self, name: &str, attrs: &str) {
        match name {
            "br" => self.line_break(),
            "hr" => {
                self.flush();
                self.blocks.push((Kind::Paragraph, "———".into()));
            }
            "ul" | "ol" => {
                self.flush();
                self.lists.push((name == "ol").then_some(1));
            }
            "li" => {
                self.flush();
                let indent = self.list_indent(self.lists.len().saturating_sub(1));
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}.", *n - 1)
                    }
                    _ if self.plain => "•".into(),
                    _ => "-".into(),
                };
                self.marker = Some(format!("{indent}{marker} "));
            }
            "blockquote" => {
                self.flush();
                self.quotes += 1;
            }
            "pre" => {
                self.flush();
                self.pre += 1;
            }
            "td" | "th" => {
                self.row = true;
                let cell = self.current();
                if !cell.trim().is_empty() {
                    let trimmed = cell.trim_end().len();
                    cell.truncate(trimmed);
                    cell.push_str("  ·  ");
                }
                if name == "th" {
                    self.open(Style::Strong, String::new());
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "dt" => {
                self.flush();
                self.open(Style::Strong, String::new());
            }
            "b" | "strong" => self.open(Style::Strong, String::new()),
            "i" | "em" => self.open(Style::Emphasis, String::new()),
            "s" => self.open(Style::Strike, String::new()),
            "u" => self.open(Style::Underline, String::new()),
            "a" => {
                let href = attribute(attrs, "href").unwrap_or_default();
                self.open(Style::Link, href);
            }
            _ if BLOCKS.contains(&name) => self.flush(),
            _ => {}
        }
    }

    fn end(&mut self, name: &str) {
        let style = match name {
            "b" | "strong" | "th" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "dt" => Some(Style::Strong),
            "i" | "em" => Some(Style::Emphasis),
            "s" => Some(Style::Strike),
            "u" => Some(Style::Underline),
            "a" => Some(Style::Link),
            _ => None,
        };
        if let Some(style) = style {
            if self.frames.iter().any(|f| f.style == style) {
                while let Some(frame) = self.frames.pop() {
                    let done = frame.style == style;
                    self.close(frame);
                    if done {
                        break;
                    }
                }
            }
        }
        match name {
            "ul" | "ol" => {
                self.flush();
                self.lists.pop();
            }
            "blockquote" => {
                self.flush();
                self.quotes = self.quotes.saturating_sub(1);
            }
            "pre" => {
                self.flush();
                self.pre = self.pre.saturating_sub(1);
            }
            "tr" | "li" | "td" | "th" => {
                if name == "tr" || name == "li" {
                    self.flush();
                }
            }
            _ if BLOCKS.contains(&name) => self.flush(),
            _ => {}
        }
    }

    fn current(&mut self) -> &mut String {
        match self.frames.last_mut() {
            Some(frame) => &mut frame.text,
            None => &mut self.line,
        }
    }

    fn text(&mut self, text: &str) {
        if self.pre > 0 {
            let mut lines = text.split('\n');
            let plain = self.plain;
            let line_text = |line: &str| {
                let line = line.replace('\t', "    ");
                if plain { line } else { escape(&line) }
            };
            if let Some(first) = lines.next() {
                let text = line_text(first);
                self.current().push_str(&text);
            }
            for line in lines {
                self.line_break();
                let text = line_text(line);
                self.current().push_str(&text);
            }
            return;
        }
        let at_start = self.at_line_start();
        let plain = self.plain;
        let out = self.current();
        let mut space = at_start || out.ends_with(' ');
        for c in text.chars() {
            if c.is_whitespace() && c != '\u{a0}' {
                if !space {
                    out.push(' ');
                    space = true;
                }
            } else {
                let c = if c == '\u{a0}' { ' ' } else { c };
                if plain {
                    out.push(c);
                } else {
                    push_escaped(out, c);
                }
                space = false;
            }
        }
    }

    /// Open spans never hold a line break (breaks close them), so the line
    /// is at its start when no span has text and the line is empty or ends
    /// with a break.
    fn at_line_start(&self) -> bool {
        self.frames.iter().all(|f| f.text.is_empty()) && (self.line.is_empty() || self.line.ends_with('\n'))
    }

    /// Roughly how much output there is, written and pending.
    fn size(&self) -> usize {
        self.written + self.line.len() + self.frames.iter().map(|f| f.text.len() + f.href.len()).sum::<usize>()
    }

    fn open(&mut self, style: Style, href: String) {
        if self.frames.len() < MAX_SPANS {
            self.frames.push(Frame { style, href, text: String::new() });
        }
    }

    /// Writes a finished inline span into its parent, keeping the spaces
    /// around it outside the markers so the markdown stays valid.
    fn close(&mut self, frame: Frame) {
        let inner = frame.text.trim();
        if inner.is_empty() {
            if !frame.text.is_empty() && !self.current().ends_with(' ') {
                self.current().push(' ');
            }
            return;
        }
        let lead = if frame.text.starts_with(' ') { " " } else { "" };
        let trail = if frame.text.ends_with(' ') { " " } else { "" };
        let span = match frame.style {
            // Plain text keeps where a link goes, unless the label already says it.
            Style::Link if self.plain && !self.caption => match url(&frame.href) {
                Some(url) if !same_target(inner, &frame.href) => format!("{inner} ({url})"),
                _ => inner.to_owned(),
            },
            _ if self.plain => inner.to_owned(),
            Style::Strong if self.bold => inner.to_owned(),
            Style::Strong => format!("**{inner}**"),
            Style::Emphasis => format!("*{inner}*"),
            Style::Strike => format!("~~{inner}~~"),
            Style::Underline => format!("<u>{inner}</u>"),
            Style::Link => match url(&frame.href) {
                Some(url) => format!("[{inner}]({url})"),
                None => inner.to_owned(),
            },
        };
        let parent = self.current();
        if !lead.is_empty() && !parent.is_empty() && !parent.ends_with([' ', '\n']) {
            parent.push(' ');
        }
        parent.push_str(&span);
        parent.push_str(trail);
    }

    /// Closes every open span and reopens it empty, so no span crosses the
    /// point where `f` breaks the line or block.
    fn around_open_spans(&mut self, f: impl FnOnce(&mut Self)) {
        let mut reopen = vec![];
        while let Some(frame) = self.frames.pop() {
            reopen.push((frame.style, frame.href.clone()));
            self.close(frame);
        }
        f(self);
        for (style, href) in reopen.into_iter().rev() {
            self.open(style, href);
        }
    }

    fn line_break(&mut self) {
        self.around_open_spans(|w| {
            let trimmed = w.line.trim_end_matches(' ').len();
            w.line.truncate(trimmed);
            w.line.push('\n');
        });
    }

    fn list_indent(&self, depth: usize) -> String {
        let mut indent = String::new();
        for list in &self.lists[..depth.min(self.lists.len())] {
            indent.push_str(if list.is_some() { "    " } else { "  " });
        }
        indent
    }

    fn flush(&mut self) {
        self.around_open_spans(|w| w.flush_line());
    }

    fn flush_line(&mut self) {
        let text = std::mem::take(&mut self.line);
        let lines: Vec<String> = text
            .split('\n')
            .map(|l| if self.plain { l.trim().to_owned() } else { start_safe(l.trim()) })
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            return;
        }
        let quote = "│ ".repeat(self.quotes.min(MAX_QUOTES));
        let continuation = match &self.marker {
            Some(m) => " ".repeat(m.chars().count()),
            None if self.lists.is_empty() => String::new(),
            None => self.list_indent(self.lists.len()),
        };
        let mut block = String::new();
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                block.push('\n');
            }
            match (i, &self.marker) {
                (0, Some(marker)) => block.push_str(marker),
                _ => block.push_str(&continuation),
            }
            block.push_str(&quote);
            // Apply a block weight inside the list/quote prefix. Link
            // destinations and escaped literal asterisks stay untouched.
            if self.bold { block.push_str("**"); }
            block.push_str(line);
            if self.bold { block.push_str("**"); }
        }
        let kind = if self.marker.is_some() || !self.lists.is_empty() {
            Kind::Item
        } else if std::mem::take(&mut self.row) {
            Kind::Row
        } else {
            Kind::Paragraph
        };
        self.marker = None;
        self.written += block.len() + GAP.len();
        self.blocks.push((kind, block));
    }
}

pub(crate) fn attribute(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs;
    while let Some(eq) = rest.find("=\"") {
        let key = rest[..eq].trim();
        let value_start = eq + 2;
        let end = rest[value_start..].find('"')? + value_start;
        if key.eq_ignore_ascii_case(name) {
            return Some(decode(&rest[value_start..end]));
        }
        rest = &rest[end + 1..];
    }
    None
}

/// A link target StyledText can hold: http, https or mailto, with the
/// characters that would end a markdown link destination percent-encoded.
pub(crate) fn url(href: &str) -> Option<String> {
    let lower = href.to_ascii_lowercase();
    if !["http://", "https://", "mailto:"].iter().any(|s| lower.starts_with(s)) {
        return None;
    }
    let mut out = String::new();
    for c in href.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '\\' => out.push_str("%5C"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    Some(out)
}

/// Whether a link's label already shows where it goes ("example.com" for
/// "https://example.com/", "ann@x.test" for "mailto:ann@x.test").
fn same_target(label: &str, href: &str) -> bool {
    let bare = |s: &str| {
        let s = s.trim().to_ascii_lowercase();
        let s = ["mailto:", "https://", "http://"].iter().fold(s, |s, p| s.strip_prefix(p).map(str::to_owned).unwrap_or(s));
        s.strip_prefix("www.").map(str::to_owned).unwrap_or(s).trim_end_matches('/').to_owned()
    };
    bare(label) == bare(href)
}

fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let entity = rest[1..].find(';').filter(|&n| n <= 10).map(|n| &rest[1..n + 1]);
        let decoded = entity.and_then(|e| match e {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ => e
                .strip_prefix("#x")
                .or_else(|| e.strip_prefix("#X"))
                .map(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| e.strip_prefix('#').map(|d| d.parse().ok()))
                .flatten()
                .and_then(char::from_u32),
        });
        match (entity, decoded) {
            (Some(e), Some(c)) => {
                out.push(c);
                rest = &rest[e.len() + 2..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn push_escaped(out: &mut String, c: char) {
    if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '!' | '~' | '|' | '&') {
        out.push('\\');
    }
    out.push(c);
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        push_escaped(&mut out, c);
    }
    out
}

/// Escapes what would make a line start a list, a heading or a rule.
fn start_safe(line: &str) -> String {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let next = line.as_bytes().get(digits).copied();
    if digits > 0 && matches!(next, Some(b'.' | b')')) {
        return format!("{}\\{}", &line[..digits], &line[digits..]);
    }
    if line.starts_with(['-', '+', '=']) {
        return format!("\\{line}");
    }
    line.to_owned()
}

#[cfg(test)]
mod tests {
    use super::markdown;

    fn styled(html: &str) -> String {
        let md = markdown(html).unwrap_or_default();
        if let Err(e) = slint::StyledText::from_markdown(&md) {
            panic!("StyledText refused {md:?} from {html:?}: {e}");
        }
        md
    }

    #[test]
    fn inline_styles_links_and_breaks() {
        assert_eq!(
            styled("<p>Hello <b>bold </b>and <i>it</i>, <s>old</s> <u>under</u></p>"),
            "Hello **bold** and *it*, ~~old~~ <u>under</u>"
        );
        assert_eq!(
            styled(r#"<p>See <a href="https://x.test/a b(c)" target="_blank">the <b>docs</b></a>.</p>"#),
            "See [the **docs**](https://x.test/a%20b%28c%29)."
        );
        assert_eq!(styled("<div>one<br>two<br/><br>three</div>"), "one\ntwo\nthree");
        assert_eq!(styled("<b>a<br>b</b>"), "**a**\n**b**");
        assert_eq!(styled(r#"<a href="javascript:alert(1)">x</a>"#), "x");
    }

    #[test]
    fn blocks_lists_quotes_tables_and_pre() {
        assert_eq!(styled("<h1>Title</h1><p>Body</p>"), "**Title**\n\n\u{a0}\n\nBody");
        assert_eq!(
            styled("<ul><li>a</li><li>b<ol><li>c</li><li>d</li></ol></li></ul><p>after</p>"),
            "- a\n- b\n  1. c\n  2. d\n\n\u{a0}\n\nafter"
        );
        assert_eq!(styled("<blockquote><p>quoted</p></blockquote>"), "│ quoted");
        assert_eq!(
            styled("<table><tr><th>Item</th><th>Cost</th></tr><tr><td>Tea</td><td>3</td></tr></table>"),
            "**Item**  ·  **Cost**\nTea  ·  3"
        );
        assert_eq!(styled("<pre>let x = 1;\n    *y*</pre>"), "let x = 1;\n\\*y\\*");
        assert_eq!(styled("<p>a</p><hr><p>b</p>"), "a\n\n\u{a0}\n\n———\n\n\u{a0}\n\nb");
    }

    #[test]
    fn markdown_syntax_in_text_stays_text() {
        for text in [
            "# not a heading",
            "- not a list",
            "1. not a list",
            "2) nor this",
            "**not bold** _nor this_ `code` [x](y) <u>raw</u> ~~s~~ | a | &amp; \\",
            "    four spaces is not code",
            "---",
            "===",
            "> not a quote",
        ] {
            let html = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            let md = styled(&format!("<p>{html}</p>"));
            assert!(!md.contains("**not bold**"), "{md}");
            assert!(!md.starts_with("    "), "{md}");
        }
        assert_eq!(styled("<p>&lt;b&gt;x&lt;/b&gt; &amp;&nbsp;&#169;&#x41;</p>"), "\\<b\\>x\\</b\\> \\& ©A");
    }

    #[test]
    fn plain_text_keeps_structure_without_markup() {
        assert_eq!(
            super::plain(r#"<h1>Hi</h1><p>A <b>*bold*</b> <a href="https://x.test">link</a> &amp; more</p><ul><li>one</li><li>two</li></ul><table><tr><td>a</td><td>b</td></tr></table>"#),
            "Hi\n\nA *bold* link (https://x.test) & more\n\n• one\n• two\n\na  ·  b"
        );
        assert_eq!(
            super::plain(r#"<a href="https://www.x.test/">x.test</a> <a href="mailto:a@x.test">a@x.test</a>"#),
            "x.test a@x.test"
        );
        assert_eq!(super::plain("<pre>x  =  1\n  y</pre>"), "x  =  1\ny");
    }

    #[test]
    fn hostile_or_huge_html_falls_back_quickly() {
        let start = std::time::Instant::now();
        // A long link wrapped around thousands of line breaks.
        let html = format!(r#"<a href="https://x.test/{}">{}</a>"#, "a".repeat(2000), "x<br>".repeat(20_000));
        assert_eq!(markdown(&html), None);
        // Thousands of tiny paragraphs fit the byte limit but not the line limit.
        assert_eq!(markdown(&"<p>x</p>".repeat(5_000)), None);
        // Deep nesting stays bounded.
        let deep = format!("{}deep{}", "<blockquote><b><i>".repeat(500), "</i></b></blockquote>".repeat(500));
        assert!(markdown(&deep).is_some_and(|md| md.len() < 1_000));
        let text = super::plain(&"<p>long paragraph of text</p>".repeat(100_000));
        assert!(text.len() <= super::MAX_PLAIN + 10 && text.ends_with("[…]"));
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
    }

    #[test]
    fn whitespace_collapses_and_empty_markup_vanishes() {
        assert_eq!(styled("<div>\n  a \n\t b  </div><p>  </p><b> </b><div><div>c</div></div>"), "a b\n\n\u{a0}\n\nc");
        assert_eq!(styled("x<b></b>y"), "xy");
        assert_eq!(styled(""), "");
        assert_eq!(markdown(""), None);
        assert_eq!(styled("<!-- hidden --><p>shown</p>"), "shown");
    }
}
