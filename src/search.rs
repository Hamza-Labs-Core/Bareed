//! Search queries like Outlook's: free text combined with `from:`, `to:`,
//! `subject:`, `category:`, `has:attachment`, `is:unread`, `is:read`, `is:flagged`,
//! `is:important`, `is:mentioned`, `folder:`, `before:` and `after:` (dates as YYYY-MM-DD). Values with spaces go in
//! double quotes: `subject:"quarterly report"`, `"exact phrase"`.
//! Also `cc:`, `bcc:`, `participants:`, `filename:`, `size:>5mb` and
//! `received:` (see `search/grammar.rs`). Every term must match; `OR` between
//! two terms asks for either of them and binds tighter than the space between
//! others; `NOT` or `-` before a term leaves out what it matches.
//!
//! Parsing is cheap and pure; the store runs the parsed filter on the reader
//! thread (see `Store::search_mail`). The filter row in the list pane edits
//! the query text with `apply`, so typed and clicked filters are one query.
mod address;
pub use address::{is_among, is_from};
use crate::i18n;
use chrono::{Datelike, NaiveDate};

mod grammar;
pub mod marks;

/// Normalizes a category name for search matching: applies Unicode case folding
/// (so `Straße` matches `STRASSE`) and Arabic/multilingual search normalization
/// (so `مدرسة` matches `مدرسه` and diacritics/alef variants match).
pub fn normalize_category(text: &str) -> String {
    let folded: String = unicode_casefold::UnicodeCaseFold::case_fold(text.trim()).collect();
    normalize(&folded)
}

/// Maps Arabic-Indic (`٠`–`٩`) and Extended Arabic-Indic / Persian (`۰`–`۹`)
/// digits to ASCII `'0'`–`'9'`, leaving every other character unchanged.
pub fn normalize_digits(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{0660}'..='\u{0669}' => out.push((b'0' + (c as u32 - 0x0660) as u8) as char),
            '\u{06F0}'..='\u{06F9}' => out.push((b'0' + (c as u32 - 0x06F0) as u8) as char),
            _ => out.push(c),
        }
    }
    out
}

/// Normalizes text for multilingual and Arabic-aware search indexing and matching:
/// - Strips Arabic diacritics / tashkeel and tatweel (kashida).
/// - Folds Arabic / Persian / Urdu letter variants (`أ إ آ ٱ` → `ا`, `ى ی ے` → `ي`,
///   `ة` → `ه`, `ؤ` → `و`, `ئ` → `ي`, `ک` → `ك`).
/// - Normalizes Arabic-Indic and Persian digits to ASCII `0`–`9`.
/// - Lowercases all other Unicode characters identically to `.to_lowercase()`.
pub fn normalize(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let lower = text.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    for c in lower.chars() {
        match c {
            // Arabic diacritics (tashkeel), Qur'anic annotation marks, and tatweel.
            '\u{0610}'..='\u{061A}'
            | '\u{0640}'
            | '\u{064B}'..='\u{065F}'
            | '\u{0670}'
            | '\u{06D6}'..='\u{06ED}' => {}
            // Alef variants → bare Alef
            '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0671}' => out.push('\u{0627}'),
            // Alef Maksura, Farsi Yeh, Urdu Yeh Barree, Yeh with Hamza → Yeh
            '\u{0649}' | '\u{06CC}' | '\u{06D2}' | '\u{0626}' => out.push('\u{064A}'),
            // Ta Marbuta → Ha
            '\u{0629}' => out.push('\u{0647}'),
            // Waw with Hamza → Waw
            '\u{0624}' => out.push('\u{0648}'),
            // Persian Keheh → Arabic Kaf
            '\u{06A9}' => out.push('\u{0643}'),
            // Arabic-Indic & Extended Arabic-Indic digits → ASCII digits
            '\u{0660}'..='\u{0669}' => out.push((b'0' + (c as u32 - 0x0660) as u8) as char),
            '\u{06F0}'..='\u{06F9}' => out.push((b'0' + (c as u32 - 0x06F0) as u8) as char),
            other => out.push(other),
        }
    }
    out
}

/// A normalized word as the text of files has it. That is kept in its plainest
/// form (NFKC, see `viewers::reading`): `m2` for `m²`, and Arabic letters as
/// they are typed, not as they are drawn.
pub fn in_files(word: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let plain: String = word.nfkc().collect();
    crate::body_index::collapse_whitespace(&normalize(&plain))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    /// Free text: every word must appear in the subject, sender, address, or body.
    pub words: Vec<String>,
    /// Each must appear in the sender's name or address.
    pub from: Vec<String>,
    /// Each must appear in a To recipient's name or address.
    pub to: Vec<String>,
    /// `to:me`: one of the mailbox's own addresses is a To recipient.
    pub to_me: bool,
    /// The mailbox's own addresses, normalized; the search fills them in.
    /// Also tells its own mail, the only kind that has Bcc.
    pub own: Vec<String>,
    /// Each must appear in a Cc recipient's name or address.
    pub cc: Vec<String>,
    /// Each must appear in the subject.
    pub subject: Vec<String>,
    /// Each must appear in the message body.
    pub body: Vec<String>,
    /// Each category must match an assigned name, ignoring case.
    pub categories: Vec<String>,
    pub attachment: bool,
    /// `is:unread` (Some(false)) or `is:read` (Some(true)).
    pub read: Option<bool>,
    pub flagged: bool,
    /// `is:important`: sent with high importance.
    pub important: bool,
    /// An explicit @handle or @address of this mailbox in the message.
    pub mentioned: bool,
    /// Account and representative message, encoded for the search box.
    pub conversation: Option<String>,
    /// Resolved by the reader for this mailbox only.
    pub members: std::collections::HashSet<String>,
    /// Only this folder, by its name or path, whatever folder is shown.
    pub folder: Option<String>,
    /// Received before this day (the day itself excluded), in local time.
    pub before: Option<NaiveDate>,
    /// Received on or after this day, in local time.
    pub after: Option<NaiveDate>,
    /// Un-normalized lowercased indexed terms (free words, `from:`, `subject:`),
    /// preserved for legacy v1 `"search"` posting lookup while v2 backfill runs.
    pub raw_indexed: Vec<String>,
    /// Each must appear in a Bcc recipient's name or address.
    pub bcc: Vec<String>,
    /// Each must appear in the sender or a recipient.
    pub participants: Vec<String>,
    /// Each must appear in the name of one attachment.
    pub filename: Vec<String>,
    /// More than this many bytes.
    pub larger: Option<u64>,
    /// Fewer than this many bytes.
    pub smaller: Option<u64>,
    /// Of each group, at least one must match.
    pub any: Vec<Vec<Filter>>,
    /// None of these may match.
    pub not: Vec<Filter>,
}
impl Filter {
    /// Text terms whose index trigrams narrow the candidates in subject/sender
    /// or body indexes.
    pub fn indexed_terms(&self) -> impl Iterator<Item = &String> {
        self.words
            .iter()
            .chain(&self.from)
            .chain(&self.subject)
            .chain(&self.body)
    }
    /// Un-normalized lowercased terms for legacy v1 `"search"` index lookups.
    pub fn legacy_indexed_terms(&self) -> impl Iterator<Item = &String> {
        self.raw_indexed.iter()
    }
    pub fn asks_for_conversation(&self) -> bool {
        self.conversation.is_some() || self.nested().any(Filter::asks_for_conversation)
    }
    /// Whether free words are asked for, which are looked for inside files too.
    pub fn searches_words(&self) -> bool {
        !self.words.is_empty() || self.nested().any(Filter::searches_words)
    }
    /// Whether this filter searches inside message bodies (free words or `body:`).
    pub fn searches_body(&self) -> bool {
        !self.words.is_empty() || !self.body.is_empty() || self.nested().any(Filter::searches_body)
    }
}

/// One whitespace-separated term of a query, as typed (`raw`), with its
/// `key:` (lowercase; empty for free text), unquoted original value
/// (`raw_value`), and normalized value (`value`).
#[derive(Clone, Debug, PartialEq)]
struct Term {
    raw: String,
    key: String,
    raw_value: String,
    value: String,
}
impl Term {
    /// The value as typed, with its case, without `key:` and quotes.
    fn typed(&self) -> String {
        let text = self.raw.replace('"', "");
        let text = match text.strip_prefix("NOT ").filter(|_| self.key.starts_with('-')) {
            Some(rest) => rest.to_owned(),
            None => text,
        };
        let text = if self.key.starts_with('-') { text.trim_start_matches('-').to_owned() } else { text };
        if matches!(self.key.as_str(), "" | "-" | OPERATOR) { text } else { text.split_once(':').map_or("", |(_, v)| v).trim().to_owned() }
    }
}
pub const KEYS: &[&str] = &[
    "from", "to", "cc", "bcc", "participants", "subject", "body", "filename", "category", "folder", "has", "is", "size",
    "received", "before", "after", "conversation",
];
/// The key of `OR`, `AND` and an unfinished `NOT`.
const OPERATOR: &str = "#";

/// Splits a query into terms. Double quotes group words, also after `key:`;
/// an unclosed quote runs to the end, so a query being typed still parses.
fn terms(query: &str) -> Vec<Term> {
    let mut out: Vec<Term> = vec![];
    let mut chars = query.chars().peekable();
    // `NOT` as typed, waiting for its term.
    let mut negated: Option<String> = None;
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            if let Some(raw) = negated {
                out.push(Term { raw, key: OPERATOR.into(), raw_value: String::new(), value: String::new() });
            }
            return out;
        }
        let (mut raw, mut text, mut quoted) = (String::new(), String::new(), false);
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() && !quoted {
                break;
            }
            chars.next();
            raw.push(c);
            if c == '"' {
                quoted = !quoted;
            } else {
                text.push(c);
            }
        }
        match raw.as_str() {
            "OR" | "AND" if negated.is_none() => {
                let value = raw.to_lowercase();
                out.push(Term { raw, key: OPERATOR.into(), raw_value: value.clone(), value });
                continue;
            }
            "NOT" if negated.is_none() => {
                negated = Some(raw);
                continue;
            }
            _ => {}
        }
        // `-word` and `-key:value`, but not a lone dash or a dashed line.
        let dash = raw.starts_with('-') && raw[1..].starts_with(|c: char| c.is_alphanumeric() || c == '"');
        if dash {
            text.remove(0);
        }
        let not = dash || negated.is_some();
        let (key, value) = match raw.trim_start_matches(|c| dash && c == '-').split_once(':') {
            Some((k, _)) if KEYS.contains(&k.to_lowercase().as_str()) => {
                (k.to_lowercase(), text.split_once(':').map_or("", |(_, v)| v).to_owned())
            }
            _ => (String::new(), text),
        };
        let raw_value = value.trim().to_lowercase();
        // A term left out has a key of its own, so nothing takes it for one asked for.
        let key = if not { format!("-{key}") } else { key };
        if let Some(word) = negated.take() {
            raw = format!("{word} {raw}");
        }
        out.push(Term { raw, key, value: normalize(&raw_value), raw_value });
    }
}

fn date(key: &str, value: &str) -> Result<NaiveDate, String> {
    let value = normalize_digits(value);
    let shaped = value.len() == 10
        && value.char_indices().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() });
    shaped
        .then(|| NaiveDate::parse_from_str(&value, "%Y-%m-%d").ok())
        .flatten()
        .ok_or_else(|| {
            i18n::tr_fmt(
                "{0}: needs a real date written YYYY-MM-DD, like {0}:2026-12-31. \"{1}\" is not one.",
                &[&key, &value],
            )
        })
}

/// Match whole handles, including aliases. A normal email address, a longer
/// handle or a handle qualified with someone else's domain is not a mention.
pub fn mentions_me(text: &str, own: &[String]) -> bool {
    let text = normalize(text);
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '+' | '.' | '@');
    text.match_indices('@').any(|(i, _)| {
        if text[..i].ends_with(part) {
            return false;
        }
        let rest = &text[i + 1..];
        let token = rest[..rest.find(|c| !part(c)).unwrap_or(rest.len())].trim_end_matches('.');
        !token.is_empty()
            && own
                .iter()
                .any(|address| token == address || address.split_once('@').is_some_and(|(handle, _)| token == handle))
    })
}

/// Parses a search query. Unknown `word:` terms (like "re:" or a web
/// address) are free text. A known key with nothing after it yet is
/// skipped, so the list does not flash an error mid-word; a value the key
/// cannot take is an error that says what it accepts.
pub fn parse(query: &str) -> Result<Filter, String> {
    let mut f = Filter::default();
    grammar::read(terms(query), &mut f)?;
    if let (Some(after), Some(before)) = (f.after, f.before) {
        if after >= before {
            return Err(i18n::tr2("No day is both on or after {} and before {}.", &after, &before));
        }
    }
    Ok(f)
}

impl Filter {
    /// Adds one term to what must match.
    fn add(&mut self, t: Term) -> Result<(), String> {
        let f = self;
        match t.key.as_str() {
            "" => {
                f.raw_indexed.push(t.raw_value);
                f.words.push(t.value);
            }
            "from" => {
                f.raw_indexed.push(t.raw_value);
                f.from.push(t.value);
            }
            "to" if t.value == ME => f.to_me = true,
            "to" => f.to.push(t.value),
            "cc" => f.cc.push(t.value),
            "subject" => {
                f.raw_indexed.push(t.raw_value);
                f.subject.push(t.value);
            }
            "body" => f.body.push(t.value),
            "bcc" => f.bcc.push(t.value),
            "participants" => f.participants.push(t.value),
            "filename" => f.filename.push(t.value),
            "size" => grammar::size(&t.value, f)?,
            "received" => grammar::received(&t.value, chrono::Local::now().date_naive(), f)?,
            "conversation" => f.conversation = Some(t.typed()),
            "folder" => f.folder = Some(t.value),
            "category" => f.categories.push(normalize_category(&t.value)),
            "has" => match t.value.as_str() {
                "attachment" | "attachments" => f.attachment = true,
                other => return Err(i18n::tr1("has: takes has:attachment, not \"{}\".", &other)),
            },
            "is" => match t.value.as_str() {
                "unread" => f.read = Some(false),
                "read" => f.read = Some(true),
                "flagged" | "starred" => f.flagged = true,
                "important" => f.important = true,
                "mentioned" => f.mentioned = true,
                other => {
                    return Err(i18n::tr1(
                        "is: takes is:unread, is:read, is:flagged, is:important or is:mentioned, not \"{}\".",
                        &other,
                    ))
                }
            },
            "before" => f.before = Some(date("before", &t.value)?),
            "after" => f.after = Some(date("after", &t.value)?),
            _ => {}
        }
        Ok(())
    }
}

/// The filter row's state for a query: which toggles are on and the date
/// choice shown. Works on any text, also one that does not parse yet.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    pub unread: bool,
    pub flagged: bool,
    pub attachment: bool,
    pub date: String,
}
/// `to:me`: any address of the mailbox.
pub const ME: &str = "me";
pub const DATES: &[&str] = &["Any time", "Today", "Last 7 days", "Last 30 days", "This year"];
fn date_start(choice: &str, today: NaiveDate) -> Option<NaiveDate> {
    match choice {
        "Today" => Some(today),
        "Last 7 days" => Some(today - chrono::Duration::days(6)),
        "Last 30 days" => Some(today - chrono::Duration::days(29)),
        "This year" => NaiveDate::from_ymd_opt(today.year(), 1, 1),
        _ => None,
    }
}
/// Reads the query as `parse` does: a key with nothing after it yet is
/// skipped, and of terms that exclude each other (`is:read` and
/// `is:unread`, two `after:`s) the last one wins.
pub fn shown(query: &str, today: NaiveDate) -> Shown {
    let ts: Vec<Term> = terms(query).into_iter().filter(|t| !t.value.is_empty()).collect();
    let has = |k: &str, values: &[&str]| ts.iter().any(|t| t.key == k && values.contains(&t.value.as_str()));
    let read = ts.iter().rev().find(|t| t.key == "is" && matches!(t.value.as_str(), "read" | "unread"));
    let after = ts.iter().rev().find(|t| t.key == "after").map(|t| t.value.clone());
    let before = ts.iter().any(|t| matches!(t.key.as_str(), "before" | "received"));
    let date = match (after, before) {
        (None, false) => "Any time".to_owned(),
        (Some(a), false) => DATES
            .iter()
            .find(|c| date_start(c, today).is_some_and(|d| d.format("%Y-%m-%d").to_string() == a))
            .map_or("Custom dates", |c| c)
            .to_owned(),
        _ => "Custom dates".to_owned(),
    };
    Shown {
        unread: read.is_some_and(|t| t.value == "unread"),
        flagged: has("is", &["flagged", "starred"]),
        attachment: has("has", &["attachment", "attachments"]),
        date,
    }
}

/// The query after a click in the filter row: a toggle ("Unread", "Flagged",
/// "Attachments") turns off what the row shows on, taking every term that
/// asks for it away, or turns it on; a date choice replaces any
/// `after:`/`before:`; "From", "To" and "Subject" add an empty `key:` to type
/// into. Other text in the query is kept as typed.
pub fn apply(query: &str, choice: &str, today: NaiveDate) -> String {
    let mut ts = terms(query);
    let on = shown(query, today);
    let toggle = |ts: &mut Vec<Term>, was: bool, key: &str, values: &[&str], add: &str| {
        leave_out(ts, |t| t.key == key && values.contains(&t.value.as_str()));
        if !was {
            ts.push(Term { raw: add.into(), key: key.into(), raw_value: String::new(), value: String::new() });
        }
    };
    match choice {
        "Mentions me" => toggle(&mut ts, asks(query, "is", "mentioned"), "is", &["mentioned"], "is:mentioned"),
        "Important" => toggle(&mut ts, asks(query, "is", "important"), "is", &["important"], "is:important"),
        "Clear filters" => return String::new(),
        c if c.starts_with("Remove:") => {
            if let Some(at) = c[7..].parse::<usize>().ok().filter(|at| *at < ts.len()) {
                take_term(&mut ts, at);
            }
        }
        c if c.starts_with("Set:") => {
            let (key, value) = c[4..].split_once(':').unwrap_or_default();
            return match key {
                "last" => set_last_day(query, value),
                "after" => set_field(query, key, &plain_date(value)),
                _ => set_field(query, key, value),
            };
        }
        // is:read and is:unread exclude each other: either goes.
        "Unread" => toggle(&mut ts, on.unread, "is", &["unread", "read"], "is:unread"),
        "Flagged" => toggle(&mut ts, on.flagged, "is", &["flagged", "starred"], "is:flagged"),
        "Attachments" => toggle(&mut ts, on.attachment, "has", &["attachment", "attachments"], "has:attachment"),
        "From" | "To" | "Subject" => {
            let key = choice.to_lowercase();
            leave_out(&mut ts, |t| t.key == key && t.value.is_empty());
            let mut text = joined(&ts);
            if !text.is_empty() {
                text.push(' ');
            }
            return text + &key + ":";
        }
        c if DATES.contains(&c) => {
            leave_out(&mut ts, |t| matches!(t.key.as_str(), "after" | "before" | "received"));
            if let Some(d) = date_start(c, today) {
                ts.push(Term { raw: format!("after:{}", d.format("%Y-%m-%d")), key: "after".into(), raw_value: String::new(), value: String::new() });
            }
        }
        _ => {}
    }
    joined(&ts)
}

/// `key:value` as query text, in quotes when the value has spaces.
fn term_text(key: &str, value: &str) -> String {
    let value = value.replace('"', " ");
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.contains(' ') { format!("{key}:\"{value}\"") } else { format!("{key}:{value}") }
}

/// The query with `key:` set to `value`, in place of every such term it has;
/// an empty value takes them away.
pub fn set_field(query: &str, key: &str, value: &str) -> String {
    let mut ts = terms(query);
    if value.replace('"', " ").trim().is_empty() {
        leave_out(&mut ts, |t| t.key == key);
        return joined(&ts);
    }
    // The first takes the value where it stands, also beside an `OR`.
    let new = Term { raw: term_text(key, value), key: "\0".into(), raw_value: String::new(), value: String::new() };
    match ts.iter().position(|t| t.key == key) {
        Some(at) => ts[at] = new,
        None => ts.push(new),
    }
    leave_out(&mut ts, |t| t.key == key);
    joined(&ts)
}

/// The value typed for `key:`, the last one when there are several.
pub fn field(query: &str, key: &str) -> String {
    terms(query)
        .iter()
        .rev()
        .find(|t| t.key == key && !t.value.is_empty())
        .map(Term::typed)
        .unwrap_or_default()
}

/// Whether the query has `key:value`.
pub fn asks(query: &str, key: &str, value: &str) -> bool {
    terms(query).iter().any(|t| t.key == key && t.value == value)
}

/// Every term of the query as a chip: its place in the query and its text.
pub fn chips(query: &str) -> Vec<(usize, String)> {
    terms(query)
        .iter()
        .enumerate()
        .filter(|(_, t)| !t.value.is_empty())
        .map(|(at, t)| {
            let typed = crate::bidi::strip_bidi_controls(&t.typed());
            let text = match (t.key.trim_start_matches('-'), t.value.as_str()) {
                (OPERATOR, "or") => i18n::tr("or").to_owned(),
                (OPERATOR, _) => i18n::tr("and").to_owned(),
                ("bcc", _) => i18n::tr1("Bcc: {}", &typed),
                ("participants", _) => i18n::tr1("From or to: {}", &typed),
                ("filename", _) => i18n::tr1("File name: {}", &typed),
                ("size", _) => i18n::tr1("Size: {}", &typed),
                ("received", _) => i18n::tr1("Received: {}", &crate::bidi::isolate_ltr(&typed)),
                ("from", _) => i18n::tr1("From: {}", &typed),
                ("to", ME) => i18n::tr("To me").to_owned(),
                ("to", _) => i18n::tr1("To: {}", &typed),
                ("cc", _) => i18n::tr1("Cc: {}", &typed),
                ("subject", _) => i18n::tr1("Subject: {}", &typed),
                ("body", _) => i18n::tr1("In the text: {}", &typed),
                ("category", _) => i18n::tr1("Category: {}", &typed),
                ("conversation", _) => i18n::tr("This conversation").to_owned(),
                ("folder", _) => i18n::tr1("Folder: {}", &typed),
                // On its own, or an Arabic line turns the parts of a day around.
                ("after", _) => i18n::tr1("From day: {}", &crate::bidi::isolate_ltr(&typed)),
                ("before", day) => match date("before", day).ok().and_then(|d| d.pred_opt()) {
                    Some(last) => i18n::tr1("To day: {}", &crate::bidi::isolate_ltr(&last.to_string())),
                    None => typed.clone(),
                },
                ("has", "attachment" | "attachments") => i18n::tr("Has attachments").to_owned(),
                ("is", "unread") => i18n::tr("Unread").to_owned(),
                ("is", "read") => i18n::tr("Read").to_owned(),
                ("is", "flagged" | "starred") => i18n::tr("Flagged").to_owned(),
                ("is", "mentioned") => i18n::tr("Mentions me").to_owned(),
                ("is", "important") => i18n::tr("Important").to_owned(),
                _ => typed.clone(),
            };
            let text = if t.key.starts_with('-') { i18n::tr1("Not {}", &text) } else { text };
            (at, text)
        })
        .collect()
}

/// A day typed as 2026-12-31, 2026/12/31 or 2026-1-5, in any digits, as
/// `after:` and `before:` take it; other text is left for `parse` to refuse.
fn plain_date(value: &str) -> String {
    let value = normalize_digits(value.trim()).replace(['/', '.'], "-");
    NaiveDate::parse_from_str(&value, "%Y-%m-%d").map_or(value, |d| d.format("%Y-%m-%d").to_string())
}

/// The last day the query takes in: the one before its `before:`.
pub fn last_day(query: &str) -> String {
    let before = field(query, "before");
    match date("before", &before).ok().and_then(|d| d.pred_opt()) {
        Some(day) => day.format("%Y-%m-%d").to_string(),
        None => before,
    }
}
fn set_last_day(query: &str, day: &str) -> String {
    let day = plain_date(day);
    let next = NaiveDate::parse_from_str(&day, "%Y-%m-%d").ok().and_then(|d| d.succ_opt());
    set_field(query, "before", &next.map_or(day, |d| d.format("%Y-%m-%d").to_string()))
}

/// The term at the end of the query, still being typed: its key ("" for
/// plain text) and normalized value. Nothing after a space.
pub fn typing(query: &str) -> (String, String) {
    let open = query.matches('"').count() % 2 == 1;
    if !open && query.ends_with(char::is_whitespace) {
        return Default::default();
    }
    terms(query).pop().map(|t| (t.key, t.value)).unwrap_or_default()
}

/// Only complete plain words from this account's history are offered.
/// Keep the original spelling and never turn a field or operator into a word.
pub fn keyword_hints(query: &str, prefix: &str) -> impl Iterator<Item = String> {
    let prefix = prefix.to_owned();
    terms(query)
        .into_iter()
        .filter(move |t| t.key.is_empty() && t.value != prefix && t.value.starts_with(&prefix) && t.raw.chars().all(char::is_alphanumeric))
        .map(|t| t.raw)
}

/// The query with the term being typed finished as `key:value`; with no
/// value, as `key:` to type one after.
pub fn finish(query: &str, key: &str, value: &str) -> String {
    let mut ts = terms(query);
    if typing(query) != Default::default() {
        ts.pop();
    }
    let raw = if key.is_empty() { value.to_owned() } else { term_text(key, value) };
    ts.push(Term {
        raw,
        key: key.into(),
        raw_value: String::new(),
        value: String::new(),
    });
    joined(&ts)
}

/// The folder a `folder:` term names: by its id, the name shown or its path.
pub fn folder_named<'a>(folders: &'a [(String, String, String, bool)], name: &str) -> Option<&'a str> {
    let name = normalize(name.trim());
    if name.is_empty() {
        return None;
    }
    let real = || folders.iter().filter(|f| !f.0.starts_with('@') && f.2 != "label");
    real()
        .find(|f| normalize(&f.0) == name)
        .or_else(|| real().find(|f| normalize(&i18n::format_folder_name(&f.0, &f.1, &f.2)) == name || normalize(&f.1) == name))
        .map(|f| f.0.as_str())
}

/// The choices of where to search, as the window keeps them.
pub const SCOPES: &[&str] = &["This folder", "With subfolders", "All folders", "All mailboxes"];

/// How far a search looks from the folder shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reach {
    #[default]
    Folder,
    /// The folder and every folder under it.
    Below,
    /// Every folder of the mailbox.
    Mailbox,
    /// Every folder of every mailbox.
    Everywhere,
    /// The Inbox role in each connected mailbox.
    Inboxes,
}
pub fn reach(scope: &str, query: &str) -> Reach {
    match scope {
        "All mailboxes" => Reach::Everywhere,
        "All folders" => Reach::Mailbox,
        _ if !field(query, "folder").is_empty() => Reach::Mailbox,
        "With subfolders" => Reach::Below,
        _ => Reach::Folder,
    }
}

/// Whether the results may be in other folders than the one shown.
pub fn crosses_folders(scope: &str, query: &str) -> bool {
    reach(scope, query) != Reach::Folder
}

/// Takes away the term at `at`, and with it the `OR` that joined it to the
/// one before it, or else to the one after it.
fn take_term(ts: &mut Vec<Term>, at: usize) {
    let or = |t: Option<&Term>| t.is_some_and(|t| t.key == OPERATOR && t.value == "or");
    let itself = or(ts.get(at));
    ts.remove(at);
    if itself {
        return;
    }
    if at > 0 && or(ts.get(at - 1)) {
        ts.remove(at - 1);
    } else if or(ts.get(at)) {
        ts.remove(at);
    }
}
fn leave_out(ts: &mut Vec<Term>, gone: impl Fn(&Term) -> bool) {
    while let Some(at) = ts.iter().position(&gone) {
        take_term(ts, at);
    }
}

/// The terms as query text, with a quote left open while typing closed, so a
/// term the filter row adds after it stays a term of its own.
fn joined(ts: &[Term]) -> String {
    // An `OR` whose other term was taken away goes with it.
    let or = |i: usize| ts.get(i).is_some_and(|t| t.key == OPERATOR && t.value == "or");
    ts.iter()
        .enumerate()
        .filter(|(i, _)| !or(*i) || *i > 0 && !or(i - 1) && i + 1 < ts.len())
        .map(|(_, t)| t)
        .map(|t| if t.raw.matches('"').count() % 2 == 1 { format!("{}\"", t.raw) } else { t.raw.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_and_chips_edit_the_typed_query() {
        let _l = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let q = set_field("plan", "from", "Ann Lee");
        assert_eq!(q, "plan from:\"Ann Lee\"");
        assert_eq!(field(&q, "from"), "Ann Lee");
        // A field is replaced where it stands, and its quotes stay balanced.
        assert_eq!(set_field("from:bo plan", "from", "a\" b"), "from:\"a b\" plan");
        assert_eq!(set_field("from:bo plan from:cy", "from", " "), "plan");
        let q = "plan from:\"Ann Lee\" is:unread before:2026-04-01 is:important cc:";
        let texts: Vec<String> = chips(q).into_iter().map(|c| c.1).collect();
        assert_eq!(texts, ["plan", "From: Ann Lee", "Unread", "To day: \u{2066}2026-03-31\u{2069}", "Important"]);
        let today = NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        assert_eq!(apply(q, "Remove:1", today), "plan is:unread before:2026-04-01 is:important cc:");
        assert_eq!(apply(q, "Remove:99", today), q);
        assert_eq!(apply(q, "Clear filters", today), "");
        assert!(parse(q).unwrap().important);
        assert_eq!(apply("a is:important", "Important", today), "a");
    }

    #[test]
    fn days_are_whole_and_taken_in_any_digits() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        let q = apply("", "Set:after:2026/3/1", today);
        let q = apply(&q, "Set:last:\u{0662}\u{0660}\u{0662}\u{0666}-\u{0660}\u{0663}-\u{0663}\u{0661}", today);
        assert_eq!(q, "after:2026-03-01 before:2026-04-01");
        assert_eq!(last_day(&q), "2026-03-31");
        assert_eq!(apply(&q, "Set:last:", today), "after:2026-03-01");
        assert!(parse(&apply("", "Set:after:soon", today)).is_err());
    }

    #[test]
    fn mentions_are_complete_handles_or_addresses() {
        let own = vec!["me@x.test".into(), "sales.team@x.test".into(), "علي@x.test".into()];
        for text in ["Hi @ME!", "(@sales.team)", "مرحبا @علي،", "@me@x.test."] {
            assert!(mentions_me(text, &own), "{text}");
        }
        for text in [
            "email@me",
            "@me2",
            "@me-other",
            "@me@other.test",
            "@me@x.test.evil",
            "@sales",
            "@@me",
        ] {
            assert!(!mentions_me(text, &own), "{text}");
        }
        assert!(parse("NOT is:mentioned").unwrap().asks_for_me());
        assert!(parse("is:mentioned OR is:read").unwrap().asks_for_me());
    }

    #[test]
    fn suggestions_finish_the_term_being_typed() {
        assert_eq!(typing("plan An"), (String::new(), "an".into()));
        assert_eq!(typing("plan from:\"An L"), ("from".into(), "an l".into()));
        assert_eq!(typing("plan "), Default::default());
        assert_eq!(finish("plan An", "from", "ann@x.test"), "plan from:ann@x.test");
        assert_eq!(finish("plan to:\"bo l", "to", "bo@x.test"), "plan to:bo@x.test");
        assert_eq!(finish("plan ", "from", "ann@x.test"), "plan from:ann@x.test");
        assert_eq!(finish("fro", "from", ""), "from:");
    }

    #[test]
    fn a_folder_is_found_by_name_or_path() {
        let _l = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let f = |id: &str, name: &str, role: &str| (id.to_owned(), name.to_owned(), role.to_owned(), false);
        let folders = [f("INBOX", "Inbox", "inbox"), f("Work/Old", "Old", ""), f("Home/Old", "Old", ""), f("x", "Tag", "label")];
        assert_eq!(folder_named(&folders, "home/old"), Some("Home/Old"));
        assert_eq!(folder_named(&folders, "Old"), Some("Work/Old"));
        assert_eq!(folder_named(&folders, "Tag"), None);
        assert_eq!(folder_named(&folders, ""), None);
        assert!(crosses_folders("This folder", "folder:old x"));
        assert!(!crosses_folders("This folder", "x"));
    }
    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn quotes_keys_and_several_terms_combine() {
        let f = parse(r#"Budget from:ann  subject:"Quarterly Report" "next week" to:"Bo Li" has:attachment is:unread is:flagged"#).unwrap();
        assert_eq!(f.words, ["budget", "next week"]);
        assert_eq!(f.from, ["ann"]);
        assert_eq!(f.subject, ["quarterly report"]);
        assert_eq!(f.to, ["bo li"]);
        assert!(f.attachment && f.flagged);
        assert_eq!(f.read, Some(false));
        // Keys in any case; the same key twice means both.
        let f = parse("FROM:ann From:lee IS:READ").unwrap();
        assert_eq!(f.from, ["ann", "lee"]);
        assert_eq!(f.read, Some(true));
        // Unknown keys and lone words are free text; a key being typed is skipped.
        let f = parse("re: https://x.test/a from:").unwrap();
        assert_eq!(f.words, ["re:", "https://x.test/a"]);
        assert!(f.from.is_empty());
        // An unclosed quote runs to the end of the query.
        assert_eq!(parse(r#"subject:"half typed"#).unwrap().subject, ["half typed"]);
        assert_eq!(parse("   ").unwrap(), Filter::default());
    }

    #[test]
    fn presets_replace_typed_ranges_without_losing_other_filters() {
        let today = day("2026-03-30");
        let q = "from:ann received:2026-02-01..2026-02-28 is:mentioned";
        assert_eq!(shown(q, today).date, "Custom dates");
        assert_eq!(apply(q, "Any time", today), "from:ann is:mentioned");
        assert_eq!(apply(q, "Last 7 days", today), "from:ann is:mentioned after:2026-03-24");
    }

    #[test]
    fn dates_must_be_real_and_written_yyyy_mm_dd() {
        let f = parse("after:2026-01-31 before:2026-03-01").unwrap();
        assert_eq!((f.after, f.before), (Some(day("2026-01-31")), Some(day("2026-03-01"))));
        for bad in ["before:2026-02-30", "before:2026-13-01", "after:2026-1-5", "after:yesterday", "before:12/31/2026", "after:2026-01-011"] {
            let error = parse(bad).unwrap_err();
            assert!(error.contains("YYYY-MM-DD"), "{bad}: {error}");
            let (key, value) = bad.split_once(':').unwrap();
            assert!(error.starts_with(key) && error.contains(value), "{bad}: {error}");
        }
        assert!(parse("after:2026-03-01 before:2026-03-01").unwrap_err().contains("No day"));
        assert!(parse("has:pictures").unwrap_err().contains("has:attachment"));
        assert!(parse("is:urgent").unwrap_err().contains("is:unread"));
    }

    #[test]
    fn the_filter_row_edits_the_query_text() {
        let today = day("2026-12-12");
        let q = apply("budget", "Unread", today);
        assert_eq!(q, "budget is:unread");
        assert!(shown(&q, today).unread);
        assert_eq!(apply(&q, "Unread", today), "budget", "a second click takes it away");
        assert_eq!(apply("is:read x", "Unread", today), "x is:unread", "read and unread exclude each other");
        assert_eq!(apply("is:unread", "Flagged", today), "is:unread is:flagged");
        assert_eq!(apply("x", "Attachments", today), "x has:attachment");
        let q = apply(r#"subject:"a b" before:2020-01-01"#, "Last 7 days", today);
        assert_eq!(q, r#"subject:"a b" after:2026-12-06"#);
        assert_eq!(shown(&q, today).date, "Last 7 days");
        assert_eq!(shown("after:2026-01-01", today).date, "This year");
        assert_eq!(shown("after:2026-05-01", today).date, "Custom dates");
        assert_eq!(apply(&q, "Any time", today), r#"subject:"a b""#);
        assert_eq!(apply("x", "From", today), "x from:");
        assert_eq!(apply("", "Subject", today), "subject:");
        assert_eq!(apply("to: x", "To", today), "x to:", "an empty key is not added twice");
        // The row shows what the query does: the last of is:read and
        // is:unread wins, and so does the last after:.
        let q = "is:unread is:read";
        assert_eq!(parse(q).unwrap().read, Some(true));
        assert!(!shown(q, today).unread);
        assert_eq!(apply(q, "Unread", today), "is:unread", "turning it on drops the read term");
        assert_eq!(parse(&apply(q, "Unread", today)).unwrap().read, Some(false));
        let q = "is:read is:unread";
        assert!(shown(q, today).unread);
        assert_eq!(apply(q, "Unread", today), "", "turning it off drops both");
        let q = "after:2026-05-01 after:2026-12-06";
        assert_eq!(parse(q).unwrap().after, Some(day("2026-12-06")));
        assert_eq!(shown(q, today).date, "Last 7 days");
        assert_eq!(shown("after:2026-12-06 after:2026-05-01", today).date, "Custom dates");
        assert!(shown("is:unread is:", today).unread, "a key with nothing after it yet is skipped");
        // A quote still open while typing is closed, so the added term stays
        // its own term instead of becoming part of the quoted text.
        let q = apply(r#"subject:"half typed"#, "Unread", today);
        assert_eq!(q, r#"subject:"half typed" is:unread"#);
        assert!(shown(&q, today).unread);
        assert_eq!(parse(&q).unwrap().read, Some(false));
        assert_eq!(apply(r#"from:"ann"#, "To", today), r#"from:"ann" to:"#);
        assert_eq!(apply("café MÜLLER", "Flagged", today), "café MÜLLER is:flagged", "other text is kept as typed");
        // Every query the row builds parses.
        for c in ["Unread", "Flagged", "Attachments", "Today", "Last 30 days", "This year"] {
            assert!(parse(&apply("hello", c, today)).is_ok(), "{c}");
        }
    }
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod store_tests;
