//! Message list sorting (matching Outlook's sort fields and both directions)
//! and Outlook-style relative list dates in the user's locale and Arabic.
use crate::i18n::{self, Lang};
use crate::store::Entry;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone};
use std::cmp::Ordering;

/// Fields by which the message list can be sorted, matching Outlook.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortField {
    #[default]
    Date,
    From,
    To,
    Subject,
    Size,
    Importance,
    Flagged,
    Category,
    Attachments,
    Read,
}

/// Sort direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    #[default]
    Desc,
}

/// Active sort order for the message list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MailSort {
    pub field: SortField,
    pub dir: SortDir,
}

impl Default for MailSort {
    fn default() -> Self {
        Self {
            field: SortField::Date,
            dir: SortDir::Desc,
        }
    }
}

impl SortField {
    pub const fn as_str(self) -> &'static str {
        match self {
            SortField::Date => "date",
            SortField::From => "from",
            SortField::To => "to",
            SortField::Subject => "subject",
            SortField::Size => "size",
            SortField::Importance => "importance",
            SortField::Flagged => "flagged",
            SortField::Category => "category",
            SortField::Attachments => "attachments",
            SortField::Read => "read",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "date" => Some(SortField::Date),
            "from" => Some(SortField::From),
            "to" => Some(SortField::To),
            "subject" => Some(SortField::Subject),
            "size" => Some(SortField::Size),
            "importance" => Some(SortField::Importance),
            "flagged" | "flag" => Some(SortField::Flagged),
            "category" | "categories" => Some(SortField::Category),
            "attachments" | "attachment" => Some(SortField::Attachments),
            "read" | "unread" => Some(SortField::Read),
            _ => None,
        }
    }

    /// Default direction when the user switches to a new sort field, matching Outlook.
    pub const fn default_dir(self) -> SortDir {
        match self {
            SortField::From | SortField::To | SortField::Subject | SortField::Category => {
                SortDir::Asc
            }
            SortField::Date
            | SortField::Size
            | SortField::Importance
            | SortField::Flagged
            | SortField::Attachments
            | SortField::Read => SortDir::Desc,
        }
    }
}

impl SortDir {
    pub const fn as_str(self) -> &'static str {
        match self {
            SortDir::Asc => "asc",
            SortDir::Desc => "desc",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "asc" | "ascending" | "oldest" => Some(SortDir::Asc),
            "desc" | "descending" | "newest" => Some(SortDir::Desc),
            _ => None,
        }
    }

    pub const fn flipped(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }
}

impl MailSort {
    pub const fn is_default(self) -> bool {
        matches!(self.field, SortField::Date) && matches!(self.dir, SortDir::Desc)
    }

    pub fn encode(self) -> String {
        format!("{}:{}", self.field.as_str(), self.dir.as_str())
    }

    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if let Some((f, d)) = trimmed.split_once(':') {
            if let (Some(field), Some(dir)) = (SortField::parse(f), SortDir::parse(d)) {
                return Self { field, dir };
            }
        }
        if let Some(field) = SortField::parse(trimmed) {
            return Self {
                field,
                dir: field.default_dir(),
            };
        }
        Self::default()
    }

    /// Applies a UI sort menu choice such as `"Mail sort:from"`, `"Mail sort:asc"`,
    /// `"Mail sort:desc"`, or `"Mail sort:flip"`.
    pub fn apply(self, choice: &str) -> Option<Self> {
        let key = choice.strip_prefix("Mail sort:").unwrap_or(choice);
        if key == "flip" {
            return Some(Self {
                field: self.field,
                dir: self.dir.flipped(),
            });
        }
        if let Some(dir) = SortDir::parse(key) {
            return Some(Self {
                field: self.field,
                dir,
            });
        }
        let field = SortField::parse(key)?;
        if field == self.field {
            Some(Self {
                field,
                dir: self.dir.flipped(),
            })
        } else {
            Some(Self {
                field,
                dir: field.default_dir(),
            })
        }
    }
}

/// Parses an RFC3339 date into Unix microseconds for stable sorting.
pub fn parse_timestamp_micros(raw: &str) -> i64 {
    DateTime::parse_from_rfc3339(raw)
        .map(|d| d.timestamp_micros())
        .unwrap_or(0)
}

/// Parses a message's importance string (`"high"`, `"low"`, `"normal"`) into a
/// compact signed rank: `1` = High, `0` = Normal, `-1` = Low.
pub fn parse_importance(raw: &str) -> i8 {
    match raw.trim().to_ascii_lowercase().as_str() {
        "high" | "urgent" | "1" | "2" => 1,
        "low" | "4" | "5" => -1,
        _ => 0,
    }
}

fn fold_key(s: &str) -> String {
    crate::search::normalize(s.trim())
}

/// Compares two mail list entries according to `sort`, keeping pinned messages
/// at the top (as Outlook does) and using newest-first date + id as tie-breakers.
pub fn compare_entries(a: &Entry, b: &Entry, sort: MailSort) -> Ordering {
    // Pinned messages stay on top in every sort mode, matching Outlook.
    let pin = b.pinned.cmp(&a.pinned);
    if pin != Ordering::Equal {
        return pin;
    }
    let primary = match sort.field {
        SortField::Date => parse_timestamp_micros(&a.received).cmp(&parse_timestamp_micros(&b.received)),
        SortField::From => fold_key(&a.subtitle).cmp(&fold_key(&b.subtitle)),
        SortField::To => fold_key(&a.to).cmp(&fold_key(&b.to)),
        SortField::Subject => fold_key(&a.title).cmp(&fold_key(&b.title)),
        SortField::Size => a.size.cmp(&b.size),
        SortField::Importance => a.importance.cmp(&b.importance),
        SortField::Flagged => a.flagged.cmp(&b.flagged),
        SortField::Category => {
            let ca = a.categories.first().map(|s| fold_key(s)).unwrap_or_default();
            let cb = b.categories.first().map(|s| fold_key(s)).unwrap_or_default();
            // In ascending order put categorized messages before uncategorized ones,
            // and vice-versa when flipped.
            match (ca.is_empty(), cb.is_empty()) {
                (false, true) => Ordering::Less,
                (true, false) => Ordering::Greater,
                _ => ca.cmp(&cb),
            }
        }
        SortField::Attachments => a.attach.cmp(&b.attach),
        // Desc ("Unread first"): unread (true) > read (false).
        SortField::Read => a.unread.cmp(&b.unread),
    };
    let ordered = match sort.dir {
        SortDir::Asc => primary,
        SortDir::Desc => primary.reverse(),
    };
    if ordered != Ordering::Equal {
        return ordered;
    }
    // Stable secondary order: newest first, then id descending.
    let by_date = parse_timestamp_micros(&b.received).cmp(&parse_timestamp_micros(&a.received));
    if by_date != Ordering::Equal {
        return by_date;
    }
    b.id.cmp(&a.id)
}

/// Start of the locale's current calendar week containing `today`.
/// English: Monday; Arabic: Sunday (matching `i18n::first_weekday()`).
fn week_start(today: NaiveDate) -> NaiveDate {
    let first = i18n::first_weekday();
    let offset = (7 + today.weekday().num_days_from_monday() as i64
        - first.num_days_from_monday() as i64)
        % 7;
    today - Duration::days(offset)
}

/// Formats a message timestamp in Outlook's message-list style:
/// - **Today**: local time (`HH:MM`, or Arabic-friendly 24h `HH:MM`)
/// - **Earlier this week** (on or after the locale's week start, before today):
///   short weekday name (`Mon`, `Tue`, ... / `الأحد`, `الاثنين`, ...)
/// - **Earlier this year**: short month and day (`Dec 12` / `12 ديسمبر`)
/// - **Other years**: short date with year (`Dec 12, 2025` / `12 ديسمبر 2025`)
///
/// Falls back to the first 10 characters when `raw` is not an RFC3339 timestamp.
pub fn format_list_date(raw: &str) -> String {
    format_list_date_at(raw, Local::now())
}

/// Deterministic version of [`format_list_date`] relative to `now` in `now`'s timezone.
pub fn format_list_date_at<Tz: TimeZone>(raw: &str, now: DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) else {
        return trimmed.chars().take(10).collect();
    };
    let local_dt = parsed.with_timezone(&now.timezone());
    let today = now.date_naive();
    let msg_day = local_dt.date_naive();

    if msg_day == today {
        return local_dt.format("%H:%M").to_string();
    }
    let start_of_week = week_start(today);
    if msg_day >= start_of_week && msg_day < today {
        return i18n::weekday_short(msg_day.weekday()).to_owned();
    }
    if msg_day.year() == today.year() {
        return match i18n::current_lang() {
            Lang::En => format!("{} {}", i18n::month_short(msg_day.month()), msg_day.day()),
            Lang::Ar => format!("{} {}", msg_day.day(), i18n::month_short(msg_day.month())),
        };
    }
    i18n::format_short_month_day_year(msg_day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn utc_plus(hours: i32, rfc3339: &str) -> DateTime<FixedOffset> {
        let tz = FixedOffset::east_opt(hours * 3600).unwrap();
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&tz)
    }

    #[test]
    fn outlook_list_dates_format_today_this_week_this_year_and_older_in_en_and_ar() {
        // Wednesday 2026-12-16 15:00 UTC
        let now = utc_plus(0, "2026-12-16T15:00:00Z");
        {
            let _g = i18n::test_support::ScopedLang::new(Lang::En);
            // Today -> time
            assert_eq!(format_list_date_at("2026-12-16T09:05:00Z", now), "09:05");
            // Monday of the same week (English week starts Monday) -> weekday
            assert_eq!(format_list_date_at("2026-12-14T11:30:00Z", now), "Mon");
            // Sunday before Monday -> last week in English -> short date (same year)
            assert_eq!(format_list_date_at("2026-12-13T11:30:00Z", now), "Dec 13");
            // Earlier in the same year -> short month & day
            assert_eq!(format_list_date_at("2026-03-04T08:00:00Z", now), "Mar 4");
            // Previous year -> short date with year
            assert_eq!(format_list_date_at("2025-11-20T08:00:00Z", now), "Nov 20, 2025");
            // Non-RFC3339 fallback
            assert_eq!(format_list_date_at("2026-12-10", now), "2026-12-10");
        }
        {
            let _g = i18n::test_support::ScopedLang::new(Lang::Ar);
            // Today -> time
            assert_eq!(format_list_date_at("2026-12-16T09:05:00Z", now), "09:05");
            // Sunday of the same week (Arabic week starts Sunday!) -> weekday
            assert_eq!(format_list_date_at("2026-12-13T11:30:00Z", now), "الأحد");
            // Saturday before Sunday -> last week in Arabic -> short date
            assert_eq!(format_list_date_at("2026-12-12T11:30:00Z", now), "12 ديسمبر");
            // Earlier in the same year
            assert_eq!(format_list_date_at("2026-03-04T08:00:00Z", now), "4 مارس");
            // Previous year
            assert_eq!(format_list_date_at("2025-11-20T08:00:00Z", now), "20 نوفمبر 2025");
        }
    }

    #[test]
    fn sort_encoding_parsing_and_toggling() {
        assert!(MailSort::default().is_default());
        assert_eq!(MailSort::default().encode(), "date:desc");
        assert_eq!(MailSort::parse("from:asc"), MailSort { field: SortField::From, dir: SortDir::Asc });
        assert_eq!(MailSort::parse("subject"), MailSort { field: SortField::Subject, dir: SortDir::Asc });
        assert_eq!(MailSort::parse("invalid"), MailSort::default());

        let s = MailSort::default();
        // Clicking Date again flips Desc -> Asc.
        let s = s.apply("Mail sort:date").unwrap();
        assert_eq!(s, MailSort { field: SortField::Date, dir: SortDir::Asc });
        // Switching to From selects its Outlook default (Asc).
        let s = s.apply("Mail sort:from").unwrap();
        assert_eq!(s, MailSort { field: SortField::From, dir: SortDir::Asc });
        // Explicit direction choice keeps the field.
        let s = s.apply("Mail sort:desc").unwrap();
        assert_eq!(s, MailSort { field: SortField::From, dir: SortDir::Desc });
    }

    #[test]
    fn compare_entries_keeps_pinned_first_and_sorts_every_field_both_directions() {
        let mk = |id: &str, from: &str, to: &str, subj: &str, dt: &str, size: u64, imp: i8, flag: bool, pin: bool, att: bool, unread: bool, cat: &str| Entry {
            id: id.into(),
            title: subj.into(),
            subtitle: from.into(),
            to: to.into(),
            received: dt.into(),
            size,
            importance: imp,
            flagged: flag,
            pinned: pin,
            attach: att,
            unread,
            categories: if cat.is_empty() { vec![] } else { vec![cat.into()] },
            ..Default::default()
        };
        let mut list = vec![
            mk("1", "Zoe", "Cy", "Beta", "2026-12-01T10:00:00Z", 500, 0, false, false, false, false, "Work"),
            mk("2", "Ann", "Bo", "Alpha", "2026-12-03T10:00:00Z", 100, 1, true, false, true, true, "AlphaCat"),
            mk("3", "Mid", "Ann", "Gamma", "2026-12-02T10:00:00Z", 900, -1, false, true, false, false, ""),
        ];
        let ids = |items: &mut Vec<Entry>, field: SortField, dir: SortDir| -> Vec<String> {
            items.sort_by(|a, b| compare_entries(a, b, MailSort { field, dir }));
            items.iter().map(|e| e.id.clone()).collect()
        };
        // Pinned ("3") always stays first.
        assert_eq!(ids(&mut list, SortField::Date, SortDir::Desc), ["3", "2", "1"]);
        assert_eq!(ids(&mut list, SortField::Date, SortDir::Asc), ["3", "1", "2"]);
        assert_eq!(ids(&mut list, SortField::From, SortDir::Asc), ["3", "2", "1"]);
        assert_eq!(ids(&mut list, SortField::From, SortDir::Desc), ["3", "1", "2"]);
        assert_eq!(ids(&mut list, SortField::To, SortDir::Asc), ["3", "2", "1"]);
        assert_eq!(ids(&mut list, SortField::Subject, SortDir::Asc), ["3", "2", "1"]);
        assert_eq!(ids(&mut list, SortField::Size, SortDir::Desc), ["3", "1", "2"]);
        assert_eq!(ids(&mut list, SortField::Size, SortDir::Asc), ["3", "2", "1"]);
        assert_eq!(ids(&mut list, SortField::Importance, SortDir::Desc), ["3", "2", "1"]);
        assert_eq!(ids(&mut list, SortField::Flagged, SortDir::Desc), ["3", "2", "1"]);
        assert_eq!(ids(&mut list, SortField::Attachments, SortDir::Desc), ["3", "2", "1"]);
        assert_eq!(ids(&mut list, SortField::Read, SortDir::Desc), ["3", "2", "1"]);
        assert_eq!(ids(&mut list, SortField::Category, SortDir::Asc), ["3", "2", "1"]);
    }
}
