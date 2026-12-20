//! Printing a file's pages. Quick print sends pictures of the pages
//! straight to this computer's default printer, with no window on the way.
//! Print… first shows the system's own print dialog, where the reader
//! picks the printer and its settings: the Windows print dialog, the Mac's
//! print panel, GTK's print dialog on Linux.
//!
//! On Windows the pages are drawn onto the printer through GDI. On macOS
//! and Linux they are put into one PDF of pictures: macOS takes it through
//! its own printing calls (Core Printing), with no other program started;
//! Linux hands it to the print service (`lp`). Either way the printer gets
//! pictures Bareed drew itself: nothing from the file is run, opened or
//! fetched.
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
/// (turned on its side for a picture wider than it is tall). Nothing else
/// is in it: no text, no links, no scripts.
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
pub fn pdf(pages: &[(u32, u32, Vec<u8>)]) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    // Object 1 is the catalogue, 2 the page list; each page then takes
    // three: the page, what it draws, and its picture.
    let mut offsets = vec![0usize; 3 + pages.len() * 3];
    let mut begin = |out: &mut Vec<u8>, id: usize| {
        offsets[id] = out.len();
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
    };
    begin(&mut out, 1);
    out.extend_from_slice(b"<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    begin(&mut out, 2);
    let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 3 + i * 3)).collect();
    out.extend_from_slice(
        format!("<< /Type /Pages /Count {} /Kids [{}] >>\nendobj\n", pages.len(), kids.join(" ")).as_bytes(),
    );
    for (i, (width, height, jpeg)) in pages.iter().enumerate() {
        let (page, content, image) = (3 + i * 3, 4 + i * 3, 5 + i * 3);
        let (w, h) = ((*width).max(1) as f32, (*height).max(1) as f32);
        // A4 in points, with a small margin all round.
        let (paper_w, paper_h) = if w > h { (842.0f32, 595.0f32) } else { (595.0, 842.0) };
        let fit = ((paper_w - 36.0) / w).min((paper_h - 36.0) / h);
        let (draw_w, draw_h) = (w * fit, h * fit);
        let (x, y) = ((paper_w - draw_w) / 2.0, (paper_h - draw_h) / 2.0);
        begin(&mut out, page);
        out.extend_from_slice(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {paper_w} {paper_h}] /Contents {content} 0 R \
/Resources << /XObject << /P {image} 0 R >> >> >>\nendobj\n"
            )
            .as_bytes(),
        );
        let draw = format!("q {draw_w:.2} 0 0 {draw_h:.2} {x:.2} {y:.2} cm /P Do Q\n");
        begin(&mut out, content);
        out.extend_from_slice(format!("<< /Length {} >>\nstream\n{draw}endstream\nendobj\n", draw.len()).as_bytes());
        begin(&mut out, image);
        out.extend_from_slice(
            format!(
                "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB \
/BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
                jpeg.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(jpeg);
        out.extend_from_slice(b"\nendstream\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for offset in &offsets[1..] {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes(),
    );
    out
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
    use super::{Fault, Frame};
    use std::ffi::c_void;

    /// Core Printing's "all is well".
    const OK: i32 = 0;
    /// `kCFStringEncodingUTF8`.
    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(allocator: *const c_void, bytes: *const u8, length: isize, encoding: u32, external: u8) -> *const c_void;
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGDataProviderCreateWithCFData(data: *const c_void) -> *const c_void;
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

    fn string(text: &str) -> Option<Held> {
        // SAFETY: the bytes are valid UTF-8 of the given length and are copied.
        let made = unsafe { CFStringCreateWithBytes(std::ptr::null(), text.as_ptr(), text.len() as isize, UTF8, 0) };
        (!made.is_null()).then_some(Held(made))
    }

    pub struct Job {
        title: String,
        pages: Vec<(u32, u32, Vec<u8>)>,
        /// What the reader chose in the print panel (a print info), or 0
        /// for the default printer.
        chosen: usize,
    }

    impl Job {
        pub fn start(title: &str) -> Result<Job, Fault> {
            Ok(Job { title: title.to_owned(), pages: Vec::new(), chosen: 0 })
        }

        pub fn choose(title: &str) -> Result<Job, Fault> {
            let (tell, told) = std::sync::mpsc::channel();
            slint::invoke_from_event_loop(move || {
                let _ = tell.send(panel());
            })
            .map_err(|_| Fault::NoDialog)?;
            let chosen = told.recv().map_err(|_| Fault::NoDialog)??;
            Ok(Job { title: title.to_owned(), pages: Vec::new(), chosen })
        }

        pub fn page(&mut self, frame: &Frame) -> Result<(), Fault> {
            let jpeg = super::jpeg(frame).ok_or(Fault::Failed)?;
            self.pages.push((frame.width, frame.height, jpeg));
            Ok(())
        }

        fn forget_choice(&mut self) {
            if self.chosen != 0 {
                // SAFETY: the print info was copied for this job and is released once.
                unsafe { ask(self.chosen as *mut c_void, c"release") };
                self.chosen = 0;
            }
        }

        /// Gives the PDF to the printer through Core Printing: no file is
        /// written and no program is started.
        pub fn finish(&mut self) -> Result<(), Fault> {
            let sent = if self.chosen == 0 { self.send_to_default() } else { self.send_to_chosen() };
            self.forget_choice();
            sent
        }

        /// To the printer, with the settings, the reader chose in the panel.
        fn send_to_chosen(&mut self) -> Result<(), Fault> {
            if self.pages.is_empty() {
                return Err(Fault::Failed);
            }
            let document = super::pdf(&self.pages);
            self.pages.clear();
            let (name, mime) = (string(&self.title).ok_or(Fault::Failed)?, string("application/pdf").ok_or(Fault::Failed)?);
            // SAFETY: the print info is this job's; what it hands out stays
            // its own and is not released here; every pointer is checked.
            unsafe {
                let info = self.chosen as *mut c_void;
                let session = ask(info, c"PMPrintSession") as *const c_void;
                let settings = ask(info, c"PMPrintSettings") as *const c_void;
                let format = ask(info, c"PMPageFormat") as *const c_void;
                if session.is_null() || settings.is_null() || format.is_null() {
                    return Err(Fault::Failed);
                }
                let mut printer = std::ptr::null();
                if PMSessionGetCurrentPrinter(session, &mut printer) != OK || printer.is_null() {
                    return Err(Fault::NoPrinter);
                }
                let _ = PMPrintSettingsSetJobName(settings, name.0);
                let data = Held(CFDataCreate(std::ptr::null(), document.as_ptr(), document.len() as isize));
                if data.0.is_null() {
                    return Err(Fault::Failed);
                }
                let provider = Held(CGDataProviderCreateWithCFData(data.0));
                if provider.0.is_null() {
                    return Err(Fault::Failed);
                }
                if PMPrinterPrintWithProvider(printer, settings, format, mime.0, provider.0) != OK {
                    return Err(Fault::Failed);
                }
            }
            Ok(())
        }

        /// To the default printer: no window is shown.
        fn send_to_default(&mut self) -> Result<(), Fault> {
            if self.pages.is_empty() {
                return Err(Fault::Failed);
            }
            let document = super::pdf(&self.pages);
            self.pages.clear();
            let (name, mime) = (string(&self.title).ok_or(Fault::Failed)?, string("application/pdf").ok_or(Fault::Failed)?);
            // SAFETY: every pointer handed over was just made here and is
            // checked; each call's result is checked before the next; what
            // was made is released by its holder. The session's printer
            // belongs to the session and is not released.
            unsafe {
                let mut made = std::ptr::null();
                if PMCreateSession(&mut made) != OK || made.is_null() {
                    return Err(Fault::NoPrinter);
                }
                let session = Printing(made);
                let mut printer = std::ptr::null();
                if PMSessionGetCurrentPrinter(session.0, &mut printer) != OK || printer.is_null() {
                    return Err(Fault::NoPrinter);
                }
                let mut made = std::ptr::null();
                if PMCreatePrintSettings(&mut made) != OK || made.is_null() {
                    return Err(Fault::Failed);
                }
                let settings = Printing(made);
                let mut made = std::ptr::null();
                if PMCreatePageFormat(&mut made) != OK || made.is_null() {
                    return Err(Fault::Failed);
                }
                let format = Printing(made);
                if PMSessionDefaultPrintSettings(session.0, settings.0) != OK || PMSessionDefaultPageFormat(session.0, format.0) != OK {
                    return Err(Fault::Failed);
                }
                // A job without its name still prints.
                let _ = PMPrintSettingsSetJobName(settings.0, name.0);
                let data = Held(CFDataCreate(std::ptr::null(), document.as_ptr(), document.len() as isize));
                if data.0.is_null() {
                    return Err(Fault::Failed);
                }
                let provider = Held(CGDataProviderCreateWithCFData(data.0));
                if provider.0.is_null() {
                    return Err(Fault::Failed);
                }
                if PMPrinterPrintWithProvider(printer, settings.0, format.0, mime.0, provider.0) != OK {
                    return Err(Fault::Failed);
                }
            }
            Ok(())
        }

        pub fn abort(&mut self) {
            self.pages.clear();
            self.forget_choice();
        }
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(test)))]
mod sys {
    use super::{Fault, Frame};
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub struct Job {
        title: String,
        pages: Vec<(u32, u32, Vec<u8>)>,
        /// Show GTK's print dialog instead of using the default printer.
        ask: bool,
    }

    /// GTK's print dialog, then the pages drawn for the printer chosen
    /// there. Runs on GTK's own thread.
    #[cfg(target_os = "linux")]
    fn dialog(title: &str, pages: &[(u32, u32, Vec<u8>)]) -> Result<(), Fault> {
        use gtk::gdk_pixbuf::prelude::*;
        use gtk::prelude::*;
        let mut pictures = Vec::with_capacity(pages.len());
        for (_, _, jpeg) in pages {
            let loader = gtk::gdk_pixbuf::PixbufLoader::new();
            let read = loader.write(jpeg);
            let closed = loader.close();
            match (read, closed, loader.pixbuf()) {
                (Ok(()), Ok(()), Some(picture)) => pictures.push(picture),
                _ => return Err(Fault::Failed),
            }
        }
        let count = pictures.len() as i32;
        let job = gtk::PrintOperation::new();
        job.set_job_name(title);
        job.set_n_pages(count);
        job.connect_draw_page(move |_, paper, number| {
            let Some(picture) = usize::try_from(number).ok().and_then(|number| pictures.get(number)) else { return };
            let Some(paint) = paper.cairo_context() else { return };
            let (width, height) = (picture.width() as f64, picture.height() as f64);
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            // As large as fits the paper, at the top, in the middle.
            let fit = (paper.width() / width).min(paper.height() / height);
            paint.translate((paper.width() - width * fit) / 2.0, 0.0);
            paint.scale(fit, fit);
            paint.set_source_pixbuf(picture, 0.0, 0.0);
            let _ = paint.paint();
        });
        match job.run(gtk::PrintOperationAction::PrintDialog, None::<&gtk::Window>) {
            Ok(gtk::PrintOperationResult::Apply | gtk::PrintOperationResult::InProgress) => Ok(()),
            Ok(gtk::PrintOperationResult::Cancel) => Err(Fault::Cancelled),
            _ => Err(Fault::Failed),
        }
    }

    impl Job {
        pub fn start(title: &str) -> Result<Job, Fault> {
            Ok(Job { title: title.to_owned(), pages: Vec::new(), ask: false })
        }

        /// GTK's dialog is shown by `finish`, once the pages are ready:
        /// GTK draws them as soon as the reader presses Print.
        #[cfg(target_os = "linux")]
        pub fn choose(title: &str) -> Result<Job, Fault> {
            if !gtk::is_initialized() {
                return Err(Fault::NoDialog);
            }
            Ok(Job { title: title.to_owned(), pages: Vec::new(), ask: true })
        }

        #[cfg(not(target_os = "linux"))]
        pub fn choose(_title: &str) -> Result<Job, Fault> {
            Err(Fault::NoDialog)
        }

        pub fn page(&mut self, frame: &Frame) -> Result<(), Fault> {
            let jpeg = super::jpeg(frame).ok_or(Fault::Failed)?;
            self.pages.push((frame.width, frame.height, jpeg));
            Ok(())
        }

        /// Hands the PDF to the print service on its standard input: no
        /// file is written, and no shell reads the job's name.
        pub fn finish(&mut self) -> Result<(), Fault> {
            if self.pages.is_empty() {
                return Err(Fault::Failed);
            }
            #[cfg(target_os = "linux")]
            if self.ask {
                let (title, pages) = (self.title.clone(), std::mem::take(&mut self.pages));
                let (tell, told) = std::sync::mpsc::channel();
                gtk::glib::idle_add_once(move || {
                    let _ = tell.send(dialog(&title, &pages));
                });
                return told.recv().map_err(|_| Fault::Failed)?;
            }
            let _ = self.ask;
            let document = super::pdf(&self.pages);
            self.pages.clear();
            let mut child = Command::new("lp")
                .args(["-s", "-o", "fit-to-page", "-t"])
                .arg(&self.title)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|_| Fault::NoPrinter)?;
            let written = child.stdin.take().map(|mut stdin| stdin.write_all(&document));
            let output = child.wait_with_output().map_err(|_| Fault::Failed)?;
            if output.status.success() && matches!(written, Some(Ok(()))) {
                return Ok(());
            }
            let said = String::from_utf8_lossy(&output.stderr).to_lowercase();
            Err(if said.contains("default destination") || said.contains("no default") {
                Fault::NoPrinter
            } else {
                Fault::Failed
            })
        }

        pub fn abort(&mut self) {
            self.pages.clear();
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
        let source = include_str!("spool.rs");
        let call = ["Command::", "new("].concat();
        assert_eq!(source.matches(&call).count(), 1);
        let at = source.find(&call).unwrap();
        let module = source[..at].rfind("\nmod sys {").unwrap();
        let guard = source[..module].lines().last().unwrap();
        assert_eq!(guard, r#"#[cfg(all(unix, not(target_os = "macos"), not(test)))]"#);
        // The Mac's own printing calls and its own print panel.
        let mac = source.find(r#"#[cfg(all(target_os = "macos", not(test)))]"#).unwrap();
        let mac = &source[mac..module];
        assert!(mac.contains(&["PMPrinterPrint", "WithProvider("].concat()));
        assert!(mac.contains("NSPrintPanel"));
        for banned in ["std::process", "std::fs", "std::net", "NSOpenPanel", "NSWorkspace"] {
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
