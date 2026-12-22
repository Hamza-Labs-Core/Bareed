//! Search queries like Outlook's: free text combined with `from:`, `to:`,
//! `subject:`, `category:`, `has:attachment`, `is:unread`, `is:read`, `is:flagged`,
//! `before:` and `after:` (dates as YYYY-MM-DD). Values with spaces go in
//! double quotes: `subject:"quarterly report"`, `"exact phrase"`.
//!
//! Parsing is cheap and pure; the store runs the parsed filter on the reader
//! thread (see `Store::search_mail`). The filter row in the list pane edits
//! the query text with `apply`, so typed and clicked filters are one query.
use crate::i18n;
use chrono::{Datelike, NaiveDate};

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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    /// Free text: every word must appear in the subject, sender, address, or body.
    pub words: Vec<String>,
    /// Each must appear in the sender's name or address.
    pub from: Vec<String>,
    /// Each must appear in a To recipient's name or address.
    pub to: Vec<String>,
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
    /// Received before this day (the day itself excluded), in local time.
    pub before: Option<NaiveDate>,
    /// Received on or after this day, in local time.
    pub after: Option<NaiveDate>,
    /// Un-normalized lowercased indexed terms (free words, `from:`, `subject:`),
    /// preserved for legacy v1 `"search"` posting lookup while v2 backfill runs.
    pub raw_indexed: Vec<String>,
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
    /// Whether this filter searches inside message bodies (free words or `body:`).
    pub fn searches_body(&self) -> bool {
        !self.words.is_empty() || !self.body.is_empty()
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
const KEYS: &[&str] = &["from", "to", "cc", "subject", "body", "category", "has", "is", "before", "after"];

/// Splits a query into terms. Double quotes group words, also after `key:`;
/// an unclosed quote runs to the end, so a query being typed still parses.
fn terms(query: &str) -> Vec<Term> {
    let mut out = vec![];
    let mut chars = query.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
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
        let (key, value) = match raw.split_once(':') {
            Some((k, _)) if KEYS.contains(&k.to_lowercase().as_str()) => {
                (k.to_lowercase(), text.split_once(':').map_or("", |(_, v)| v).to_owned())
            }
            _ => (String::new(), text),
        };
        let raw_value = value.trim().to_lowercase();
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

/// Parses a search query. Unknown `word:` terms (like "re:" or a web
/// address) are free text. A known key with nothing after it yet is
/// skipped, so the list does not flash an error mid-word; a value the key
/// cannot take is an error that says what it accepts.
pub fn parse(query: &str) -> Result<Filter, String> {
    let mut f = Filter::default();
    for t in terms(query) {
        if t.value.is_empty() {
            continue;
        }
        match t.key.as_str() {
            "" => {
                f.raw_indexed.push(t.raw_value);
                f.words.push(t.value);
            }
            "from" => {
                f.raw_indexed.push(t.raw_value);
                f.from.push(t.value);
            }
            "to" => f.to.push(t.value),
            "cc" => f.cc.push(t.value),
            "subject" => {
                f.raw_indexed.push(t.raw_value);
                f.subject.push(t.value);
            }
            "body" => f.body.push(t.value),
            "category" => f.categories.push(normalize_category(&t.value)),
            "has" => match t.value.as_str() {
                "attachment" | "attachments" => f.attachment = true,
                other => return Err(i18n::tr1("has: takes has:attachment, not \"{}\".", &other)),
            },
            "is" => match t.value.as_str() {
                "unread" => f.read = Some(false),
                "read" => f.read = Some(true),
                "flagged" | "starred" => f.flagged = true,
                other => return Err(i18n::tr1("is: takes is:unread, is:read or is:flagged, not \"{}\".", &other)),
            },
            "before" => f.before = Some(date("before", &t.value)?),
            "after" => f.after = Some(date("after", &t.value)?),
            _ => unreachable!(),
        }
    }
    if let (Some(after), Some(before)) = (f.after, f.before) {
        if after >= before {
            return Err(i18n::tr2("No day is both on or after {} and before {}.", &after, &before));
        }
    }
    Ok(f)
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
    let before = ts.iter().any(|t| t.key == "before");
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
        ts.retain(|t| !(t.key == key && values.contains(&t.value.as_str())));
        if !was {
            ts.push(Term { raw: add.into(), key: key.into(), raw_value: String::new(), value: String::new() });
        }
    };
    match choice {
        // is:read and is:unread exclude each other: either goes.
        "Unread" => toggle(&mut ts, on.unread, "is", &["unread", "read"], "is:unread"),
        "Flagged" => toggle(&mut ts, on.flagged, "is", &["flagged", "starred"], "is:flagged"),
        "Attachments" => toggle(&mut ts, on.attachment, "has", &["attachment", "attachments"], "has:attachment"),
        "From" | "To" | "Subject" => {
            let key = choice.to_lowercase();
            ts.retain(|t| !(t.key == key && t.value.is_empty()));
            let mut text = joined(&ts);
            if !text.is_empty() {
                text.push(' ');
            }
            return text + &key + ":";
        }
        c if DATES.contains(&c) => {
            ts.retain(|t| t.key != "after" && t.key != "before");
            if let Some(d) = date_start(c, today) {
                ts.push(Term { raw: format!("after:{}", d.format("%Y-%m-%d")), key: "after".into(), raw_value: String::new(), value: String::new() });
            }
        }
        _ => {}
    }
    joined(&ts)
}

/// The terms as query text, with a quote left open while typing closed, so a
/// term the filter row adds after it stays a term of its own.
fn joined(ts: &[Term]) -> String {
    ts.iter()
        .map(|t| if t.raw.matches('"').count() % 2 == 1 { format!("{}\"", t.raw) } else { t.raw.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(parse("is:important").unwrap_err().contains("is:unread"));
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
