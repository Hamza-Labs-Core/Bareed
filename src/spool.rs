//! Printing a file's pages. Quick print sends pictures of the pages
//! straight to this computer's default printer, with no window on the way.
//! Print… first shows the system's own print dialog, where the reader
//! picks the printer and its settings: the Windows print dialog, the Mac's
//! print panel, GTK's print dialog on Linux.
//!
//! On Windows the pages are drawn onto the printer through GDI. On macOS
//! and Linux they go, a page at a time, into one PDF of pictures: macOS
//! takes it through its own printing calls (Core Printing), with no other
//! program started; Linux writes it straight to the print service (`lp`).
//! Either way the printer gets pictures Bareed drew itself: nothing from
//! the file is run, opened or fetched, and only one page is held in memory
//! at once.
//! Tests never reach a printer: they count the pages instead.
use crate::viewers::Frame;

/// Why nothing was printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// This computer has no default printer, or no print service.
    NoPrinter,
    /// The printer or the print service refused the job.
    Failed,
    /// The reader closed the print dialog without printing.
    Cancelled,
    /// This computer has no system print dialog Bareed can show.
    NoDialog,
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

    /// Starts a job on the printer the reader picks in the system's print
    /// dialog. [`Fault::Cancelled`] if they close it without printing (on
    /// Linux the dialog shows once the pages are ready, so that comes from
    /// [`Job::finish`]); [`Fault::NoDialog`] where there is no such dialog.
    /// Call it off the UI thread: it waits for the reader.
    pub fn choose(title: &str) -> Result<Job, Fault> {
        let title: String = title.chars().filter(|c| !c.is_control()).take(120).collect();
        Ok(Job { inner: sys::Job::choose(&title)?, done: false })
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
        pub fn choose(title: &str) -> Result<Job, Fault> {
            match title {
                "no dialog" => Err(Fault::NoDialog),
                "cancelled" => Err(Fault::Cancelled),
                _ => Job::start(title),
            }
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

#[cfg(all(target_os = "macos", not(test)))]
mod sys {
    use super::{Fault, Frame, Pdf};
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::{Seek, SeekFrom};

    /// Core Printing's "all is well".
    const OK: i32 = 0;
    /// `kCFStringEncodingUTF8`.
    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(allocator: *const c_void, bytes: *const u8, length: isize, encoding: u32, external: u8) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }

    /// How the print system reads the PDF from us (`CGDataProviderSequentialCallbacks`).
    #[repr(C)]
    struct Reading {
        version: u32,
        get: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> usize,
        skip: unsafe extern "C" fn(*mut c_void, i64) -> i64,
        rewind: unsafe extern "C" fn(*mut c_void),
        release: unsafe extern "C" fn(*mut c_void),
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGDataProviderCreateSequential(info: *mut c_void, calls: *const Reading) -> *const c_void;
        fn PMCreateSession(session: *mut *const c_void) -> i32;
        fn PMCreatePrintSettings(settings: *mut *const c_void) -> i32;
        fn PMSessionDefaultPrintSettings(session: *const c_void, settings: *const c_void) -> i32;
        fn PMCreatePageFormat(format: *mut *const c_void) -> i32;
        fn PMSessionDefaultPageFormat(session: *const c_void, format: *const c_void) -> i32;
        fn PMSessionGetCurrentPrinter(session: *const c_void, printer: *mut *const c_void) -> i32;
        fn PMPrintSettingsSetJobName(settings: *const c_void, name: *const c_void) -> i32;
        fn PMPrinterPrintWithProvider(
            printer: *const c_void,
            settings: *const c_void,
            format: *const c_void,
            mime: *const c_void,
            provider: *const c_void,
        ) -> i32;
        fn PMRelease(object: *const c_void) -> i32;
    }

    // The print panel is AppKit's. It is asked for by name through the
    // Objective-C runtime: three classes' worth of calls need no more.
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const std::ffi::c_char) -> *mut c_void;
        fn sel_registerName(name: *const std::ffi::c_char) -> *const c_void;
        fn objc_msgSend();
    }

    /// `[object name]`, for a call that takes nothing and gives a pointer.
    /// Null if the object is null or does not answer to the name.
    unsafe fn ask(object: *mut c_void, name: &std::ffi::CStr) -> *mut c_void {
        if object.is_null() {
            return std::ptr::null_mut();
        }
        let selector = sel_registerName(name.as_ptr());
        let answers: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void) -> u8 =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        if answers(object, sel_registerName(c"respondsToSelector:".as_ptr()), selector) == 0 {
            return std::ptr::null_mut();
        }
        let send: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send(object, selector)
    }

    /// Shows the Mac's print panel and gives the reader's choice: a print
    /// info that is ours to release, as a number so it can cross threads.
    /// Runs on the main thread, where AppKit shows its windows.
    fn panel() -> Result<usize, Fault> {
        // SAFETY: plain Objective-C calls with the argument and return
        // types AppKit documents; every object is checked before use, and
        // the copy made here is released here or by the job.
        unsafe {
            let shared = ask(objc_getClass(c"NSPrintInfo".as_ptr()), c"sharedPrintInfo");
            let info = ask(shared, c"copy");
            let panel = ask(objc_getClass(c"NSPrintPanel".as_ptr()), c"printPanel");
            if info.is_null() || panel.is_null() {
                ask(info, c"release");
                return Err(Fault::NoDialog);
            }
            let run = sel_registerName(c"runModalWithPrintInfo:".as_ptr());
            let answers: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void) -> u8 =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            if answers(panel, sel_registerName(c"respondsToSelector:".as_ptr()), run) == 0 {
                ask(info, c"release");
                return Err(Fault::NoDialog);
            }
            let show: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> isize =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            // 1 is OK (Print); anything else is the reader closing it.
            if show(panel, run, info) != 1 {
                ask(info, c"release");
                return Err(Fault::Cancelled);
            }
            Ok(info as usize)
        }
    }

    /// Something Core Foundation made for us, given back when dropped.
    struct Held(*const c_void);

    impl Drop for Held {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: made by a Create call, owned here, released once.
                unsafe { CFRelease(self.0) }
            }
        }
    }

    /// Something Core Printing made for us, given back when dropped.
    struct Printing(*const c_void);

    impl Drop for Printing {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: made by a PMCreate call, owned here, released once.
                unsafe { PMRelease(self.0) };
            }
        }
    }

    // What the print system calls to read the PDF. `info` is the file,
    // boxed by `reader` below and freed by `release`. None of them panics.
    unsafe extern "C" fn get(info: *mut c_void, buffer: *mut c_void, count: usize) -> usize {
        use std::io::Read;
        let file = &mut *(info as *mut File);
        let out = std::slice::from_raw_parts_mut(buffer as *mut u8, count);
        let mut done = 0;
        while done < count {
            match file.read(&mut out[done..]) {
                Ok(0) => break,
                Ok(read) => done += read,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        done
    }

    unsafe extern "C" fn skip(info: *mut c_void, count: i64) -> i64 {
        let file = &mut *(info as *mut File);
        match file.seek(SeekFrom::Current(count)) {
            Ok(_) => count,
            Err(_) => 0,
        }
    }

    unsafe extern "C" fn rewind(info: *mut c_void) {
        let file = &mut *(info as *mut File);
        let _ = file.seek(SeekFrom::Start(0));
    }

    unsafe extern "C" fn release(info: *mut c_void) {
        drop(Box::from_raw(info as *mut File));
    }

    static READING: Reading = Reading { version: 0, get, skip, rewind, release };

    /// The PDF in `file`, from its start, as something the print system
    /// reads a piece at a time. The file is closed when it is done with it.
    fn reader(mut file: File) -> Option<Held> {
        file.seek(SeekFrom::Start(0)).ok()?;
        let info = Box::into_raw(Box::new(file));
        // SAFETY: `info` is a file of our own; the calls above are the only
        // ones that touch it, and `release` frees it exactly once.
        let made = unsafe { CGDataProviderCreateSequential(info.cast(), &READING) };
        if made.is_null() {
            // SAFETY: nothing took the file: it is still ours to free.
            drop(unsafe { Box::from_raw(info) });
            return None;
        }
        Some(Held(made))
    }

    fn string(text: &str) -> Option<Held> {
        // SAFETY: the bytes are valid UTF-8 of the given length and are copied.
        let made = unsafe { CFStringCreateWithBytes(std::ptr::null(), text.as_ptr(), text.len() as isize, UTF8, 0) };
        (!made.is_null()).then_some(Held(made))
    }

    /// The PDF is written, a page at a time, to a file with no name that
    /// the system removes when it is closed; the print system reads it
    /// from there. One page is in memory at a time.
    pub struct Job {
        title: String,
        pdf: Option<Pdf<File>>,
        /// What the reader chose in the print panel (a print info), or 0
        /// for the default printer.
        chosen: usize,
    }

    impl Job {
        fn new(title: &str, chosen: usize) -> Result<Job, Fault> {
            let pdf = tempfile::tempfile().and_then(Pdf::new);
            let mut job = Job { title: title.to_owned(), pdf: None, chosen };
            match pdf {
                Ok(pdf) => job.pdf = Some(pdf),
                Err(_) => {
                    job.forget_choice();
                    return Err(Fault::Failed);
                }
            }
            Ok(job)
        }

        pub fn start(title: &str) -> Result<Job, Fault> {
            Job::new(title, 0)
        }

        pub fn choose(title: &str) -> Result<Job, Fault> {
            let (tell, told) = std::sync::mpsc::channel();
            slint::invoke_from_event_loop(move || {
                let _ = tell.send(panel());
            })
            .map_err(|_| Fault::NoDialog)?;
            let chosen = told.recv().map_err(|_| Fault::NoDialog)??;
            Job::new(title, chosen)
        }

        pub fn page(&mut self, frame: &Frame) -> Result<(), Fault> {
            let jpeg = super::jpeg(frame).ok_or(Fault::Failed)?;
            let pdf = self.pdf.as_mut().ok_or(Fault::Failed)?;
            pdf.page(frame.width, frame.height, &jpeg).map_err(|_| Fault::Failed)
        }

        fn forget_choice(&mut self) {
            if self.chosen != 0 {
                // SAFETY: the print info was copied for this job and is released once.
                unsafe { ask(self.chosen as *mut c_void, c"release") };
                self.chosen = 0;
            }
        }

        /// Gives the PDF to the printer through Core Printing: no program
        /// is started. To the printer and with the settings the reader
        /// chose in the panel, or to the default printer with no window.
        pub fn finish(&mut self) -> Result<(), Fault> {
            let sent = self.send();
            self.forget_choice();
            sent
        }

        fn send(&mut self) -> Result<(), Fault> {
            let pdf = self.pdf.take().filter(|pdf| pdf.pages() > 0).ok_or(Fault::Failed)?;
            let file = pdf.finish().map_err(|_| Fault::Failed)?;
            let (name, mime) = (string(&self.title).ok_or(Fault::Failed)?, string("application/pdf").ok_or(Fault::Failed)?);
            // SAFETY: every pointer handed over was just made or asked for
            // here and is checked; each call's result is checked before the
            // next; what was made here is released by its holder. What a
            // print info hands out stays its own, and a session's printer
            // belongs to the session: neither is released.
            unsafe {
                // Held until the job has gone, when there is no print info.
                let mut made_here = Vec::new();
                let (session, settings, format) = if self.chosen != 0 {
                    let info = self.chosen as *mut c_void;
                    let session = ask(info, c"PMPrintSession") as *const c_void;
                    let settings = ask(info, c"PMPrintSettings") as *const c_void;
                    let format = ask(info, c"PMPageFormat") as *const c_void;
                    if session.is_null() || settings.is_null() || format.is_null() {
                        return Err(Fault::Failed);
                    }
                    (session, settings, format)
                } else {
                    let mut session = std::ptr::null();
                    if PMCreateSession(&mut session) != OK || session.is_null() {
                        return Err(Fault::NoPrinter);
                    }
                    made_here.push(Printing(session));
                    let mut settings = std::ptr::null();
                    if PMCreatePrintSettings(&mut settings) != OK || settings.is_null() {
                        return Err(Fault::Failed);
                    }
                    made_here.push(Printing(settings));
                    let mut format = std::ptr::null();
                    if PMCreatePageFormat(&mut format) != OK || format.is_null() {
                        return Err(Fault::Failed);
                    }
                    made_here.push(Printing(format));
                    if PMSessionDefaultPrintSettings(session, settings) != OK || PMSessionDefaultPageFormat(session, format) != OK {
                        return Err(Fault::Failed);
                    }
                    (session, settings, format)
                };
                let mut printer = std::ptr::null();
                if PMSessionGetCurrentPrinter(session, &mut printer) != OK || printer.is_null() {
                    return Err(Fault::NoPrinter);
                }
                // A job without its name still prints.
                let _ = PMPrintSettingsSetJobName(settings, name.0);
                let provider = reader(file).ok_or(Fault::Failed)?;
                let sent = PMPrinterPrintWithProvider(printer, settings, format, mime.0, provider.0);
                drop(made_here);
                if sent != OK {
                    return Err(Fault::Failed);
                }
            }
            Ok(())
        }

        pub fn abort(&mut self) {
            self.pdf = None;
            self.forget_choice();
        }
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(test)))]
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
    const EXIT_TIMEOUT: Duration = Duration::from_secs(60);
    /// Longer than the longest quick print: the time allowed to draw the
    /// pages, to open the file and draw one last page, and for the print
    /// service to answer, and a minute more. A slow file that runs out of
    /// drawing time still sends the pages it has.
    const JOB_TIMEOUT: Duration = Duration::from_secs(
        crate::viewers::QUICK_PRINT_TIMEOUT.as_secs()
            + crate::viewers::OPEN_TIMEOUT.as_secs()
            + crate::viewers::DRAW_TIMEOUT.as_secs()
            + EXIT_TIMEOUT.as_secs()
            + 60,
    );

    /// The print service, running, with the PDF going down its standard
    /// input a page at a time: no file is written, no shell reads the
    /// job's name, and only one page is held at once.
    pub struct Lp {
        child: Arc<Mutex<Child>>,
        /// Set when the job is over, for the thread that watches the clock.
        over: Arc<AtomicBool>,
        pdf: Option<Pdf<ChildStdin>>,
    }

    impl Lp {
        pub fn start(title: &str) -> Result<Lp, Fault> {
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
            let mut job = Lp { child, over, pdf: None };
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
            if !whole {
                // The end of the PDF did not go through: the print service
                // is stopped before it can queue a broken document.
                self.abort();
                return Err(Fault::Failed);
            }
            self.settle()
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
    /// The pages of a job whose printer is picked in GTK's print dialog.
    /// GTK asks for them one at a time once the reader presses Print, so
    /// they wait in a file with no name, which the system removes when it
    /// is closed: one page is in memory at a time here too.
    #[cfg(target_os = "linux")]
    pub struct Kept {
        file: std::fs::File,
        /// Where each page's JPEG starts, and how long it is.
        pages: Vec<(u64, usize)>,
        end: u64,
    }

    #[cfg(target_os = "linux")]
    impl Kept {
        fn new() -> std::io::Result<Kept> {
            Ok(Kept { file: tempfile::tempfile()?, pages: Vec::new(), end: 0 })
        }

        fn push(&mut self, jpeg: &[u8]) -> std::io::Result<()> {
            use std::io::{Seek, SeekFrom, Write};
            self.file.seek(SeekFrom::Start(self.end))?;
            self.file.write_all(jpeg)?;
            self.pages.push((self.end, jpeg.len()));
            self.end += jpeg.len() as u64;
            Ok(())
        }

        fn page(&mut self, number: usize) -> Option<Vec<u8>> {
            use std::io::{Seek, SeekFrom};
            let (start, length) = *self.pages.get(number)?;
            let mut jpeg = vec![0u8; length];
            self.file.seek(SeekFrom::Start(start)).ok()?;
            self.file.read_exact(&mut jpeg).ok()?;
            Some(jpeg)
        }
    }

    /// GTK's print dialog, then the pages drawn for the printer chosen
    /// there. Runs on GTK's own thread.
    #[cfg(target_os = "linux")]
    fn dialog(title: &str, kept: Kept) -> Result<(), Fault> {
        use gtk::gdk_pixbuf::prelude::*;
        use gtk::prelude::*;
        let count = kept.pages.len() as i32;
        let kept = std::cell::RefCell::new(kept);
        let job = gtk::PrintOperation::new();
        job.set_job_name(title);
        job.set_n_pages(count);
        job.connect_draw_page(move |_, paper, number| {
            let Some(jpeg) = usize::try_from(number).ok().and_then(|number| kept.borrow_mut().page(number)) else { return };
            let loader = gtk::gdk_pixbuf::PixbufLoader::new();
            let read = loader.write(&jpeg);
            let closed = loader.close();
            let (Ok(()), Ok(()), Some(picture)) = (read, closed, loader.pixbuf()) else { return };
            let Some(paint) = paper.cairo_context() else { return };
            let (width, height) = (picture.width() as f64, picture.height() as f64);
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            // As large as fits the paper, at the top, in the middle.
            let fit = (paper.width() / width).min(paper.height() / height);
            paint.translate((paper.width() - width * fit) / 2.0, 0.0);
            paint.scale(fit, fit);
            paint.set_source_pixbuf(&picture, 0.0, 0.0);
            let _ = paint.paint();
        });
        match job.run(gtk::PrintOperationAction::PrintDialog, None::<&gtk::Window>) {
            Ok(gtk::PrintOperationResult::Apply | gtk::PrintOperationResult::InProgress) => Ok(()),
            Ok(gtk::PrintOperationResult::Cancel) => Err(Fault::Cancelled),
            _ => Err(Fault::Failed),
        }
    }

    /// How long GTK's loop may take to start showing the print dialog.
    #[cfg(target_os = "linux")]
    const DIALOG_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

    /// A job for the default printer, through the print service, or for
    /// the printer picked in GTK's dialog.
    pub enum Job {
        Service(Lp),
        #[cfg(target_os = "linux")]
        Dialog { title: String, kept: Option<Kept> },
    }

    impl Job {
        pub fn start(title: &str) -> Result<Job, Fault> {
            Lp::start(title).map(Job::Service)
        }

        /// GTK's dialog is shown by `finish`, once the pages are ready:
        /// GTK draws them as soon as the reader presses Print.
        #[cfg(target_os = "linux")]
        pub fn choose(title: &str) -> Result<Job, Fault> {
            // Without GTK's own loop running nothing would ever show the dialog.
            if !gtk::is_initialized() || !crate::unix::GTK_RUNNING.load(std::sync::atomic::Ordering::Acquire) {
                return Err(Fault::NoDialog);
            }
            let kept = Kept::new().map_err(|_| Fault::Failed)?;
            Ok(Job::Dialog { title: title.to_owned(), kept: Some(kept) })
        }

        #[cfg(not(target_os = "linux"))]
        pub fn choose(_title: &str) -> Result<Job, Fault> {
            Err(Fault::NoDialog)
        }

        pub fn page(&mut self, frame: &Frame) -> Result<(), Fault> {
            match self {
                Job::Service(lp) => lp.page(frame),
                #[cfg(target_os = "linux")]
                Job::Dialog { kept, .. } => {
                    let jpeg = super::jpeg(frame).ok_or(Fault::Failed)?;
                    kept.as_mut().ok_or(Fault::Failed)?.push(&jpeg).map_err(|_| Fault::Failed)
                }
            }
        }

        pub fn finish(&mut self) -> Result<(), Fault> {
            match self {
                Job::Service(lp) => lp.finish(),
                #[cfg(target_os = "linux")]
                Job::Dialog { title, kept } => {
                    let kept = kept.take().filter(|kept| !kept.pages.is_empty()).ok_or(Fault::Failed)?;
                    let title = title.clone();
                    if !crate::unix::GTK_RUNNING.load(std::sync::atomic::Ordering::Acquire) {
                        return Err(Fault::Failed);
                    }
                    let (tell, told) = std::sync::mpsc::channel();
                    gtk::glib::idle_add_once(move || {
                        // First that GTK took the job up, then how it ended.
                        let _ = tell.send(None);
                        let _ = tell.send(Some(dialog(&title, kept)));
                    });
                    // A loop that never takes it up is not waited on for
                    // ever. Once the dialog is open the wait is the
                    // reader's own, and ends with the dialog or with GTK.
                    match told.recv_timeout(DIALOG_WAIT) {
                        Ok(None) => {}
                        _ => return Err(Fault::Failed),
                    }
                    match told.recv() {
                        Ok(Some(done)) => done,
                        _ => Err(Fault::Failed),
                    }
                }
            }
        }

        pub fn abort(&mut self) {
            match self {
                Job::Service(lp) => lp.abort(),
                #[cfg(target_os = "linux")]
                Job::Dialog { kept, .. } => *kept = None,
            }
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

    /// What the Windows print dialog is asked and answers (`PRINTDLGW`).
    #[cfg_attr(target_pointer_width = "32", repr(C, packed))]
    #[cfg_attr(not(target_pointer_width = "32"), repr(C))]
    struct PrintDialog {
        size: u32,
        owner: *mut c_void,
        dev_mode: *mut c_void,
        dev_names: *mut c_void,
        dc: *mut c_void,
        flags: u32,
        from_page: u16,
        to_page: u16,
        min_page: u16,
        max_page: u16,
        copies: u16,
        instance: *mut c_void,
        custom: isize,
        print_hook: *const c_void,
        setup_hook: *const c_void,
        print_template_name: *const u16,
        setup_template_name: *const u16,
        print_template: *mut c_void,
        setup_template: *mut c_void,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn PrintDlgW(dialog: *mut PrintDialog) -> i32;
        fn CommDlgExtendedError() -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalFree(memory: *mut c_void) -> *mut c_void;
    }

    /// No "selection" or page numbers to pick (the pages are pictures), no
    /// "print to file", the printer does the copies, and the answer is a
    /// drawing surface for the printer chosen.
    const DIALOG_FLAGS: u32 = 0x4 | 0x8 | 0x100 | 0x4_0000 | 0x10_0000;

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
            Job::begin(dc, title)
        }

        /// The Windows print dialog; the job goes to the printer picked there.
        pub fn choose(title: &str) -> Result<Job, Fault> {
            // SAFETY: an all-zero dialog request is a valid one; the size
            // and flags are set before the call; what the dialog allocates
            // is freed here, and the surface it returns becomes the job's.
            let dc = unsafe {
                let mut dialog: PrintDialog = std::mem::zeroed();
                dialog.size = std::mem::size_of::<PrintDialog>() as u32;
                // Over Bareed's window, which the reader has just clicked in.
                dialog.owner = GetForegroundWindow();
                dialog.flags = DIALOG_FLAGS;
                let printed = PrintDlgW(&mut dialog) != 0;
                let refused = if printed { 0 } else { CommDlgExtendedError() };
                let (mode, names, dc) = (dialog.dev_mode, dialog.dev_names, dialog.dc);
                if !mode.is_null() {
                    GlobalFree(mode);
                }
                if !names.is_null() {
                    GlobalFree(names);
                }
                if !printed {
                    // No error code: the reader closed the dialog.
                    return Err(match refused {
                        0 => Fault::Cancelled,
                        // PDERR_NODEFAULTPRN, PDERR_NODEVICES
                        0x1008 | 0x1007 => Fault::NoPrinter,
                        _ => Fault::Failed,
                    });
                }
                dc
            };
            if dc.is_null() {
                return Err(Fault::Failed);
            }
            Job::begin(dc, title)
        }

        /// Starts the document on a printer's drawing surface, which is the job's from here.
        fn begin(dc: *mut c_void, title: &str) -> Result<Job, Fault> {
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

    #[test]
    fn only_linux_hands_the_job_to_another_program() {
        let source = include_str!("spool.rs").replace("\r\n", "\n");
        let source = source.as_str();
        let call = ["Command::", "new("].concat();
        assert_eq!(source.matches(&call).count(), 1);
        let at = source.find(&call).unwrap();
        let module = source[..at].rfind("\nmod sys {").unwrap();
        // It is stopped if it hangs, and when the job is called off.
        assert!(source[module..].contains("child.kill()") && source[module..].contains("EXIT_TIMEOUT"));
        // The clock on a whole job runs past the longest quick print, so a
        // slow file still sends the pages it has.
        let clock = source[module..].find("const JOB_TIMEOUT").unwrap();
        let clock = &source[module + clock..];
        let clock = &clock[..clock.find(");").unwrap()];
        for part in ["QUICK_PRINT_TIMEOUT", "OPEN_TIMEOUT", "DRAW_TIMEOUT", "EXIT_TIMEOUT", "+ 60"] {
            assert!(clock.contains(part), "{part}");
        }
        // A PDF whose end was not written is never left with the print service.
        let end = source[module..].find("let whole = pdf.finish().is_ok();").unwrap();
        let end = &source[module + end..];
        assert!(end.find("self.abort();").unwrap() < end.find("self.settle()").unwrap());
        let guard = source[..module].lines().last().unwrap();
        assert_eq!(guard, r#"#[cfg(all(unix, not(target_os = "macos"), not(test)))]"#);
        // The Mac's own printing calls and its own print panel.
        let mac = source.find(r#"#[cfg(all(target_os = "macos", not(test)))]"#).unwrap();
        let mac = &source[mac..module];
        assert!(mac.contains(&["PMPrinterPrint", "WithProvider("].concat()));
        assert!(mac.contains("NSPrintPanel"));
        // The PDF waits in a file with no name; no named file is written.
        assert!(mac.contains("tempfile::tempfile()"));
        for banned in ["std::process", "std::net", "File::create", "fs::write", "NamedTempFile", "NSOpenPanel", "NSWorkspace"] {
            assert!(!mac.contains(banned), "{banned}");
        }
    }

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
