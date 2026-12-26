//! The parts of a query beyond plain terms: `OR`, `NOT`, sizes and days.
use super::*;

/// Reads the terms into `f`: all of them must match, `OR` joins the terms on
/// its two sides, and a term with `NOT` or `-` must not match. An operator
/// with nothing to join yet, as while typing, says nothing.
pub(super) fn read(terms: Vec<Term>, f: &mut Filter) -> Result<(), String> {
    let mut groups: Vec<Vec<Term>> = vec![];
    let mut or = false;
    for t in terms {
        if t.key == OPERATOR {
            or = t.value == "or" && !groups.is_empty();
        } else if !t.value.is_empty() {
            match groups.last_mut().filter(|_| or) {
                Some(group) => group.push(t),
                None => groups.push(vec![t]),
            }
            or = false;
        }
    }
    for mut group in groups {
        if group.len() > 1 {
            f.any.push(group.into_iter().map(alone).collect::<Result<_, _>>()?);
        } else if let Some(t) = group.pop() {
            if t.key.starts_with('-') {
                f.not.extend(alone(t)?.not);
            } else {
                f.add(t)?;
            }
        }
    }
    Ok(())
}

/// One term as a filter of its own.
fn alone(mut t: Term) -> Result<Filter, String> {
    let mut f = Filter::default();
    let not = t.key.starts_with('-');
    t.key = t.key.trim_start_matches('-').to_owned();
    if t.key == "folder" {
        return Err(i18n::tr("folder: can't be combined with OR or NOT.").into());
    }
    f.add(t)?;
    Ok(if not { Filter { not: vec![f], ..Default::default() } } else { f })
}

impl Filter {
    /// The filters inside this one.
    pub fn nested(&self) -> impl Iterator<Item = &Filter> {
        self.any.iter().flatten().chain(&self.not)
    }
    /// Whether a size is asked for, also in an `OR` or left out.
    pub fn asks_for_size(&self) -> bool {
        self.larger.is_some() || self.smaller.is_some() || self.nested().any(Filter::asks_for_size)
    }
    /// Whether the mailbox addresses are needed, also in an `OR` or left out.
    pub fn asks_for_me(&self) -> bool {
        self.to_me || self.mentioned || self.nested().any(Filter::asks_for_me)
    }
    /// Says which addresses are the mailbox's own, normalized.
    pub fn sent_from(&mut self, own: &[String]) {
        self.own = own.to_vec();
        for f in self.any.iter_mut().flatten().chain(&mut self.not) {
            f.sent_from(own);
        }
    }
}

/// `5mb`, `300 kb` or `1200` in bytes.
fn bytes(text: &str) -> Option<u64> {
    let text = normalize_digits(text.trim());
    let digits = text.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(text.len());
    let number: f64 = text[..digits].parse().ok()?;
    let unit = match text[digits..].trim() {
        "" | "b" => 1.0,
        "k" | "kb" => 1024.0,
        "m" | "mb" => 1024.0 * 1024.0,
        "g" | "gb" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number * unit) as u64)
}

/// `size:>5mb`, `size:<100kb` or `size:1mb..5mb`; a size alone is the least.
pub(super) fn size(value: &str, f: &mut Filter) -> Result<(), String> {
    let refuse = || i18n::tr1("size: takes a size like size:>5mb, size:<100kb or size:1mb..5mb, not \"{}\".", &value);
    if let Some((least, most)) = value.split_once("..") {
        let (least, most) = (bytes(least).ok_or_else(refuse)?, bytes(most).ok_or_else(refuse)?);
        // Both ends are taken in.
        f.larger = (least > 0).then(|| least - 1);
        f.smaller = Some(most.saturating_add(1));
    } else if let Some(most) = value.strip_prefix("<=") {
        f.smaller = Some(bytes(most).ok_or_else(refuse)?.saturating_add(1));
    } else if let Some(most) = value.strip_prefix('<') {
        f.smaller = Some(bytes(most).ok_or_else(refuse)?);
    } else if let Some(more) = value.strip_prefix('>').filter(|m| !m.starts_with('=')) {
        f.larger = Some(bytes(more).ok_or_else(refuse)?);
    } else {
        let least = bytes(value.trim_start_matches(">=")).ok_or_else(refuse)?;
        f.larger = (least > 0).then(|| least - 1);
    }
    Ok(())
}

/// `received:2026-03-01`, with `>`, `>=`, `<` or `<=` before the day,
/// `received:2026-03-01..2026-03-31`, or a word such as `today`.
pub(super) fn received(value: &str, today: NaiveDate, f: &mut Filter) -> Result<(), String> {
    let next = |d: NaiveDate| d.succ_opt().unwrap_or(d);
    let month = |d: NaiveDate| d.with_day(1).unwrap_or(d);
    let year = |d: NaiveDate| NaiveDate::from_ymd_opt(d.year(), 1, 1).unwrap_or(d);
    let before = |d: NaiveDate| d.pred_opt().unwrap_or(d);
    let day = |v: &str| date("received", v.trim());
    let (after, until) = match value {
        "today" => (Some(today), Some(next(today))),
        "yesterday" => (Some(before(today)), Some(today)),
        "this month" => (Some(month(today)), None),
        "last month" => (Some(month(before(month(today)))), Some(month(today))),
        "this year" => (Some(year(today)), None),
        "last year" => (Some(year(before(year(today)))), Some(year(today))),
        v => {
            if let Some((a, b)) = v.split_once("..") {
                (Some(day(a)?), Some(next(day(b)?)))
            } else if let Some(d) = v.strip_prefix(">=") {
                (Some(day(d)?), None)
            } else if let Some(d) = v.strip_prefix('>') {
                (Some(next(day(d)?)), None)
            } else if let Some(d) = v.strip_prefix("<=") {
                (None, Some(next(day(d)?)))
            } else if let Some(d) = v.strip_prefix('<') {
                (None, Some(day(d)?))
            } else {
                let d = day(v)?;
                (Some(d), Some(next(d)))
            }
        }
    };
    f.after = after.or(f.after);
    f.before = until.or(f.before);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> Option<NaiveDate> {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
    }

    #[test]
    fn or_joins_its_neighbours_and_not_leaves_out() {
        let f = parse("budget OR from:ann is:unread -lunch NOT from:\"Bo Li\"").unwrap();
        assert_eq!((f.read, f.words.len()), (Some(false), 0));
        assert_eq!(f.any.len(), 1);
        assert_eq!((f.any[0][0].words[0].as_str(), f.any[0][1].from[0].as_str()), ("budget", "ann"));
        assert_eq!((f.not[0].words[0].as_str(), f.not[1].from[0].as_str()), ("lunch", "bo li"));
        // One of the two may be a term left out.
        assert_eq!(parse("a OR -b").unwrap().any[0][1].not[0].words, ["b"]);
        // Small letters, quotes, a lone dash and hyphenated words are text.
        assert_eq!(parse("this or that \"OR\" - co-op").unwrap().words, ["this", "or", "that", "or", "-", "co-op"]);
        // Nothing to join yet.
        for q in ["OR a", "a OR", "a AND", "a NOT", "a OR OR"] {
            let f = parse(q).unwrap();
            assert_eq!((f.words.len(), f.any.len(), f.not.len()), (1, 0, 0), "{q}");
        }
        assert!(parse("folder:Work OR a").is_err());
    }

    #[test]
    fn terms_left_out_do_not_count_as_asked_for() {
        let _l = i18n::test_support::ScopedLang::new(i18n::Lang::En);
        let today = day("2026-12-23").unwrap();
        assert!(!shown("-is:unread", today).unread);
        assert_eq!(field("-from:ann", "from"), "");
        let q = "a OR from:bo NOT from:ann -is:read";
        let texts: Vec<String> = chips(q).into_iter().map(|c| c.1).collect();
        assert_eq!(texts, ["a", "or", "From: bo", "Not From: ann", "Not Read"]);
        // An OR goes with the term it joined.
        assert_eq!(apply(q, "Remove:2", today), "a NOT from:ann -is:read");
        assert_eq!(apply(q, "Remove:0", today), "from:bo NOT from:ann -is:read");
        assert_eq!(apply(q, "Remove:1", today), "a from:bo NOT from:ann -is:read");
        assert_eq!(apply("x a OR b OR c", "Remove:1", today), "x b OR c");
        assert_eq!(apply("x a OR b OR c", "Remove:3", today), "x a OR c");
        assert_eq!(set_field("x from:a OR b from:c", "from", "d"), "x from:d OR b");
        assert_eq!(set_field("x from:a OR b", "from", ""), "x b");
    }

    #[test]
    fn sizes_and_days_in_each_form() {
        let s = |q: &str| parse(q).map(|f| (f.larger, f.smaller));
        assert_eq!(s("size:>5mb").unwrap(), (Some(5 * 1024 * 1024), None));
        assert_eq!(s("size:<100KB").unwrap(), (None, Some(102_400)));
        assert_eq!(s("size:1kb..2kb").unwrap(), (Some(1023), Some(2049)));
        assert_eq!(s("size:1.5k").unwrap(), (Some(1535), None));
        assert!(s("size:big").unwrap_err().contains("size:>5mb"));
        let today = day("2026-01-15").unwrap();
        let r = |v: &str| {
            let mut f = Filter::default();
            received(v, today, &mut f).map(|()| (f.after, f.before))
        };
        assert_eq!(r("today").unwrap(), (day("2026-01-15"), day("2026-01-16")));
        assert_eq!(r("last month").unwrap(), (day("2025-12-01"), day("2026-01-01")));
        assert_eq!(r("last year").unwrap(), (day("2025-01-01"), day("2026-01-01")));
        assert_eq!(r("2026-01-02").unwrap(), (day("2026-01-02"), day("2026-01-03")));
        assert_eq!(r(">2026-01-02").unwrap(), (day("2026-01-03"), None));
        assert_eq!(r("<=2026-01-02").unwrap(), (None, day("2026-01-03")));
        assert_eq!(r("2026-01-02..2026-01-04").unwrap(), (day("2026-01-02"), day("2026-01-05")));
        assert!(r("soon").is_err());
    }
}
