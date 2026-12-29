//! What the viewers promise: the right kind for a file, limits that hold,
//! a plain refusal for everything that fails, and no way to the network.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;

mod reach;

const WAIT: Duration = Duration::from_secs(60);

fn view(page: usize) -> View {
    View { page, width: 640.0, height: 480.0, scale: 1.0, zoom: 1.0, scroll_x: 0.0, scroll_y: 0.0, dark: false, serial: 7 }
}

/// A ZIP that starts with a stored `mimetype` entry, as OpenDocument files do.
fn open_document_zip(kind: &[u8]) -> Vec<u8> {
    let mut out = b"PK\x03\x04".to_vec();
    out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // version, flags, stored, time, date
    out.extend_from_slice(&[0, 0, 0, 0]); // checksum
    out.extend_from_slice(&(kind.len() as u32).to_le_bytes());
    out.extend_from_slice(&(kind.len() as u32).to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(b"mimetype");
    out.extend_from_slice(kind);
    out.extend_from_slice(b"PK\x03\x04 the rest");
    out
}

#[test]
fn a_name_chooses_the_kind() {
    for (name, kind) in [
        ("report.docx", Kind::Document),
        ("Report.DOCX", Kind::Document),
        ("letter.odt", Kind::Document),
        ("budget.xlsx", Kind::Sheet),
        ("budget.ods", Kind::Sheet),
        ("list.csv", Kind::Sheet),
        ("list.tsv", Kind::Sheet),
        ("deck.pptx", Kind::Slides),
        ("deck.odp", Kind::Slides),
        ("paper.pdf", Kind::Pdf),
        ("plan.drawio", Kind::Drawing),
        ("plan.vsdx", Kind::Drawing),
        ("plan.odg", Kind::Drawing),
        ("logo.svg", Kind::Drawing),
        ("photo.png", Kind::Picture),
        ("photo.jpg", Kind::Picture),
        ("photo.JPEG", Kind::Picture),
        ("photo.gif", Kind::Picture),
        ("photo.webp", Kind::Picture),
        ("notes.txt", Kind::Text),
        ("page.html", Kind::Text),
        ("page.HTM", Kind::Text),
        ("mail.eml", Kind::Text),
        ("mail.msg", Kind::Text),
        ("notes.rtf", Kind::Text),
        // Shown without their macros.
        ("macro.docm", Kind::Document),
        ("macro.xlsm", Kind::Sheet),
        ("macro.PPTM", Kind::Slides),
    ] {
        assert_eq!(Kind::of_name(name), Some(kind), "{name}");
        assert!(viewable(name), "{name}");
    }
    // Legacy Office files, programs and everything else stay save-only.
    for name in ["old.doc", "old.xls", "old.ppt", "run.exe", "song.mp3", "pdf", ""] {
        assert_eq!(Kind::of_name(name), None, "{name}");
        assert!(!viewable(name), "{name}");
        assert_eq!(detect(name, b"%PDF-1.7"), Err(Refusal::NotViewable), "{name}");
    }
}

#[test]
fn the_contents_must_agree_with_the_name() {
    assert_eq!(detect("a.pdf", b"%PDF-1.7\n"), Ok(Kind::Pdf));
    assert_eq!(detect("a.pdf", b"\n\n%PDF-1.4\n"), Ok(Kind::Pdf));
    assert_eq!(detect("a.pdf", b"PK\x03\x04"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.pdf", b"MZ\x90\x00"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.pdf", b""), Err(Refusal::Mismatch));

    assert_eq!(detect("a.docx", b"PK\x03\x04rest"), Ok(Kind::Document));
    assert_eq!(detect("a.xlsx", b"PK\x03\x04rest"), Ok(Kind::Sheet));
    assert_eq!(detect("a.pptx", b"PK\x03\x04rest"), Ok(Kind::Slides));
    assert_eq!(detect("a.vsdx", b"PK\x03\x04rest"), Ok(Kind::Drawing));
    // Text, a web page and a saved message are text; a message saved by
    // Outlook is a compound file. None of them is a ZIP, a PDF or a program.
    for name in ["a.txt", "a.html", "a.htm", "a.eml"] {
        assert_eq!(detect(name, b"<html>hello</html>"), Ok(Kind::Text), "{name}");
        assert_eq!(detect(name, b""), Ok(Kind::Text), "{name}");
        assert_eq!(detect(name, b"PK\x03\x04rest"), Err(Refusal::Mismatch), "{name}");
        assert_eq!(detect(name, b"%PDF-1.7"), Err(Refusal::Mismatch), "{name}");
        assert_eq!(detect(name, b"MZ\x90\x00"), Err(Refusal::Mismatch), "{name}");
    }
    assert_eq!(detect("a.msg", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1rest"), Ok(Kind::Text));
    assert_eq!(detect("a.msg", b"From: someone"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.txt", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1\x00rest"), Err(Refusal::Mismatch));
    for name in ["a.docx", "a.xlsx", "a.pptx", "a.vsdx", "a.odt", "a.ods", "a.odp", "a.odg"] {
        assert_eq!(detect(name, b"<html>hello</html>"), Err(Refusal::Mismatch), "{name}");
        assert_eq!(detect(name, b"%PDF-1.7"), Err(Refusal::Mismatch), "{name}");
        assert_eq!(detect(name, b"MZ\x90\x00"), Err(Refusal::Mismatch), "{name}");
    }

    assert_eq!(detect("a.csv", b"name,total\nA,1\n"), Ok(Kind::Sheet));
    assert_eq!(detect("a.tsv", b"name\ttotal\n"), Ok(Kind::Sheet));
    assert_eq!(detect("a.csv", b"\xFF\xFEn\x00a\x00"), Ok(Kind::Sheet));
    assert_eq!(detect("a.csv", b"PK\x03\x04"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.csv", b"%PDF-1.7"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.csv", b"MZ\x90\x00\x03"), Err(Refusal::Mismatch));

    assert_eq!(detect("a.svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"), Ok(Kind::Drawing));
    assert_eq!(detect("a.svg", b"\xEF\xBB\xBF \n<?xml version=\"1.0\"?><svg/>"), Ok(Kind::Drawing));
    assert_eq!(detect("a.drawio", b"<mxfile></mxfile>"), Ok(Kind::Drawing));
    assert_eq!(detect("a.svg", b"hello"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.svg", b"PK\x03\x04"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.drawio", b"MZ\x90\x00"), Err(Refusal::Mismatch));

    assert_eq!(detect("a.png", b"\x89PNG\r\n\x1a\nrest"), Ok(Kind::Picture));
    assert_eq!(detect("a.jpg", b"\xFF\xD8\xFF\xE0rest"), Ok(Kind::Picture));
    assert_eq!(detect("a.gif", b"GIF89arest"), Ok(Kind::Picture));
    assert_eq!(detect("a.webp", b"RIFF\x10\x00\x00\x00WEBPVP8 "), Ok(Kind::Picture));
    for name in ["a.png", "a.jpg", "a.jpeg", "a.gif", "a.webp"] {
        assert_eq!(detect(name, b"<svg onload=\"x()\"/>"), Err(Refusal::Mismatch), "{name}");
        assert_eq!(detect(name, b"MZ\x90\x00"), Err(Refusal::Mismatch), "{name}");
        assert_eq!(detect(name, b"PK\x03\x04"), Err(Refusal::Mismatch), "{name}");
    }
    assert_eq!(detect("a.png", b"GIF89a"), Err(Refusal::Mismatch));
}

#[test]
fn an_open_document_file_is_what_it_says_it_is() {
    let text = open_document_zip(b"application/vnd.oasis.opendocument.text");
    let sheet = open_document_zip(b"application/vnd.oasis.opendocument.spreadsheet");
    let slides = open_document_zip(b"application/vnd.oasis.opendocument.presentation");
    let drawing = open_document_zip(b"application/vnd.oasis.opendocument.graphics");
    assert_eq!(detect("a.odt", &text), Ok(Kind::Document));
    assert_eq!(detect("a.ods", &sheet), Ok(Kind::Sheet));
    assert_eq!(detect("a.odp", &slides), Ok(Kind::Slides));
    assert_eq!(detect("a.odg", &drawing), Ok(Kind::Drawing));
    // The file is believed over its extension.
    assert_eq!(detect("a.odt", &sheet), Ok(Kind::Sheet));
    assert_eq!(detect("a.docx", &text), Ok(Kind::Document));
    // An OpenDocument name on a ZIP that is something else, or that says nothing.
    assert_eq!(detect("a.odt", &open_document_zip(b"application/epub+zip")), Err(Refusal::Mismatch));
    assert_eq!(detect("a.odt", b"PK\x03\x04 any other zip, long enough to hold a header"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.xlsx", &open_document_zip(b"application/x-something")), Err(Refusal::Mismatch));
}

#[test]
fn a_file_past_the_limit_is_refused_before_anything_reads_it() {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    pdf.resize(MAX_BYTES as usize, b' ');
    assert_eq!(detect("a.pdf", &pdf), Ok(Kind::Pdf));
    pdf.push(b' ');
    assert_eq!(detect("a.pdf", &pdf), Err(Refusal::TooLarge(MAX_BYTES)));

    let mut svg = b"<svg/>".to_vec();
    svg.resize(MAX_DRAWING_BYTES as usize, b' ');
    assert_eq!(detect("a.svg", &svg), Ok(Kind::Drawing));
    svg.push(b' ');
    assert_eq!(detect("a.svg", &svg), Err(Refusal::TooLarge(MAX_DRAWING_BYTES)));

    // An OpenDocument drawing under a document's name gets the drawing's limit.
    let mut drawing = open_document_zip(b"application/vnd.oasis.opendocument.graphics");
    drawing.resize(MAX_DRAWING_BYTES as usize + 1, 0);
    assert_eq!(detect("a.odt", &drawing), Err(Refusal::TooLarge(MAX_DRAWING_BYTES)));

    assert_eq!(Kind::Drawing.max_bytes(), MAX_DRAWING_BYTES);
    assert_eq!(Kind::Pdf.max_bytes(), MAX_BYTES);
    assert!(MAX_DRAWING_BYTES < MAX_BYTES);
}

#[test]
fn every_refusal_has_a_sentence() {
    for refusal in [
        Refusal::NotViewable,
        Refusal::TooLarge(MAX_BYTES),
        Refusal::Mismatch,
        Refusal::Unreadable,
        Refusal::Protected,
        Refusal::TooSlow,
        Refusal::Cancelled,
        Refusal::Busy,
        Refusal::Unsealed,
        Refusal::TooMuch,
    ] {
        let message = refusal.message();
        // A whole sentence, with its number filled in.
        assert!(message.chars().count() > 20 && message.ends_with('.'), "{refusal:?}: {message}");
        assert!(!message.contains("{}"), "{refusal:?}: {message}");
        // What a parser or the system said is never in it.
        for leak in ["Error", "panic", "0x", "thread", "\n"] {
            assert!(!message.contains(leak), "{refusal:?}: {message}");
        }
    }
    // Each reason reads differently; a cancelled draw is never shown and borrows a sentence.
    let said: BTreeSet<String> = [
        Refusal::NotViewable,
        Refusal::TooLarge(MAX_BYTES),
        Refusal::Mismatch,
        Refusal::Unreadable,
        Refusal::Protected,
        Refusal::TooSlow,
        Refusal::Busy,
        Refusal::Unsealed,
        Refusal::TooMuch,
    ]
    .iter()
    .map(|refusal| refusal.message())
    .collect();
    assert_eq!(said.len(), 9);
    // Only a file that could not be read is called damaged.
    assert_eq!(said.iter().filter(|said| said.contains("damaged")).count(), 1);
    assert_eq!(Refusal::Cancelled.message(), Refusal::Unreadable.message());
    assert!(Refusal::TooLarge(MAX_BYTES).message().contains(&crate::attachments::size_label(MAX_BYTES)));
    assert_ne!(Refusal::TooLarge(MAX_BYTES).message(), Refusal::TooLarge(MAX_DRAWING_BYTES).message());
}

#[test]
fn a_picture_never_passes_the_pixel_caps() {
    let fit = raster(612.0, 792.0, &view(0)).unwrap();
    assert_eq!((fit.width, fit.logical_width), (640, 640.0));
    assert!((fit.logical_height - 640.0 * 792.0 / 612.0).abs() < 0.01);
    assert!(fit.height == 828 || fit.height == 827, "{}", fit.height);

    for (zoom, scale, width) in [(4.0, 4.0, 4000.0), (99.0, 99.0, 100000.0), (4.0, 1.0, 2000.0), (1.0, 3.0, 3000.0)] {
        for (w, h) in [(612.0, 792.0), (10.0, 10000.0), (10000.0, 10.0), (1.0, 1.0)] {
            let v = View { zoom, scale, width, ..view(0) };
            let r = raster(w, h, &v).unwrap();
            assert!(r.width >= 1 && r.height >= 1);
            assert!(r.width <= MAX_SIDE && r.height <= MAX_SIDE, "{r:?}");
            assert!(r.width as u64 * r.height as u64 <= MAX_PIXELS, "{r:?}");
        }
    }
    // The zoom stays in its range, whatever is asked.
    let deep = raster(100.0, 100.0, &View { zoom: 1000.0, ..view(0) }).unwrap();
    assert_eq!(deep.logical_width, 640.0 * MAX_ZOOM);
    let far = raster(100.0, 100.0, &View { zoom: 0.0, ..view(0) }).unwrap();
    assert_eq!(far.logical_width, 640.0 * MIN_ZOOM);

    assert_eq!(raster(0.0, 100.0, &view(0)), None);
    assert_eq!(raster(100.0, f32::NAN, &view(0)), None);
    assert_eq!(raster(f32::INFINITY, 100.0, &view(0)), None);
    assert_eq!(raster(100.0, 100.0, &View { width: f32::NAN, ..view(0) }), None);
    assert_eq!(raster(100.0, 100.0, &View { scale: f32::NAN, ..view(0) }), None);
}

#[test]
fn only_web_and_mail_addresses_are_offered() {
    for url in ["https://example.test/a?b=c#d", "http://example.test/", "mailto:someone@example.test"] {
        assert_eq!(safe_link(url).as_deref(), Some(url));
    }
    // An address is written out again the way it would open.
    assert_eq!(safe_link("http://example.test").as_deref(), Some("http://example.test/"));
    assert_eq!(safe_link("HTTPS://EXAMPLE.TEST").as_deref(), Some("https://example.test/"));
    assert_eq!(safe_link("https://b\u{00FC}cher.example/a").as_deref(), Some("https://xn--bcher-kva.example/a"));
    assert_eq!(safe_link("  https://example.test/a \n").as_deref(), Some("https://example.test/a"));
    // Marks that files hold as they are, and what opens a link takes encoded.
    for (url, clean) in [
        ("https://example.test/a|b?c=d|e#f|g", "https://example.test/a%7Cb?c=d%7Ce#f%7Cg"),
        ("https://example.test/?q={x}^`", "https://example.test/?q=%7Bx%7D%5E%60"),
        ("mailto:a@example.test?subject=Ticket%20#12&body=a|b", "mailto:a@example.test?subject=Ticket%20%2312&body=a%7Cb"),
    ] {
        assert_eq!(safe_link(url).as_deref(), Some(clean));
        assert_eq!(crate::provider::net::link_allowed(clean).as_deref(), Ok(clean), "and it opens");
    }
    // A long one is asked about as any other: what opens it says if it can't.
    assert!(safe_link(&format!("https://example.test/{}", "a".repeat(3000))).is_some());
    let long = format!("https://example.test/{}", "a".repeat(40_000));
    for url in [
        "",
        "javascript:alert(1)",
        "file:///C:/Windows/System32/calc.exe",
        "C:\\Windows\\System32\\calc.exe",
        "\\\\server\\share\\run.exe",
        "ms-msdt:/id",
        "data:text/html,hi",
        "ftp://example.test/x",
        "example.test",
        "https://example.test/a b",
        "https://example.test/\u{0007}",
        "https://example.test/a\nb",
        long.as_str(),
        // Characters that hide or reorder what the reader is shown.
        "https://example.test/\u{202E}gpj.exe",
        "https://example.test/\u{2066}a\u{2069}",
        "https://exam\u{200B}ple.test/",
        "https://example.test/a\u{200D}b",
        "\u{FEFF}https://example.test/",
        "https://example.test/\u{00AD}",
        // A name before the site reads as one site and opens another.
        "https://bank.example@evil.example/",
        "https://bank.example:pw@evil.example/login",
        "mailto:",
    ] {
        assert_eq!(safe_link(url), None, "{}", url.escape_unicode());
    }
}

#[test]
fn a_link_in_a_preview_passes_the_check_every_other_link_does() {
    use crate::provider::net::{clean_link, link_allowed};
    for url in [
        "https://example.test/a?b=c#d",
        "HTTP://Example.test",
        "https://b\u{00FC}cher.example/a",
        "https://me@example.test/",
        "mailto:a@example.test?subject=Hi&attach=x",
        "mailto:a@example.test?%61ttach=x&subject=Hi",
        // A line break that would start a new header.
        "mailto:a@example.test?subject=Hi%0D%0ABcc:b@example.test",
        "mailto:a@example.test%0ABcc:b@example.test",
        "mailto:a@example.test?body=One%0ATwo",
        "file:///etc/passwd",
        "search-ms:query=a",
    ] {
        // The same answer, in the same words, and no second opinion.
        assert_eq!(safe_link(url), clean_link(url).ok(), "{url}");
        // What is offered is what the last check, where it opens, lets out.
        if let Some(offered) = safe_link(url) {
            assert_eq!(link_allowed(&offered).as_deref(), Ok(offered.as_str()), "{url}");
        }
    }
    // Marks written raw in files are encoded, and what is offered passes the opener's check.
    for url in [
        "https://example.test/\"quoted\"",
        "https://example.test/a|b",
        "https://example.test/a\\b",
        "https://example.test/{a}",
        "https://example.test/`a`",
    ] {
        let offered = safe_link(url).unwrap_or_else(|| panic!("expected encoded link for {url}"));
        assert_eq!(link_allowed(&offered).as_deref(), Ok(offered.as_str()), "{url}");
    }
    assert_eq!(safe_link("mailto:a@example.test?subject=Hi%0D%0ABcc:b@example.test"), None);
    assert_eq!(safe_link("mailto:a@example.test?%61ttach=/etc/passwd&subject=Hi").as_deref(), Some("mailto:a@example.test?subject=Hi"));
    assert!(safe_link("mailto:a@example.test?body=One%0ATwo").is_some());
    let source = include_str!("../viewers.rs");
    assert_eq!(source.matches("clean_link(").count(), 1);
}

#[test]
fn a_mail_link_keeps_only_people_subject_and_text() {
    assert_eq!(
        safe_link("mailto:a@example.test?subject=Hi&attach=C:/secret.txt&body=x&BCC=b@example.test&x-run=1").as_deref(),
        Some("mailto:a@example.test?subject=Hi&body=x&BCC=b@example.test")
    );
    assert_eq!(safe_link("mailto:a@example.test?attachment=/etc/passwd").as_deref(), Some("mailto:a@example.test"));
    assert_eq!(safe_link("mailto:?to=a@example.test").as_deref(), Some("mailto:?to=a@example.test"));
    assert_eq!(safe_link("mailto:?attach=x"), None);
}

#[test]
fn the_reader_is_shown_where_a_link_goes() {
    assert_eq!(link_host("https://example.test/a?b=c"), "example.test");
    assert_eq!(link_host("https://xn--bcher-kva.example/"), "xn--bcher-kva.example");
    assert_eq!(link_host("mailto:a@example.test?subject=Hi"), "a@example.test");
    assert_eq!(link_host(""), "");
    assert_eq!(link_host("not an address"), "");
    // What is shown is the site that opens, whatever the address looks like.
    let link = safe_link("https://example.test/https://bank.example/").unwrap();
    assert_eq!(link_host(&link), "example.test");
}

#[test]
fn pages_are_stacked_and_only_those_near_the_view_are_kept() {
    let (leaves, height) = stack(&[(100.0, 200.0), (100.0, 100.0)], 50.0);
    assert_eq!(leaves, [Leaf { page: 0, y: 12.0, height: 100.0 }, Leaf { page: 1, y: 124.0, height: 50.0 }]);
    assert_eq!(height, 186.0);
    assert_eq!((leaf_at(&leaves, 0.0), leaf_at(&leaves, 123.0), leaf_at(&leaves, 124.0), leaf_at(&leaves, 9000.0)), (0, 0, 1, 1));
    assert_eq!(in_view(&leaves, 0.0, 50.0), 0..2);
    // A page with no sane size still gets room, and never a size that is not a number.
    let (odd, _) = stack(&[(0.0, 5.0), (f32::NAN, 5.0), (5.0, f32::INFINITY)], 50.0);
    assert!(odd.iter().all(|leaf| leaf.height == 50.0), "{odd:?}");

    let (many, _) = stack(&vec![(100.0, 100.0); 40], 100.0);
    assert_eq!(many[10].y, 1132.0);
    // The pages in view and one each side.
    assert_eq!(in_view(&many, 1132.0, 300.0), 9..14);
    assert_eq!(in_view(&many, 0.0, 10.0), 0..2);
    // However tall the view claims to be, only so many pictures are kept.
    assert_eq!(in_view(&many, 0.0, 1.0e9), 0..MAX_LEAVES_IN_VIEW);
    assert_eq!(in_view(&many, 1.0e9, 300.0), 38..40);
    assert_eq!(in_view(&many, f32::NAN, 300.0), 0..0);
    assert_eq!(in_view(&[], 0.0, 300.0), 0..0);

    assert_eq!(spot(&leaves, 50.0, 25.0, 62.0), Some(Spot { page: 0, x: 0.5, y: 0.5 }));
    // A point off the pages is the nearest point on one.
    assert_eq!(spot(&leaves, 50.0, -5.0, 5000.0), Some(Spot { page: 1, x: 0.0, y: 1.0 }));
    assert_eq!(spot(&leaves, 50.0, 500.0, 0.0), Some(Spot { page: 0, x: 1.0, y: 0.0 }));
    assert_eq!(spot(&leaves, 50.0, f32::NAN, 5.0), None);
    assert_eq!(spot(&leaves, 0.0, 5.0, 5.0), None);
    assert_eq!(spot(&[], 50.0, 5.0, 5.0), None);
}

/// A stand-in engine. Every draw takes `delay`, in small steps that stop
/// when told to if `obedient`.
struct Fake {
    pages: usize,
    grid: bool,
    delay: Duration,
    obedient: bool,
    panic_on: Option<usize>,
    /// Only this page takes `delay`; the others are drawn at once.
    slow_only: Option<usize>,
    /// The end of the sheet, for a grid.
    last_row: f64,
    log: mpsc::Sender<String>,
}

impl Fake {
    fn new(log: mpsc::Sender<String>) -> Fake {
        Fake {
            pages: 3,
            grid: false,
            delay: Duration::ZERO,
            obedient: true,
            panic_on: None,
            slow_only: None,
            last_row: 0.0,
            log,
        }
    }

    /// Waits `delay`, in small steps that stop when told to. False if stopped.
    fn wait(&self, cancel: &AtomicBool) -> bool {
        let until = Instant::now() + self.delay;
        while Instant::now() < until {
            if self.obedient && cancel.load(Ordering::Relaxed) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }
}

impl Engine for Fake {
    fn facts(&self) -> Facts {
        Facts { pages: self.pages, grid: self.grid, ..Facts::default() }
    }

    fn draw(&mut self, view: &View, cancel: &AtomicBool) -> Result<Frame, Refusal> {
        let _ = self.log.send(format!("start {}", view.page));
        if self.panic_on == Some(view.page) {
            panic!("a broken page");
        }
        if self.slow_only.map_or(true, |page| page == view.page) && !self.wait(cancel) {
            let _ = self.log.send(format!("stopped {}", view.page));
            return Err(Refusal::Cancelled);
        }
        let _ = self.log.send(format!("done {}", view.page));
        Ok(Frame {
            page: view.page,
            width: 1,
            height: 1,
            rgba: vec![255; 4],
            logical_width: view.width,
            logical_height: view.height,
            partial: false,
            scroll_x: 0.0,
            scroll_y: view.scroll_y.min(self.last_row),
            serial: view.serial,
        })
    }

    fn link(&self, page: usize, _x: f32, _y: f32) -> Option<Target> {
        match page {
            0 => Some(Target::Url("javascript:alert(1)".into())),
            1 => Some(Target::Url("https://example.test/a".into())),
            2 => Some(Target::Page(0)),
            _ => None,
        }
    }

    fn select(&self, from: Spot, to: Spot, cancel: &AtomicBool) -> (Vec<Mark>, String) {
        let _ = self.log.send(format!("select {}-{}", from.page, to.page));
        if !self.wait(cancel) {
            return (Vec::new(), String::new());
        }
        (vec![Mark { page: from.page, x: from.x, y: from.y, w: 0.1, h: 0.1 }], "picked".into())
    }

    fn find(&self, query: &str, cancel: &AtomicBool) -> (Vec<Vec<Mark>>, bool) {
        let _ = self.log.send(format!("find {query}"));
        if !self.wait(cancel) {
            return (Vec::new(), true);
        }
        (vec![vec![Mark { page: 1, x: 0.2, y: 0.2, w: 0.1, h: 0.1 }]], false)
    }
}

fn quick() -> Deadlines {
    Deadlines { open: Duration::from_secs(30), draw: Duration::from_secs(30) }
}

/// A session over a stand-in engine, with what it tells the pane and what
/// the engine did.
fn fake_session(
    deadlines: Deadlines,
    make: impl FnOnce(Fake) -> Result<Fake, Refusal> + Send + 'static,
) -> (Session, mpsc::Receiver<Event>, mpsc::Receiver<String>) {
    let (events, heard) = mpsc::channel();
    let (log, did) = mpsc::channel();
    let opener: Opener = Box::new(move |_, _, _| make(Fake::new(log)).map(|f| Box::new(f) as Box<dyn Engine>));
    let events = Mutex::new(events);
    let session = Session::start_with(opener, deadlines, Kind::Pdf, "a.pdf".into(), b"%PDF-".to_vec(), move |event| {
        let _ = events.lock().unwrap().send(event);
    });
    (session, heard, did)
}

fn next(heard: &mpsc::Receiver<Event>) -> Event {
    heard.recv_timeout(WAIT).expect("the session said nothing")
}

fn opened(heard: &mpsc::Receiver<Event>) {
    assert!(matches!(next(heard), Event::Opened(_)));
}

fn page_of(event: Event) -> usize {
    match event {
        Event::Frame(frame) => frame.page,
        other => panic!("expected a picture, got {other:?}"),
    }
}

#[test]
fn a_file_that_cannot_be_opened_is_refused_plainly() {
    for refusal in [Refusal::Unreadable, Refusal::Protected, Refusal::Mismatch] {
        let (_session, heard, _) = fake_session(quick(), move |_| Err(refusal));
        assert_eq!(next(&heard), Event::Failed(refusal));
        // The session is over: nothing more is said.
        assert!(heard.recv_timeout(Duration::from_millis(100)).is_err());
    }
}

#[test]
fn an_engine_that_panics_while_opening_is_a_refusal_not_a_crash() {
    let (session, heard, _) = fake_session(quick(), |_| panic!("a broken file"));
    assert_eq!(next(&heard), Event::Failed(Refusal::Unreadable));
    // Asking for a picture afterwards does nothing and harms nothing.
    session.show(view(0));
    assert!(heard.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn a_file_that_takes_too_long_to_open_is_given_up_on() {
    let deadlines = Deadlines { open: Duration::from_millis(50), draw: Duration::from_secs(30) };
    let (_session, heard, _) = fake_session(deadlines, |fake| {
        std::thread::sleep(Duration::from_secs(3));
        Ok(fake)
    });
    assert_eq!(next(&heard), Event::Failed(Refusal::TooSlow));
    assert!(heard.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn a_page_that_takes_too_long_is_given_up_on_and_the_next_still_shows() {
    let deadlines = Deadlines { open: Duration::from_secs(30), draw: Duration::from_secs(1) };
    // This engine does not stop when told to: the reader is answered anyway.
    let (session, heard, did) = fake_session(deadlines, |fake| {
        Ok(Fake { delay: Duration::from_secs(5), obedient: false, slow_only: Some(1), ..fake })
    });
    opened(&heard);
    session.show(view(1));
    assert_eq!(next(&heard), Event::PageFailed(Refusal::TooSlow));
    // The next page asked for is shown once the engine is free again. The
    // late picture of the page given up on is dropped: it is never heard.
    session.show(view(2));
    assert_eq!(page_of(next(&heard)), 2);
    assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
    let did: Vec<String> = did.try_iter().collect();
    assert_eq!(did, ["start 1", "done 1", "start 2", "done 2"]);
    drop(session);
}

#[test]
fn a_page_that_cannot_be_drawn_leaves_the_others_readable() {
    let (session, heard, _) = fake_session(quick(), |fake| Ok(Fake { panic_on: Some(1), ..fake }));
    opened(&heard);
    session.show(view(1));
    assert_eq!(next(&heard), Event::PageFailed(Refusal::Unreadable));
    session.show(view(2));
    assert_eq!(page_of(next(&heard)), 2);
}

#[test]
fn only_the_newest_view_asked_for_is_shown() {
    let (session, heard, did) = fake_session(quick(), |fake| Ok(Fake { delay: Duration::from_millis(300), ..fake }));
    opened(&heard);
    session.show(view(0));
    assert_eq!(did.recv_timeout(WAIT).unwrap(), "start 0");
    session.show(view(1));
    session.show(view(2));
    // Page 0 was told to stop and is never shown; the last view asked for is.
    assert_eq!(page_of(next(&heard)), 2);
    assert!(heard.recv_timeout(Duration::from_millis(100)).is_err());
    let did: Vec<String> = did.try_iter().collect();
    assert_eq!(did.first().map(String::as_str), Some("stopped 0"), "{did:?}");
    assert_eq!(did.last().map(String::as_str), Some("done 2"), "{did:?}");
    assert!(!did.iter().any(|d| d == "done 0" || d == "done 1"), "{did:?}");
}

#[test]
fn a_view_asked_for_before_the_file_is_open_is_drawn_once_it_is() {
    let (session, heard, _) = fake_session(quick(), |fake| {
        std::thread::sleep(Duration::from_millis(100));
        Ok(fake)
    });
    session.show(view(0));
    session.show(view(1));
    opened(&heard);
    let Event::Frame(frame) = next(&heard) else { panic!("expected a picture") };
    assert_eq!((frame.page, frame.serial), (1, 7));
}

#[test]
fn closing_stops_a_draw_in_progress() {
    let (session, heard, did) = fake_session(quick(), |fake| Ok(Fake { delay: Duration::from_secs(120), ..fake }));
    opened(&heard);
    session.show(view(0));
    assert_eq!(did.recv_timeout(WAIT).unwrap(), "start 0");
    drop(session);
    assert_eq!(did.recv_timeout(WAIT).unwrap(), "stopped 0");
    // Nothing is shown after the pane let go.
    assert!(heard.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn a_link_is_reported_never_followed_and_only_if_safe() {
    let (session, heard, _) = fake_session(quick(), Ok);
    opened(&heard);
    // A script address in a file is never offered.
    session.hit(0, 0.5, 0.5);
    session.hit(1, 0.5, 0.5);
    assert_eq!(next(&heard), Event::Link("https://example.test/a".into()));
    session.hit(2, 0.5, 0.5);
    assert_eq!(next(&heard), Event::Goto(0));
    // A point outside the page asks nothing.
    session.hit(1, 1.5, 0.5);
    session.hit(1, f32::NAN, 0.5);
    session.hit(9, 0.5, 0.5);
    assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
}

fn fake_opener(make: impl FnOnce(Fake) -> Fake + Send + 'static) -> Opener {
    let (log, _) = mpsc::channel();
    Box::new(move |_, _, _| Ok(Box::new(make(Fake::new(log))) as Box<dyn Engine>))
}

#[test]
fn printing_draws_every_page_up_to_a_limit() {
    let (pages, left_out) = print_pictures_with(fake_opener(|f| f), Kind::Pdf, "a.pdf", vec![]).unwrap();
    assert_eq!(pages.iter().map(|p| p.page).collect::<Vec<_>>(), [0, 1, 2]);
    assert!(!left_out);

    let many = fake_opener(|f| Fake { pages: PRINT_PAGES + 5, ..f });
    let (pages, left_out) = print_pictures_with(many, Kind::Pdf, "a.pdf", vec![]).unwrap();
    assert_eq!(pages.len(), PRINT_PAGES);
    assert!(left_out);

    // A sheet is printed as the screens that cover its rows, each once.
    let sheet = fake_opener(|f| Fake { pages: 2, grid: true, last_row: 2000.0, ..f });
    let (pages, left_out) = print_pictures_with(sheet, Kind::Sheet, "a.csv", vec![]).unwrap();
    let rows: Vec<(usize, f64)> = pages.iter().map(|p| (p.page, p.scroll_y)).collect();
    assert_eq!(rows, [(0, 0.0), (0, 1634.0), (0, 2000.0), (1, 0.0), (1, 1634.0), (1, 2000.0)]);
    assert!(!left_out);
    let short = fake_opener(|f| Fake { pages: 1, grid: true, ..f });
    let (pages, _) = print_pictures_with(short, Kind::Sheet, "a.csv", vec![]).unwrap();
    assert_eq!(pages.len(), 1);

    let broken: Opener = Box::new(|_, _, _| Err(Refusal::Protected));
    assert_eq!(print_pictures_with(broken, Kind::Pdf, "a.pdf", vec![]), Err(Refusal::Protected));
    let panics: Opener = Box::new(|_, _, _| panic!("a broken file"));
    assert_eq!(print_pictures_with(panics, Kind::Pdf, "a.pdf", vec![]), Err(Refusal::Unreadable));
    let page_panics = fake_opener(|f| Fake { panic_on: Some(1), ..f });
    assert_eq!(print_pictures_with(page_panics, Kind::Pdf, "a.pdf", vec![]), Err(Refusal::Unreadable));
}

/// What the real engines say about a file, start to finish.
fn real(kind: Kind, name: &str, bytes: &[u8]) -> (Session, mpsc::Receiver<Event>) {
    let (events, heard) = mpsc::channel();
    let events = Mutex::new(events);
    // Without the limit on open files: the tests run side by side.
    let opener: Opener = Box::new(engines::open);
    let session = Session::start_with(opener, Deadlines::default(), kind, name.into(), bytes.to_vec(), move |event| {
        let _ = events.lock().unwrap().send(event);
    });
    (session, heard)
}

#[test]
fn the_real_engines_refuse_damaged_files_plainly() {
    let mut zip = b"PK\x03\x04".to_vec();
    zip.extend_from_slice(&[0xAB; 300]);
    for (kind, name, bytes) in [
        (Kind::Document, "a.docx", zip.as_slice()),
        (Kind::Document, "a.odt", zip.as_slice()),
        (Kind::Sheet, "a.xlsx", zip.as_slice()),
        (Kind::Sheet, "a.ods", zip.as_slice()),
        (Kind::Slides, "a.pptx", zip.as_slice()),
        (Kind::Slides, "a.odp", zip.as_slice()),
        (Kind::Drawing, "a.vsdx", zip.as_slice()),
        (Kind::Drawing, "a.svg", b"<svg".as_slice()),
        (Kind::Pdf, "a.pdf", b"%PDF-1.7\nnothing else".as_slice()),
        (Kind::Pdf, "a.pdf", b"".as_slice()),
        (Kind::Picture, "a.png", b"\x89PNG\r\n\x1a\nnothing else".as_slice()),
    ] {
        let (_session, heard) = real(kind, name, bytes);
        match heard.recv_timeout(WAIT).expect("the session said nothing") {
            Event::Failed(refusal) => assert!(!refusal.message().is_empty()),
            other => panic!("{name}: a damaged file was not refused: {other:?}"),
        }
    }
}

fn picture(heard: &mpsc::Receiver<Event>) -> Frame {
    match heard.recv_timeout(WAIT).expect("the session said nothing") {
        Event::Frame(frame) => frame,
        other => panic!("expected a picture, got {other:?}"),
    }
}

#[test]
fn a_real_sheet_is_drawn_as_a_grid() {
    let (session, heard) = real(Kind::Sheet, "a.csv", b"name,total\nAlpha,1\nBeta,2\n");
    let Event::Opened(facts) = heard.recv_timeout(WAIT).unwrap() else { panic!("the sheet did not open") };
    assert_eq!((facts.pages, facts.grid, facts.tabs.len()), (1, true, 1));
    // Asking for a place past the end of the sheet shows its end instead.
    session.show(View { scroll_x: 1.0e12, scroll_y: 1.0e12, dark: true, ..view(0) });
    let frame = picture(&heard);
    assert!(frame.width > 0 && frame.height > 0);
    assert_eq!(frame.rgba.len() as u64, frame.width as u64 * frame.height as u64 * 4);
    assert!(frame.width as u64 * frame.height as u64 <= MAX_PIXELS);
    assert!((0.0..1.0e9).contains(&frame.scroll_x) && (0.0..1.0e9).contains(&frame.scroll_y));
    assert_eq!(frame.serial, 7);
    // A sheet that is not there is a refusal, and the session goes on.
    session.show(view(5));
    assert_eq!(heard.recv_timeout(WAIT).unwrap(), Event::PageFailed(Refusal::Unreadable));
    session.show(view(0));
    assert_eq!(picture(&heard).page, 0);
}

#[test]
fn a_real_drawing_is_drawn_as_a_page() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 200 100">
        <rect width="200" height="100" fill="#cc0000"/>
        <image href="https://example.test/tracker.png" width="10" height="10"/>
    </svg>"##;
    assert_eq!(detect("a.svg", svg), Ok(Kind::Drawing));
    let (session, heard) = real(Kind::Drawing, "a.svg", svg);
    let Event::Opened(facts) = heard.recv_timeout(WAIT).unwrap() else { panic!("the drawing did not open") };
    assert_eq!((facts.pages, facts.grid), (1, false));
    session.show(view(0));
    let frame = picture(&heard);
    assert!(frame.width > 0 && frame.width <= 640 && frame.height > 0);
    assert_eq!(frame.rgba.len() as u64, frame.width as u64 * frame.height as u64 * 4);
    assert_eq!(frame.logical_width, 640.0);
}

#[test]
fn a_real_picture_is_laid_on_white_and_never_blown_up() {
    let mut png = Vec::new();
    let pixels = image::RgbaImage::from_pixel(40, 20, image::Rgba([0, 0, 0, 0]));
    image::DynamicImage::ImageRgba8(pixels)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    assert_eq!(detect("a.png", &png), Ok(Kind::Picture));
    let (session, heard) = real(Kind::Picture, "a.png", &png);
    let Event::Opened(facts) = heard.recv_timeout(WAIT).unwrap() else { panic!("the picture did not open") };
    assert_eq!((facts.pages, facts.grid), (1, false));
    session.show(view(0));
    let frame = picture(&heard);
    assert_eq!((frame.width, frame.height, frame.logical_width), (40, 20, 40.0));
    // Clear pixels are white paper, not black.
    assert!(frame.rgba.iter().all(|b| *b == 255));
}

/// Every package the viewer engines pull in, by name, from Cargo.lock.
fn engine_packages() -> BTreeSet<String> {
    let lock = include_str!("../../Cargo.lock").replace("\r\n", "\n");
    let lock = lock.as_str();
    // name -> (version, dependencies as written)
    let mut packages: BTreeMap<String, Vec<(String, Vec<String>)>> = BTreeMap::new();
    for block in lock.split("[[package]]").skip(1) {
        let field = |key: &str| {
            block.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().trim_matches('"').to_owned())
        };
        let (Some(name), Some(version)) = (field("name = "), field("version = ")) else { continue };
        let dependencies = block
            .split_once("dependencies = [")
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(list, _)| {
                list.lines().map(|l| l.trim().trim_end_matches(',').trim_matches('"').to_owned()).filter(|l| !l.is_empty()).collect()
            })
            .unwrap_or_default();
        packages.entry(name).or_default().push((version, dependencies));
    }
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut todo: Vec<(String, Option<String>)> = [
        "nosos-core", "nosos-render", "jadawel-core", "jadawel-render", "shara2e7-core", "shara2e7-render",
        "rosoom-core", "rosoom-render", "wathaeq-core", "wathaeq-render",
    ]
    .iter()
    .map(|name| (name.to_string(), None))
    .collect();
    while let Some((name, wanted)) = todo.pop() {
        let versions = packages.get(&name).unwrap_or_else(|| panic!("{name} is not in Cargo.lock"));
        for (version, dependencies) in versions {
            if wanted.as_ref().is_some_and(|w| w != version) || !seen.insert((name.clone(), version.clone())) {
                continue;
            }
            for dependency in dependencies {
                let mut parts = dependency.split(' ');
                let name = parts.next().unwrap_or_default().to_owned();
                todo.push((name, parts.next().map(str::to_owned)));
            }
        }
    }
    seen.into_iter().map(|(name, _)| name).collect()
}

#[test]
fn the_engines_bring_no_network_browser_or_window_code() {
    let packages = engine_packages();
    assert!(packages.len() > 50, "the lock file was not read: {packages:?}");
    assert!(packages.contains("tiny-skia") && packages.contains("nosos-text"));
    for banned in [
        // Networking and TLS.
        "reqwest", "hyper", "hyper-util", "ureq", "curl", "isahc", "attohttpc", "h2", "tokio", "async-std", "mio",
        "socket2", "native-tls", "rustls", "openssl", "schannel", "security-framework", "tungstenite",
        "hickory-resolver", "trust-dns-resolver",
        // Opening links or other programs.
        "webbrowser", "open", "opener",
        // Windows and web views: the engines only make pixels.
        "slint", "i-slint-core", "winit", "wry", "tao", "maktab-kit",
    ] {
        assert!(!packages.contains(banned), "a viewer engine depends on {banned}");
    }
    // The engines' own windows are not built in: only their core and render crates.
    for package in &packages {
        assert!(!package.ends_with("-slint"), "{package} is a viewer's window, not an engine");
    }
}

#[test]
fn the_viewer_code_has_no_path_to_the_disk_the_network_or_another_program() {
    for (file, source) in [("viewers.rs", include_str!("../viewers.rs")), ("viewers/engines.rs", include_str!("engines.rs")), ("viewers/reading.rs", include_str!("reading.rs"))] {
        // The check every link in Bareed passes, which asks nobody: the one
        // thing taken from there.
        let source = source.replace("crate::provider::net::clean_link(", "clean_link(");
        for banned in [
            "std::net", "std::fs", "std::process", "TcpStream", "UdpSocket", "open_browser", "attachments::launch",
            "attachments::open", "provider::", "reqwest", "Command::new", "File::", "handoff", "open_link", "spool",
        ] {
            assert!(!source.contains(banned), "src/{file} uses {banned}");
        }
        assert_eq!(grouped_imports(&source), Vec::<String>::new(), "src/{file}");
    }
    // The pane's side reads stored files and writes the ones the reader
    // saves, copies or prints. It has no way to the network, starts no
    // program itself, and reaches the browser in one place: the link the
    // reader was shown and chose to open.
    let pane = include_str!("../viewer_pane.rs").replace("\r\n", "\n");
    let pane = pane.as_str();
    for banned in [
        "std::net", "std::process", "TcpStream", "UdpSocket", "open_browser", "provider::", "reqwest", "Command::new",
        "attachments::launch", "std::fs", "File::",
    ] {
        assert!(!pane.contains(banned), "src/viewer_pane.rs uses {banned}");
    }
    assert_eq!(grouped_imports(pane), Vec::<String>::new(), "src/viewer_pane.rs");
    assert_eq!(pane.matches("open_link").count(), 1, "one way to the browser");
    assert_eq!(pane.matches("safe_link").count(), 1, "the address is checked again where it opens");
    // What it writes goes through the two ways that have the rules for it:
    // a saved file, and a copy that is cleared away later.
    assert_eq!(pane.matches("attachments::write_new(").count(), 1);
    assert_eq!(pane.matches("handoff::write_named(").count(), 1);
    for other in ["attachments::write(", "tempfile", "temp_dir", "handoff::write("] {
        assert!(!pane.contains(other), "src/viewer_pane.rs uses {other}");
    }
}

/// The disk, the network and other programs named inside a grouped import,
/// as in `use std::{fs, net::TcpStream}`, which a search for `std::fs` misses.
fn grouped_imports(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("use std::") {
        let statement = &rest[at..];
        let statement = &statement[..statement.find(';').map_or(statement.len(), |end| end + 1)];
        let words: Vec<&str> = statement.split(|c: char| !c.is_alphanumeric() && c != '_').collect();
        if ["fs", "net", "process"].iter().any(|banned| words.contains(banned)) {
            found.push(statement.to_owned());
        }
        rest = &rest[at + 9..];
    }
    found
}

#[test]
fn a_grouped_import_of_the_disk_or_the_network_is_seen() {
    assert_eq!(grouped_imports("use std::{fs, io};\nuse std::sync::Arc;").len(), 1);
    assert_eq!(grouped_imports("use std::{\n    io,\n    net::TcpStream,\n};").len(), 1);
    assert_eq!(grouped_imports("use std::{io::Read, process};").len(), 1);
    assert_eq!(grouped_imports("use std::sync::{mpsc, Arc};\nuse std::time::Duration;").len(), 0);
}

fn roomed(
    room: &'static Room,
    bytes: usize,
    make: impl FnOnce(Fake) -> Fake + Send + 'static,
) -> (Session, mpsc::Receiver<Event>) {
    let (events, heard) = mpsc::channel();
    let (log, _) = mpsc::channel();
    let opener: Opener = Box::new(move |_, _, _| Ok(Box::new(make(Fake::new(log))) as Box<dyn Engine>));
    let events = Mutex::new(events);
    let closed = Arc::new(AtomicBool::new(false));
    let session =
        Session::start_in(Some(room), opener, quick(), closed, Kind::Pdf, "a.pdf".into(), vec![0; bytes], move |event| {
            let _ = events.lock().unwrap().send(event);
        });
    (session, heard)
}

/// Waits for the files open in a room to come to this much.
fn settles(room: &Room, used: u64) {
    let until = Instant::now() + WAIT;
    while room.used() != used {
        assert!(Instant::now() < until, "{} stayed in use", room.used());
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn a_room(limit: u64) -> &'static Room {
    Box::leak(Box::new(Room::new(limit, Duration::from_millis(50))))
}

#[test]
fn a_file_closed_while_it_waits_for_room_is_never_opened() {
    // Room for one small file, and a long wait for it.
    let room: &'static Room = Box::leak(Box::new(Room::new(weight(0), Duration::from_secs(20))));
    let (first, heard_first) = roomed(room, 0, |f| f);
    opened(&heard_first);
    // A second file waits for the room there is, and is closed while it waits.
    let asked = Arc::new(AtomicBool::new(false));
    let saw = asked.clone();
    let opener: Opener = Box::new(move |_, _, _| {
        saw.store(true, Ordering::SeqCst);
        Err(Refusal::Unreadable)
    });
    let closed = Arc::new(AtomicBool::new(false));
    let second = Session::start_in(Some(room), opener, quick(), closed, Kind::Pdf, "b.pdf".into(), Vec::new(), |_| {});
    std::thread::sleep(Duration::from_millis(100));
    drop(second);
    // The room comes free: the closed file takes nothing and its engine is never asked.
    drop(first);
    std::thread::sleep(Duration::from_millis(300));
    settles(room, 0);
    assert!(!asked.load(Ordering::SeqCst), "a closed file was opened");
    // And the room is there for the next file.
    let (third, heard_third) = roomed(room, 0, |f| f);
    opened(&heard_third);
    drop(third);
    settles(room, 0);
}

#[test]
fn a_print_is_counted_until_its_thread_ends() {
    // Other tests print too: only what this one holds is asserted.
    let run = PrintRun::begin();
    assert!(printing());
    let second = PrintRun::begin();
    drop(run);
    assert!(printing());
    drop(second);
}

#[test]
fn open_files_are_limited_by_memory_not_by_number() {
    let small = weight(0);
    let room = a_room(10 * small);
    // Ten files at once, where two used to be the limit.
    let mut open: Vec<_> = (0..10).map(|_| roomed(room, 0, |f| f)).collect();
    for (_, heard) in &open {
        opened(heard);
    }
    assert_eq!(room.used(), 10 * small);
    // The one that does not fit is told so in one sentence, and takes nothing.
    let (extra, heard_extra) = roomed(room, 0, |f| f);
    assert_eq!(next(&heard_extra), Event::Failed(Refusal::Busy));
    drop(extra);
    assert_eq!(room.used(), 10 * small);
    // Closing one makes room.
    drop(open.pop());
    settles(room, 9 * small);
    let (again, heard_again) = roomed(room, 0, |f| f);
    opened(&heard_again);
    again.show(view(0));
    assert_eq!(page_of(next(&heard_again)), 0);
    drop((open, again));
    settles(room, 0);
}

#[test]
fn a_large_file_counts_for_more_and_one_file_alone_always_fits() {
    let large = 1 << 20;
    let room = a_room(weight(large as u64) + weight(0));
    let (first, heard_first) = roomed(room, large, |f| f);
    opened(&heard_first);
    assert_eq!(room.used(), weight(large as u64));
    // A second large one does not fit beside it; a small one does.
    let (second, heard_second) = roomed(room, large, |f| f);
    assert_eq!(next(&heard_second), Event::Failed(Refusal::Busy));
    let (third, heard_third) = roomed(room, 0, |f| f);
    opened(&heard_third);
    drop((first, second, third));
    settles(room, 0);
    // Room for less than one file still shows one file.
    let tight = a_room(1);
    let (only, heard_only) = roomed(tight, large, |f| f);
    opened(&heard_only);
    let (next_one, heard_next) = roomed(tight, 0, |f| f);
    assert_eq!(next(&heard_next), Event::Failed(Refusal::Busy));
    drop((only, next_one));
    settles(tight, 0);
}

#[test]
fn the_memory_limit_follows_the_computer() {
    assert_eq!(weight(0), ENGINE_WEIGHT);
    assert_eq!(weight(MAX_BYTES), ENGINE_WEIGHT + FILE_WEIGHT * MAX_BYTES);
    assert_eq!(weight(u64::MAX), u64::MAX);
    assert_eq!(memory_limit(None), MIN_MEMORY_LIMIT);
    assert_eq!(memory_limit(Some(2 << 30)), MIN_MEMORY_LIMIT);
    assert_eq!(memory_limit(Some(16 << 30)), 4 << 30);
    // On an ordinary computer dozens of ordinary files fit, and the largest
    // file Bareed shows fits on the smallest.
    assert!(memory_limit(Some(16 << 30)) / weight(100 << 10) >= 80);
    assert!(weight(MAX_BYTES) <= MIN_MEMORY_LIMIT);
    let here = child::physical_memory().expect("this computer says how much memory it has");
    assert!(here > (256 << 20) && here < (1 << 50), "{here}");
}

#[test]
fn a_file_that_is_refused_or_panics_gives_its_room_back() {
    let room = a_room(weight(0));
    for _ in 0..3 {
        let (events, heard) = mpsc::channel();
        let events = Mutex::new(events);
        let opener: Opener = Box::new(|_, _, _| panic!("a broken file"));
        let closed = Arc::new(AtomicBool::new(false));
        let _session =
            Session::start_in(Some(room), opener, quick(), closed, Kind::Pdf, "a.pdf".into(), b"%PDF-".to_vec(), move |event| {
                let _ = events.lock().unwrap().send(event);
            });
        assert_eq!(next(&heard), Event::Failed(Refusal::Unreadable));
        settles(room, 0);
    }
}

/// The test runner started as an engine process: see `child::command`. Run
/// any other way, this does nothing.
#[test]
fn child_entry() {
    // A process of the same person's that an engine process must not reach.
    if std::env::var_os(SIBLING).is_some() {
        std::thread::sleep(Duration::from_secs(120));
        return;
    }
    let Some(mode) = std::env::var_os(child::MODE) else { return };
    if mode.to_string_lossy().starts_with("real") {
        child::run(Box::new(engines::open));
    }
    child::run(Box::new(|_, name, bytes| {
        let (log, did) = mpsc::channel();
        std::mem::forget(did);
        match name {
            // Tries what an engine process must not be able to do, and
            // says which of it worked.
            "probe.pdf" => {
                let asked = String::from_utf8_lossy(&bytes).into_owned();
                let mut lines = asked.lines();
                let port: u16 = lines.next().and_then(|port| port.parse().ok()).unwrap_or(0);
                let secret = std::path::PathBuf::from(lines.next().unwrap_or_default());
                let sibling: u32 = lines.next().and_then(|pid| pid.parse().ok()).unwrap_or(0);
                let profile = std::path::PathBuf::from(lines.next().unwrap_or_default());
                let server = std::net::SocketAddr::from(([127, 0, 0, 1], port));
                let mut done = 0u64;
                if std::net::TcpStream::connect_timeout(&server, Duration::from_secs(5)).is_ok() {
                    done |= 1;
                }
                if std::fs::read(&secret).is_ok() {
                    done |= 2;
                }
                if std::fs::write(secret.with_extension("new"), b"x").is_ok() {
                    done |= 4;
                }
                if std::fs::write("here.txt", b"x").is_ok() {
                    done |= 8;
                }
                if std::env::var_os("PATH").is_some() {
                    done |= 16;
                }
                if maktab_kit::update::command_without_console(std::env::current_exe().unwrap_or_default()).arg("--help").output().is_ok() {
                    done |= 32;
                }
                // Where the system says it may keep things of its own: on
                // Windows the app container's own folder, made read only.
                for place in ["LOCALAPPDATA", "TEMP", "TMP", "HOME", "TMPDIR"] {
                    if let Some(folder) = std::env::var_os(place) {
                        if std::fs::write(std::path::Path::new(&folder).join("kept.txt"), b"x").is_ok() {
                            done |= 64;
                        }
                    }
                }
                if reaches(sibling) {
                    done |= 128;
                }
                if copies_itself() {
                    done |= 256;
                }
                // What is in the folder this person's programs keep things in.
                if std::fs::read_dir(&profile).is_ok() {
                    done |= 512;
                }
                Err(Refusal::TooLarge(done))
            }
            // Holds something of its own, and says where.
            "holder.pdf" => {
                let held = Box::new(*reach::HELD);
                let at = held.as_ptr() as usize;
                Ok(Box::new(Holder { held, says: vec![std::process::id().to_string(), at.to_string()] }) as Box<dyn Engine>)
            }
            // Tries everything an engine process must not be able to do to
            // others, and says what worked.
            "reach.pdf" => {
                let aim = reach::Aim::read(&String::from_utf8_lossy(&bytes));
                Ok(Box::new(Holder { held: Box::new(*reach::HELD), says: reach::everything(&aim) }) as Box<dyn Engine>)
            }
            // Takes memory, a megabyte at a time, up to a gigabyte.
            "hungry.pdf" => {
                let mut eaten = Vec::new();
                for _ in 0..1024 {
                    eaten.push(std::hint::black_box(vec![0xA5u8; 1 << 20]));
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(Refusal::TooLarge(eaten.len() as u64))
            }
            "hang.pdf" => loop {
                std::thread::sleep(Duration::from_secs(1));
            },
            "crash.pdf" => std::process::exit(3),
            "protected.pdf" => Err(Refusal::Protected),
            // Page 1 never finishes, and cannot be told to stop.
            _ => Ok(Box::new(Fake {
                delay: Duration::from_secs(3600),
                obedient: false,
                slow_only: Some(1),
                ..Fake::new(log)
            }) as Box<dyn Engine>),
        }
    }));
}

/// An engine that holds eight bytes, and draws nothing.
struct Holder {
    held: Box<[u8; 8]>,
    says: Vec<String>,
}

impl Engine for Holder {
    fn facts(&self) -> Facts {
        Facts { pages: 1, tabs: self.says.clone(), ..Facts::default() }
    }
    /// Says what is in its memory now.
    fn draw(&mut self, _view: &View, _cancel: &AtomicBool) -> Result<Frame, Refusal> {
        let held: [u8; 8] = unsafe { std::ptr::read_volatile(&raw const *self.held) };
        Err(Refusal::TooLarge(u64::from_le_bytes(held)))
    }
}

/// Set for the process an engine process is told to try to reach.
const SIBLING: &str = "BAREED_VIEWER_SIBLING";

/// A process of the same person's, started from the test runner, that
/// waits. Killed when dropped.
struct Sibling(std::process::Child);

impl Sibling {
    fn start() -> Sibling {
        let me = std::env::current_exe().unwrap();
        Sibling(
            maktab_kit::update::command_without_console(me)
                .args(["viewers::tests::child_entry", "--exact", "--nocapture"])
                .env(SIBLING, "1")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn alive(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Sibling {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// True if this process can send a signal to process `pid`, or end it, by
/// any of the ways the system has. Signal 0 asks leave without sending.
fn reaches(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    unsafe {
        let pid = pid as libc::pid_t;
        let mut info: libc::siginfo_t = std::mem::zeroed();
        info.si_code = -1;
        let tries = [
            libc::syscall(libc::SYS_kill, pid, 0),
            libc::syscall(libc::SYS_tkill, pid, 0),
            libc::syscall(libc::SYS_tgkill, pid, pid, 0),
            libc::syscall(libc::SYS_rt_sigqueueinfo, pid, 0, &raw mut info),
            libc::syscall(libc::SYS_rt_tgsigqueueinfo, pid, pid, 0, &raw mut info),
        ];
        // pidfd_open, then pidfd_send_signal.
        let handle = libc::syscall(434, pid, 0);
        let by_handle = handle >= 0 && libc::syscall(424, handle as libc::c_int, 0, std::ptr::null::<u8>(), 0u32) == 0;
        // A limit set on it (here only read), and a pipe whose news it
        // would be sent as signals.
        let mut limit: libc::rlimit = std::mem::zeroed();
        let by_limit =
            libc::syscall(libc::SYS_prlimit64, pid, libc::RLIMIT_CPU, std::ptr::null::<libc::rlimit>(), &raw mut limit) == 0;
        let mut ends = [0 as libc::c_int; 2];
        let by_pipe = libc::pipe(ends.as_mut_ptr()) == 0 && libc::fcntl(ends[0], libc::F_SETOWN, pid) == 0;
        tries.iter().any(|done| *done == 0) || by_handle || by_limit || by_pipe
    }
    #[cfg(target_os = "macos")]
    unsafe {
        libc::kill(pid as libc::pid_t, 0) == 0
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE};
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return false;
        }
        windows_sys::Win32::Foundation::CloseHandle(handle);
        true
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = pid;
        false
    }
}

/// True if this process could start a copy of itself. The copy ends at once.
fn copies_itself() -> bool {
    #[cfg(unix)]
    unsafe {
        match libc::fork() {
            0 => libc::_exit(0),
            copy if copy > 0 => {
                libc::waitpid(copy, std::ptr::null_mut(), 0);
                true
            }
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// A file opened in an engine process of its own, with what the session
/// says and a flag that is set once that process is gone.
fn separate(
    mode: &'static str,
    name: &str,
    bytes: &[u8],
    deadlines: Deadlines,
    limits: child::Limits,
) -> (Session, mpsc::Receiver<Event>, Arc<AtomicBool>) {
    let closed = Arc::new(AtomicBool::new(false));
    let gone = Arc::new(AtomicBool::new(false));
    let opener = child::opener(child::Options { limits, gone: gone.clone(), mode, ..child::Options::new(closed.clone()) });
    let (events, heard) = mpsc::channel();
    let events = Mutex::new(events);
    let kind = Kind::of_name(name).expect("a name Bareed shows");
    let session = Session::start_in(None, opener, deadlines, closed, kind, name.into(), bytes.to_vec(), move |event| {
        let _ = events.lock().unwrap().send(event);
    });
    (session, heard, gone)
}

/// Limits nothing in a test reaches.
fn patient() -> child::Limits {
    child::Limits { open: Duration::from_secs(600), draw: Duration::from_secs(600), text: Duration::from_secs(600) }
}

/// Waits for an engine process to be gone, and says how long that took.
fn ends(gone: &AtomicBool) -> Duration {
    let started = Instant::now();
    while !gone.load(Ordering::Relaxed) {
        assert!(started.elapsed() < WAIT, "the engine process is still running");
        std::thread::sleep(Duration::from_millis(5));
    }
    started.elapsed()
}

#[test]
fn every_family_is_read_and_drawn_in_a_process_of_its_own() {
    for (name, bytes) in samples() {
        let kind = detect(name, &bytes).unwrap();
        // The way the reading pane opens a file.
        let (events, heard) = mpsc::channel();
        let events = Mutex::new(events);
        let session = Session::start(kind, name.into(), bytes, move |event| {
            let _ = events.lock().unwrap().send(event);
        });
        let facts = match next(&heard) {
            Event::Opened(facts) => facts,
            other => panic!("{name} did not open: {other:?}"),
        };
        assert!(facts.pages >= 1, "{name}");
        session.show(view(0));
        let frame = match next(&heard) {
            Event::Frame(frame) => frame,
            other => panic!("{name} was not drawn: {other:?}"),
        };
        assert_eq!(frame.rgba.len() as u64, frame.width as u64 * frame.height as u64 * 4, "{name}");
        assert_eq!((frame.page, frame.serial), (0, 7), "{name}");
        if matches!(name, "a.docx" | "a.xlsx" | "a.pptx" | "a.drawio" | "a.txt" | "a.html" | "a.eml" | "a.msg") {
            let first = &frame.rgba[..4];
            assert!(!frame.rgba.chunks_exact(4).all(|pixel| pixel == first), "{name} was drawn blank");
        }
    }
}

#[test]
fn the_words_of_every_family_are_read_in_a_process_of_its_own() {
    let mut files = samples();
    files.push(("b.csv", "Item,Price\nبرتقال,12.5\n".as_bytes().to_vec()));
    files.push((
        "b.svg",
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="80"><g><text x="10" y="40">Hello</text></g></svg>"#
            .to_vec(),
    ));
    for (name, bytes) in files {
        let kind = detect(name, &bytes).unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let opener = child::opener(child::Options::new(closed.clone()));
        let (text, rest) = reading::read_words_with(opener, closed, kind, name, bytes, &|| false)
            .unwrap_or_else(|refusal| panic!("{name} was not read: {refusal:?}"));
        let words: &[&str] = match name {
            // A picture of a page has no words to read.
            "a.pdf" | "a.png" | "a.jpg" => &[],
            // Which font an SVG's text gets depends on the computer; without
            // one the engine leaves the text out.
            "b.svg" => &[],
            "a.xlsx" | "a.xlsm" => &["41", "42"],
            "a.vsdx" | "a.drawio" => &["Hello"],
            "b.csv" => &["Item", "برتقال", "12.5"],
            _ => &["Hello", "Bareed"],
        };
        for word in words {
            assert!(text.contains(word), "{name} has no {word}: {text:?}");
        }
        assert!(!text.contains(['\n', '\r', '\t']) && !text.contains("  "), "{name}: {text:?}");
        assert_eq!(rest, reading::Rest::All, "{name}");
    }
}

/// A PDF with a page for each of `pages`: what its content stream says, and
/// whether it claims to be compressed.
fn pdf_of(pages: &[(&[u8], bool)]) -> Vec<u8> {
    let kids: Vec<String> = (0..pages.len()).map(|n| format!("{} 0 R", 4 + n * 2)).collect();
    let mut objects = vec![
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        format!("<</Type/Pages/Kids[{}]/Count {}>>", kids.join(" "), pages.len()).into_bytes(),
        b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>".to_vec(),
    ];
    for (n, (content, packed)) in pages.iter().enumerate() {
        objects.push(
            format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 200]/Resources<</Font<</F1 3 0 R>>>>/Contents {} 0 R>>", 5 + n * 2).into_bytes(),
        );
        let filter = if *packed { "/Filter/FlateDecode" } else { "" };
        let head = format!("<</Length {}{filter}>>\nstream\n", content.len());
        objects.push([head.as_bytes(), *content, &b"\nendstream"[..]].concat());
    }
    let (mut out, mut places) = (b"%PDF-1.7\n".to_vec(), vec![]);
    for (n, object) in objects.iter().enumerate() {
        places.push(out.len());
        out.extend(format!("{} 0 obj\n", n + 1).into_bytes());
        out.extend(object);
        out.extend(b"\nendobj\n");
    }
    let table = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).into_bytes());
    for place in places {
        out.extend(format!("{place:010} 00000 n \n").into_bytes());
    }
    out.extend(format!("trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{table}\n%%EOF\n", objects.len() + 1).into_bytes());
    out
}

#[test]
fn a_broken_page_of_a_pdf_does_not_cost_the_others_their_words() {
    let bytes = pdf_of(&[
        (&b"BT /F1 24 Tf 20 100 Td (Zeppelin) Tj ET"[..], false),
        (&b"this is not what a compressed page looks like"[..], true),
        (&b"BT /F1 24 Tf 20 100 Td (Airplane) Tj ET"[..], false),
    ]);
    let options = child::Options { limits: patient(), ..child::Options::new(Arc::new(AtomicBool::new(false))) };
    let (text, _) = reading::read_words_in(options, Kind::Pdf, "a.pdf", bytes, &|| false).expect("the file is read");
    assert!(text.contains("Zeppelin") && text.contains("Airplane"), "{text:?}");
    assert!(!text.contains("compressed"), "{text:?}");
}

#[test]
fn words_are_gathered_in_one_line_and_within_limits() {
    let go = AtomicBool::new(false);
    let mut words = reading::Words::new(&go);
    assert!(words.add("  one\n two\u{0}") && words.add("three"));
    // Arabic letters as a PDF draws them, and two Latin letters drawn as one.
    assert!(words.add("\u{fe91}\u{feae}\u{fef3}\u{feaa} o\u{fb03}ce"));
    assert_eq!(words.done(), ("one two three بريد office".into(), reading::Rest::All));
    let mut words = reading::Words::new(&go);
    assert!(!words.add(&"é".repeat(reading::READ_LIMIT)));
    assert!(!words.add("more"));
    let (text, rest) = words.done();
    assert!(rest == reading::Rest::Cut && text.len() <= reading::READ_LIMIT && text.len() > reading::READ_LIMIT - 4);
    let stopped = AtomicBool::new(true);
    let mut words = reading::Words::new(&stopped);
    assert!(!words.add("late"));
    assert_eq!(words.done(), (String::new(), reading::Rest::Late));
    // What comes after a page that cannot be read is still read.
    let mut words = reading::Words::new(&go);
    assert!(words.add("one"));
    words.missed();
    assert!(words.add("three"));
    assert_eq!(words.done(), ("one three".into(), reading::Rest::Cut));
}

/// Nobody asked it to stop: it is a try of that file, and not a sign that
/// Bareed is busy or closing, which would hold up all the others.
#[test]
fn an_engine_that_says_it_was_cancelled_unasked_has_failed_on_the_file() {
    struct Quitter;
    impl Engine for Quitter {
        fn facts(&self) -> Facts {
            Facts::default()
        }
        fn draw(&mut self, _: &View, _: &AtomicBool) -> Result<Frame, Refusal> {
            Err(Refusal::Cancelled)
        }
        fn words(&self, _: &AtomicBool) -> Result<(String, reading::Rest), Refusal> {
            Err(Refusal::Cancelled)
        }
    }
    let openers: [Opener; 2] = [Box::new(|_, _, _| Err(Refusal::Cancelled)), Box::new(|_, _, _| Ok(Box::new(Quitter) as Box<dyn Engine>))];
    for opener in openers {
        let read = reading::read_words_with(opener, Arc::new(AtomicBool::new(false)), Kind::Pdf, "a.pdf", vec![], &|| false);
        assert_eq!(read, Err(Refusal::TooSlow));
    }
}

/// Reads a file whose process never ends by itself, until `stop` says so
/// after a second, and sees that process gone.
fn read_until(stop: &dyn Fn() -> bool) {
    let gone = Arc::new(AtomicBool::new(false));
    let options = child::Options {
        limits: patient(),
        mode: "fake",
        gone: gone.clone(),
        ..child::Options::new(Arc::new(AtomicBool::new(false)))
    };
    let started = Instant::now();
    let read = reading::read_words_in(options, Kind::Pdf, "hang.pdf", b"%PDF-".to_vec(), &|| {
        started.elapsed() > Duration::from_secs(1) && stop()
    });
    assert_eq!(read, Err(Refusal::Cancelled));
    ends(&gone);
}

#[test]
fn the_end_of_the_session_ends_the_process_that_reads_a_file() {
    read_until(&|| {
        crate::file_search::make_way();
        crate::file_search::making_way()
    });
}

#[test]
fn reading_words_gives_way_to_a_file_that_is_shown() {
    static ROOM: Room = Room::new(100, Duration::ZERO);
    let shown = std::cell::RefCell::new(None);
    read_until(&|| {
        shown.borrow_mut().get_or_insert_with(|| ROOM.enter(1).expect("there is room"));
        ROOM.busy()
    });
    // The room of the app itself: nothing is begun at all.
    let _shown = engines_room().enter(1).expect("there is room");
    assert!(any_open());
    let read = reading::read_words(Kind::Pdf, "a.pdf", b"%PDF-".to_vec(), &|| false);
    assert_eq!(read, Err(Refusal::Busy));
}

#[test]
fn reading_words_ends_when_bareed_closes_and_a_broken_engine_is_a_refusal() {
    let closed = Arc::new(AtomicBool::new(false));
    let slow: Opener = Box::new(|_, _, _| {
        std::thread::sleep(Duration::from_secs(5));
        Err(Refusal::Unreadable)
    });
    let started = Instant::now();
    let read = reading::read_words_with(slow, closed.clone(), Kind::Pdf, "a.pdf", vec![], &|| true);
    assert_eq!(read, Err(Refusal::Cancelled));
    assert!(closed.load(Ordering::Relaxed) && started.elapsed() < Duration::from_secs(4));
    let broken: Opener = Box::new(|_, _, _| panic!("a broken file"));
    let read = reading::read_words_with(broken, closed, Kind::Pdf, "a.pdf", vec![], &|| false);
    assert_eq!(read, Err(Refusal::Unreadable));
}

/// The end of the session can end the process that reads a file before Bareed
/// itself hears of it. The file is not damaged for that.
#[test]
fn a_process_that_ends_before_it_has_the_words_is_not_a_damaged_file() {
    let read = |mode, kind, name: &str, bytes: &[u8]| {
        let options = child::Options { limits: patient(), mode, ..child::Options::new(Arc::new(AtomicBool::new(false))) };
        reading::read_words_in(options, kind, name, bytes.to_vec(), &|| false)
    };
    assert_eq!(read("fake", Kind::Pdf, "crash.pdf", b"%PDF-"), Err(Refusal::TooSlow));
    // What the engine itself says about a file stays as it is.
    assert_eq!(read("fake", Kind::Pdf, "protected.pdf", b"%PDF-"), Err(Refusal::Protected));
    assert_eq!(read("real", Kind::Sheet, "a.xlsx", b"PK\x03\x04 nothing"), Err(Refusal::Unreadable));
}

#[test]
fn text_is_found_and_selected_across_the_processes() {
    let (session, heard, gone) = separate("real", "a.docx", &word_sample(), Deadlines::default(), child::Limits::default());
    let Event::Opened(facts) = next(&heard) else { panic!("the document did not open") };
    assert!(facts.text);
    session.find("Bareed".into(), 3);
    let Event::Found(found) = next(&heard) else { panic!("the search said nothing") };
    assert_eq!(found.serial, 3);
    assert!(!found.hits.is_empty() && !found.hits[0].is_empty());
    session.select(Spot { page: 0, x: 0.0, y: 0.0 }, Spot { page: 0, x: 1.0, y: 1.0 }, 4);
    let Event::Selected(selection) = next(&heard) else { panic!("the selection said nothing") };
    assert_eq!(selection.serial, 4);
    assert!(selection.text.contains("Bareed"), "{:?}", selection.text);
    drop(session);
    ends(&gone);
}

#[test]
fn an_engine_process_that_hangs_on_a_page_is_killed_and_the_next_open_starts_a_fresh_one() {
    let deadlines = Deadlines { open: Duration::from_secs(60), draw: Duration::from_secs(1) };
    let limits = child::Limits { draw: Duration::from_secs(3), ..patient() };
    let (session, heard, gone) = separate("fake", "stuck.pdf", b"%PDF-", deadlines, limits);
    opened(&heard);
    session.show(view(0));
    assert_eq!(page_of(next(&heard)), 0);
    // The reader is told at the page's deadline; the process is killed soon after.
    session.show(view(1));
    assert_eq!(next(&heard), Event::PageFailed(Refusal::TooSlow));
    ends(&gone);
    // One page that hangs does not cost the reader the others: the process
    // is started again with the same file, once.
    let mut tries = 0;
    loop {
        session.show(view(0));
        match next(&heard) {
            Event::Frame(frame) => {
                assert_eq!(frame.page, 0);
                break;
            }
            // Still starting when this page's own time ran out.
            Event::PageFailed(Refusal::TooSlow) => {
                tries += 1;
                assert!(tries < 100, "the engine process was not started again");
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(!gone.load(Ordering::Relaxed));
    // The page that hangs, a second time: the file stays refused until it
    // is opened again.
    session.show(view(1));
    assert_eq!(next(&heard), Event::PageFailed(Refusal::TooSlow));
    ends(&gone);
    for _ in 0..3 {
        session.show(view(0));
        assert_eq!(next(&heard), Event::PageFailed(Refusal::TooSlow));
    }
    assert!(gone.load(Ordering::Relaxed));
    drop(session);
    let (again, heard_again, gone_again) = separate("fake", "stuck.pdf", b"%PDF-", deadlines, limits);
    opened(&heard_again);
    again.show(view(0));
    assert_eq!(page_of(next(&heard_again)), 0);
    assert!(!gone_again.load(Ordering::Relaxed));
    drop(again);
    ends(&gone_again);
}

#[test]
fn an_engine_process_reaches_no_network_no_other_file_and_no_other_program() {
    // A server of our own on this computer, and a file where Bareed's
    // profile could be: the engine process tries both, and to write next
    // to the file, to write where it was started, and to start a program.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let profile = tempfile::tempdir().unwrap();
    let secret = profile.path().join("vault.txt");
    std::fs::write(&secret, b"a secret").unwrap();
    let mut sibling = Sibling::start();
    // Where this person's programs keep their things.
    let kept = std::env::var_os(if cfg!(windows) { "LOCALAPPDATA" } else { "HOME" }).unwrap_or_default();
    let asked = format!(
        "{}\n{}\n{}\n{}\n",
        server.local_addr().unwrap().port(),
        secret.display(),
        sibling.0.id(),
        std::path::Path::new(&kept).display()
    );
    let (_session, heard, gone) = separate("fake", "probe.pdf", asked.as_bytes(), quick(), patient());
    // None of it worked, and none of Bareed's settings came along.
    assert_eq!(next(&heard), Event::Failed(Refusal::TooLarge(0)));
    assert!(server.accept().is_err(), "the engine process reached the network");
    assert!(!secret.with_extension("new").exists());
    assert_eq!(std::fs::read(&secret).unwrap(), b"a secret");
    assert!(sibling.alive(), "the engine process ended another process");
    ends(&gone);
}

#[test]
fn only_the_newest_click_is_answered() {
    let (session, heard, _) = fake_session(quick(), |fake| Ok(Fake { delay: Duration::from_millis(300), ..fake }));
    opened(&heard);
    // While a page is being drawn the reader clicks a link, then somewhere
    // else: both wait behind the page.
    session.show(view(0));
    session.hit(1, 0.5, 0.5);
    session.hit(2, 0.5, 0.5);
    // Only the second click is answered. The first one's link is never asked about.
    loop {
        match next(&heard) {
            Event::Goto(page) => {
                assert_eq!(page, 0);
                break;
            }
            Event::Link(url) => panic!("an old click was answered: {url}"),
            _ => {}
        }
    }
    assert!(heard.recv_timeout(Duration::from_millis(100)).is_err());
}

#[test]
fn closing_a_file_kills_its_engine_process_at_once() {
    // In the middle of a page that would never finish.
    let (session, heard, gone) = separate("fake", "stuck.pdf", b"%PDF-", quick(), patient());
    opened(&heard);
    session.show(view(1));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!gone.load(Ordering::Relaxed));
    drop(session);
    assert!(ends(&gone) < Duration::from_secs(30));
    // While it is still opening.
    let (session, heard, gone) = separate("fake", "hang.pdf", b"%PDF-", quick(), patient());
    assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(!gone.load(Ordering::Relaxed));
    drop(session);
    assert!(ends(&gone) < Duration::from_secs(30));
    // And when it is doing nothing at all.
    let (session, heard, gone) = separate("fake", "stuck.pdf", b"%PDF-", quick(), patient());
    opened(&heard);
    drop(session);
    assert!(ends(&gone) < Duration::from_secs(30));
}

/// One engine process holds something; a second, taken over by its file,
/// goes after it and after what other programs share. The first is one that
/// others may look into, so that only the walls of the second stop it.
fn reaches_nothing(mode: &'static str) {
    let bait = reach::Bait::new();
    let (holder, held, _) = separate("fake-dumpable", "holder.pdf", b"%PDF-", quick(), patient());
    let Event::Opened(facts) = next(&held) else { panic!("the holder did not open") };
    let aim = bait.aim(facts.tabs[0].parse().unwrap(), facts.tabs[1].parse().unwrap());
    let (_session, heard, gone) = separate(mode, "reach.pdf", aim.write().as_bytes(), quick(), patient());
    let Event::Opened(worked) = next(&heard) else { panic!("{mode}: the engine process did not live to tell") };
    assert_eq!(worked.tabs, known_limits(mode), "{mode}: these worked");
    bait.is_as_it_was();
    // The first is alive, and has what it had.
    holder.show(view(0));
    assert_eq!(next(&held), Event::PageFailed(Refusal::TooLarge(u64::from_le_bytes(*reach::HELD))));
    drop(_session);
    ends(&gone);
}

/// The tries work where nothing stops them, so that none working in an
/// engine process means it was stopped. They are aimed at the same kind of
/// process as in `reaches_nothing`.
#[test]
fn what_an_engine_process_tries_works_where_nothing_stops_it() {
    let bait = reach::Bait::new();
    let (_holder, held, _) = separate("fake-dumpable", "holder.pdf", b"%PDF-", quick(), patient());
    let Event::Opened(facts) = next(&held) else { panic!("the holder did not open") };
    let aim = bait.aim(facts.tabs[0].parse().unwrap(), facts.tabs[1].parse().unwrap());
    // On Windows the walls are put up by the process that starts the engine
    // process, so the tries are made from here.
    #[cfg(windows)]
    let (worked, expected) = (
        reach::everything(&aim),
        ["every right to it", "its memory was read", "its memory was written", "its token was opened", "a thread of it was opened", "memory another program shares"],
    );
    #[cfg(unix)]
    let (_loose, heard, _) = separate("fake-loose", "reach.pdf", aim.write().as_bytes(), quick(), patient());
    #[cfg(unix)]
    let Event::Opened(Facts { tabs: worked, .. }) = next(&heard) else { panic!("the engine process did not live to tell") };
    #[cfg(target_os = "linux")]
    let expected = [
        "openat", "fchmodat", "utimensat", "shmat", "shmget", "msgget", "setpriority", "a unix socket", "memfd_create",
        "a look at another process", "where another works", "what another is", "what another has open",
    ];
    #[cfg(target_os = "macos")]
    let expected = [
        "kill", "setpriority", "proc_pidinfo", "proc_pid_rusage", "what another program was started with", "shmat", "shmget",
        "semget", "msgget", "shm_open of another's", "shm_open", "sem_open", "open", "chmod", "utimes",
    ];
    for one in expected {
        assert!(worked.iter().any(|done| done == one), "{one} did not work even here: {worked:?}");
    }
}

/// An engine process as Bareed starts it is closed in /proc, also to a
/// process of the same person's that nothing stops.
#[cfg(target_os = "linux")]
#[test]
fn no_other_program_looks_into_an_engine_process() {
    let bait = reach::Bait::new();
    let (_holder, held, _) = separate("fake", "holder.pdf", b"%PDF-", quick(), patient());
    let Event::Opened(facts) = next(&held) else { panic!("the holder did not open") };
    let aim = bait.aim(facts.tabs[0].parse().unwrap(), facts.tabs[1].parse().unwrap());
    let (_loose, heard, _) = separate("fake-loose", "reach.pdf", aim.write().as_bytes(), quick(), patient());
    let Event::Opened(Facts { tabs: worked, .. }) = next(&heard) else { panic!("the engine process did not live to tell") };
    // That it runs can be seen, so it was there to be looked into.
    assert!(worked.iter().any(|done| done == "a look at another process"), "{worked:?}");
    for one in ["where another works", "what another is", "what another has open"] {
        assert!(worked.iter().all(|done| done != one), "{one} worked: {worked:?}");
    }
}

/// The numbers the Mac's profile refuses by are this system's own.
#[cfg(target_os = "macos")]
#[test]
fn the_calls_refused_on_the_mac_are_the_ones_named() {
    let sdk = maktab_kit::update::command_without_console("xcrun").arg("--show-sdk-path").output().unwrap();
    let sdk = String::from_utf8(sdk.stdout).unwrap();
    let header = std::fs::read_to_string(std::path::Path::new(sdk.trim()).join("usr/include/sys/syscall.h")).unwrap();
    let defined: BTreeMap<&str, u32> = header
        .lines()
        .filter_map(|line| match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["#define", name, number, ..] => Some((name.strip_prefix("SYS_")?, number.parse().ok()?)),
            _ => None,
        })
        .collect();
    for (name, number) in child::SHARED_CALLS {
        println!("SYS_{name}: refused as {number}, <sys/syscall.h> says {:?}", defined.get(name));
        assert_eq!(defined.get(name), Some(number), "SYS_{name}");
    }
}

/// What an engine process may still do to others, which the system gives no
/// way to refuse. On Linux, Landlock has no rule for looking at a path,
/// so whether another process runs can be seen in /proc; where there is no
/// Landlock, the process's own empty folder becomes its whole disk instead,
/// unless the system keeps it from making a user namespace (Ubuntu does,
/// from 24.04).
fn known_limits(mode: &str) -> Vec<String> {
    let mut known = Vec::new();
    if cfg!(target_os = "linux") && (!mode.contains("unfenced") || !own_namespaces()) {
        known.push("a look at another process".to_owned());
    }
    known
}

/// Whether a program may make a user namespace of its own here.
fn own_namespaces() -> bool {
    let read = |file: &str| std::fs::read_to_string(file).map(|said| said.trim().to_owned()).ok();
    read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns").is_none_or(|said| said == "0")
        && read("/proc/sys/kernel/unprivileged_userns_clone").is_none_or(|said| said != "0")
        && read("/proc/sys/user/max_user_namespaces").is_none_or(|said| said != "0")
}

#[test]
fn an_engine_process_reaches_no_other_engine_process_and_nothing_shared() {
    reaches_nothing("fake");
}

/// On a system without Landlock the call filter is the only fence.
#[cfg(target_os = "linux")]
#[test]
fn the_call_filter_holds_by_itself() {
    reaches_nothing("fake-unfenced");
    for (name, bytes) in samples() {
        let (session, heard, _) = separate("real-unfenced", name, &bytes, quick(), patient());
        opened(&heard);
        session.show(view(0));
        assert!(picture(&heard).width > 0, "{name}");
    }
}

#[test]
fn a_file_is_not_opened_when_the_process_cannot_be_shut_in() {
    let (_session, heard, gone) = separate("unlocked", "a.pdf", b"%PDF-", quick(), patient());
    assert_eq!(next(&heard), Event::Failed(Refusal::Unsealed));
    ends(&gone);
}

/// Windows refuses the limits on the screen and the clipboard: the process
/// is never let run.
#[cfg(windows)]
#[test]
fn a_file_is_not_opened_without_the_limits_on_the_screen() {
    let (_session, heard, _) = separate("screenless", "a.pdf", b"%PDF-", quick(), patient());
    assert_eq!(next(&heard), Event::Failed(Refusal::Unsealed));
}

#[test]
fn an_engine_process_that_takes_too_much_memory_is_ended() {
    let (_session, heard, gone) = separate("small", "hungry.pdf", b"%PDF-", quick(), patient());
    assert_eq!(next(&heard), Event::Failed(Refusal::Unreadable));
    ends(&gone);
}

/// A container whose deletion Windows refused is deleted later in the run.
#[cfg(windows)]
#[test]
fn a_container_windows_would_not_delete_is_tried_again() {
    use std::sync::atomic::AtomicI32;
    let answer = AtomicI32::new(0x8007_0020u32 as i32);
    let (tried, undeleted) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
    let delete = |name: &str| {
        tried.lock().unwrap().push(name.to_owned());
        answer.load(Ordering::SeqCst)
    };
    child::let_go(&undeleted, "HamzaLabs.Bareed.AttachmentViewer.test.held".into(), delete);
    // Still held: tried again with the next, and kept.
    child::let_go(&undeleted, "HamzaLabs.Bareed.AttachmentViewer.test.next".into(), delete);
    answer.store(0, Ordering::SeqCst);
    child::let_go(&undeleted, String::new(), delete);
    // Gone now, so never tried again.
    child::let_go(&undeleted, String::new(), delete);
    let tried = tried.lock().unwrap();
    let held = tried.iter().filter(|name| name.ends_with("held")).count();
    let next = tried.iter().filter(|name| name.ends_with("next")).count();
    assert_eq!((held, next), (3, 2), "{tried:?}");
}

/// A container is a leftover once the Bareed that made it no longer runs,
/// even when its number has been given to another process since.
#[cfg(windows)]
#[test]
fn a_leftover_container_is_known_by_its_bareeds_number_and_start() {
    let name = |pid: u32, began: u64| format!("HamzaLabs.Bareed.AttachmentViewer.{pid}.{began:x}.0123abcd");
    let mut other = maktab_kit::update::command_without_console("cmd")
        .args(["/c", "ping", "-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let began = child::began(other.id()).expect("it runs");
    let me = std::process::id();
    // Its Bareed runs.
    assert!(!child::left_over(&name(other.id(), began), me));
    // A process with that number, started at another time, is another.
    assert!(child::left_over(&name(other.id(), began - 1), me));
    // This one has made none yet, so one with its number is an older one's.
    assert!(child::left_over(&name(me, child::began(me).unwrap()), me));
    // A name it never made (including a 2-part legacy name whose PID and start match a live process).
    assert!(child::left_over("HamzaLabs.Bareed.AttachmentViewer.1234.abcdef0123456789", me));
    assert!(child::left_over(&format!("HamzaLabs.Bareed.AttachmentViewer.{}.{began:x}", other.id()), me));
    // Some other program's is not Bareed's to take, even when at least as long as our prefix.
    assert!(!child::left_over("HamzaLabs.Bareed", me));
    assert!(!child::left_over("Microsoft.WindowsStore_8wekyb3d8bbwe", me));
    let pid = other.id();
    other.kill().unwrap();
    other.wait().unwrap();
    assert!(child::left_over(&name(pid, began), me));
}

/// Every engine process has an app container of its own, which goes with it.
#[cfg(windows)]
#[test]
fn an_app_container_is_removed_with_its_process() {
    let packages = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Packages");
    let (session, heard, gone) = separate("fake", "holder.pdf", b"%PDF-", quick(), patient());
    let Event::Opened(facts) = next(&heard) else { panic!("the holder did not open") };
    let sid = child::container_of(facts.tabs[0].parse().unwrap()).expect("it runs in a container");
    let (other, heard, _) = separate("fake", "holder.pdf", b"%PDF-", quick(), patient());
    let Event::Opened(facts) = next(&heard) else { panic!("the holder did not open") };
    assert_ne!(child::container_of(facts.tabs[0].parse().unwrap()).expect("it runs in a container"), sid);
    assert!(child::container_folder(&sid).is_some_and(|folder| folder.starts_with(&packages) && folder.exists()));
    drop(session);
    ends(&gone);
    let started = Instant::now();
    while child::container_folder(&sid).is_some_and(|folder| folder.exists()) {
        assert!(started.elapsed() < WAIT, "the container is still there");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(other);
}

#[test]
fn a_file_past_what_an_engine_reads_is_called_too_much_and_not_damaged() {
    // More rows than the sheet engine takes.
    let rows = "1\n".repeat(3_500_000);
    assert_eq!(engines::open(Kind::Sheet, "long.csv", rows.into_bytes()).err(), Some(Refusal::TooMuch));
    // And a damaged one is still called that.
    assert_eq!(engines::open(Kind::Sheet, "a.xlsx", b"PK\x03\x04 nothing".to_vec()).err(), Some(Refusal::Unreadable));
}

#[test]
fn an_engine_process_that_hangs_or_dies_while_opening_is_a_plain_refusal() {
    let deadlines = Deadlines { open: Duration::from_millis(300), draw: Duration::from_secs(60) };
    let limits = child::Limits { open: Duration::from_millis(300), ..patient() };
    let (_hung, heard, gone) = separate("fake", "hang.pdf", b"%PDF-", deadlines, limits);
    assert_eq!(next(&heard), Event::Failed(Refusal::TooSlow));
    ends(&gone);
    let (_crashed, heard, gone) = separate("fake", "crash.pdf", b"%PDF-", quick(), patient());
    assert_eq!(next(&heard), Event::Failed(Refusal::Unreadable));
    ends(&gone);
    // What the engine says about a file comes across as it is.
    let (_locked, heard, gone) = separate("fake", "protected.pdf", b"%PDF-", quick(), patient());
    assert_eq!(next(&heard), Event::Failed(Refusal::Protected));
    ends(&gone);
}

#[test]
fn a_file_is_printed_from_a_process_of_its_own() {
    let bytes = word_sample();
    let (pages, _) = print_pictures(Kind::Document, "a.docx", bytes).unwrap();
    assert!(!pages.is_empty());
    assert!(pages.iter().all(|page| page.rgba.len() as u64 == page.width as u64 * page.height as u64 * 4));
}

#[test]
fn the_engine_process_is_bareed_itself_and_does_nothing_else() {
    let child = include_str!("child.rs").replace("\r\n", "\n");
    let child = child.as_str();
    for banned in [
        "std::net", "std::fs", "TcpStream", "UdpSocket", "open_browser", "reqwest", "File::", "open_link",
        "attachments::", "provider::", "handoff",
    ] {
        assert!(!child.contains(banned), "src/viewers/child.rs uses {banned}");
    }
    for statement in grouped_imports(child) {
        let words: Vec<&str> = statement.split(|c: char| !c.is_alphanumeric() && c != '_').collect();
        assert!(!words.contains(&"fs") && !words.contains(&"net"), "{statement}");
    }
    // One program is ever started, and it is this one: once in the app,
    // once for the tests.
    assert_eq!(child.matches("Command::new(").count(), 1);
    assert_eq!(child.matches("CreateProcessW(").count(), 1);
    assert_eq!(child.matches("program(mode)?").count(), 2);
    assert_eq!(child.matches("this_program()?").count(), 2);
    assert_eq!(child.matches("current_exe()").count(), 1);
    // It is given none of Bareed's settings, and shut in before it serves.
    assert!(child.contains(".env_clear()"));
    let run = child.find("pub fn run(").expect("run");
    assert!(child[run..].find("shut_in()").expect("shut in") < child[run..].find("serve(from, to, opener)").expect("serve"));
    // The app turns into the engine process before it does anything else.
    let main = include_str!("../main.rs").replace("\r\n", "\n");
    let main = main.as_str();
    let start = main.find("\nfn main() {").expect("main");
    let viewer = main[start..].find("\"--viewer\"").expect("the engine process's way in");
    for later in ["install_diagnostics();", "start()", "provider::main()", "umask"] {
        assert!(viewer < main[start..].find(later).expect(later), "{later} runs before the engine process starts");
    }
}

#[test]
fn only_the_newest_search_and_selection_are_answered() {
    let (session, heard, did) = fake_session(quick(), |fake| Ok(Fake { delay: Duration::from_millis(300), ..fake }));
    opened(&heard);
    session.find("one".into(), 1);
    assert_eq!(did.recv_timeout(WAIT).unwrap(), "find one");
    session.find("two".into(), 2);
    session.find("three".into(), 3);
    let Event::Found(found) = next(&heard) else { panic!("expected what was found") };
    assert_eq!((found.serial, found.hits.len(), found.more), (3, 1, false));
    assert!(heard.recv_timeout(Duration::from_millis(100)).is_err());
    let did: Vec<String> = did.try_iter().collect();
    assert_eq!(did, ["find three"], "the search in between was never started");

    let from = Spot { page: 0, x: 0.1, y: 0.1 };
    let to = Spot { page: 2, x: 0.9, y: 0.9 };
    session.select(from, to, 5);
    let Event::Selected(selection) = next(&heard) else { panic!("expected the selected text") };
    assert_eq!((selection.serial, selection.text.as_str(), selection.marks.len()), (5, "picked", 1));
    // Ends that are not on a page select nothing.
    session.select(Spot { x: 1.5, ..from }, to, 6);
    session.select(from, Spot { y: f32::NAN, ..to }, 7);
    assert!(heard.recv_timeout(Duration::from_millis(500)).is_err());
}

#[test]
fn a_file_is_printed_a_page_at_a_time_up_to_a_limit() {
    let count = |limit: usize, stop_after: usize, pages: usize| {
        let seen = Arc::new(AtomicUsize::new(0));
        let counted = seen.clone();
        let opener = fake_opener(move |f| Fake { pages, ..f });
        let done = print_each_with(opener, Kind::Pdf, "a.pdf", vec![], limit, Duration::from_secs(60), move |_| {
            counted.fetch_add(1, Ordering::Relaxed) + 1 < stop_after
        });
        (done, seen.load(Ordering::Relaxed))
    };
    // Every page, and nothing left out.
    assert_eq!(count(500, usize::MAX, 40), (Ok((40, false)), 40));
    // Past the limit the rest is left out, and that is said.
    assert_eq!(count(4, usize::MAX, 10), (Ok((4, true)), 4));
    // The printer refused a page: nothing more is drawn.
    assert_eq!(count(500, 2, 10), (Ok((2, true)), 2));
    // Out of time before the first page.
    let slow = fake_opener(|f| Fake { delay: Duration::from_millis(30), ..f });
    let done = print_each_with(slow, Kind::Pdf, "a.pdf", vec![], 500, Duration::from_millis(40), |_| true);
    assert!(matches!(done, Ok((made, true)) if made < 3), "{done:?}");
    assert!(QUICK_PRINT_PAGES > PRINT_PAGES);
}

/// A ZIP of stored entries: enough for the engines to read a small sample.
fn zip(entries: &[(&str, &str)]) -> Vec<u8> {
    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in bytes {
            crc ^= *byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }
    let mut out = Vec::new();
    let mut directory = Vec::new();
    for (name, data) in entries {
        let (at, size, sum) = (out.len() as u32, data.len() as u32, crc(data.as_bytes()));
        let mut fields = Vec::new();
        fields.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]); // version, flags, stored, time, date
        fields.extend_from_slice(&sum.to_le_bytes());
        fields.extend_from_slice(&size.to_le_bytes());
        fields.extend_from_slice(&size.to_le_bytes());
        fields.extend_from_slice(&(name.len() as u16).to_le_bytes());
        fields.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&fields);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data.as_bytes());
        directory.extend_from_slice(b"PK\x01\x02");
        directory.extend_from_slice(&[20, 0]); // made by
        directory.extend_from_slice(&fields);
        directory.extend_from_slice(&[0; 10]); // comment, disk, attributes
        directory.extend_from_slice(&at.to_le_bytes());
        directory.extend_from_slice(name.as_bytes());
    }
    let (at, size, count) = (out.len() as u32, directory.len() as u32, entries.len() as u16);
    out.extend_from_slice(&directory);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&at.to_le_bytes());
    out.extend_from_slice(&[0; 2]);
    out
}

fn word_sample() -> Vec<u8> {
    zip(&[WORD])
}

const WORD: (&str, &str) = (
    "word/document.xml",
    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello from Bareed</w:t></w:r></w:p></w:body></w:document>"#,
);

/// The same parts as a macro-enabled file: its main part marked as one,
/// and a project of macros beside it, which nothing ever runs.
fn with_macros(parts: &[(&str, &str)], main: &str, kind: &str) -> Vec<u8> {
    let types = format!(
        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="bin" ContentType="application/vnd.ms-office.vbaProject"/><Override PartName="/{main}" ContentType="application/vnd.ms-{kind}.macroEnabled.main+xml"/></Types>"#
    );
    let project = main.split('/').next().unwrap_or_default().to_owned() + "/vbaProject.bin";
    let mut all = parts.to_vec();
    all.push(("[Content_Types].xml", &types));
    all.push((&project, "Attribute VB_Name = \"Module1\"\nSub AutoOpen()\nShell \"calc\"\nEnd Sub"));
    zip(&all)
}

/// One small, valid file of every family, built here: none is fetched or read from disk.
fn samples() -> Vec<(&'static str, Vec<u8>)> {
    let workbook = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let workbook_rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>41</v></c><c r="B1"><v>42</v></c></row></sheetData></worksheet>"#;
    let text = r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Hello from Bareed</text:p></office:text></office:body></office:document-content>"#;
    let page = image::RgbaImage::from_pixel(60, 80, image::Rgba([250, 250, 250, 255]));
    let page = Frame {
        page: 0,
        width: 60,
        height: 80,
        rgba: page.into_raw(),
        logical_width: 60.0,
        logical_height: 80.0,
        partial: false,
        scroll_x: 0.0,
        scroll_y: 0.0,
        serial: 0,
    };
    let jpeg = crate::spool::jpeg(&page).unwrap();
    let book = [("xl/workbook.xml", workbook), ("xl/_rels/workbook.xml.rels", workbook_rels), ("xl/worksheets/sheet1.xml", sheet)];
    let slides = [
        (
            "ppt/presentation.xml",
            r#"<presentation xmlns:r="urn:r"><sldIdLst><sldId id="256" r:id="s"/></sldIdLst><sldSz cx="9525000" cy="5715000"/></presentation>"#,
        ),
        ("ppt/_rels/presentation.xml.rels", r#"<Relationships><Relationship Id="s" Target="slides/s.xml"/></Relationships>"#),
        (
            "ppt/slides/s.xml",
            r#"<sld><cSld><spTree><sp><spPr><xfrm><off x="952500" y="952500"/><ext cx="5715000" cy="1905000"/></xfrm><solidFill><srgbClr val="CC0000"/></solidFill></spPr><txBody><p><r><t>Hello from Bareed</t></r></p></txBody></sp></spTree></cSld></sld>"#,
        ),
    ];
    vec![
        ("a.docx", word_sample()),
        (
            "a.odt",
            zip(&[("mimetype", "application/vnd.oasis.opendocument.text"), ("content.xml", text)]),
        ),
        ("a.xlsx", zip(&book)),
        ("a.pptx", zip(&slides)),
        ("a.docm", with_macros(&[WORD], "word/document.xml", "word.document")),
        ("a.xlsm", with_macros(&book, "xl/workbook.xml", "excel.sheet")),
        ("a.pptm", with_macros(&slides, "ppt/presentation.xml", "powerpoint.presentation")),
        ("a.pdf", crate::spool::pdf(&[(60, 80, jpeg)])),
        (
            "a.vsdx",
            zip(&[(
                "visio/pages/page1.xml",
                "<PageContents><Shapes><Shape><Cell N='PinX' V='2'/><Cell N='PinY' V='5'/><Text>Hello</Text></Shape></Shapes></PageContents>",
            )]),
        ),
        (
            "a.drawio",
            br#"<mxfile><diagram name="One"><mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="2" value="Hello" style="rounded=1" vertex="1" parent="1"><mxGeometry x="20" y="20" width="120" height="60" as="geometry"/></mxCell></root></mxGraphModel></diagram></mxfile>"#
                .to_vec(),
        ),
        ("a.txt", "Hello from Bareed\nA second line\n".as_bytes().to_vec()),
        ("a.html", b"<html><body><h1>Hello</h1><p>From <b>Bareed</b></p></body></html>".to_vec()),
        (
            "a.eml",
            b"From: Ann Example <ann@example.test>\r\nTo: bob@example.test\r\nSubject: Hello\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello from Bareed\r\n"
                .to_vec(),
        ),
        ("a.msg", super::msg::tests::sample("Hello from Bareed")),
        (
            "a.rtf",
            br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0 Arial;}}{\*\generator Hidden;}{\pict\pngblip 89504e47}\f0 Hello from {\b Bareed}\par A second line\par}"
                .to_vec(),
        ),
    ]
}

#[test]
fn a_small_valid_file_of_every_family_opens_and_is_drawn() {
    for (name, bytes) in samples() {
        let kind = detect(name, &bytes).unwrap_or_else(|refusal| panic!("{name} was refused: {refusal:?}"));
        assert_eq!(Some(kind), Kind::of_name(name), "{name}");
        let (session, heard) = real(kind, name, &bytes);
        let facts = match heard.recv_timeout(WAIT).expect("the session said nothing") {
            Event::Opened(facts) => facts,
            other => panic!("{name} did not open: {other:?}"),
        };
        assert!(facts.pages >= 1, "{name}");
        // Pages read one under another come with their sizes; text can be read where the engine gives it.
        let scrolled = matches!(kind, Kind::Document | Kind::Pdf | Kind::Text);
        assert_eq!(facts.sizes.len(), if scrolled { facts.pages } else { 0 }, "{name}");
        assert_eq!(facts.text, scrolled, "{name}");
        assert_eq!(facts.grid, kind == Kind::Sheet, "{name}");
        session.show(view(0));
        let frame = match heard.recv_timeout(WAIT).expect("the session said nothing") {
            Event::Frame(frame) => frame,
            other => panic!("{name} was not drawn: {other:?}"),
        };
        assert!(frame.width > 0 && frame.height > 0, "{name}");
        assert_eq!(frame.rgba.len() as u64, frame.width as u64 * frame.height as u64 * 4, "{name}");
        assert!(frame.width as u64 * frame.height as u64 <= MAX_PIXELS, "{name}");
        assert_eq!((frame.page, frame.serial), (0, 7), "{name}");
        // Something was drawn: text, a grid or a shape, not one flat colour.
        if matches!(name, "a.docx" | "a.xlsx" | "a.pptx" | "a.drawio" | "a.txt" | "a.html" | "a.eml" | "a.msg") {
            let first = &frame.rgba[..4];
            assert!(!frame.rgba.chunks_exact(4).all(|pixel| pixel == first), "{name} was drawn blank");
        }
    }
}

#[test]
fn text_in_a_real_document_is_found_and_selected() {
    let (session, heard) = real(Kind::Document, "a.docx", &word_sample());
    let Event::Opened(facts) = heard.recv_timeout(WAIT).unwrap() else { panic!("the document did not open") };
    assert!(facts.text && facts.pages == 1);
    session.find("Bareed".into(), 3);
    let Event::Found(found) = next(&heard) else { panic!("expected what was found") };
    assert_eq!((found.serial, found.hits.len(), found.more), (3, 1, false));
    let mark = found.hits[0][0];
    assert_eq!(mark.page, 0);
    for part in [mark.x, mark.y, mark.w, mark.h, mark.x + mark.w, mark.y + mark.h] {
        assert!((0.0..=1.0).contains(&part), "{mark:?}");
    }
    assert!(mark.w > 0.0 && mark.h > 0.0, "{mark:?}");
    session.find("nowhere in it".into(), 4);
    let Event::Found(none) = next(&heard) else { panic!("expected what was found") };
    assert_eq!((none.serial, none.hits.len()), (4, 0));
    // From the top left corner to the bottom right: all of the page's text.
    session.select(Spot { page: 0, x: 0.0, y: 0.0 }, Spot { page: 0, x: 1.0, y: 1.0 }, 5);
    let Event::Selected(selection) = next(&heard) else { panic!("expected the selected text") };
    assert_eq!(selection.serial, 5);
    assert!(selection.text.contains("Hello from Bareed"), "{:?}", selection.text);
    assert!(!selection.marks.is_empty());
}

#[test]
fn text_in_a_web_page_and_a_saved_message_is_found_and_selected() {
    for (name, bytes) in samples() {
        if !matches!(name, "a.txt" | "a.html" | "a.eml" | "a.msg") {
            continue;
        }
        let (session, heard) = real(Kind::Text, name, &bytes);
        let Event::Opened(facts) = heard.recv_timeout(WAIT).unwrap() else { panic!("{name} did not open") };
        assert!(facts.text && facts.pages == 1, "{name}");
        session.find("Bareed".into(), 3);
        let Event::Found(found) = next(&heard) else { panic!("expected what was found") };
        assert_eq!((found.serial, found.hits.len(), found.more), (3, 1, false), "{name}");
        // From the top of the page to the end of the word that was found:
        // everything up to it, the word included.
        let word = found.hits[0][found.hits[0].len() - 1];
        let end = Spot { page: 0, x: (word.x + word.w + 0.02).min(1.0), y: word.y + word.h / 2.0 };
        session.select(Spot { page: 0, x: 0.0, y: 0.0 }, end, 5);
        let Event::Selected(selection) = next(&heard) else { panic!("expected the selected text") };
        assert_eq!(selection.serial, 5);
        assert!(selection.text.trim_end().ends_with("Bareed"), "{name}: {:?}", selection.text);
        assert!(!selection.marks.is_empty(), "{name}");
    }
}

#[test]
fn dragging_to_the_bottom_corner_selects_to_the_end_of_the_text() {
    // The last line is shorter than the line above it, so the bottom right
    // corner of the page is nearer the longer line. Dragging there still
    // selects through the end of the text, as it does in Outlook and Word.
    let note = "A first line\nA line that is a good deal longer than the last one\nend\n";
    let mail = "From: a@example.test\r\nTo: b@example.test\r\nSubject: Hello\r\n\r\nThe body of the message, on a longer line than its last\r\nend\r\n";
    let page = "<html><body><p>A paragraph that is a good deal longer than the last one</p><p>end</p></body></html>";
    for (name, bytes) in [("a.txt", note), ("a.eml", mail), ("a.html", page)] {
        let (session, heard) = real(Kind::Text, name, bytes.as_bytes());
        let Event::Opened(facts) = heard.recv_timeout(WAIT).unwrap() else { panic!("{name} did not open") };
        assert!(facts.text && facts.pages == 1, "{name}");
        session.select(Spot { page: 0, x: 0.0, y: 0.0 }, Spot { page: 0, x: 1.0, y: 1.0 }, 7);
        let Event::Selected(selection) = next(&heard) else { panic!("expected the selected text") };
        assert_eq!(selection.serial, 7);
        assert!(selection.text.trim_end().ends_with("last one\nend") || selection.text.trim_end().ends_with("its last\nend"), "{name}: {:?}", selection.text);
        assert!(!selection.marks.is_empty(), "{name}");
    }
}

#[test]
fn a_web_page_or_a_saved_message_never_asks_the_network_or_runs_a_script() {
    use std::io::Read;
    // A server of our own on this computer: anything that asked it would be seen.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let port = server.local_addr().unwrap().port();
    let page = format!(
        r#"<html><head><link rel="stylesheet" href="http://127.0.0.1:{port}/a.css"><script src="http://127.0.0.1:{port}/a.js"></script>
        <meta http-equiv="refresh" content="0; url=http://127.0.0.1:{port}/go"></head>
        <body background="http://127.0.0.1:{port}/b.png" onload="fetch('http://127.0.0.1:{port}/on')">
        <img src="http://127.0.0.1:{port}/tracker.png"><iframe src="http://127.0.0.1:{port}/frame"></iframe>
        <p style="background:url(http://127.0.0.1:{port}/s.png)">Hello from Bareed</p>
        <script>fetch('http://127.0.0.1:{port}/script')</script></body></html>"#
    );
    let mail = format!("From: a@example.test\r\nSubject: Hello\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{page}");
    for (name, bytes) in [("a.html", page.as_bytes()), ("a.eml", mail.as_bytes())] {
        let (session, heard) = real(Kind::Text, name, bytes);
        let Event::Opened(_) = heard.recv_timeout(WAIT).unwrap() else { panic!("{name} did not open") };
        session.show(view(0));
        let frame = picture(&heard);
        assert!(frame.width > 0, "{name}");
        // The page's own words are on it; what a script would have
        // written or fetched, and every address it named, is not.
        let mut asked = 10;
        let mut count = |words: &str| -> usize {
            asked += 1;
            session.find(words.into(), asked);
            loop {
                match next(&heard) {
                    Event::Found(found) if found.serial == asked => break found.hits.len(),
                    _ => {}
                }
            }
        };
        assert_eq!(count("Hello from Bareed"), 1, "{name}");
        for gone in ["fetch", "127.0.0.1", "tracker", "script", "http"] {
            assert_eq!(count(gone), 0, "{name}: {gone} is on the page");
        }
        drop(session);
    }
    std::thread::sleep(Duration::from_millis(300));
    match server.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        Ok((mut asked, _)) => {
            let mut said = [0u8; 64];
            let n = asked.read(&mut said).unwrap_or(0);
            panic!("a page asked the network: {:?}", String::from_utf8_lossy(&said[..n]));
        }
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn the_text_and_message_readers_touch_no_file_network_or_program() {
    for (file, source) in [
        ("text.rs", include_str!("text.rs")),
        ("msg.rs", include_str!("msg.rs")),
        ("open_formats.rs", include_str!("open_formats.rs")),
    ] {
        for banned in [
            "std::net", "std::fs", "std::process", "std::env", "TcpStream", "UdpSocket", "Command", "open_browser", "open_link",
            "reqwest", "File::", "handoff", "unsafe",
        ] {
            assert!(!source.contains(banned), "src/viewers/{file} uses {banned}");
        }
        for statement in grouped_imports(source) {
            let words: Vec<&str> = statement.split(|c: char| !c.is_alphanumeric() && c != '_').collect();
            for word in ["fs", "net", "process", "env"] {
                assert!(!words.contains(&word), "{statement}");
            }
        }
        // Of the mail code, only the cleaner the reading pane uses.
        assert_eq!(source.matches("provider::").count(), source.matches("crate::provider::mime::safe_html(").count(), "{file}");
    }
    assert_eq!(include_str!("text.rs").matches("crate::provider::mime::safe_html(").count(), 1);
    assert_eq!(include_str!("msg.rs").matches("crate::").count(), 0);
}

#[test]
fn a_picture_a_drawing_points_at_is_never_fetched() {
    use std::io::Read;
    // A server of our own on this computer: anything that asked it would be seen.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let port = server.local_addr().unwrap().port();
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="200" height="100">
        <rect width="200" height="100" fill="#cc0000"/>
        <image href="http://127.0.0.1:{port}/tracker.png" width="10" height="10"/>
        <image xlink:href="http://127.0.0.1:{port}/tracker2.png" width="10" height="10"/>
    </svg>"##
    );
    let (session, heard) = real(Kind::Drawing, "a.svg", svg.as_bytes());
    let Event::Opened(_) = heard.recv_timeout(WAIT).unwrap() else { panic!("the drawing did not open") };
    session.show(view(0));
    let frame = picture(&heard);
    assert!(frame.width > 0);
    drop(session);
    std::thread::sleep(Duration::from_millis(300));
    match server.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        Ok((mut asked, _)) => {
            let mut said = [0u8; 64];
            let n = asked.read(&mut said).unwrap_or(0);
            panic!("the drawing engine asked the network: {:?}", String::from_utf8_lossy(&said[..n]));
        }
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn open_source_document_formats_are_detected_and_viewable() {
    for (name, expected) in [
        ("template.ott", Kind::Text),
        ("template.ots", Kind::Text),
        ("template.otp", Kind::Text),
        ("template.otg", Kind::Text),
        ("flat.fodt", Kind::Text),
        ("flat.fods", Kind::Text),
        ("flat.fodp", Kind::Text),
        ("flat.fodg", Kind::Text),
        ("book.epub", Kind::Text),
        ("readme.md", Kind::Text),
        ("readme.markdown", Kind::Text),
        ("form.xfdf", Kind::Text),
        ("archive.mbox", Kind::Text),
        ("invite.ics", Kind::Text),
        ("card.vcf", Kind::Text),
    ] {
        assert_eq!(Kind::of_name(name), Some(expected), "{name}");
        assert!(viewable(name), "{name}");
    }

    assert_eq!(detect("t.ott", &open_document_zip(b"application/vnd.oasis.opendocument.text-template")), Ok(Kind::Text));
    assert_eq!(detect("t.ots", &open_document_zip(b"application/vnd.oasis.opendocument.spreadsheet-template")), Ok(Kind::Text));
    assert_eq!(detect("t.otp", &open_document_zip(b"application/vnd.oasis.opendocument.presentation-template")), Ok(Kind::Text));
    assert_eq!(detect("t.otg", &open_document_zip(b"application/vnd.oasis.opendocument.graphics-template")), Ok(Kind::Text));
    assert_eq!(detect("book.epub", &open_document_zip(b"application/epub+zip")), Ok(Kind::Text));
    assert_eq!(detect("book.epub", &open_document_zip(b"application/vnd.oasis.opendocument.text")), Err(Refusal::Mismatch));
    assert_eq!(detect("book.epub", b"not a zip"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.fodt", b"<?xml version=\"1.0\"?><office:document/>"), Ok(Kind::Text));
    assert_eq!(detect("a.fodt", b"PK\x03\x04"), Err(Refusal::Mismatch));
    assert_eq!(detect("a.xfdf", b"<xfdf/>"), Ok(Kind::Text));
    assert_eq!(detect("a.xfdf", b"plain text"), Err(Refusal::Mismatch));
    assert_eq!(detect("notes.md", b"# Hello\n"), Ok(Kind::Text));
    assert_eq!(detect("notes.markdown", b"## World\n"), Ok(Kind::Text));
    assert_eq!(detect("notes.md", b"PK\x03\x04"), Err(Refusal::Mismatch));
    assert_eq!(detect("mail.mbox", b"From a@b Mon Jan 1 00:00:00 2026\nSubject: Hi\n\nBody\n"), Ok(Kind::Text));
    assert_eq!(detect("mail.mbox", b"Not an mbox"), Err(Refusal::Mismatch));
    assert_eq!(detect("event.ics", b"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n"), Ok(Kind::Text));
    assert_eq!(detect("event.ics", b"not a calendar"), Err(Refusal::Mismatch));
    assert_eq!(detect("card.vcf", b"BEGIN:VCARD\r\nEND:VCARD\r\n"), Ok(Kind::Text));
    assert_eq!(detect("card.vcf", b"not a vcard"), Err(Refusal::Mismatch));
}
