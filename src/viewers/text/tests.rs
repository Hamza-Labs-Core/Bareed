//! What showing text promises: every kind becomes plain paragraphs within
//! fixed limits, a web page loses everything that runs or fetches, and a
//! saved message shows who, when and what about before its text.
use super::*;
use crate::viewers::msg::tests as outlook_file;

/// The paragraphs of a document, each as its text.
fn paragraphs(document: &Document) -> Vec<String> {
    document
        .blocks
        .iter()
        .map(|block| match block {
            Block::Paragraph(paragraph) => paragraph.runs.iter().map(|run| run.text.as_str()).collect::<String>(),
            _ => panic!("only paragraphs are written"),
        })
        .collect()
}

/// Every stretch of text, with how it looks.
fn runs(document: &Document) -> Vec<&Run> {
    document
        .blocks
        .iter()
        .flat_map(|block| match block {
            Block::Paragraph(paragraph) => paragraph.runs.iter(),
            _ => panic!("only paragraphs are written"),
        })
        .collect()
}

fn run_of<'a>(document: &'a Document, text: &str) -> &'a Run {
    runs(document).into_iter().find(|run| run.text.trim() == text).unwrap_or_else(|| panic!("no run says {text:?}"))
}

fn shown(name: &str, bytes: &[u8]) -> (Document, bool) {
    open(name, bytes).unwrap_or_else(|refusal| panic!("{name} was refused: {refusal:?}"))
}

#[test]
fn a_text_file_is_its_lines() {
    let (document, partial) = shown("notes.txt", b"First line\r\n\r\n\tIndented\x07 line\nLast");
    assert_eq!(paragraphs(&document), ["First line", "", "    Indented line", "Last"]);
    assert!(!partial);
    // An empty file is an empty page, not a refusal.
    let (empty, partial) = shown("empty.txt", b"");
    assert_eq!(paragraphs(&empty), [""]);
    assert!(!partial);
    // Arabic lines are written from the right, the others from the left.
    let (mixed, _) = shown("mixed.txt", "مرحبا بكم\nHello\n123".as_bytes());
    let from_right: Vec<Option<bool>> = mixed
        .blocks
        .iter()
        .map(|block| match block {
            Block::Paragraph(paragraph) => paragraph.format.bidi,
            _ => None,
        })
        .collect();
    assert_eq!(from_right, [Some(true), Some(false), Some(false)]);
    assert_eq!(open("notes.pdf", b"x").err(), Some(Refusal::NotViewable));
}

#[test]
fn text_is_read_in_its_own_encoding() {
    let arabic = "هذا ملف نصي قديم مكتوب باللغة العربية. يحتوي على عدة جمل حتى يتعرف البرنامج على ترميزه بثقة. شكرا لكم على القراءة.";
    assert_eq!(decode(arabic.as_bytes()), arabic);
    let mut marked = vec![0xEF, 0xBB, 0xBF];
    marked.extend_from_slice(arabic.as_bytes());
    assert_eq!(decode(&marked), arabic);
    let mut little = vec![0xFF, 0xFE];
    little.extend(arabic.encode_utf16().flat_map(u16::to_le_bytes));
    assert_eq!(decode(&little), arabic);
    let mut big = vec![0xFE, 0xFF];
    big.extend(arabic.encode_utf16().flat_map(u16::to_be_bytes));
    assert_eq!(decode(&big), arabic);
    // An older Arabic encoding, with nothing to say which.
    let (old, _, lossy) = encoding_rs::WINDOWS_1256.encode(arabic);
    assert!(!lossy);
    assert_eq!(decode(&old), arabic);
    // Bytes that are no text at all still come out as something, never a crash.
    let noise: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
    assert!(!decode(&noise).is_empty());
}

#[test]
fn what_is_shown_is_bounded() {
    // More text than is shown: cut, and said to be cut.
    let long = "word ".repeat(MAX_TEXT / 5 + 5000);
    let (document, partial) = shown("long.txt", long.as_bytes());
    assert!(partial);
    let total: usize = paragraphs(&document).iter().map(String::len).sum();
    assert!(total <= MAX_TEXT, "{total}");
    // One endless line is cut into paragraphs the layout takes.
    let line = "é".repeat(60_000);
    let (document, partial) = shown("line.txt", line.as_bytes());
    assert!(!partial);
    let pieces = paragraphs(&document);
    assert!(pieces.len() > 1 && pieces.iter().all(|piece| piece.len() <= MAX_PARAGRAPH), "{}", pieces.len());
    assert_eq!(pieces.concat(), line);
    // More lines than are shown.
    let many = "a\n".repeat(MAX_PARAGRAPHS + 50);
    let (document, partial) = shown("many.txt", many.as_bytes());
    assert!(partial);
    assert_eq!(document.blocks.len(), MAX_PARAGRAPHS);
}

const PAGE: &str = r#"<!DOCTYPE html><html><head><title>A page</title>
<script>fetch("https://tracker.test/steal")</script>
<style>body { background: url(https://tracker.test/bg.png) }</style>
<link rel="stylesheet" href="https://tracker.test/style.css"></head>
<body onload="steal()">
<h1>Report</h1>
<p onclick="steal()">Hello   <b>bold</b> and <i>slanted</i>
   and <a href="https://example.test/more">more</a> and <a href="javascript:steal()">trap</a>.</p>
<img src="https://tracker.test/pixel.png" alt="pixel">
<iframe src="https://tracker.test/frame"></iframe>
<form action="https://tracker.test/post"><input name="q" value="typed"></form>
<ul><li>one</li><li>two</li></ul>
<ol><li>first</li><li>second</li></ol>
<pre>kept
  as   written</pre>
<table><tr><th>Name</th><td>Value</td></tr></table>
<p>Fish &amp; chips &lt;fresh&gt;</p>
</body></html>"#;

#[test]
fn a_web_page_keeps_its_words_and_loses_everything_that_runs_or_fetches() {
    let (document, partial) = shown("page.html", PAGE.as_bytes());
    assert!(!partial);
    let lines: Vec<String> = paragraphs(&document).into_iter().filter(|line| !line.trim().is_empty()).collect();
    for wanted in [
        "Report",
        "Hello bold and slanted and more and trap.",
        "• one",
        "• two",
        "1. first",
        "2. second",
        "kept",
        "  as   written",
        "Name    Value",
        "Fish & chips <fresh>",
    ] {
        assert!(lines.iter().any(|line| line == wanted), "{wanted:?} is not in {lines:?}");
    }
    // Nothing of a script, a style sheet, a frame, a form or a picture's
    // address is left, as text or as anything else.
    let everything = format!("{document:?}");
    for gone in ["tracker.test", "steal", "fetch", "background", "javascript", "onclick", "onload"] {
        assert!(!everything.contains(gone), "{gone} survived");
    }
    assert!(runs(&document).iter().all(|run| run.picture.is_none()));
    assert!(document.external.is_empty());
    // What little of its looks carries over.
    let heading = run_of(&document, "Report");
    assert!(heading.format.bold && heading.format.size == Some(22.0));
    assert!(run_of(&document, "bold").format.bold);
    assert!(run_of(&document, "slanted").format.italic);
    // A link is kept as a place to ask about; a trap is only its words.
    let link = run_of(&document, "more");
    assert_eq!(link.format.link.as_deref(), Some("https://example.test/more"));
    assert!(link.format.underline);
    assert_eq!(run_of(&document, "trap").format.link, None);
    let links: Vec<&str> = runs(&document).iter().filter_map(|run| run.format.link.as_deref()).collect();
    assert_eq!(links, ["https://example.test/more"]);
}

#[test]
fn a_web_page_cannot_make_endless_work() {
    // Nested far past what is followed, never closed, and cut mid-tag.
    let deep = format!("{}text{}", "<div><b>".repeat(200), "<a href=\"https://example.test/");
    let (document, _) = shown("deep.htm", deep.as_bytes());
    assert!(format!("{:?}", paragraphs(&document)).contains("text"));
    let long = format!("<p>{}</p>", "word ".repeat(MAX_TEXT / 4));
    let (document, partial) = shown("long.html", long.as_bytes());
    assert!(partial);
    assert!(paragraphs(&document).iter().map(String::len).sum::<usize>() <= MAX_TEXT);
}

const MAIL: &str = "From: Ann Example <ann@example.test>\r\n\
To: Bob <bob@example.test>, carol@example.test\r\n\
Cc: dan@example.test\r\n\
Subject: Quarterly numbers\r\n\
Date: Sun, 20 Dec 2026 09:00:00 +0000\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"cut\"\r\n\
\r\n\
--cut\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>Here are the <b>numbers</b>.</p><script>steal()</script><img src=\"https://tracker.test/p.png\">\r\n\
--cut\r\n\
Content-Type: application/pdf; name=\"numbers.pdf\"\r\n\
Content-Disposition: attachment; filename=\"numbers.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0=\r\n\
--cut--\r\n";

#[test]
fn a_saved_message_shows_who_when_and_what_about_before_its_text() {
    let (document, partial) = shown("mail.eml", MAIL.as_bytes());
    assert!(!partial);
    let lines = paragraphs(&document);
    assert_eq!(lines[0], "From: Ann Example <ann@example.test>");
    assert_eq!(lines[1], "To: Bob <bob@example.test>, carol@example.test");
    assert_eq!(lines[2], "Cc: dan@example.test");
    assert!(lines[3].starts_with("Date: ") && lines[3].contains("2026"), "{}", lines[3]);
    assert_eq!(lines[4], "Subject: Quarterly numbers");
    assert_eq!(lines[5], "Attachments: numbers.pdf");
    assert!(lines[6].chars().all(|c| c == '─') && !lines[6].is_empty());
    assert!(lines[7..].iter().any(|line| line == "Here are the numbers."), "{lines:?}");
    assert!(run_of(&document, "From:").format.bold);
    assert!(run_of(&document, "numbers").format.bold);
    let everything = format!("{document:?}");
    assert!(!everything.contains("steal") && !everything.contains("tracker.test"));

    // A plain one: its lines as they are, and no line for what it has not.
    let plain = "From: ann@example.test\r\nSubject: Short\r\n\r\nLine one\r\nLine two\r\n";
    let (document, _) = shown("plain.eml", plain.as_bytes());
    let lines = paragraphs(&document);
    assert_eq!(&lines[..2], ["From: ann@example.test", "Subject: Short"]);
    assert!(lines[2].starts_with('─'));
    assert_eq!(&lines[3..5], ["Line one", "Line two"]);
}

#[test]
fn a_message_saved_by_outlook_shows_the_same() {
    let (document, partial) = shown("mail.msg", &outlook_file::sample("Hello from Outlook.\r\nSecond line."));
    assert!(!partial);
    let lines = paragraphs(&document);
    assert_eq!(lines[0], "From: Ann Example <ann@example.test>");
    assert_eq!(lines[1], "To: Bob; Carol");
    assert_eq!(lines[2], "Cc: Dan");
    assert!(lines[3].starts_with("Date: ") && lines[3].contains("20 Dec 2026 09:00:00"), "{}", lines[3]);
    assert_eq!(lines[4], "Subject: Quarterly numbers");
    assert_eq!(lines[5], "Attachments: numbers 2026.xlsx, notes.txt");
    assert_eq!(&lines[7..], ["Hello from Outlook.", "Second line."]);
    // Only a web text: shown, cleaned like any web page.
    let web_only = outlook_file::compound(&[
        outlook_file::Node::Stream("__substg1.0_0037001F", outlook_file::wide("Web only")),
        outlook_file::Node::Stream("__substg1.0_10130102", b"<p>Just <b>this</b></p><script>steal()</script>".to_vec()),
    ]);
    let (document, _) = shown("web.msg", &web_only);
    let lines = paragraphs(&document);
    assert_eq!(lines[0], "Subject: Web only");
    assert!(lines.iter().any(|line| line == "Just this"), "{lines:?}");
    assert!(!format!("{document:?}").contains("steal"));
    // Not a message: refused in one plain way.
    assert_eq!(open("fake.msg", b"hello").err(), Some(Refusal::Unreadable));
    assert_eq!(open("old.msg", &outlook_file::compound(&[])).err(), Some(Refusal::Unreadable));
}

#[test]
fn a_rich_text_file_is_its_words_and_simple_looks_and_nothing_it_embeds() {
    let rich = br#"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0\fswiss Arial;}}{\colortbl;\red255\green0\blue0;}{\*\generator Secret Writer;}{\info{\author Hidden Person}}
\pard\f0 Hello {\b bold} and {\i italic}\par
{\pict\pngblip\picw10\pich10 89504e470d0a1a0a}{\object\objemb{\*\objdata 01050000}}{\field{\*\fldinst HYPERLINK ""https://example.test/""}{\fldrslt Shown link}}\par
Caf\'e9 \u1605?\u1585?\u1581?\u1576?\u1575? \{braces\}\par
}"#;
    let (document, partial) = shown("letter.rtf", rich);
    assert!(!partial);
    assert_eq!(paragraphs(&document), ["Hello bold and italic", "Shown link", "Café مرحبا {braces}"]);
    assert!(run_of(&document, "bold").format.bold);
    assert!(run_of(&document, "italic").format.italic);
    // Nothing from the tables, the facts about the file, the picture, the
    // object or the hidden half of the field.
    let all = paragraphs(&document).join("\n");
    for hidden in ["Arial", "Secret", "Hidden", "89504e47", "01050000", "HYPERLINK", "example.test"] {
        assert!(!all.contains(hidden), "{hidden} was shown");
    }
}

#[test]
fn rich_text_in_an_older_code_page_and_rich_text_that_never_ends_are_read_safely() {
    // Arabic in Windows-1256.
    let (arabic, _) = shown("old.rtf", br"{\rtf1\ansi\ansicpg1256 \'e3\'d1\'cd\'c8\'c7\par}");
    assert_eq!(paragraphs(&arabic), ["مرحبا"]);
    // Arabic whose code page only its font tells, in a file said to be
    // Western; and after it, words in the file's own.
    let by_font = br"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0\fcharset0 Arial;}{\f1\fcharset178 Arial;}}{\f1 \'e3\'d1\'cd\'c8\'c7} caf\'e9\par}";
    let (by_font, _) = shown("wordpad.rtf", by_font);
    assert_eq!(paragraphs(&by_font), ["مرحبا café"]);
    // Characters by name, and one written as two halves.
    let (named, _) = shown("named.rtf", br"{\rtf1 \ldblquote don\rquote t\rdblquote  \endash  \u-10179?\u-8704?\par}");
    assert_eq!(paragraphs(&named), ["\u{201c}don\u{2019}t\u{201d} \u{2013} \u{1f600}"]);
    // Groups inside groups past any real file: the rest is left out.
    let mut deep = b"{\\rtf1 ".to_vec();
    deep.extend(std::iter::repeat_n(b'{', 100_000));
    deep.extend_from_slice(b"deep");
    let (_, partial) = shown("deep.rtf", &deep);
    assert!(partial);
    // Cut short, a raw block that claims more than there is, and a number
    // with too many digits: read without a hang.
    for broken in [&br"{\rtf1 Hello \'"[..], br"{\rtf1 A\bin99999999999 B}", br"{\rtf1 \u99999999999999999? C}"] {
        let _ = shown("broken.rtf", broken);
    }
}
