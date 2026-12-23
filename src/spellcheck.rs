//! Offline spell checking for compose (English and Arabic; grammar skipped).
//!
//! Text never leaves the computer:
//! - Windows: native COM `ISpellCheckerFactory` / `ISpellChecker` (`windows-sys`).
//! - macOS: native `NSSpellChecker` (`objc2-app-kit`).
//! - Linux: pure-Rust MPL-2.0 reader for OS-installed Hunspell/MySpell `.dic`/`.aff`
//!   dictionaries (`/usr/share/hunspell`, `/usr/share/myspell`, `$HOME/.local/share/hunspell`).
//!   Zero GPL/AGPL/LGPL dependencies.

#![allow(dead_code)]

use crate::rich_editor::layout::BlockMisspelling;
use crate::rich_editor::{RichDocument, OBJECT_REPLACEMENT};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// Proofing language mode selectable in the compose toolbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpellLang {
    /// Detect script per word: Arabic words checked with Arabic, Latin with English.
    #[default]
    Auto,
    English,
    Arabic,
    Off,
}

impl SpellLang {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::English => "en",
            Self::Arabic => "ar",
            Self::Off => "off",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "en" => Self::English,
            "ar" => Self::Arabic,
            "off" => Self::Off,
            _ => Self::Auto,
        }
    }
}

/// One misspelled word within a block or text slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Misspelling {
    pub start: usize,
    pub end: usize,
    pub word: String,
    pub lang: &'static str,
}

/// Backend abstraction so OS checkers and in-memory test dictionaries share one engine.
pub trait SpellBackend: Send {
    fn has_language(&mut self, lang: &str) -> bool;
    fn check_word(&mut self, word: &str, lang: &str) -> bool;
    fn suggest(&mut self, word: &str, lang: &str, limit: usize) -> Vec<String>;
    fn add_word(&mut self, _word: &str, _lang: &str) {}
}

/// Complete offline spell engine handling script detection, URL/email/code filtering,
/// per-session ignored words, and user-added words.
pub struct SpellEngine<B: SpellBackend = PlatformBackend> {
    backend: B,
    ignored: HashSet<String>,
    added: HashSet<String>,
}

impl SpellEngine<PlatformBackend> {
    pub fn system() -> Self {
        Self::with_backend(PlatformBackend::new())
    }
}

impl<B: SpellBackend> SpellEngine<B> {
    pub fn with_backend(backend: B) -> Self {
        Self {
            backend,
            ignored: HashSet::new(),
            added: HashSet::new(),
        }
    }

    pub fn ignore_word(&mut self, word: &str) {
        let norm = normalize_word(word);
        if !norm.is_empty() {
            self.ignored.insert(norm);
        }
    }

    pub fn add_word(&mut self, word: &str, lang: SpellLang) {
        let norm = normalize_word(word);
        if norm.is_empty() {
            return;
        }
        self.added.insert(norm);
        let code = resolve_word_lang(word, lang);
        if let Some(code) = code {
            self.backend.add_word(word, code);
        }
    }

    pub fn is_known_custom(&self, word: &str) -> bool {
        let norm = normalize_word(word);
        self.ignored.contains(&norm) || self.added.contains(&norm)
    }

    /// Checks a plain text string and returns UTF-8 byte ranges of misspelled words.
    pub fn check_text(&mut self, text: &str, lang: SpellLang) -> Vec<Misspelling> {
        if lang == SpellLang::Off || text.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (start, end, word) in extract_checkable_words(text) {
            if self.is_known_custom(word) {
                continue;
            }
            let Some(code) = resolve_word_lang(word, lang) else {
                continue;
            };
            if !self.backend.has_language(code) {
                continue;
            }
            if !self.backend.check_word(word, code) {
                out.push(Misspelling {
                    start,
                    end,
                    word: word.to_owned(),
                    lang: code,
                });
            }
        }
        out
    }

    /// Checks an entire `RichDocument`, automatically skipping `CodeBlock`, inline `code`,
    /// links, and inline picture placeholders.
    pub fn check_document(&mut self, doc: &RichDocument, lang: SpellLang) -> Vec<BlockMisspelling> {
        if lang == SpellLang::Off {
            return Vec::new();
        }
        let snap = doc.spell_snapshot();
        self.check_snapshot(&snap, lang)
    }

    /// Checks a lightweight [`crate::rich_editor::SpellBlockSnapshot`] slice without
    /// cloning undo/redo history or full rich-style metadata.
    pub fn check_snapshot(
        &mut self,
        blocks: &[crate::rich_editor::SpellBlockSnapshot],
        lang: SpellLang,
    ) -> Vec<BlockMisspelling> {
        if lang == SpellLang::Off {
            return Vec::new();
        }
        let mut out = Vec::new();
        for blk in blocks {
            if blk.text.is_empty() {
                continue;
            }
            for miss in self.check_text(&blk.text, lang) {
                let skipped = blk
                    .skip_ranges
                    .iter()
                    .any(|&(s, e)| s < miss.end && e > miss.start);
                if !skipped {
                    out.push(BlockMisspelling {
                        block: blk.block,
                        start: miss.start,
                        end: miss.end,
                        word: miss.word,
                    });
                }
            }
        }
        out
    }

    /// Returns up to `limit` offline spelling suggestions for `word`.
    pub fn suggest(&mut self, word: &str, lang: SpellLang, limit: usize) -> Vec<String> {
        let Some(code) = resolve_word_lang(word, lang) else {
            return Vec::new();
        };
        if !self.backend.has_language(code) {
            return Vec::new();
        }
        self.backend.suggest(word, code, limit)
    }

    /// Reports which proofing languages (`"en"`, `"ar"`) are available on this machine.
    pub fn available_languages(&mut self) -> Vec<&'static str> {
        let mut langs = Vec::new();
        if self.backend.has_language("en") {
            langs.push("en");
        }
        if self.backend.has_language("ar") {
            langs.push("ar");
        }
        langs
    }
}

type SpellJob<B> = Box<dyn FnOnce(&mut SpellEngine<B>) + Send>;

struct SpellQueue<B: SpellBackend + Send + 'static> {
    /// Reliable FIFO queue for Add, Ignore, and Suggest commands (never overwritten).
    commands: std::collections::VecDeque<SpellJob<B>>,
    /// Per-session coalesced document checks so one draft never overwrites another
    /// draft's check and never drops a pending command.
    doc_checks: std::collections::HashMap<u64, SpellJob<B>>,
    doc_order: std::collections::VecDeque<u64>,
}

impl<B: SpellBackend + Send + 'static> Default for SpellQueue<B> {
    fn default() -> Self {
        Self {
            commands: std::collections::VecDeque::new(),
            doc_checks: std::collections::HashMap::new(),
            doc_order: std::collections::VecDeque::new(),
        }
    }
}

/// How long dropping a [`SpellWorker`] waits for its thread.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Dedicated background spell-check worker thread.
///
/// Reliable commands (`Add`, `Ignore`, `Suggest`) run in FIFO order before any
/// coalesced per-session document check, ensuring mutations are never dropped
/// and concurrent drafts never cancel each other's checks.
pub struct SpellWorker<B: SpellBackend + Send + 'static = PlatformBackend> {
    queue: Arc<Mutex<SpellQueue<B>>>,
    wake: Option<std::sync::mpsc::SyncSender<()>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl<B: SpellBackend + Send + 'static> Drop for SpellWorker<B> {
    /// Lets the worker finish what is queued, such as a word being added to
    /// the dictionary, but never waits long for a stalled system checker.
    fn drop(&mut self) {
        self.wake.take();
        if let Some(handle) = self.handle.take() {
            let started = std::time::Instant::now();
            while !handle.is_finished() {
                if started.elapsed() >= STOP_WAIT {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let _ = handle.join();
        }
    }
}

impl Default for SpellWorker<PlatformBackend> {
    fn default() -> Self {
        Self::new()
    }
}

impl SpellWorker<PlatformBackend> {
    pub fn new() -> Self {
        Self::with_engine_factory(SpellEngine::system)
    }
}

impl<B: SpellBackend + Send + 'static> SpellWorker<B> {
    #[cfg(test)]
    pub(crate) fn with_engine(engine: SpellEngine<B>) -> Self {
        let cell = std::sync::Mutex::new(Some(engine));
        Self::with_engine_factory(move || cell.lock().unwrap().take().unwrap())
    }

    fn with_engine_factory(make_engine: impl FnOnce() -> SpellEngine<B> + Send + 'static) -> Self {
        let queue = Arc::new(Mutex::new(SpellQueue::<B>::default()));
        let slot = queue.clone();
        let (wake, rx) = std::sync::mpsc::sync_channel(1);
        let handle = std::thread::Builder::new()
            .name("bareed-spellcheck".into())
            .spawn(move || {
                let mut make_engine = Some(make_engine);
                let mut engine: Option<SpellEngine<B>> = None;
                while rx.recv().is_ok() {
                    loop {
                        let next_job = {
                            let mut q = slot.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(cmd) = q.commands.pop_front() {
                                Some(cmd)
                            } else {
                                let mut found = None;
                                while let Some(sid) = q.doc_order.pop_front() {
                                    if let Some(job) = q.doc_checks.remove(&sid) {
                                        found = Some(job);
                                        break;
                                    }
                                }
                                found
                            }
                        };
                        let Some(job) = next_job else { break };
                        let eng = engine.get_or_insert_with(|| {
                            (make_engine.take().expect("engine factory called once"))()
                        });
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            job(eng);
                        }));
                    }
                }
            })
            .expect("spawn spellcheck worker");
        Self {
            queue,
            wake: Some(wake),
            handle: Some(handle),
        }
    }

    /// Enqueues a reliable command (`Add`, `Ignore`, `Suggest`) that is never dropped.
    pub fn enqueue_command(&self, job: impl FnOnce(&mut SpellEngine<B>) + Send + 'static) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .commands
            .push_back(Box::new(job));
        if let Some(wake) = &self.wake {
            let _ = wake.try_send(());
        }
    }

    /// Coalesces a document check for `session_id` without disturbing other sessions
    /// or any queued commands.
    pub fn enqueue_doc_check(
        &self,
        session_id: u64,
        job: impl FnOnce(&mut SpellEngine<B>) + Send + 'static,
    ) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let is_new = q.doc_checks.insert(session_id, Box::new(job)).is_none();
        if is_new {
            q.doc_order.push_back(session_id);
        }
        drop(q);
        if let Some(wake) = &self.wake {
            let _ = wake.try_send(());
        }
    }

    /// Drops any pending document check for a closed session.
    pub fn cancel_session(&self, session_id: u64) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .doc_checks
            .remove(&session_id);
    }

    /// Legacy alias routing to the reliable command queue.
    #[allow(dead_code)]
    pub fn request(&self, job: impl FnOnce(&mut SpellEngine<B>) + Send + 'static) {
        self.enqueue_command(job);
    }
}

// ---------------------------------------------------------------------------
// Script detection, tokenization, and UTF-16 offset conversion
// ---------------------------------------------------------------------------

fn normalize_word(word: &str) -> String {
    word.trim().to_lowercase()
}

fn is_arabic_char(c: char) -> bool {
    matches!(
        c as u32,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
    )
}

fn is_arabic_letter_or_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0621..=0x063A | 0x0640..=0x065F | 0x0670..=0x06D3 | 0x06D5..=0x06ED
    )
}

fn resolve_word_lang(word: &str, mode: SpellLang) -> Option<&'static str> {
    let has_ar = word.chars().any(is_arabic_letter_or_mark);
    let has_latin = word.chars().any(|c| c.is_ascii_alphabetic());
    match mode {
        SpellLang::Off => None,
        SpellLang::English => has_latin.then_some("en"),
        SpellLang::Arabic => has_ar.then_some("ar"),
        SpellLang::Auto => {
            if has_ar && !has_latin {
                Some("ar")
            } else if has_latin && !has_ar {
                Some("en")
            } else {
                None
            }
        }
    }
}

/// Extracts `(start_byte, end_byte, word)` tokens from `text`, skipping URLs,
/// email addresses, pure numbers, single-character tokens, and `\u{FFFC}`.
pub fn extract_checkable_words(text: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let bytes = text.as_bytes();
    while i < bytes.len() {
        while i < bytes.len() {
            let ch = text[i..].chars().next().unwrap();
            if !ch.is_whitespace() && ch != OBJECT_REPLACEMENT {
                break;
            }
            i += ch.len_utf8();
        }
        if i >= bytes.len() {
            break;
        }
        let tok_start = i;
        while i < bytes.len() {
            let ch = text[i..].chars().next().unwrap();
            if ch.is_whitespace() || ch == OBJECT_REPLACEMENT {
                break;
            }
            i += ch.len_utf8();
        }
        let tok = &text[tok_start..i];
        let lower = tok.to_ascii_lowercase();
        // Skip URLs and email addresses completely.
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
            || lower.starts_with("www.")
            || tok.contains('@')
            || tok.contains("://")
        {
            continue;
        }
        // Split token further on non-word punctuation (keeping internal apostrophes for English).
        let mut sub_start: Option<usize> = None;
        for (rel, ch) in tok.char_indices() {
            let is_word_ch = ch.is_alphabetic()
                || is_arabic_letter_or_mark(ch)
                || (ch == '\'' || ch == '\u{2019}');
            if is_word_ch {
                if sub_start.is_none() {
                    sub_start = Some(rel);
                }
            } else if let Some(s) = sub_start.take() {
                push_cleaned_word(text, tok_start + s, tok_start + rel, &mut out);
            }
        }
        if let Some(s) = sub_start {
            push_cleaned_word(text, tok_start + s, tok_start + tok.len(), &mut out);
        }
    }
    out
}

fn push_cleaned_word<'a>(
    full: &'a str,
    mut start: usize,
    mut end: usize,
    out: &mut Vec<(usize, usize, &'a str)>,
) {
    while start < end {
        let ch = full[start..end].chars().next().unwrap();
        if ch == '\'' || ch == '\u{2019}' {
            start += ch.len_utf8();
        } else {
            break;
        }
    }
    while start < end {
        let ch = full[start..end].chars().next_back().unwrap();
        if ch == '\'' || ch == '\u{2019}' {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    if start >= end {
        return;
    }
    let word = &full[start..end];
    // Skip single-character words, all-caps acronyms (<=5 chars), and tokens with digits.
    let letter_count = word
        .chars()
        .filter(|c| c.is_alphabetic() || is_arabic_char(*c))
        .count();
    if letter_count < 2 || word.chars().any(char::is_numeric) {
        return;
    }
    if word.chars().all(|c| c.is_ascii_uppercase()) && word.len() <= 5 {
        return;
    }
    out.push((start, end, word));
}

/// Converts a UTF-16 `(start, len)` span into a UTF-8 `(start_byte, end_byte)` range.
pub fn utf16_range_to_utf8(text: &str, start_u16: usize, len_u16: usize) -> Option<(usize, usize)> {
    let end_u16 = start_u16.checked_add(len_u16)?;
    let mut cur_u16 = 0usize;
    let mut start_byte = None;
    let mut end_byte = None;
    for (idx, ch) in text.char_indices() {
        if cur_u16 == start_u16 && start_byte.is_none() {
            start_byte = Some(idx);
        }
        cur_u16 += ch.len_utf16();
        if cur_u16 == end_u16 {
            end_byte = Some(idx + ch.len_utf8());
            break;
        }
    }
    if start_u16 == cur_u16 && start_byte.is_none() {
        start_byte = Some(text.len());
    }
    if end_u16 == cur_u16 && end_byte.is_none() {
        end_byte = Some(text.len());
    }
    Some((start_byte?, end_byte?))
}

// ---------------------------------------------------------------------------
// Windows backend: native COM ISpellCheckerFactory / ISpellChecker
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win_backend {
    use super::SpellBackend;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};
    use windows_sys::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };

    // Official Microsoft Spell Checking API CLSID/IID from spellcheck.h (Windows 8+).
    const CLSID_SPELL_CHECKER_FACTORY: GUID = GUID::from_u128(0x7AB36653_1796_484B_BDFA_E74F1DB7C1DC);
    const IID_ISPELL_CHECKER_FACTORY: GUID = GUID::from_u128(0x8E018A9D_2415_4677_BF08_794EA61F94BB);

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct ISpellCheckerFactoryVtbl {
        base: IUnknownVtbl,
        get_supported_languages: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
        is_supported: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut i32) -> HRESULT,
        create_spell_checker: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct ISpellCheckerVtbl {
        base: IUnknownVtbl,
        get_language_tag: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
        check: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HRESULT,
        suggest: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HRESULT,
        add: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
        ignore: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    }

    #[repr(C)]
    struct IEnumSpellingErrorVtbl {
        base: IUnknownVtbl,
        next: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct IEnumStringVtbl {
        base: IUnknownVtbl,
        next: unsafe extern "system" fn(*mut c_void, u32, *mut PWSTR, *mut u32) -> HRESULT,
    }

    struct ComPtr(*mut c_void);

    impl ComPtr {
        unsafe fn release(&mut self) {
            if !self.0.is_null() {
                let vtbl = *(self.0 as *const *const IUnknownVtbl);
                ((*vtbl).release)(self.0);
                self.0 = std::ptr::null_mut();
            }
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            unsafe { self.release() };
        }
    }

    // COM pointers are owned exclusively by the dedicated spell-check worker thread.
    unsafe impl Send for ComPtr {}

    pub struct PlatformBackend {
        com_inited: bool,
        factory: Option<ComPtr>,
        checkers: HashMap<String, Option<ComPtr>>,
    }

    impl Drop for PlatformBackend {
        fn drop(&mut self) {
            self.checkers.clear();
            self.factory = None;
            if self.com_inited {
                unsafe { CoUninitialize() };
            }
        }
    }

    impl PlatformBackend {
        pub fn new() -> Self {
            let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            // S_OK (0) or S_FALSE (1) means we balance with CoUninitialize; RPC_E_CHANGED_MODE means already initialized.
            let com_inited = hr == 0 || hr == 1;
            let mut factory_ptr: *mut c_void = std::ptr::null_mut();
            let factory = unsafe {
                if CoCreateInstance(
                    &CLSID_SPELL_CHECKER_FACTORY,
                    std::ptr::null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IID_ISPELL_CHECKER_FACTORY,
                    &mut factory_ptr,
                ) == 0
                    && !factory_ptr.is_null()
                {
                    Some(ComPtr(factory_ptr))
                } else {
                    None
                }
            };
            Self {
                com_inited,
                factory,
                checkers: HashMap::new(),
            }
        }

        fn checker_for(&mut self, lang: &str) -> Option<*mut c_void> {
            if let Some(cached) = self.checkers.get(lang) {
                return cached.as_ref().map(|p| p.0);
            }
            let candidates: &[&str] = match lang {
                "en" => &["en-US", "en-GB", "en"],
                "ar" => &["ar-SA", "ar-EG", "ar-AE", "ar-JO", "ar"],
                other => &[other],
            };
            let mut found = None;
            if let Some(factory) = &self.factory {
                unsafe {
                    let vtbl = *(factory.0 as *const *const ISpellCheckerFactoryVtbl);
                    for tag in candidates {
                        let wide = to_wide(tag);
                        let mut supported: i32 = 0;
                        if ((*vtbl).is_supported)(factory.0, wide.as_ptr(), &mut supported) == 0
                            && supported != 0
                        {
                            let mut checker: *mut c_void = std::ptr::null_mut();
                            if ((*vtbl).create_spell_checker)(factory.0, wide.as_ptr(), &mut checker)
                                == 0
                                && !checker.is_null()
                            {
                                found = Some(ComPtr(checker));
                                break;
                            }
                        }
                    }
                }
            }
            let ptr = found.as_ref().map(|p| p.0);
            self.checkers.insert(lang.to_owned(), found);
            ptr
        }
    }

    impl SpellBackend for PlatformBackend {
        fn has_language(&mut self, lang: &str) -> bool {
            self.checker_for(lang).is_some()
        }

        fn check_word(&mut self, word: &str, lang: &str) -> bool {
            let Some(checker) = self.checker_for(lang) else {
                return true;
            };
            let wide = to_wide(word);
            unsafe {
                let vtbl = *(checker as *const *const ISpellCheckerVtbl);
                let mut enum_ptr: *mut c_void = std::ptr::null_mut();
                if ((*vtbl).check)(checker, wide.as_ptr(), &mut enum_ptr) != 0 || enum_ptr.is_null()
                {
                    return true;
                }
                let _enum_guard = ComPtr(enum_ptr);
                let evtbl = *(enum_ptr as *const *const IEnumSpellingErrorVtbl);
                let mut err_ptr: *mut c_void = std::ptr::null_mut();
                let hr = ((*evtbl).next)(enum_ptr, &mut err_ptr);
                if hr == 0 && !err_ptr.is_null() {
                    let _err_guard = ComPtr(err_ptr);
                    return false;
                }
                true
            }
        }

        fn suggest(&mut self, word: &str, lang: &str, limit: usize) -> Vec<String> {
            let Some(checker) = self.checker_for(lang) else {
                return Vec::new();
            };
            let wide = to_wide(word);
            let mut out = Vec::new();
            unsafe {
                let vtbl = *(checker as *const *const ISpellCheckerVtbl);
                let mut enum_ptr: *mut c_void = std::ptr::null_mut();
                if ((*vtbl).suggest)(checker, wide.as_ptr(), &mut enum_ptr) != 0
                    || enum_ptr.is_null()
                {
                    return out;
                }
                let _enum_guard = ComPtr(enum_ptr);
                let evtbl = *(enum_ptr as *const *const IEnumStringVtbl);
                while out.len() < limit {
                    let mut raw_str: PWSTR = std::ptr::null_mut();
                    let mut fetched: u32 = 0;
                    let hr = ((*evtbl).next)(enum_ptr, 1, &mut raw_str, &mut fetched);
                    if hr != 0 || fetched == 0 || raw_str.is_null() {
                        break;
                    }
                    let s = from_wide(raw_str);
                    CoTaskMemFree(raw_str.cast());
                    if !s.is_empty() && !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
            out
        }

        fn add_word(&mut self, word: &str, lang: &str) {
            let Some(checker) = self.checker_for(lang) else {
                return;
            };
            let wide = to_wide(word);
            unsafe {
                let vtbl = *(checker as *const *const ISpellCheckerVtbl);
                let _ = ((*vtbl).add)(checker, wide.as_ptr());
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn from_wide(ptr: PWSTR) -> String {
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

#[cfg(windows)]
pub use win_backend::PlatformBackend;

// ---------------------------------------------------------------------------
// macOS backend: native NSSpellChecker via objc2-app-kit
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod mac_backend {
    use super::SpellBackend;
    use objc2_app_kit::NSSpellChecker;
    use objc2_foundation::{NSRange, NSString};
    use std::collections::HashMap;

    pub struct PlatformBackend {
        tag: isize,
        resolved: HashMap<String, Option<String>>,
    }

    impl PlatformBackend {
        pub fn new() -> Self {
            Self {
                tag: NSSpellChecker::uniqueSpellDocumentTag(),
                resolved: HashMap::new(),
            }
        }

        fn resolve_lang(&mut self, lang: &str) -> Option<String> {
            if let Some(cached) = self.resolved.get(lang) {
                return cached.clone();
            }
            let checker = NSSpellChecker::sharedSpellChecker();
            let avail = checker.availableLanguages();
            let mut list = Vec::new();
            for item in avail.iter() {
                list.push(item.to_string());
            }
            let prefixes: &[&str] = match lang {
                "en" => &["en_US", "en_GB", "en"],
                "ar" => &["ar", "ar_SA", "ar_EG"],
                other => &[other],
            };
            let found = prefixes
                .iter()
                .find_map(|p| {
                    list.iter()
                        .find(|a| a.eq_ignore_ascii_case(p) || a.starts_with(&format!("{p}_")))
                        .cloned()
                });
            self.resolved.insert(lang.to_owned(), found.clone());
            found
        }
    }

    impl Drop for PlatformBackend {
        fn drop(&mut self) {
            let checker = NSSpellChecker::sharedSpellChecker();
            checker.closeSpellDocumentWithTag(self.tag);
        }
    }

    impl SpellBackend for PlatformBackend {
        fn has_language(&mut self, lang: &str) -> bool {
            self.resolve_lang(lang).is_some()
        }

        fn check_word(&mut self, word: &str, lang: &str) -> bool {
            let Some(mac_lang) = self.resolve_lang(lang) else {
                return true;
            };
            let checker = NSSpellChecker::sharedSpellChecker();
            let ns_word = NSString::from_str(word);
            let ns_lang = NSString::from_str(&mac_lang);
            let range = unsafe {
                checker.checkSpellingOfString_startingAt_language_wrap_inSpellDocumentWithTag_wordCount(
                    &ns_word,
                    0,
                    Some(&ns_lang),
                    false,
                    self.tag,
                    std::ptr::null_mut(),
                )
            };
            range.length == 0
        }

        fn suggest(&mut self, word: &str, lang: &str, limit: usize) -> Vec<String> {
            let Some(mac_lang) = self.resolve_lang(lang) else {
                return Vec::new();
            };
            let checker = NSSpellChecker::sharedSpellChecker();
            let ns_word = NSString::from_str(word);
            let ns_lang = NSString::from_str(&mac_lang);
            let range = NSRange::new(0, ns_word.length());
            let Some(guesses) = checker
                .guessesForWordRange_inString_language_inSpellDocumentWithTag(
                    range,
                    &ns_word,
                    Some(&ns_lang),
                    self.tag,
                )
            else {
                return Vec::new();
            };
            guesses
                .iter()
                .take(limit)
                .map(|s| s.to_string())
                .collect()
        }

        fn add_word(&mut self, word: &str, _lang: &str) {
            let checker = NSSpellChecker::sharedSpellChecker();
            checker.learnWord(&NSString::from_str(word));
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac_backend::PlatformBackend;

// ---------------------------------------------------------------------------
// Linux backend: pure-Rust MPL-2.0 reader for OS-installed Hunspell .dic/.aff
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "linux", test))]
pub mod dict_backend {
    #[cfg(target_os = "linux")]
    use super::SpellBackend;
    use std::collections::{HashMap, HashSet};
    use std::path::Path;
    #[cfg(target_os = "linux")]
    use std::path::PathBuf;

    #[derive(Clone, Debug)]
    struct AffixRule {
        strip: String,
        add: String,
        cond_suffix: String,
    }

    /// Hard upper bounds on dictionary file size, rule count, and expansion size
    /// so malformed or giant system dictionaries cannot exhaust memory.
    pub const MAX_DIC_BYTES: usize = 16 * 1024 * 1024;
    pub const MAX_AFF_BYTES: usize = 2 * 1024 * 1024;
    pub const MAX_AFFIX_RULES: usize = 8_192;
    pub const MAX_DICT_WORDS: usize = 500_000;
    pub const MAX_EXPANSIONS_PER_WORD: usize = 64;

    /// Lightweight pure-Rust dictionary loaded from standard Hunspell/MySpell `.dic`/`.aff` files.
    #[derive(Default)]
    pub struct HunspellDict {
        words: HashSet<String>,
        by_len: HashMap<usize, Vec<String>>,
    }

    impl HunspellDict {
        pub fn from_dic_aff(dic_bytes: &[u8], aff_bytes: Option<&[u8]>) -> Self {
            Self::from_dic_aff_bounded(
                dic_bytes,
                aff_bytes,
                MAX_DIC_BYTES,
                MAX_AFF_BYTES,
                MAX_AFFIX_RULES,
                MAX_DICT_WORDS,
                MAX_EXPANSIONS_PER_WORD,
            )
        }

        pub fn from_dic_aff_bounded(
            dic_bytes: &[u8],
            aff_bytes: Option<&[u8]>,
            max_dic_bytes: usize,
            max_aff_bytes: usize,
            max_rules: usize,
            max_words: usize,
            max_expansions_per_word: usize,
        ) -> Self {
            let dic_slice = &dic_bytes[..dic_bytes.len().min(max_dic_bytes)];
            let aff_slice = aff_bytes.map(|b| &b[..b.len().min(max_aff_bytes)]);
            let encoding = aff_slice
                .and_then(detect_set_encoding)
                .unwrap_or(encoding_rs::UTF_8);
            let (dic_text, _, _) = encoding.decode(dic_slice);
            let aff_text = aff_slice.map(|b| encoding.decode(b).0.into_owned());

            let (sfx, pfx) = aff_text
                .as_deref()
                .map(|t| parse_affix_rules(t, max_rules))
                .unwrap_or_default();

            let mut words = HashSet::new();
            let mut lines = dic_text.lines();
            // First line is typically the word count.
            if let Some(first) = lines.next() {
                if first.trim().parse::<usize>().is_err() {
                    insert_dic_entry(first, &sfx, &pfx, &mut words, max_words, max_expansions_per_word);
                }
            }
            for line in lines {
                if words.len() >= max_words {
                    break;
                }
                insert_dic_entry(line, &sfx, &pfx, &mut words, max_words, max_expansions_per_word);
            }

            let mut by_len: HashMap<usize, Vec<String>> = HashMap::new();
            for w in &words {
                let len = w.chars().count();
                by_len.entry(len).or_default().push(w.clone());
            }
            Self { words, by_len }
        }

        pub fn word_count(&self) -> usize {
            self.words.len()
        }

        pub fn load_from_path(dic_path: &Path) -> Option<Self> {
            use std::io::Read;
            let mut dic_bytes = Vec::new();
            std::fs::File::open(dic_path)
                .ok()?
                .take(MAX_DIC_BYTES as u64)
                .read_to_end(&mut dic_bytes)
                .ok()?;
            let aff_path = dic_path.with_extension("aff");
            let aff_bytes = std::fs::File::open(&aff_path).ok().and_then(|f| {
                let mut buf = Vec::new();
                f.take(MAX_AFF_BYTES as u64).read_to_end(&mut buf).ok()?;
                Some(buf)
            });
            Some(Self::from_dic_aff(&dic_bytes, aff_bytes.as_deref()))
        }

        pub fn contains(&self, word: &str) -> bool {
            let trimmed = word.trim();
            if self.words.contains(trimmed) {
                return true;
            }
            let lower = trimmed.to_lowercase();
            self.words.contains(&lower)
        }

        pub fn suggest(&self, word: &str, limit: usize) -> Vec<String> {
            let query = word.to_lowercase();
            let q_chars: Vec<char> = query.chars().collect();
            let q_len = q_chars.len();
            if q_len == 0 || limit == 0 {
                return Vec::new();
            }
            let min_len = q_len.saturating_sub(2).max(1);
            let max_len = q_len + 2;
            let mut scored: Vec<(usize, &str)> = Vec::new();
            for len in min_len..=max_len {
                if let Some(bucket) = self.by_len.get(&len) {
                    for cand in bucket {
                        let d = damerau_levenshtein(&q_chars, cand);
                        if d <= 2 {
                            scored.push((d, cand.as_str()));
                        }
                    }
                }
            }
            scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
            scored.dedup_by(|a, b| a.1 == b.1);
            scored
                .into_iter()
                .take(limit)
                .map(|(_, w)| w.to_owned())
                .collect()
        }

        pub fn add(&mut self, word: &str) {
            let w = word.trim().to_lowercase();
            if !w.is_empty() && self.words.insert(w.clone()) {
                let len = w.chars().count();
                self.by_len.entry(len).or_default().push(w);
            }
        }
    }

    fn detect_set_encoding(aff: &[u8]) -> Option<&'static encoding_rs::Encoding> {
        let preview = String::from_utf8_lossy(&aff[..aff.len().min(4096)]);
        for line in preview.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 && parts[0] == "SET" {
                return encoding_rs::Encoding::for_label(parts[1].as_bytes());
            }
        }
        None
    }

    fn parse_affix_rules(
        aff: &str,
        max_rules: usize,
    ) -> (HashMap<char, Vec<AffixRule>>, HashMap<char, Vec<AffixRule>>) {
        let mut sfx: HashMap<char, Vec<AffixRule>> = HashMap::new();
        let mut pfx: HashMap<char, Vec<AffixRule>> = HashMap::new();
        let mut total_rules = 0usize;
        for line in aff.lines() {
            if total_rules >= max_rules {
                break;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 5 {
                continue;
            }
            let is_sfx = parts[0] == "SFX";
            let is_pfx = parts[0] == "PFX";
            if !is_sfx && !is_pfx {
                continue;
            }
            let Some(flag) = parts[1].chars().next() else {
                continue;
            };
            if parts[1].chars().count() != 1 {
                continue;
            }
            // Header lines look like `SFX S Y 4` (second field is Y/N).
            if parts[2] == "Y" || parts[2] == "N" {
                continue;
            }
            let strip = if parts[2] == "0" {
                String::new()
            } else {
                parts[2].to_owned()
            };
            let add = if parts[3] == "0" {
                String::new()
            } else {
                parts[3].split('/').next().unwrap_or("").to_owned()
            };
            let cond = parts[4];
            let cond_suffix = if cond == "." || cond.contains(['[', ']', '^']) {
                String::new()
            } else {
                cond.to_owned()
            };
            let rule = AffixRule {
                strip,
                add,
                cond_suffix,
            };
            if is_sfx {
                sfx.entry(flag).or_default().push(rule);
            } else {
                pfx.entry(flag).or_default().push(rule);
            }
            total_rules += 1;
        }
        (sfx, pfx)
    }

    fn insert_dic_entry(
        line: &str,
        sfx: &HashMap<char, Vec<AffixRule>>,
        pfx: &HashMap<char, Vec<AffixRule>>,
        words: &mut HashSet<String>,
        max_words: usize,
        max_expansions_per_word: usize,
    ) {
        if words.len() >= max_words {
            return;
        }
        let entry = line.split_whitespace().next().unwrap_or("").trim();
        if entry.is_empty() || entry.starts_with('#') {
            return;
        }
        let (stem, flags) = match entry.split_once('/') {
            Some((s, f)) => (s, f),
            None => (entry, ""),
        };
        if stem.is_empty() {
            return;
        }
        let lower_stem = stem.to_lowercase();
        words.insert(stem.to_owned());
        if words.len() < max_words {
            words.insert(lower_stem.clone());
        }

        let mut expanded = 0usize;
        for flag in flags.chars() {
            if words.len() >= max_words || expanded >= max_expansions_per_word {
                break;
            }
            if let Some(rules) = sfx.get(&flag) {
                for r in rules {
                    if words.len() >= max_words || expanded >= max_expansions_per_word {
                        break;
                    }
                    if !r.cond_suffix.is_empty() && !stem.ends_with(&r.cond_suffix) {
                        continue;
                    }
                    if let Some(base) = stem.strip_suffix(&r.strip) {
                        let form = format!("{base}{}", r.add);
                        words.insert(form.to_lowercase());
                        expanded += 1;
                    }
                }
            }
            if let Some(rules) = pfx.get(&flag) {
                for r in rules {
                    if words.len() >= max_words || expanded >= max_expansions_per_word {
                        break;
                    }
                    if !r.cond_suffix.is_empty() && !stem.starts_with(&r.cond_suffix) {
                        continue;
                    }
                    if let Some(base) = stem.strip_prefix(&r.strip) {
                        let form = format!("{}{base}", r.add);
                        words.insert(form.to_lowercase());
                        expanded += 1;
                    }
                }
            }
        }
    }

    fn damerau_levenshtein(a: &[char], b_str: &str) -> usize {
        let b: Vec<char> = b_str.chars().collect();
        let (m, n) = (a.len(), b.len());
        if m.abs_diff(n) > 2 {
            return 3;
        }
        let mut d = vec![vec![0usize; n + 1]; m + 1];
        for (i, row) in d.iter_mut().enumerate() {
            row[0] = i;
        }
        for (j, cell) in d[0].iter_mut().enumerate() {
            *cell = j;
        }
        for i in 1..=m {
            for j in 1..=n {
                let cost = usize::from(a[i - 1] != b[j - 1]);
                let mut best = (d[i - 1][j] + 1)
                    .min(d[i][j - 1] + 1)
                    .min(d[i - 1][j - 1] + cost);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    best = best.min(d[i - 2][j - 2] + 1);
                }
                d[i][j] = best;
            }
        }
        d[m][n]
    }

    #[cfg(target_os = "linux")]
    pub struct LinuxBackend {
        dicts: HashMap<String, Option<HunspellDict>>,
    }

    #[cfg(target_os = "linux")]
    impl LinuxBackend {
        pub fn new() -> Self {
            Self {
                dicts: HashMap::new(),
            }
        }

        fn search_dirs() -> Vec<PathBuf> {
            let mut dirs = vec![
                PathBuf::from("/usr/share/hunspell"),
                PathBuf::from("/usr/share/myspell/dicts"),
                PathBuf::from("/usr/share/myspell"),
            ];
            if let Ok(home) = std::env::var("HOME") {
                dirs.insert(0, PathBuf::from(home).join(".local/share/hunspell"));
            }
            dirs
        }

        fn dict_for(&mut self, lang: &str) -> Option<&mut HunspellDict> {
            if !self.dicts.contains_key(lang) {
                let names: &[&str] = match lang {
                    "en" => &["en_US", "en_GB", "en"],
                    "ar" => &["ar", "ar_SA", "ar_EG", "ar_AE"],
                    other => &[other],
                };
                let mut loaded = None;
                'outer: for dir in Self::search_dirs() {
                    for name in names {
                        let candidate = dir.join(format!("{name}.dic"));
                        if candidate.is_file() {
                            if let Some(d) = HunspellDict::load_from_path(&candidate) {
                                loaded = Some(d);
                                break 'outer;
                            }
                        }
                    }
                }
                self.dicts.insert(lang.to_owned(), loaded);
            }
            self.dicts.get_mut(lang).and_then(|o| o.as_mut())
        }
    }

    #[cfg(target_os = "linux")]
    impl SpellBackend for LinuxBackend {
        fn has_language(&mut self, lang: &str) -> bool {
            self.dict_for(lang).is_some()
        }

        fn check_word(&mut self, word: &str, lang: &str) -> bool {
            self.dict_for(lang).map_or(true, |d| d.contains(word))
        }

        fn suggest(&mut self, word: &str, lang: &str, limit: usize) -> Vec<String> {
            self.dict_for(lang)
                .map(|d| d.suggest(word, limit))
                .unwrap_or_default()
        }

        fn add_word(&mut self, word: &str, lang: &str) {
            if let Some(d) = self.dict_for(lang) {
                d.add(word);
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use dict_backend::LinuxBackend as PlatformBackend;

// Fallback for any other non-Windows/macOS/Linux target.
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub struct PlatformBackend;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl PlatformBackend {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl SpellBackend for PlatformBackend {
    fn has_language(&mut self, _lang: &str) -> bool {
        false
    }
    fn check_word(&mut self, _word: &str, _lang: &str) -> bool {
        true
    }
    fn suggest(&mut self, _word: &str, _lang: &str, _limit: usize) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::dict_backend::HunspellDict;
    use super::*;
    use crate::rich_editor::{BlockKind, DocPos, DocSelection, RichDocument};

    struct MemoryBackend {
        en: HunspellDict,
        ar: HunspellDict,
    }

    /// Adds a word, or answers a check, only after a while.
    struct SlowBackend {
        delay: std::time::Duration,
        added: Arc<Mutex<Vec<String>>>,
    }

    impl SpellBackend for SlowBackend {
        fn has_language(&mut self, _lang: &str) -> bool {
            true
        }
        fn check_word(&mut self, _word: &str, _lang: &str) -> bool {
            true
        }
        fn suggest(&mut self, _word: &str, _lang: &str, _limit: usize) -> Vec<String> {
            Vec::new()
        }
        fn add_word(&mut self, word: &str, _lang: &str) {
            std::thread::sleep(self.delay);
            self.added.lock().unwrap().push(word.to_owned());
        }
    }

    #[test]
    fn stopping_keeps_added_words_and_never_waits_for_a_stalled_checker() {
        use std::time::{Duration, Instant};
        let stop = |delay: Duration, words: &[&'static str]| {
            let added = Arc::new(Mutex::new(Vec::new()));
            let worker = SpellWorker::with_engine(SpellEngine::with_backend(SlowBackend {
                delay,
                added: added.clone(),
            }));
            for &word in words {
                worker.enqueue_command(move |engine| engine.add_word(word, SpellLang::English));
            }
            let started = Instant::now();
            drop(worker);
            let words = added.lock().unwrap().clone();
            (words, started.elapsed())
        };
        let (words, _) = stop(Duration::from_millis(50), &["Bareed", "Maktab"]);
        assert_eq!(words, ["Bareed", "Maktab"]);
        let (words, waited) = stop(Duration::from_secs(20), &["Bareed"]);
        assert!(words.is_empty());
        assert!(waited < Duration::from_secs(10), "{waited:?}");
    }

    impl SpellBackend for MemoryBackend {
        fn has_language(&mut self, lang: &str) -> bool {
            matches!(lang, "en" | "ar")
        }
        fn check_word(&mut self, word: &str, lang: &str) -> bool {
            match lang {
                "en" => self.en.contains(word),
                "ar" => self.ar.contains(word),
                _ => true,
            }
        }
        fn suggest(&mut self, word: &str, lang: &str, limit: usize) -> Vec<String> {
            match lang {
                "en" => self.en.suggest(word, limit),
                "ar" => self.ar.suggest(word, limit),
                _ => Vec::new(),
            }
        }
        fn add_word(&mut self, word: &str, lang: &str) {
            match lang {
                "en" => self.en.add(word),
                "ar" => self.ar.add(word),
                _ => {}
            }
        }
    }

    fn test_engine() -> SpellEngine<MemoryBackend> {
        let en = HunspellDict::from_dic_aff(
            b"4\nhello\nworld/S\nmessage/S\nmeeting/S\n",
            Some(b"SET UTF-8\nSFX S Y 1\nSFX S 0 s .\n"),
        );
        let ar = HunspellDict::from_dic_aff(
            "3\nمرحبا\nالعالم\nرسالة\n".as_bytes(),
            Some(b"SET UTF-8\n"),
        );
        SpellEngine::with_backend(MemoryBackend { en, ar })
    }

    #[test]
    fn auto_language_checks_english_and_arabic_and_skips_urls_emails_and_code() {
        let mut engine = test_engine();
        let text = "Hello wrld https://example.test/wrld user@example.test مرحبا العالِم 12345";
        let hits = engine.check_text(text, SpellLang::Auto);
        let words: Vec<&str> = hits.iter().map(|m| m.word.as_str()).collect();
        assert!(words.contains(&"wrld"), "should flag English typo: {words:?}");
        assert!(
            words.contains(&"العالِم"),
            "should flag Arabic typo: {words:?}"
        );
        assert!(
            !words.iter().any(|w| w.contains("example") || *w == "12345"),
            "must skip URLs, emails, and numbers: {words:?}"
        );

        let en_sug = engine.suggest("wrld", SpellLang::Auto, 5);
        assert!(en_sug.contains(&"world".to_owned()), "got {en_sug:?}");

        let ar_sug = engine.suggest("مرحب", SpellLang::Auto, 5);
        assert!(ar_sug.contains(&"مرحبا".to_owned()), "got {ar_sug:?}");

        // Affix expansion: "meetings" matches via SFX S rule.
        assert!(engine.check_text("meetings messages", SpellLang::English).is_empty());

        // File-based .dic/.aff loading works cleanly from disk.
        let dir = tempfile::tempdir().unwrap();
        let dic_path = dir.path().join("en_US.dic");
        let aff_path = dir.path().join("en_US.aff");
        std::fs::write(&dic_path, b"2\nalpha/S\nbeta\n").unwrap();
        std::fs::write(&aff_path, b"SET UTF-8\nSFX S Y 1\nSFX S 0 s .\n").unwrap();
        let loaded = HunspellDict::load_from_path(&dic_path).unwrap();
        assert!(loaded.contains("alphas"));
        assert!(loaded.contains("beta"));
        assert!(!loaded.contains("gamma"));

        // Ignore and add remove future warnings.
        engine.ignore_word("wrld");
        assert!(!engine
            .check_text("Hello wrld", SpellLang::English)
            .iter()
            .any(|m| m.word == "wrld"));
    }

    #[test]
    fn check_document_skips_code_blocks_inline_code_and_links() {
        let mut engine = test_engine();
        let mut doc = RichDocument::from_plain_text("Hello badword");
        doc.set_selection(DocSelection {
            anchor: DocPos::new(0, 6),
            focus: DocPos::new(0, 13),
        });
        doc.toggle_code();
        doc.move_doc_end(false);
        doc.insert_newline();
        doc.insert_text("otherbad");
        doc.set_block_kind(BlockKind::CodeBlock);
        assert!(
            engine.check_document(&doc, SpellLang::Auto).is_empty(),
            "inline code and code blocks must not be flagged"
        );
    }

    #[test]
    fn utf16_range_conversion_handles_arabic_and_emoji_surrogates() {
        let text = "Hi 😀 مرحبا!";
        // "Hi " = 3 UTF-16 units, "😀" = 2 UTF-16 units, " " = 1 UTF-16 unit -> "مرحبا" starts at 6, len 5.
        let (s, e) = utf16_range_to_utf8(text, 6, 5).unwrap();
        assert_eq!(&text[s..e], "مرحبا");
    }

    #[cfg(windows)]
    #[test]
    fn windows_ispellchecker_checks_english_offline() {
        let mut engine = SpellEngine::system();
        if engine.available_languages().contains(&"en") {
            let hits = engine.check_text("Hello world zzznotawordxxx", SpellLang::English);
            assert!(
                hits.iter().any(|m| m.word == "zzznotawordxxx"),
                "Windows ISpellChecker should flag nonsense word: {hits:?}"
            );
            assert!(
                !hits.iter().any(|m| m.word == "Hello" || m.word == "world"),
                "Windows ISpellChecker should accept common English words: {hits:?}"
            );
            let sug = engine.suggest("helo", SpellLang::English, 5);
            assert!(!sug.is_empty(), "Windows ISpellChecker should return suggestions for 'helo'");
        }
    }
}
