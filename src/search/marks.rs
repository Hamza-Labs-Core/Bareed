//! What a search found inside a text, to show it to the reader.
use super::{normalize, parse, Filter};
use std::ops::Range;

/// The words of a query to mark, normalized, by where they were asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Words {
    pub sender: Vec<String>,
    pub subject: Vec<String>,
    pub text: Vec<String>,
    /// A result can show a recipient or file name in place of the body.
    pub preview: Vec<String>,
}

pub fn words(query: &str) -> Words {
    fn add(f: &Filter, out: &mut Words) {
        out.sender.extend(f.words.iter().chain(&f.from).chain(&f.participants).cloned());
        out.subject.extend(f.words.iter().chain(&f.subject).cloned());
        out.text.extend(f.words.iter().chain(&f.body).cloned());
        out.preview.extend(
            f.to.iter()
                .chain(&f.cc)
                .chain(&f.bcc)
                .chain(&f.participants)
                .chain(&f.filename)
                .cloned(),
        );
        // What the query leaves out is not in the results.
        for one in f.any.iter().flatten() {
            add(one, out);
        }
    }
    let mut out = Words::default();
    if let Ok(f) = parse(query) {
        add(&f, &mut out);
    }
    // One Latin letter would mark half of every line.
    out.preview.extend(out.text.iter().cloned());
    for list in [&mut out.sender, &mut out.subject, &mut out.text, &mut out.preview] {
        list.retain(|w| !w.is_empty() && !(w.len() == 1 && w.is_ascii()));
        list.sort();
        list.dedup();
    }
    out
}

/// Where `words` are in `text`: byte ranges in order, none touching another.
/// Letters match as the search matches them: any case, with or without
/// Arabic marks.
pub fn found(text: &str, words: &[String]) -> Vec<Range<usize>> {
    if words.is_empty() || text.is_empty() {
        return vec![];
    }
    // The text as the search reads it, and for each of its bytes the
    // character of `text` it came from.
    let (mut plain, mut from) = (String::with_capacity(text.len()), Vec::with_capacity(text.len()));
    for (at, c) in text.char_indices() {
        if c.is_ascii() {
            plain.push(c.to_ascii_lowercase());
        } else {
            plain.push_str(&normalize(c.encode_utf8(&mut [0; 4])));
        }
        from.resize(plain.len(), at);
    }
    let mut out: Vec<Range<usize>> = vec![];
    for word in words {
        for (at, _) in plain.match_indices(word.as_str()) {
            let last = from[at + word.len() - 1];
            // The marks written on the last letter go with it.
            let end = text[last..]
                .char_indices()
                .skip(1)
                .find(|(_, c)| c.is_ascii() || !normalize(c.encode_utf8(&mut [0; 4])).is_empty())
                .map_or(text.len(), |(i, _)| last + i);
            out.push(from[at]..end);
        }
    }
    out.sort_by_key(|r| (r.start, r.end));
    let mut joined: Vec<Range<usize>> = vec![];
    for r in out {
        match joined.last_mut().filter(|last| r.start <= last.end) {
            Some(last) => last.end = last.end.max(r.end),
            None => joined.push(r),
        }
    }
    joined
}

/// `text` as Markdown with every word that holds a match bold and underlined;
/// None when nothing matches. Whole words, so letters that join stay joined.
pub fn marked(text: &str, words: &[String]) -> Option<String> {
    use unicode_segmentation::UnicodeSegmentation;
    let found = found(text, words);
    if found.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len() * 2);
    let (mut next, mut open) = (0, false);
    // At the start of a line spaces are kept, and an empty line has one, as
    // Markdown would drop them.
    let mut fresh = true;
    for (at, piece) in text.split_word_bound_indices() {
        while next < found.len() && found[next].end <= at {
            next += 1;
        }
        let hit = found.get(next).is_some_and(|r| r.start < at + piece.len()) && piece.contains(char::is_alphanumeric);
        if hit != open {
            out.push_str(if hit { "<u>" } else { "</u>" });
            open = hit;
        }
        if hit {
            out.push_str("**");
        }
        for c in piece.chars() {
            match c {
                '\n' => {
                    out.push_str(if fresh { "\u{a0}  \n" } else { "  \n" });
                    fresh = true;
                    continue;
                }
                '\r' => continue,
                ' ' | '\t' if fresh => {
                    out.push('\u{a0}');
                    continue;
                }
                c if c.is_ascii_punctuation() => out.extend(['\\', c]),
                c => out.push(c),
            }
            fresh = false;
        }
        if hit {
            out.push_str("**");
        }
    }
    if open {
        out.push_str("</u>");
    }
    Some(out)
}

#[test]
fn matches_are_found_as_the_search_finds_them() {
    let all = |text: &str, query: &str| -> Vec<String> {
        found(text, &words(query).text).into_iter().map(|r| text[r].to_owned()).collect()
    };
    assert_eq!(all("The Plan, a plan and a planet", "plan"), ["Plan", "plan", "plan"]);
    assert_eq!(all("Straße 12", "12"), ["12"]);
    // Arabic with its marks, another form of the first letter, and digits.
    assert_eq!(all("وصلت الرِّسالةُ الأولى ٢٠٢٦", "الرسالة الاولى 2026"), ["الرِّسالةُ", "الأولى", "٢٠٢٦"]);
    assert_eq!(all("plan a, plan b", "\"plan b\" OR lunch"), ["plan b"]);
    assert!(all("a plan", "-plan is:unread").is_empty());
    assert!(all("a plan", "a").is_empty());
    assert_eq!(all("planplan", "plan"), ["planplan"]);
    let w = words("from:ann subject:budget body:totals");
    assert_eq!((w.sender, w.subject, w.text), (vec!["ann".into()], vec!["budget".into()], vec!["totals".into()]));
}

#[test]
fn a_marked_line_keeps_its_text() {
    let words = words("plan");
    assert_eq!(marked("Lunch", &words.text), None);
    assert_eq!(marked("a\n\n    plan", &words.text).unwrap(), "a  \n\u{a0}  \n\u{a0}\u{a0}\u{a0}\u{a0}<u>**plan**</u>");
    for text in ["a *planet* <b> [x](y)", "plan plan\nplan & plan", "خطة plan خطة", "__plan__ `plan` #1"] {
        let md = marked(text, &words.text).unwrap();
        assert!(md.contains("<u>**plan"), "{md}");
        assert!(slint::StyledText::from_markdown(&md).is_ok(), "{md}");
    }
}
