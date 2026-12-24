//! A search in the words a mail server takes: IMAP search keys, or the query
//! language of Microsoft's `$search`.
use super::*;
use chrono::Days;

/// A part of an IMAP search, as typed or as a string.
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    Raw(String),
    Text(String),
}
use Key::{Raw, Text};

const WITHOUT: &str =
    "The mail server can't search by attachment, file name, category or importance. Take that filter out to search on the server.";
const TOGETHER: &str =
    "The mail server can't join read, flagged or category filters with OR. Take them out to search on the server.";

/// Parses a query with the words as they were typed. A server knows nothing
/// of the spellings Bareed treats as the same.
pub fn parse_as_typed(query: &str) -> Result<Filter, String> {
    let mut f = Filter::default();
    let typed = terms(query).into_iter().map(|t| if t.key == OPERATOR { t } else { Term { value: t.raw_value.clone(), ..t } });
    grammar::read(typed.collect(), &mut f)?;
    Ok(f)
}

/// Whether a message of this time is within the days asked for, as they are
/// on this computer. Servers count days in a time zone of their own, so they
/// are asked for one more on each side.
pub fn within_days(f: &Filter, received: &str) -> bool {
    let zone = crate::zones::local();
    let start = |d: Option<NaiveDate>| d.and_then(|d| crate::zones::day_start(&zone, d));
    let (after, before) = (start(f.after), start(f.before));
    if after.is_none() && before.is_none() {
        return true;
    }
    chrono::DateTime::parse_from_rfc3339(received)
        .is_ok_and(|at| after.is_none_or(|t| at.timestamp_micros() >= t) && before.is_none_or(|t| at.timestamp_micros() < t))
}

fn day_before(d: NaiveDate) -> NaiveDate {
    d.checked_sub_days(Days::new(1)).unwrap_or(d)
}
fn day_after(d: NaiveDate) -> NaiveDate {
    d.checked_add_days(Days::new(1)).unwrap_or(d)
}

/// The IMAP keys for a search, all of which must match.
pub fn imap(f: &Filter) -> Result<Vec<Key>, String> {
    let mut wide = f.clone();
    wide.after = f.after.map(day_before);
    wide.before = f.before.map(day_after);
    let keys = imap_keys(&wide)?;
    Ok(if keys.is_empty() { vec![Raw("ALL".into())] } else { keys.concat() })
}

fn word(name: &str, value: &str) -> Vec<Key> {
    vec![Raw(name.into()), Text(value.into())]
}
fn raw(text: impl Into<String>) -> Vec<Key> {
    vec![Raw(text.into())]
}

/// One key that any of these match. `OR` takes exactly two.
fn either(mut keys: Vec<Vec<Key>>) -> Vec<Key> {
    let Some(last) = keys.pop() else { return raw("ALL") };
    let mut out = vec![];
    for key in keys {
        out.extend(raw("OR"));
        out.extend(key);
    }
    out.extend(last);
    out
}
fn opposite(key: Vec<Key>) -> Vec<Key> {
    [raw("NOT"), key].concat()
}
/// One key that all of these match, for a place that takes a single one.
fn both(mut keys: Vec<Vec<Key>>) -> Vec<Key> {
    match keys.len() {
        0 => raw("ALL"),
        1 => keys.remove(0),
        _ => opposite(either(keys.into_iter().map(opposite).collect())),
    }
}

/// Keys that each stand for one condition.
fn imap_keys(f: &Filter) -> Result<Vec<Vec<Key>>, String> {
    if f.attachment || f.important || !f.categories.is_empty() || !f.filename.is_empty() {
        return Err(i18n::tr(WITHOUT).into());
    }
    let mut out = vec![];
    for (name, values) in [
        ("TEXT", &f.words),
        ("FROM", &f.from),
        ("TO", &f.to),
        ("CC", &f.cc),
        ("BCC", &f.bcc),
        ("SUBJECT", &f.subject),
        ("BODY", &f.body),
    ] {
        out.extend(values.iter().map(|v| word(name, v)));
    }
    if f.to_me && !f.own.is_empty() {
        out.push(either(f.own.iter().map(|a| word("TO", a)).collect()));
    }
    for who in &f.participants {
        out.push(either(["FROM", "TO", "CC", "BCC"].iter().map(|name| word(name, who)).collect()));
    }
    if let Some(read) = f.read {
        out.push(raw(if read { "SEEN" } else { "UNSEEN" }));
    }
    if f.flagged {
        out.push(raw("FLAGGED"));
    }
    // In English whatever the language of the window.
    let day = |d: NaiveDate| {
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        format!("{}-{}-{:04}", d.day(), MONTHS[d.month0() as usize], d.year())
    };
    out.extend(f.after.map(|d| raw(format!("SINCE {}", day(d)))));
    out.extend(f.before.map(|d| raw(format!("BEFORE {}", day(d)))));
    // Servers take 32-bit sizes.
    out.extend(f.larger.map(|n| raw(format!("LARGER {}", n.min(u32::MAX.into())))));
    out.extend(f.smaller.map(|n| raw(format!("SMALLER {}", n.min(u32::MAX.into())))));
    for group in &f.any {
        let single = |one: &Filter| -> Result<Vec<Key>, String> { Ok(both(imap_keys(one)?)) };
        out.push(either(group.iter().map(single).collect::<Result<Vec<_>, _>>()?));
    }
    for one in &f.not {
        out.push(opposite(both(imap_keys(one)?)));
    }
    Ok(out)
}

/// The text of Microsoft's `$search`; empty when nothing of the search can be
/// asked there. `passes` then looks at the rest.
pub fn kql(f: &Filter) -> Result<String, String> {
    let mut wide = f.clone();
    wide.after = f.after.map(day_before);
    wide.before = f.before.map(day_after);
    wide.not.retain(|one| !only_seen_in_the_answer(one));
    Ok(kql_parts(&wide)?.join(" AND "))
}

/// Whether nothing but the message itself tells: its read state, its flag and
/// its categories can't be searched for.
fn only_seen_in_the_answer(f: &Filter) -> bool {
    f.read.is_some() || f.flagged || !f.categories.is_empty()
}

/// A value without what has a meaning in the query; in quotes, or for a
/// plain word also its longer forms.
fn quoted(value: &str) -> Option<String> {
    let clean: String = value.chars().map(|c| if c == '"' || c == '\\' || c == '*' || c.is_control() { ' ' } else { c }).collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        None
    } else if clean.chars().all(char::is_alphanumeric) {
        Some(format!("{clean}*"))
    } else {
        Some(format!("\"{clean}\""))
    }
}

fn kql_parts(f: &Filter) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = f.words.iter().filter_map(|w| quoted(w)).collect();
    for (name, values) in [
        ("from", &f.from),
        ("to", &f.to),
        ("cc", &f.cc),
        ("bcc", &f.bcc),
        ("subject", &f.subject),
        ("body", &f.body),
        ("participants", &f.participants),
        ("attachment", &f.filename),
    ] {
        out.extend(values.iter().filter_map(|v| quoted(v)).map(|v| format!("{name}:{v}")));
    }
    if f.to_me && !f.own.is_empty() {
        let me: Vec<String> = f.own.iter().filter_map(|a| quoted(a)).map(|a| format!("to:{a}")).collect();
        out.push(format!("({})", me.join(" OR ")));
    }
    if f.attachment {
        out.push("hasAttachments:true".into());
    }
    if f.important {
        out.push("importance:high".into());
    }
    out.extend(f.after.map(|d| format!("received>={}", d.format("%Y-%m-%d"))));
    out.extend(f.before.map(|d| format!("received<{}", d.format("%Y-%m-%d"))));
    out.extend(f.larger.map(|n| format!("size>{n}")));
    out.extend(f.smaller.map(|n| format!("size<{n}")));
    let one = |one: &Filter| -> Result<String, String> {
        if one.nested().chain([one]).any(only_seen_in_the_answer) {
            return Err(i18n::tr(TOGETHER).into());
        }
        Ok(format!("({})", kql_parts(one)?.join(" AND ")))
    };
    for group in &f.any {
        let group: Vec<String> = group.iter().map(one).collect::<Result<_, _>>()?;
        out.push(format!("({})", group.iter().filter(|g| *g != "()").cloned().collect::<Vec<_>>().join(" OR ")));
    }
    for left_out in &f.not {
        out.push(format!("NOT {}", one(left_out)?));
    }
    out.retain(|part| !matches!(part.as_str(), "()" | "NOT ()"));
    Ok(out)
}

/// Whether a message Microsoft found also has what `kql` could not ask for.
pub fn passes(f: &Filter, read: bool, flagged: bool, categories: &[String]) -> bool {
    let has = |want: &String| categories.iter().any(|c| normalize_category(c) == *want);
    f.read.is_none_or(|r| r == read)
        && (!f.flagged || flagged)
        && f.categories.iter().all(has)
        && !f.not.iter().any(|one| only_seen_in_the_answer(one) && passes(one, read, flagged, categories))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(query: &str) -> String {
        let text = |k: &Key| match k {
            Raw(r) => r.clone(),
            Text(t) => format!("{t:?}"),
        };
        let f = parse_as_typed(query).unwrap();
        imap(&f).unwrap().iter().map(text).collect::<Vec<_>>().join(" ")
    }
    fn asked(query: &str) -> String {
        kql(&parse_as_typed(query).unwrap()).unwrap()
    }

    #[test]
    fn imap_takes_every_term_it_has_a_key_for() {
        assert_eq!(keys("harbour plan"), r#"TEXT "harbour" TEXT "plan""#);
        assert_eq!(keys("from:ann subject:\"quarterly report\""), r#"FROM "ann" SUBJECT "quarterly report""#);
        assert_eq!(keys("is:unread is:flagged"), "UNSEEN FLAGGED");
        assert_eq!(keys("size:<100kb"), "SMALLER 102400");
        // One more day on each side; the exact ones are looked at here.
        assert_eq!(keys("after:2026-03-01 before:2026-04-01"), "SINCE 28-Feb-2026 BEFORE 2-Apr-2026");
        // The spelling typed, not the one Bareed compares by.
        assert_eq!(keys("مدرسة"), r#"TEXT "مدرسة""#);
    }

    #[test]
    fn imap_joins_and_leaves_out_with_one_key_each() {
        assert_eq!(keys("ann OR bo OR cy"), r#"OR TEXT "ann" OR TEXT "bo" TEXT "cy""#);
        assert_eq!(keys("-from:ann plan"), r#"TEXT "plan" NOT FROM "ann""#);
        assert_eq!(keys("participants:ann"), r#"OR FROM "ann" OR TO "ann" OR CC "ann" BCC "ann""#);
        assert_eq!(
            keys("ann OR received:2026-03-01..2026-03-31"),
            r#"OR TEXT "ann" NOT OR NOT SINCE 1-Mar-2026 NOT BEFORE 1-Apr-2026"#
        );
    }

    #[test]
    fn what_a_server_has_no_answer_for_is_refused() {
        for query in ["has:attachment", "filename:roof", "category:work", "is:important", "plan OR has:attachment"] {
            assert!(imap(&parse_as_typed(query).unwrap()).is_err(), "{query}");
        }
        assert!(kql(&parse_as_typed("plan OR is:unread").unwrap()).is_err());
    }

    #[test]
    fn microsoft_gets_its_query_language() {
        assert_eq!(asked("harbour plan"), "harbour* AND plan*");
        assert_eq!(asked("from:ann@x.test \"two words\""), "\"two words\" AND from:\"ann@x.test\"");
        assert_eq!(asked("has:attachment -subject:old"), "hasAttachments:true AND NOT (subject:old*)");
        assert_eq!(asked("ann OR bo"), "((ann*) OR (bo*))");
        assert_eq!(asked("after:2026-03-01"), "received>=2026-02-28");
        // Nothing typed can end the quotes or add an operator.
        assert_eq!(asked("a\\b*c"), "\"a b c\"");
        // Left to look at in the answer.
        assert_eq!(asked("is:unread -is:flagged"), "");
    }

    #[test]
    fn the_answer_is_held_to_the_rest_of_the_search() {
        let f = parse_as_typed("is:unread -is:flagged category:work").unwrap();
        let work = ["Work".to_owned()];
        assert!(passes(&f, false, false, &work));
        assert!(!passes(&f, true, false, &work));
        assert!(!passes(&f, false, true, &work));
        assert!(!passes(&f, false, false, &[]));
        let days = parse_as_typed("after:2026-03-10 before:2026-03-12").unwrap();
        assert!(within_days(&days, "2026-03-11T00:00:00Z"));
        assert!(!within_days(&days, "2026-03-08T12:00:00Z"));
        assert!(!within_days(&days, "2026-03-13T12:00:00Z"));
        assert!(!within_days(&days, "someday"));
    }
}
