//! What the pane's side promises: pages laid out and let go of as the reader
//! scrolls, a place kept through a zoom, files saved, copied and printed
//! under their own names, and previews that close with what they belong to.
use super::*;
use crate::viewers::{Found, Selection};

fn source(account: &str, message: &str, name: &str) -> Source {
    Source {
        account: account.into(),
        kind: "message".into(),
        id: message.into(),
        file: "0".into(),
        name: name.into(),
        can_open: true,
    }
}

fn page(width: u32, height: u32) -> Frame {
    Frame {
        page: 0,
        width,
        height,
        rgba: vec![255; (width * height * 4) as usize],
        logical_width: width as f32,
        logical_height: height as f32,
        partial: false,
        scroll_x: 0.0,
        scroll_y: 0.0,
        serial: 0,
    }
}

/// A picture of `page`, shown `width` wide and `height` tall.
fn drawn(page: usize, serial: u64, width: f32, height: f32) -> Frame {
    Frame {
        page,
        width: 2,
        height: 2,
        rgba: vec![255; 16],
        logical_width: width,
        logical_height: height,
        partial: false,
        scroll_x: 0.0,
        scroll_y: 0.0,
        serial,
    }
}

/// A preview with room measured, before its file is open.
fn surface(kind: Kind) -> Surface {
    let mut surface = Surface::new(PANE, None, source("a", "m1", "a.pdf"), 1);
    surface.kind = Some(kind);
    surface.size = (840.0, 600.0);
    surface
}

fn square_pages(pages: usize) -> Facts {
    Facts { pages, sizes: vec![(100.0, 100.0); pages], text: true, ..Facts::default() }
}

fn mark(page: usize) -> Mark {
    Mark { page, x: 0.1, y: 0.5, w: 0.2, h: 0.01 }
}

#[test]
fn a_print_view_is_pictures_and_nothing_that_runs_or_fetches() {
    let html = print_document("a <b>\"report\"</b>.pdf", &[page(4, 2), page(2, 2)], true).unwrap();
    assert!(html.contains("default-src 'none'; img-src data:;"));
    assert!(html.contains("a &lt;b&gt;"));
    assert!(!html.contains("<b>"));
    assert_eq!(html.matches("<img alt=\"\" src=\"data:image/png;base64,").count(), 2);
    for banned in ["<script", "http://", "https://", "href=", "onload", "<iframe", "<link", "url("] {
        assert!(!html.contains(banned), "{banned}");
    }
    // A picture whose bytes do not match its size is refused, not printed wrong.
    let mut broken = page(4, 4);
    broken.rgba.truncate(5);
    assert!(print_document("a.pdf", &[broken], false).is_err());
}

#[test]
fn pages_are_scrolled_through_and_only_those_near_the_view_keep_pictures() {
    let mut s = surface(Kind::Pdf);
    assert!(s.stage == Stage::Loading);
    s.take(Event::Opened(square_pages(40)), 1.0);
    // All the pages are there to scroll at once, white until their pictures come.
    assert!(s.continuous() && s.has_text());
    assert!(s.stage == Stage::Ready);
    assert_eq!(s.page_width, 800.0);
    assert_eq!((s.leaves.len(), s.rows.row_count()), (40, 40));
    assert_eq!(s.content, 12.0 + 40.0 * 812.0);
    let view = s.view();
    assert!(view.continuous && view.text && !view.grid);
    assert_eq!((view.state.as_str(), view.pages, view.content_height), ("ready", 40, s.content));

    // One picture is asked for at a time, the page in view first.
    assert_eq!((s.inflight, s.serial), (Some(0), 1));
    s.take(Event::Frame(drawn(0, 1, 800.0, 800.0)), 1.0);
    assert!(s.pics[0].image.is_some() && s.pics[0].fresh);
    assert_eq!((s.inflight, s.serial), (Some(1), 2));
    s.take(Event::Frame(drawn(1, 2, 800.0, 800.0)), 1.0);
    // The pages in view and the one after have pictures: nothing more is asked.
    assert_eq!((s.inflight, s.serial), (None, 2));
    assert_eq!(s.pics.iter().filter(|pic| pic.image.is_some()).count(), 2);

    // Far down the file: the page shown follows, pictures left behind are let go.
    let top = s.leaves[20].y;
    assert!(s.scrolled(top, 600.0, 1.0));
    assert_eq!(s.page, 20);
    assert_eq!(s.view().position.as_str(), i18n::tr2("Page {} of {}", &21, &40));
    assert!(s.pics.iter().all(|pic| pic.image.is_none()));
    assert_eq!(s.inflight, Some(20));
    // A picture that comes for a page that has scrolled away is not kept.
    s.take(Event::Frame(drawn(0, 1, 800.0, 800.0)), 1.0);
    assert!(s.pics[0].image.is_none());
    assert_eq!(s.inflight, Some(20));
    // Scrolling on within the same page changes nothing the pane must repaint.
    assert!(!s.scrolled(top + 10.0, 600.0, 1.0));
    assert!(!s.scrolled(f32::NAN, 600.0, 1.0));

    // However far the reader scrolls, only a few pictures are held.
    for at in 0..40 {
        let top = s.leaves[at].y;
        s.scrolled(top, 600.0, 1.0);
        while let Some(page) = s.inflight {
            let serial = s.serial;
            s.take(Event::Frame(drawn(page, serial, 800.0, 800.0)), 1.0);
        }
        let held = s.pics.iter().filter(|pic| pic.image.is_some()).count();
        assert!((1..=viewers::MAX_LEAVES_IN_VIEW).contains(&held), "{held} pictures at page {at}");
    }
}

#[test]
fn a_zoom_keeps_the_readers_place_and_a_turn_goes_to_the_page() {
    let mut s = surface(Kind::Document);
    s.take(Event::Opened(square_pages(40)), 1.0);
    let top = s.leaves[20].y;
    s.scrolled(top, 600.0, 1.0);
    let serial = s.serial;
    s.take(Event::Frame(drawn(20, serial, 800.0, 800.0)), 1.0);
    assert!(s.pics[20].fresh);

    // Zoom in: the pages are wider, every picture is stale, and page 21 is still at the top.
    let jumps = s.jump;
    s.zoom = 1.25;
    s.relay();
    assert_eq!(s.page_width, 1000.0);
    assert_eq!((s.jump, s.jump_y), (jumps + 1, s.leaves[20].y));
    assert_eq!(s.page, 20);
    assert!(s.pics.iter().all(|pic| !pic.fresh));
    assert_eq!(s.view().zoom.as_str(), "125%");
    // A picture drawn for the old width is shown until the new one comes, and is asked for again.
    s.ask_pictures(1.0);
    let asked = s.inflight.unwrap();
    let serial = s.serial;
    s.take(Event::Frame(drawn(asked, serial, 800.0, 800.0)), 1.0);
    assert!(s.pics[asked].image.is_some() && !s.pics[asked].fresh);

    let jumps = s.jump;
    s.turn(5, 1.0);
    assert_eq!((s.page, s.jump, s.jump_y), (5, jumps + 1, s.leaves[5].y - viewers::PAGE_GAP));
    // A page that is not there is not gone to.
    s.turn(99, 1.0);
    assert_eq!((s.page, s.jump), (5, jumps + 1));
    s.turn(39, 1.0);
    assert_eq!((s.page, s.jump_y), (39, s.leaves[39].y - viewers::PAGE_GAP));
    // The view stops at the end of the file, not past it, and never goes above its top.
    s.jump_to(1.0e9);
    assert_eq!(s.jump_y, s.content - 600.0);
    s.jump_to(-50.0);
    assert_eq!(s.jump_y, 0.0);
    s.jump_to(f32::NAN);
    assert_eq!(s.jump_y, 0.0);
}

#[test]
fn found_and_selected_text_is_marked_on_the_pages_in_view() {
    let mut s = surface(Kind::Pdf);
    s.take(Event::Opened(square_pages(40)), 1.0);
    s.turn(5, 1.0);
    s.query = "x".into();
    s.find_serial = 9;
    s.searching = true;
    assert_eq!(s.found(), i18n::tr("Searching…"));
    // The answer to an older search is dropped.
    s.take(Event::Found(Found { hits: vec![vec![mark(7)]], more: false, serial: 8 }), 1.0);
    assert!(s.hits.is_empty() && s.searching);
    // The view goes to the first place on or after the page shown.
    s.take(Event::Found(Found { hits: vec![vec![mark(2)], vec![mark(30)]], more: true, serial: 9 }), 1.0);
    assert!(!s.searching);
    assert_eq!((s.hit, s.page), (1, 30));
    assert_eq!(s.found(), i18n::tr2("{} of the first {}", &2, &2));
    // Only the place in view is drawn, as the one the reader is at.
    assert_eq!(s.marks.row_count(), 1);
    let shown = s.marks.row_data(0).unwrap();
    assert_eq!(shown.kind, 2);
    assert_eq!((shown.x, shown.width), (0.1 * s.page_width, 0.2 * s.page_width));
    assert_eq!(shown.y, s.leaves[30].y + 0.5 * s.leaves[30].height);
    // Next wraps round to the first place.
    s.hit = (s.hit + 1) % s.hits.len();
    s.reveal_hit();
    s.mark();
    assert_eq!((s.hit, s.page), (0, 2));
    s.more = false;
    assert_eq!(s.found(), i18n::tr2("{} of {}", &1, &2));

    // Selected text: the newest selection only.
    s.select_serial = 4;
    s.take(Event::Selected(Selection { marks: vec![mark(2)], text: "old".into(), serial: 3 }), 1.0);
    assert!(s.selected.is_empty() && !s.view().selected);
    s.take(Event::Selected(Selection { marks: vec![mark(2)], text: "hello".into(), serial: 4 }), 1.0);
    assert_eq!(s.selected, "hello");
    assert!(s.view().selected);
    assert_eq!(s.marks.row_count(), 2);
    assert_eq!(s.marks.row_data(1).unwrap().kind, 0);
    // A click lets go of it, and an answer still on its way is dropped.
    assert!(s.click(-50.0, 0.0));
    assert!(s.selected.is_empty() && s.selection.is_empty());
    assert_eq!((s.marks.row_count(), s.select_serial), (1, 5));
    s.take(Event::Selected(Selection { marks: vec![mark(2)], text: "late".into(), serial: 4 }), 1.0);
    assert!(s.selected.is_empty());
    assert!(!s.click(-50.0, 0.0));

    // A new search clears what the last one found.
    s.find("  ");
    assert!(s.hits.is_empty() && s.query.is_empty());
    assert_eq!((s.found(), s.marks.row_count()), (String::new(), 0));
    s.find("words");
    assert_eq!(s.found(), i18n::tr("No results"));
}

#[test]
fn slides_show_one_at_a_time() {
    let mut s = surface(Kind::Slides);
    s.take(Event::Opened(Facts { pages: 3, ..Facts::default() }), 1.0);
    assert!(!s.continuous() && !s.has_text());
    // Nothing to show until the first picture comes.
    assert!(s.stage == Stage::Loading);
    assert_eq!((s.leaves.len(), s.serial), (0, 1));
    s.take(Event::Frame(drawn(0, 1, 800.0, 450.0)), 1.0);
    assert!(s.stage == Stage::Ready);
    assert_eq!((s.leaves.len(), s.rows.row_count(), s.page_width), (1, 1, 800.0));
    assert_eq!(s.content, 450.0 + 2.0 * viewers::PAGE_GAP);
    let view = s.view();
    assert!(!view.continuous && !view.text && !view.grid);
    assert_eq!(view.position.as_str(), i18n::tr2("Slide {} of {}", &1, &3));
    s.turn(2, 1.0);
    assert_eq!((s.page, s.serial), (2, 2));
    s.turn(7, 1.0);
    assert_eq!((s.page, s.serial), (2, 2));
    // A slide that cannot be drawn says so and leaves the others reachable.
    s.take(Event::PageFailed(Refusal::Unreadable), 1.0);
    assert!(s.stage == Stage::Ready);
    assert_eq!((s.note.as_str(), s.leaves.len()), (Refusal::Unreadable.message().as_str(), 0));
    s.turn(0, 1.0);
    assert_eq!(s.page, 0);
    // A file that cannot be opened is one sentence and nothing else.
    s.take(Event::Failed(Refusal::Protected), 1.0);
    assert_eq!((s.view().state.as_str(), s.view().message.as_str()), ("failed", Refusal::Protected.message().as_str()));
}

#[test]
fn a_sheet_is_scrolled_by_its_engine_and_its_tab_names_are_plain() {
    let mut s = surface(Kind::Sheet);
    let tabs = vec!["One".to_owned(), "Two\u{202E}".to_owned()];
    s.take(Event::Opened(Facts { pages: 2, grid: true, tabs, ..Facts::default() }), 1.0);
    assert!(s.grid() && !s.continuous());
    let mut frame = drawn(0, 1, 840.0, 600.0);
    frame.scroll_y = 40.0;
    s.take(Event::Frame(frame), 1.0);
    assert_eq!(s.scroll, (0.0, 40.0));
    // Only the newest answer says where the view is.
    let mut late = drawn(0, 0, 840.0, 600.0);
    late.scroll_y = 900.0;
    s.take(Event::Frame(late), 1.0);
    assert_eq!(s.scroll, (0.0, 40.0));
    let view = s.view();
    assert!(view.grid && !view.continuous);
    assert_eq!(view.tabs.row_count(), 2);
    assert_eq!(view.tabs.row_data(1).unwrap().as_str(), "Two");
    assert_eq!(view.position.as_str(), i18n::tr2("Sheet {} of {}", &1, &2));

    // The same room again asks for nothing; new room does.
    let serial = s.serial;
    assert!(!s.resize(840.0, 600.0, 1.0));
    assert!(!s.resize(f32::NAN, 600.0, 1.0));
    assert_eq!(s.serial, serial);
    assert!(s.resize(500.0, 600.0, 1.0));
    assert_eq!(s.serial, serial + 1);
}

#[test]
fn a_link_is_shown_with_its_site_before_anything_opens() {
    let mut s = surface(Kind::Pdf);
    s.take(Event::Opened(square_pages(2)), 1.0);
    assert!(s.view().ask.is_empty() && s.view().ask_host.is_empty());
    s.take(Event::Link("https://example.test/a?b=c".into()), 1.0);
    let view = s.view();
    assert_eq!(view.ask_host.as_str(), "example.test");
    // The address reads left to right whatever surrounds it, and is all there.
    assert_eq!(view.ask.as_str(), crate::bidi::isolate_ltr("https://example.test/a?b=c"));
    assert!(view.ask.contains("https://example.test/a?b=c"));
    // Going to another page takes the question away.
    s.turn(1, 1.0);
    assert!(s.ask.is_empty());
}

fn put(id: u32, account: &str, message: &str) {
    SURFACES.with(|all| all.borrow_mut().push(Surface::new(id, None, source(account, message, "a.pdf"), next())));
}

fn ids() -> Vec<u32> {
    ids_of(|_| true)
}

#[test]
fn the_pane_goes_back_to_the_message_when_another_is_selected() {
    // Nothing previewed: nothing to leave.
    assert!(!pane_left(|_| false));
    put(PANE, "a", "m1");
    assert!(!pane_left(|source| source.id == "m1"));
    assert!(pane_left(|source| source.id == "m2"));
    follow_selection(|source| source.id == "m1");
    assert_eq!(ids(), [PANE]);
    follow_selection(|source| source.id == "m2");
    assert!(ids().is_empty());
    // A file window is not the pane's: it stays whatever is selected.
    put(7, "a", "m1");
    follow_selection(|_| false);
    assert_eq!(ids(), [7]);
}

#[test]
fn previews_close_with_their_account_and_with_bareed() {
    put(PANE, "a", "m1");
    put(7, "b", "m2");
    put(8, "a", "m3");
    close_account("c");
    assert_eq!(ids(), [PANE, 7, 8]);
    close_account("a");
    assert_eq!(ids(), [7]);
    put(PANE, "a", "m1");
    close_all();
    assert!(ids().is_empty());
    // Closing what is not there is harmless.
    close_all();
    close(PANE);
}

#[test]
fn a_removed_accounts_copy_is_taken_off_the_clipboard_and_no_other() {
    let path = PathBuf::from("copies").join("report.pdf");
    COPIED.with(|copied| *copied.borrow_mut() = Some(("a".to_owned(), path.clone())));
    // Another account going away leaves it.
    assert_eq!(copy_of("b"), None);
    // Its own account going away: this is the file to take off, asked once.
    assert_eq!(copy_of("a"), Some(path));
    assert_eq!(copy_of("a"), None);
    // The check that the clipboard still holds that file, and the clearing, are in close_account.
    // Read with one kind of line ending: a Windows checkout has the other.
    let source = include_str!("../viewer_pane.rs").replace("\r\n", "\n");
    let start = source.find("pub(crate) fn close_account(").unwrap();
    let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
    assert!(body.contains("copy_of(account)") && body.contains("files.contains(&path)") && body.contains("clipboard.clear()"));
}

#[test]
fn a_print_that_is_stuck_keeps_the_next_one_out() {
    // A print thread that has not ended, as one stuck in an engine has not.
    let stuck = viewers::PrintRun::begin();
    assert!(may_print().is_none());
    // Turned away without taking the place.
    assert!(!PRINTING.load(Ordering::SeqCst));
    drop(stuck);
    // The place is given back when the print is over, however it ends:
    // also when the thread that holds it panics.
    PRINTING.store(true, Ordering::SeqCst);
    let place = PrintPlace;
    let ended = std::thread::spawn(move || {
        let _held = place;
        panic!("a print that went wrong");
    })
    .join();
    assert!(ended.is_err());
    assert!(!PRINTING.load(Ordering::SeqCst));
    // Nothing but that guard gives it back.
    let source = include_str!("../viewer_pane.rs");
    assert_eq!(source.matches("PRINTING.store(false").count(), 1);
}

#[test]
fn a_preview_is_not_reached_from_inside_its_own_work() {
    put(PANE, "a", "m1");
    assert_eq!(with_surface(PANE, |_| with_surface(PANE, |_| 1)), Some(None));
    assert_eq!(with_surface(9, |_| 1), None);
    assert_eq!(with_surface(PANE, |s| s.id), Some(PANE));
}

#[test]
fn the_attachment_menu_lists_outlooks_items_in_outlooks_order() {
    let menu = |name: &str, risky: bool| -> Vec<String> {
        crate::workspace::file_menu(name, risky).iter().map(|item| item.to_string()).collect()
    };
    assert_eq!(menu("a.pdf", false), ["Preview", "Open", "Quick print", "Print", "Save as", "Save all", "Copy"]);
    // A file Bareed does not show: nothing that needs its pages.
    assert_eq!(menu("song.mp3", false), ["Open", "Save as", "Save all", "Copy"]);
    // Text, a web page and a saved message are shown too.
    for name in ["notes.txt", "mail.eml", "mail.msg"] {
        assert_eq!(menu(name, false), ["Preview", "Open", "Quick print", "Print", "Save as", "Save all", "Copy"]);
    }
    for name in ["mail.EML", "mail.MSG"] {
        assert_eq!(menu(name, true), ["Preview", "Open", "Quick print", "Print", "Save as", "Save all"]);
    }
    // A web page is shown here, cleaned, but never handed to another program.
    assert_eq!(menu("page.html", true), ["Preview", "Quick print", "Print", "Save as", "Save all"]);
    // A program: saved on purpose or not at all.
    assert_eq!(menu("run.exe", true), ["Save as", "Save all"]);
    assert_eq!(menu("", false), ["Open", "Save as", "Save all", "Copy"]);
}

#[test]
fn a_file_that_acts_from_its_folder_is_never_saved_or_copied_from_a_preview() {
    let dir = tempfile::tempdir().unwrap();
    let names = ["report.pdf", "invoice.url", "a.lnk", "search.search-ms", "desktop.ini", "\u{202E}fdp.library-ms"];
    let sources: Vec<Source> = names.iter().map(|name| source("a", "m", name)).collect();
    let (missed, _) = save_files(&sources, dir.path(), |source| Ok((source.name.clone(), b"hello".to_vec())));
    assert_eq!(missed, names[1..]);
    let written: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(written, ["report.pdf"]);
    // The message names why.
    let why = attachments::unsafe_to_save("invoice.url").unwrap();
    assert!(save_report(dir.path(), names.len(), &missed, true).ends_with(&why));
    for source in &sources[1..] {
        let copied = copy_file(source, |source| Ok((source.name.clone(), vec![1])), |_, _| panic!("it was written"));
        assert!(copied.is_err(), "{}", source.name);
    }
    // Save as from a preview asks the same question before it asks for a place.
    let pane = include_str!("../viewer_pane.rs").replace("\r\n", "\n");
    let save = &pane[pane.find("\nfn save(id: u32) {").unwrap()..];
    assert!(save.find("attachments::unsafe_to_save(").unwrap() < save.find("AsyncFileDialog").unwrap());
}

#[test]
fn a_copy_from_a_preview_is_marked_kept_apart_and_cleared_away() {
    use crate::security::handoff;
    let root = tempfile::tempdir().unwrap();
    let copy = |name: &str| {
        let write = |name: &str, bytes: &[u8]| handoff::write_named(root.path(), "a", name, bytes).map_err(|e| e.to_string());
        copy_file(&source("a", "m", name), |source| Ok((source.name.clone(), b"%PDF-".to_vec())), write).unwrap().1
    };
    let first = copy("Report.pdf");
    assert_eq!(std::fs::read(&first).unwrap(), b"%PDF-");
    // Alone in a folder of its own, under the private folder for such copies.
    assert_eq!(std::fs::read_dir(first.parent().unwrap()).unwrap().count(), 1);
    #[cfg(windows)]
    {
        let mut mark = first.clone().into_os_string();
        mark.push(":Zone.Identifier");
        assert!(std::fs::read_to_string(mark).unwrap().contains("ZoneId=3"), "marked as downloaded");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&first).unwrap().permissions().mode() & 0o077, 0, "for this person only");
    }
    // The next copy takes its place, and the account's go with the account.
    let second = copy("Second.pdf");
    assert!(!first.exists() && second.exists());
    handoff::remove_account(root.path(), "a");
    assert!(!second.exists());
}

#[test]
fn saving_all_goes_on_past_a_file_that_fails_and_says_which() {
    let dir = tempfile::tempdir().unwrap();
    let sources = [source("a", "m", "one.txt"), source("a", "m", "gone.pdf"), source("a", "m", "one.txt")];
    let (missed, marked) = save_files(&sources, dir.path(), |source| {
        if source.name == "gone.pdf" {
            Err("not on this computer".into())
        } else {
            Ok((source.name.clone(), b"hello".to_vec()))
        }
    });
    assert_eq!(missed, ["gone.pdf"]);
    assert!(marked);
    let mut written: Vec<String> =
        std::fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    written.sort();
    // Two files of one name are both kept; nothing is left of the one that failed.
    assert_eq!(written, ["one (2).txt", "one.txt"]);
    assert_eq!(std::fs::read(dir.path().join("one (2).txt")).unwrap(), b"hello");

    // A folder that cannot be written to: every file is named, none is left half done.
    let nowhere = dir.path().join("missing");
    let (missed, _) = save_files(&sources[..2], &nowhere, |source| Ok((source.name.clone(), b"hello".to_vec())));
    assert_eq!(missed, ["one.txt", "gone.pdf"]);
    assert!(!nowhere.exists());

    let place = crate::bidi::isolate_ltr(&dir.path().display().to_string());
    let all = save_report(dir.path(), 3, &[], true);
    let some = save_report(dir.path(), 3, &["gone.pdf".to_owned()], true);
    let none = save_report(dir.path(), 2, &["one.txt".to_owned(), "gone.pdf".to_owned()], true);
    assert_eq!(all, i18n::tr1("Saved the attachments to {}.", &place));
    assert!(some.contains(&place) && some.contains(&crate::bidi::isolate_auto("gone.pdf")), "{some}");
    assert!(none.contains(&place) && !none.contains("gone.pdf"), "{none}");
    assert!(all != some && some != none && all != none);
    // A file that is never saved says why; so does a disk that keeps no mark.
    let blocked = save_report(dir.path(), 3, &["a.lnk".to_owned()], true);
    assert!(blocked.ends_with(&attachments::unsafe_to_save("a.lnk").unwrap()), "{blocked}");
    let unmarked = save_report(dir.path(), 3, &[], false);
    assert_eq!(unmarked, format!("{all} {}", attachments::unmarked_note()));
}

#[test]
fn save_all_offers_every_file_ticked_and_saves_only_the_ticked_ones() {
    let mut files: Vec<(Source, bool)> =
        ["one.pdf", "two.docx", "three.png"].iter().map(|name| (source("a", "m", name), true)).collect();
    let names = |rows: &[SaveChoice]| rows.iter().map(|row| (row.name.to_string(), row.picked)).collect::<Vec<_>>();
    let (rows, picked) = choice_rows(&files);
    assert_eq!(names(&rows), [("one.pdf".to_owned(), true), ("two.docx".to_owned(), true), ("three.png".to_owned(), true)]);
    assert_eq!(picked, 3);
    // Unticking one leaves the others; ticking it again brings it back.
    tick(&mut files, 1);
    assert_eq!(choice_rows(&files).1, 2);
    assert_eq!(ticked(files.clone()).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["one.pdf", "three.png"]);
    tick(&mut files, 1);
    assert_eq!(choice_rows(&files).1, 3);
    // A row that is not there changes nothing.
    tick(&mut files, 3);
    tick(&mut files, -1);
    assert_eq!(choice_rows(&files).1, 3);
    tick_every(&mut files, false);
    assert_eq!(choice_rows(&files).1, 0);
    assert!(ticked(files.clone()).is_empty());
    tick_every(&mut files, true);
    assert_eq!(ticked(files).len(), 3);
}

#[test]
fn the_save_all_dialog_has_a_checkbox_for_every_file() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    struct Headless;
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless));
    let ui = Desktop::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1200.0, 760.0));
    let files: Vec<(Source, bool)> = vec![(source("a", "m", "one.pdf"), true), (source("a", "m", "two.docx"), false)];
    let (rows, picked) = choice_rows(&files);
    ui.set_save_all_files(ModelRc::new(VecModel::from(rows)));
    ui.set_save_all_picked(picked);
    let toggled = Rc::new(RefCell::new(Vec::new()));
    let done = Rc::new(RefCell::new(Vec::new()));
    let (saw_toggle, saw_done) = (toggled.clone(), done.clone());
    ui.on_save_all_toggle(move |i| saw_toggle.borrow_mut().push(i));
    ui.on_save_all_done(move |save| saw_done.borrow_mut().push(save));
    // Closed: nothing of it is there.
    assert!(ElementHandle::find_by_accessible_label(&ui, "one.pdf").next().is_none());
    ui.set_save_all_open(true);
    let one = ElementHandle::find_by_accessible_label(&ui, "one.pdf").next().expect("the first file's checkbox");
    let two = ElementHandle::find_by_accessible_label(&ui, "two.docx").next().expect("the second file's checkbox");
    assert_eq!((one.accessible_checked(), two.accessible_checked()), (Some(true), Some(false)));
    two.invoke_accessible_default_action();
    assert_eq!(*toggled.borrow(), [1]);
    // Save says which files it means, and Cancel saves nothing.
    let save = ElementHandle::find_by_accessible_label(&ui, i18n::tr("Save the ticked files")).next().expect("Save");
    assert_eq!(save.accessible_enabled(), Some(true));
    save.invoke_accessible_default_action();
    let cancel = ElementHandle::find_by_accessible_label(&ui, i18n::tr("Close without saving")).next().expect("Cancel");
    cancel.invoke_accessible_default_action();
    assert_eq!(*done.borrow(), [true, false]);
    // With nothing ticked there is nothing to save.
    ui.set_save_all_picked(0);
    let save = ElementHandle::find_by_accessible_label(&ui, i18n::tr("Save the ticked files")).next().expect("Save");
    assert_eq!(save.accessible_enabled(), Some(false));
}

#[test]
fn back_puts_the_keys_on_the_preview_button_of_the_row_the_file_came_from() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Key, WindowEvent};
    struct Headless;
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))
        }
    }
    let _ = slint::platform::set_platform(Box::new(Headless));
    let ui = Desktop::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1200.0, 760.0));
    ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    let file = |name: &str| crate::Attachment {
        name: name.into(),
        size: "1 KB".into(),
        risky: false,
        viewable: true,
        menu: ModelRc::new(VecModel::from(Vec::<slint::SharedString>::new())),
    };
    // A message is open in the reading pane, with two files.
    ui.set_profile_loaded(true);
    ui.set_subject("Two files".into());
    ui.set_attachments(ModelRc::new(VecModel::from(vec![file("one.pdf"), file("two.pdf")])));
    ui.show().unwrap();
    // What the row asks for, in order: (action, row).
    let asked = Rc::new(RefCell::new(Vec::new()));
    let saw = asked.clone();
    ui.on_attachment(move |action, row| saw.borrow_mut().push((action.to_string(), row)));
    // Back closes the file, as the app does.
    let weak = ui.as_weak();
    ui.on_file_action(move |name| {
        if name == "back" {
            weak.unwrap().set_file_view(crate::FileView::default());
        }
    });
    let press = |key: slint::SharedString| {
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: key });
        slint::platform::update_timers_and_animations();
    };
    slint::platform::update_timers_and_animations();
    // Before any file was shown, Enter is not on a Preview button.
    press(Key::Return.into());
    assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());

    // The second row's file is shown...
    let preview = ElementHandle::find_by_accessible_label(&ui, &i18n::tr1("Show {} here", &"two.pdf")).next().expect("the second row's Preview");
    preview.invoke_accessible_default_action();
    assert_eq!(*asked.borrow(), [("Preview".to_owned(), 1)]);
    ui.set_file_view(crate::FileView { open: true, state: "ready".into(), name: "two.pdf".into(), ..Default::default() });
    slint::platform::update_timers_and_animations();
    // ...and while it is, Enter does not reach the row under it.
    press(Key::Return.into());
    assert_eq!(asked.borrow().len(), 1, "{:?}", asked.borrow());

    // Back: the file is gone and the keys are on that row's Preview button.
    let back = ElementHandle::find_by_accessible_label(&ui, i18n::tr("Back to message")).next().expect("Back");
    back.invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
    assert!(!ui.get_file_view().open);
    assert_eq!((ui.get_file_return(), ui.get_file_return_tick()), (1, 1));
    press(Key::Return.into());
    assert_eq!(*asked.borrow(), [("Preview".to_owned(), 1), ("Preview".to_owned(), 1)]);
}

#[test]
fn a_copied_file_keeps_its_name_and_a_program_is_never_copied() {
    let file = source("a", "m", "Quarterly report.pdf");
    let copied = copy_file(
        &file,
        |source| Ok((source.name.clone(), b"%PDF-".to_vec())),
        |name, bytes| {
            assert_eq!((name, bytes), ("Quarterly report.pdf", b"%PDF-".as_slice()));
            Ok(PathBuf::from("copies").join(name))
        },
    );
    assert_eq!(copied, Ok(("Quarterly report.pdf".to_owned(), PathBuf::from("copies").join("Quarterly report.pdf"))));

    // Refused before anything is written, in a sentence that names the file.
    for name in ["run.exe", "macro.docm", "page.html", "report.pdf.exe", "no-ending"] {
        let refused = copy_file(&source("a", "m", name), |source| Ok((source.name.clone(), vec![1])), |_, _| {
            panic!("a file that is not copied was written")
        })
        .unwrap_err();
        assert!(refused.contains(&crate::bidi::isolate_auto(name)), "{refused}");
    }
    // A name that hides its ending is shown as what it is.
    let disguised = "invoice\u{202E}fdp.exe";
    let refused = copy_file(&source("a", "m", disguised), |source| Ok((source.name.clone(), vec![1])), |_, _| {
        panic!("a file that is not copied was written")
    })
    .unwrap_err();
    assert!(refused.contains(&crate::bidi::isolate_auto(disguised)));

    // A file that cannot be read, or a copy that cannot be written, says why.
    let unread = copy_file(&file, |_| Err("gone".into()), |_, _| panic!("written"));
    assert_eq!(unread, Err("gone".to_owned()));
    let unwritten = copy_file(&file, |source| Ok((source.name.clone(), vec![1])), |_, _| Err("full".into()));
    assert_eq!(unwritten, Err("full".to_owned()));
}

#[test]
fn quick_print_sends_every_page_and_calls_the_job_off_when_one_fails() {
    let job = spool::Job::start("report.pdf").unwrap();
    let outcome = print_to(job, |mut each| {
        for _ in 0..3 {
            assert!(each(page(4, 4)));
        }
        Ok((3, false))
    });
    assert_eq!(outcome, Ok((3, false)));

    // Pages left out are reported as left out.
    let job = spool::Job::start("long.pdf").unwrap();
    assert_eq!(print_to(job, |mut each| Ok((usize::from(each(page(4, 4))), true))), Ok((1, true)));

    // The printer refuses a page: drawing stops and the reader is told.
    let job = spool::Job::start("report.pdf").unwrap();
    let refused = print_to(job, |mut each| {
        let mut broken = page(4, 4);
        broken.rgba.truncate(3);
        assert!(!each(broken));
        Ok((1, true))
    });
    assert_eq!(refused, Err(fault(spool::Fault::Failed)));

    // The file cannot be drawn: its own sentence, and nothing is sent.
    let job = spool::Job::start("locked.pdf").unwrap();
    assert_eq!(print_to(job, |_| Err(Refusal::Protected)), Err(Refusal::Protected.message()));

    // No printer: said plainly, with the other way to print.
    assert_eq!(spool::Job::start("no printer").err(), Some(spool::Fault::NoPrinter));
    assert!(fault(spool::Fault::NoPrinter) != fault(spool::Fault::Failed));
    assert!(!fault(spool::Fault::NoPrinter).is_empty());
    // Print… asks the system's dialog first. Closing it prints nothing and says so.
    assert_eq!(spool::Job::choose("cancelled").err(), Some(spool::Fault::Cancelled));
    assert_eq!(fault(spool::Fault::Cancelled), i18n::tr("Nothing was printed."));
    // Where there is no dialog, Print… falls back to the print view.
    assert_eq!(spool::Job::choose("no dialog").err(), Some(spool::Fault::NoDialog));
    // A printer picked there gets the pages as a quick print does.
    let job = spool::Job::choose("picked.pdf").unwrap();
    assert_eq!(print_to(job, |mut each| Ok((usize::from(each(page(4, 2))), false))), Ok((1, false)));
    assert_eq!(sent("a.pdf", 1, false), i18n::tr1("Sent {} to the printer.", &crate::bidi::isolate_auto("a.pdf")));
}

#[test]
fn a_preview_in_its_own_window_follows_theme_and_direction_at_once() {
    use maktab_kit::{
        settings::Look,
        shared::{Language, Theme},
    };
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    struct Headless;
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))
        }
    }
    let _lang = i18n::test_support::ScopedLang::new(i18n::Lang::En);
    let _ = slint::platform::set_platform(Box::new(Headless));
    let ui = Desktop::new().unwrap();
    let (tx, _rx) = std::sync::mpsc::sync_channel(1);
    let queues = WorkQueues { inspect: tx.clone(), sign_in: tx.clone(), local: tx.clone(), provider: tx.clone(), background: tx.clone(), toggles: tx };
    install(&ui, queues);
    let window = FileWindow::new().unwrap();
    let shown = Surface::new(7, Some(window.clone_strong()), source("a", "m", "one.pdf"), 1);
    SURFACES.with(|s| s.borrow_mut().push(shown));
    let look = |theme, dark, language| Look {
        dark,
        rtl: language == Language::Arabic,
        page: 1,
        language,
        theme,
        saved: true,
    };
    crate::show_look(&ui, &look(Theme::Light, false, Language::English), None);
    assert!(!window.get_dark());

    crate::show_look(&ui, &look(Theme::Dark, true, Language::Arabic), None);
    assert!(window.get_dark());
    // A BAREED_LANG of the machine must not decide this test.
    if i18n::select_language_pref(None, "ar").2.is_none() {
        assert!(window.get_rtl());
    }

    // "Save as" is open over the window: it stays until that ends.
    let own = Surface::new(8, FileWindow::new().ok(), source("a", "m", "two.pdf"), 2);
    SURFACES.with(|s| s.borrow_mut().push(own));
    with_surface(8, |s| s.panel = true);
    assert!(!close(8));
    assert!(with_surface(8, |_| ()).is_some());
    panel_ended(8);
    assert!(with_surface(8, |_| ()).is_none());
    // The closed window is dropped a moment later: here, not with the thread.
    slint::platform::update_timers_and_animations();
    // Without a request to close, it stays also after that.
    with_surface(7, |s| s.panel = true);
    panel_ended(7);
    assert!(with_surface(7, |_| ()).is_some());

    // With the system's theme, the answer that came with the look counts,
    // also when only that has changed.
    for dark in [false, true, false] {
        crate::show_look(&ui, &look(Theme::System, dark, Language::Arabic), None);
        assert_eq!((ui.get_dark(), window.get_dark()), (dark, dark));
    }
    SURFACES.with(|s| s.borrow_mut().clear());
}
