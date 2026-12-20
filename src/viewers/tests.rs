//! What the viewers promise: the right kind for a file, limits that hold,
//! a plain refusal for everything that fails, and no way to the network.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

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
    ] {
        assert_eq!(Kind::of_name(name), Some(kind), "{name}");
        assert!(viewable(name), "{name}");
    }
    // Macro-enabled and legacy Office files, programs and everything else stay save-only.
    for name in ["old.doc", "old.xls", "old.ppt", "macro.docm", "macro.xlsm", "run.exe", "page.html", "notes.txt", "pdf", ""] {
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
    ] {
        assert!(!refusal.message().trim().is_empty(), "{refusal:?}");
    }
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
    for url in ["https://example.test/a?b=c#d", "http://example.test", "HTTPS://EXAMPLE.TEST", "mailto:someone@example.test"] {
        assert_eq!(safe_link(url).as_deref(), Some(url));
    }
    assert_eq!(safe_link("  https://example.test/a \n").as_deref(), Some("https://example.test/a"));
    let long = format!("https://example.test/{}", "a".repeat(3000));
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
    ] {
        assert_eq!(safe_link(url), None, "{url}");
    }
}

/// A stand-in engine. Every draw takes `delay`, in small steps that stop
/// when told to if `obedient`.
struct Fake {
    pages: usize,
    grid: bool,
    delay: Duration,
    obedient: bool,
    panic_on: Option<usize>,
    /// The end of the sheet, for a grid.
    last_row: f64,
    log: mpsc::Sender<String>,
}

impl Fake {
    fn new(log: mpsc::Sender<String>) -> Fake {
        Fake { pages: 3, grid: false, delay: Duration::ZERO, obedient: true, panic_on: None, last_row: 0.0, log }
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
        let until = Instant::now() + self.delay;
        while Instant::now() < until {
            if self.obedient && cancel.load(Ordering::Relaxed) {
                let _ = self.log.send(format!("stopped {}", view.page));
                return Err(Refusal::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(2));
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
        std::thread::sleep(Duration::from_millis(600));
        Ok(fake)
    });
    assert_eq!(next(&heard), Event::Failed(Refusal::TooSlow));
    assert!(heard.recv_timeout(Duration::from_millis(900)).is_err());
}

#[test]
fn a_page_that_takes_too_long_is_given_up_on_and_the_next_still_shows() {
    let deadlines = Deadlines { open: Duration::from_secs(30), draw: Duration::from_millis(50) };
    // This engine does not stop when told to: the reader is answered anyway.
    let (session, heard, _) = fake_session(deadlines, |fake| {
        Ok(Fake { delay: Duration::from_millis(400), obedient: false, ..fake })
    });
    opened(&heard);
    session.show(view(1));
    assert_eq!(next(&heard), Event::PageFailed(Refusal::TooSlow));
    // The late picture of the page given up on is dropped, not shown.
    assert!(heard.recv_timeout(Duration::from_millis(700)).is_err());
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
    let session = Session::start(kind, name.into(), bytes.to_vec(), move |event| {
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
    let lock = include_str!("../../Cargo.lock");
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
    for (file, source) in [("viewers.rs", include_str!("../viewers.rs")), ("viewers/engines.rs", include_str!("engines.rs"))] {
        for banned in [
            "std::net", "std::fs", "std::process", "TcpStream", "UdpSocket", "open_browser", "attachments::launch",
            "attachments::open", "provider::", "reqwest", "Command::new", "File::", "handoff",
        ] {
            assert!(!source.contains(banned), "src/{file} uses {banned}");
        }
    }
}
