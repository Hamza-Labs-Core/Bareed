//! Quick print: pictures of pages sent straight to this computer's default
//! printer, with no window on the way.
//!
//! On Windows the pages are drawn onto the printer through GDI. On macOS
//! and Linux they go, a page at a time, into one PDF of pictures written
//! straight to the system's print service (`lp`). Either way the printer
//! gets pictures Bareed drew itself: nothing from the file is run, opened
//! or fetched, and only one page is held at once.
//! Tests never reach a printer: they count the pages instead.
use crate::viewers::Frame;

/// Why nothing was printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// This computer has no default printer, or no print service.
    NoPrinter,
    /// The printer or the print service refused the job.
    Failed,
}

/// One print job. Pages are added as they are drawn; `finish` sends it.
/// Dropped unfinished, it is called off.
pub struct Job {
    inner: sys::Job,
    done: bool,
}

impl Job {
    /// Starts a job with this name on the default printer.
    pub fn start(title: &str) -> Result<Job, Fault> {
        // A job name is a plain, short line.
        let title: String = title.chars().filter(|c| !c.is_control()).take(120).collect();
        Ok(Job { inner: sys::Job::start(&title)?, done: false })
    }

    /// Adds one page: `frame`, as large as fits the paper.
    pub fn page(&mut self, frame: &Frame) -> Result<(), Fault> {
        let pixels = frame.width as u64 * frame.height as u64;
        if pixels == 0 || pixels > crate::viewers::MAX_PIXELS * 2 || frame.rgba.len() as u64 != pixels * 4 {
            return Err(Fault::Failed);
        }
        self.inner.page(frame)
    }

    /// Sends the job to the printer.
    pub fn finish(mut self) -> Result<(), Fault> {
        self.done = true;
        self.inner.finish()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.done {
            self.inner.abort();
        }
    }
}

/// A PDF whose pages are JPEG pictures, each as large as fits an A4 page
/// (turned on its side for a picture wider than it is tall), written out a
/// page at a time so that no more than one page is ever held. Nothing else
/// is in it: no text, no links, no scripts.
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
pub struct Pdf<W: std::io::Write> {
    out: W,
    /// Bytes written so far.
    at: usize,
    /// Where each object starts, by its number. Object 1 is the catalogue
    /// and 2 the page list, both written last; each page takes three: the
    /// page, what it draws, and its picture.
    offsets: Vec<usize>,
    pages: usize,
}

#[cfg_attr(all(windows, not(test)), allow(dead_code))]
impl<W: std::io::Write> Pdf<W> {
    pub fn new(out: W) -> std::io::Result<Pdf<W>> {
        let mut pdf = Pdf { out, at: 0, offsets: vec![0; 3], pages: 0 };
        pdf.put(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(pdf)
    }

    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.out.write_all(bytes)?;
        self.at += bytes.len();
        Ok(())
    }

    fn begin(&mut self, id: usize) -> std::io::Result<()> {
        if self.offsets.len() <= id {
            self.offsets.resize(id + 1, 0);
        }
        self.offsets[id] = self.at;
        self.put(format!("{id} 0 obj\n").as_bytes())
    }

    /// Adds a page: a JPEG of this many pixels.
    pub fn page(&mut self, width: u32, height: u32, jpeg: &[u8]) -> std::io::Result<()> {
        let i = self.pages;
        let (page, content, image) = (3 + i * 3, 4 + i * 3, 5 + i * 3);
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        // A4 in points, with a small margin all round.
        let (paper_w, paper_h) = if w > h { (842.0f32, 595.0f32) } else { (595.0, 842.0) };
        let fit = ((paper_w - 36.0) / w).min((paper_h - 36.0) / h);
        let (draw_w, draw_h) = (w * fit, h * fit);
        let (x, y) = ((paper_w - draw_w) / 2.0, (paper_h - draw_h) / 2.0);
        self.begin(page)?;
        self.put(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {paper_w} {paper_h}] /Contents {content} 0 R \
/Resources << /XObject << /P {image} 0 R >> >> >>\nendobj\n"
            )
            .as_bytes(),
        )?;
        let draw = format!("q {draw_w:.2} 0 0 {draw_h:.2} {x:.2} {y:.2} cm /P Do Q\n");
        self.begin(content)?;
        self.put(format!("<< /Length {} >>\nstream\n{draw}endstream\nendobj\n", draw.len()).as_bytes())?;
        self.begin(image)?;
        self.put(
            format!(
                "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB \
/BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
                jpeg.len()
            )
            .as_bytes(),
        )?;
        self.put(jpeg)?;
        self.put(b"\nendstream\nendobj\n")?;
        self.pages += 1;
        Ok(())
    }

    /// How many pages were added.
    pub fn pages(&self) -> usize {
        self.pages
    }

    /// Writes the page list, the catalogue and the table of where
    /// everything is, and gives back what it was written to.
    pub fn finish(mut self) -> std::io::Result<W> {
        self.begin(1)?;
        self.put(b"<< /Type /Catalog /Pages 2 0 R >>\nendobj\n")?;
        self.begin(2)?;
        let kids: Vec<String> = (0..self.pages).map(|i| format!("{} 0 R", 3 + i * 3)).collect();
        self.put(format!("<< /Type /Pages /Count {} /Kids [{}] >>\nendobj\n", self.pages, kids.join(" ")).as_bytes())?;
        let xref = self.at;
        let count = self.offsets.len();
        self.put(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes())?;
        for id in 1..count {
            let offset = self.offsets[id];
            self.put(format!("{offset:010} 00000 n \n").as_bytes())?;
        }
        self.put(format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes())?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// The whole PDF of these pages at once.
#[cfg(test)]
pub fn pdf(pages: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
    let mut pdf = Pdf::new(Vec::new()).expect("memory takes every byte");
    for (width, height, jpeg) in pages {
        pdf.page(*width, *height, jpeg).expect("memory takes every byte");
    }
    pdf.finish().expect("memory takes every byte")
}

/// A page's picture as a JPEG, without its (opaque) fourth channel.
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
pub fn jpeg(frame: &Frame) -> Option<Vec<u8>> {
    let rgb: Vec<u8> = frame.rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88)
        .encode(&rgb, frame.width, frame.height, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(out)
}

#[cfg(test)]
mod sys {
    use super::{Fault, Frame};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Pages that tests "printed", and jobs they sent.
    pub static PAGES: AtomicUsize = AtomicUsize::new(0);
    pub static SENT: AtomicUsize = AtomicUsize::new(0);

    pub struct Job;

    impl Job {
        pub fn start(title: &str) -> Result<Job, Fault> {
            if title == "no printer" {
                return Err(Fault::NoPrinter);
            }
            Ok(Job)
        }
        pub fn page(&mut self, _frame: &Frame) -> Result<(), Fault> {
            PAGES.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        pub fn finish(&mut self) -> Result<(), Fault> {
            SENT.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        pub fn abort(&mut self) {}
    }
}

#[cfg(all(unix, not(test)))]
mod sys {
    use super::{Fault, Frame, Pdf};
    use std::io::Read;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// The longest a whole job may take, and the longest the print service
    /// may take to say yes or no once it has every page. Past either it is
    /// stopped: a print service that hangs cannot hold Bareed.
    const JOB_TIMEOUT: Duration = Duration::from_secs(600);
    const EXIT_TIMEOUT: Duration = Duration::from_secs(60);

    /// The print service, running, with the PDF going down its standard
    /// input a page at a time: no file is written, no shell reads the
    /// job's name, and only one page is held at once.
    pub struct Job {
        child: Arc<Mutex<Child>>,
        /// Set when the job is over, for the thread that watches the clock.
        over: Arc<AtomicBool>,
        pdf: Option<Pdf<ChildStdin>>,
    }

    impl Job {
        pub fn start(title: &str) -> Result<Job, Fault> {
            let mut child = Command::new("lp")
                .args(["-s", "-o", "fit-to-page", "-t"])
                .arg(title)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|_| Fault::NoPrinter)?;
            let stdin = child.stdin.take();
            let child = Arc::new(Mutex::new(child));
            let over = Arc::new(AtomicBool::new(false));
            let (watched, done) = (child.clone(), over.clone());
            let watching = std::thread::Builder::new().name("print-clock".into()).spawn(move || {
                let end = Instant::now() + JOB_TIMEOUT;
                while !done.load(Ordering::Relaxed) {
                    if Instant::now() >= end {
                        let _ = watched.lock().unwrap_or_else(|e| e.into_inner()).kill();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            });
            let mut job = Job { child, over, pdf: None };
            if watching.is_err() {
                job.abort();
                return Err(Fault::Failed);
            }
            match stdin.map(Pdf::new) {
                Some(Ok(pdf)) => job.pdf = Some(pdf),
                // It left at once: no printer, most likely. It says which.
                _ => return Err(job.settle().err().unwrap_or(Fault::Failed)),
            }
            Ok(job)
        }

        pub fn page(&mut self, frame: &Frame) -> Result<(), Fault> {
            let jpeg = super::jpeg(frame).ok_or(Fault::Failed)?;
            let Some(pdf) = self.pdf.as_mut() else { return Err(Fault::Failed) };
            if pdf.page(frame.width, frame.height, &jpeg).is_err() {
                // The print service stopped reading: it says why.
                return Err(self.settle().err().unwrap_or(Fault::Failed));
            }
            Ok(())
        }

        /// Ends the PDF, closes the print service's input and waits for
        /// its answer.
        pub fn finish(&mut self) -> Result<(), Fault> {
            let Some(pdf) = self.pdf.take() else { return Err(Fault::Failed) };
            if pdf.pages() == 0 {
                self.abort();
                return Err(Fault::Failed);
            }
            // The input closes when what `finish` gives back is dropped.
            let whole = pdf.finish().is_ok();
            self.settle()?;
            if whole {
                Ok(())
            } else {
                Err(Fault::Failed)
            }
        }

        /// Closes the print service's input and waits, not for ever, for
        /// it to leave. Ok if it took the job.
        fn settle(&mut self) -> Result<(), Fault> {
            self.pdf = None;
            let end = Instant::now() + EXIT_TIMEOUT;
            let status = loop {
                {
                    let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
                    match child.try_wait() {
                        Ok(Some(status)) => break Some(status),
                        Ok(None) if Instant::now() < end => {}
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break None;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
            };
            self.over.store(true, Ordering::Relaxed);
            let Some(status) = status else { return Err(Fault::Failed) };
            if status.success() {
                return Ok(());
            }
            // It has left, so what it said is all there: a short line.
            let mut said = String::new();
            if let Some(errors) = self.child.lock().unwrap_or_else(|e| e.into_inner()).stderr.take() {
                let _ = errors.take(4096).read_to_string(&mut said);
            }
            let said = said.to_lowercase();
            Err(if said.contains("default destination") || said.contains("no default") {
                Fault::NoPrinter
            } else {
                Fault::Failed
            })
        }

        /// Calls the job off: the print service is stopped before it has
        /// the whole PDF, so nothing is printed.
        pub fn abort(&mut self) {
            if self.over.swap(true, Ordering::Relaxed) {
                return;
            }
            let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
            let _ = child.kill();
            let _ = child.wait();
            drop(child);
            self.pdf = None;
        }
    }
}

#[cfg(all(windows, not(test)))]
mod sys {
    use super::{Fault, Frame};
    use std::ffi::c_void;

    #[repr(C)]
    struct DocInfo {
        size: i32,
        name: *const u16,
        output: *const u16,
        datatype: *const u16,
        kind: u32,
    }

    #[repr(C)]
    struct BitmapHeader {
        size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bit_count: u16,
        compression: u32,
        size_image: u32,
        x_per_metre: i32,
        y_per_metre: i32,
        colours_used: u32,
        colours_important: u32,
    }

    #[link(name = "winspool")]
    unsafe extern "system" {
        fn GetDefaultPrinterW(buffer: *mut u16, size: *mut u32) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateDCW(driver: *const u16, device: *const u16, port: *const u16, mode: *const c_void) -> *mut c_void;
        fn DeleteDC(dc: *mut c_void) -> i32;
        fn StartDocW(dc: *mut c_void, info: *const DocInfo) -> i32;
        fn EndDoc(dc: *mut c_void) -> i32;
        fn AbortDoc(dc: *mut c_void) -> i32;
        fn StartPage(dc: *mut c_void) -> i32;
        fn EndPage(dc: *mut c_void) -> i32;
        fn GetDeviceCaps(dc: *mut c_void, index: i32) -> i32;
        fn SetStretchBltMode(dc: *mut c_void, mode: i32) -> i32;
        fn StretchDIBits(
            dc: *mut c_void,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            from_x: i32,
            from_y: i32,
            from_width: i32,
            from_height: i32,
            bits: *const c_void,
            info: *const BitmapHeader,
            usage: u32,
            operation: u32,
        ) -> i32;
    }

    const HORZRES: i32 = 8;
    const VERTRES: i32 = 10;
    const HALFTONE: i32 = 4;
    const SRCCOPY: u32 = 0x00CC_0020;

    /// The printer's drawing surface, kept as a number so that the job can
    /// move to the thread that draws the pages. One thread uses it at a time.
    pub struct Job {
        dc: usize,
    }

    impl Job {
        fn dc(&self) -> *mut c_void {
            self.dc as *mut c_void
        }

        pub fn start(title: &str) -> Result<Job, Fault> {
            let mut printer = [0u16; 512];
            let mut size = printer.len() as u32;
            // SAFETY: the buffer is as long as `size` says.
            if unsafe { GetDefaultPrinterW(printer.as_mut_ptr(), &mut size) } == 0 {
                return Err(Fault::NoPrinter);
            }
            // SAFETY: `printer` is a NUL-ended name the call above wrote.
            let dc = unsafe { CreateDCW(std::ptr::null(), printer.as_ptr(), std::ptr::null(), std::ptr::null()) };
            if dc.is_null() {
                return Err(Fault::NoPrinter);
            }
            let job = Job { dc: dc as usize };
            let name: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let info = DocInfo {
                size: std::mem::size_of::<DocInfo>() as i32,
                name: name.as_ptr(),
                output: std::ptr::null(),
                datatype: std::ptr::null(),
                kind: 0,
            };
            // SAFETY: `info` and the name it points to live past the call.
            if unsafe { StartDocW(job.dc(), &info) } <= 0 {
                // SAFETY: the surface was made above and is not used again.
                unsafe { DeleteDC(job.dc()) };
                std::mem::forget(job);
                return Err(Fault::Failed);
            }
            Ok(job)
        }

        pub fn page(&mut self, frame: &Frame) -> Result<(), Fault> {
            let (width, height) = (frame.width as usize, frame.height as usize);
            // GDI wants blue first and the bottom row first.
            let mut bits = vec![0u8; width * height * 4];
            for (row, line) in frame.rgba.chunks_exact(width * 4).enumerate() {
                let to = &mut bits[(height - 1 - row) * width * 4..(height - row) * width * 4];
                for (pixel, out) in line.chunks_exact(4).zip(to.chunks_exact_mut(4)) {
                    out.copy_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
                }
            }
            let header = BitmapHeader {
                size: std::mem::size_of::<BitmapHeader>() as u32,
                width: width as i32,
                height: height as i32,
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_per_metre: 0,
                y_per_metre: 0,
                colours_used: 0,
                colours_important: 0,
            };
            // SAFETY: the surface is this job's; `bits` holds `width` ×
            // `height` pixels of 32 bits as `header` says, and both live
            // past the calls.
            unsafe {
                let (paper_w, paper_h) = (GetDeviceCaps(self.dc(), HORZRES), GetDeviceCaps(self.dc(), VERTRES));
                if paper_w <= 0 || paper_h <= 0 || StartPage(self.dc()) <= 0 {
                    return Err(Fault::Failed);
                }
                let fit = (paper_w as f64 / width as f64).min(paper_h as f64 / height as f64);
                let (draw_w, draw_h) = ((width as f64 * fit) as i32, (height as f64 * fit) as i32);
                SetStretchBltMode(self.dc(), HALFTONE);
                let drawn = StretchDIBits(
                    self.dc(),
                    (paper_w - draw_w) / 2,
                    0,
                    draw_w,
                    draw_h,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    bits.as_ptr().cast(),
                    &header,
                    0,
                    SRCCOPY,
                );
                if EndPage(self.dc()) <= 0 || drawn <= 0 {
                    return Err(Fault::Failed);
                }
            }
            Ok(())
        }

        pub fn finish(&mut self) -> Result<(), Fault> {
            // SAFETY: the surface is this job's and is not used again.
            let sent = unsafe { EndDoc(self.dc()) } > 0;
            unsafe { DeleteDC(self.dc()) };
            self.dc = 0;
            if sent {
                Ok(())
            } else {
                Err(Fault::Failed)
            }
        }

        pub fn abort(&mut self) {
            if self.dc != 0 {
                // SAFETY: the surface is this job's and is not used again.
                unsafe {
                    AbortDoc(self.dc());
                    DeleteDC(self.dc());
                }
                self.dc = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32) -> Frame {
        Frame {
            page: 0,
            width,
            height,
            rgba: vec![200; (width * height * 4) as usize],
            logical_width: width as f32,
            logical_height: height as f32,
            partial: false,
            scroll_x: 0.0,
            scroll_y: 0.0,
            serial: 0,
        }
    }

    #[test]
    fn a_print_document_is_pictures_only_and_reads_back_as_a_pdf() {
        let tall = jpeg(&frame(40, 60)).unwrap();
        let wide = jpeg(&frame(60, 40)).unwrap();
        assert!(tall.starts_with(&[0xFF, 0xD8, 0xFF]));
        let document = pdf(&[(40, 60, tall), (60, 40, wide)]);
        let text = String::from_utf8_lossy(&document);
        assert!(text.starts_with("%PDF-1.4"));
        assert!(text.trim_end().ends_with("%%EOF"));
        assert_eq!(text.matches("/Type /Page ").count(), 2);
        assert!(text.contains("/MediaBox [0 0 595 842]") && text.contains("/MediaBox [0 0 842 595]"));
        // Nothing in it can run, link or fetch (looked for with the pictures left out).
        let bare = pdf(&[(40, 60, Vec::new()), (60, 40, Vec::new())]);
        let bare = String::from_utf8_lossy(&bare);
        for banned in ["/JavaScript", "/JS", "/URI", "/Launch", "/OpenAction", "/AA", "/EmbeddedFile", "/GoToR"] {
            assert!(!bare.contains(banned), "{banned}");
        }
        // The engine that shows PDFs reads it: two pages of the right shape.
        let read = wathaeq_core::Document::open(document, wathaeq_core::Limits::attachment()).unwrap();
        assert_eq!(read.page_count(), 2);
        let (first, second) = (read.page_info(0).unwrap(), read.page_info(1).unwrap());
        assert!(first.height > first.width && second.width > second.height);
    }

    /// What takes a PDF a few bytes at a time, as a pipe does, and counts
    /// the most it was ever handed at once.
    struct Trickle {
        all: Vec<u8>,
        largest: usize,
        /// Refuses everything once this many bytes are in.
        full_at: usize,
    }

    impl std::io::Write for Trickle {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.all.len() >= self.full_at {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            let take = bytes.len().min(7);
            self.largest = self.largest.max(bytes.len());
            self.all.extend_from_slice(&bytes[..take]);
            Ok(take)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_print_document_is_written_a_page_at_a_time() {
        let pages: Vec<(u32, u32, Vec<u8>)> =
            (0..40u32).map(|i| (40 + i, 60, jpeg(&frame(40 + i, 60)).unwrap())).collect();
        let largest_page = pages.iter().map(|page| page.2.len()).max().unwrap();
        let mut pdf = Pdf::new(Trickle { all: Vec::new(), largest: 0, full_at: usize::MAX }).unwrap();
        for (width, height, jpeg) in &pages {
            pdf.page(*width, *height, jpeg).unwrap();
        }
        assert_eq!(pdf.pages(), 40);
        let written = pdf.finish().unwrap();
        // Never more than one page's picture in one piece, however many pages.
        assert!(written.largest <= largest_page, "{} > {largest_page}", written.largest);
        // Byte for byte what writing it all at once gives, and the PDF
        // engine reads every page of it.
        assert_eq!(written.all, super::pdf(&pages));
        let read = wathaeq_core::Document::open(written.all, wathaeq_core::Limits::attachment()).unwrap();
        assert_eq!(read.page_count(), 40);
        // What it is written to stops taking it: said at once, not hidden.
        let mut pdf = Pdf::new(Trickle { all: Vec::new(), largest: 0, full_at: 300 }).unwrap();
        assert!(pdf.page(40, 60, &pages[0].2).is_err());
        // A document with no pages still ends properly.
        let empty = Pdf::new(Vec::new()).unwrap().finish().unwrap();
        assert!(String::from_utf8_lossy(&empty).contains("/Count 0"));
    }

    #[test]
    fn a_job_counts_its_pages_and_refuses_a_picture_that_is_not_one() {
        assert_eq!(Job::start("no printer").err(), Some(Fault::NoPrinter));
        let before = sys::PAGES.load(std::sync::atomic::Ordering::Relaxed);
        let mut job = Job::start("report.pdf\u{0007}").unwrap();
        job.page(&frame(4, 4)).unwrap();
        let mut broken = frame(4, 4);
        broken.rgba.truncate(7);
        assert_eq!(job.page(&broken), Err(Fault::Failed));
        assert_eq!(job.page(&frame(0, 4)), Err(Fault::Failed));
        job.finish().unwrap();
        assert!(sys::PAGES.load(std::sync::atomic::Ordering::Relaxed) > before);
    }
}
