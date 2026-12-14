//! Pure-Rust Umm al-Qura (Saudi civil) Hijri calendar conversion.
//!
//! Uses the official KACST / ICU / .NET Umm al-Qura month-length table covering
//! Hijri years 1318–1500 AH (Gregorian 1900-04-30 through 2077-11-16). Each
//! year is encoded as a 12-bit mask where bit `m - 1` is `1` if month `m` has
//! 30 days and `0` if it has 29 days.
#[cfg(test)]
use chrono::Duration;
use chrono::NaiveDate;

use crate::i18n::Lang;

/// First Hijri year in `MONTH_MASKS` (1 Muharram 1318 AH = 1900-04-30 CE).
pub const MIN_HIJRI_YEAR: i32 = 1318;
/// Last Hijri year in `MONTH_MASKS` (30 Dhu al-Hijjah 1500 AH = 2077-11-16 CE).
#[cfg(test)]
pub const MAX_HIJRI_YEAR: i32 = 1500;

/// Gregorian date corresponding to 1 Muharram 1318 AH (`1900-04-30`).
fn epoch_gregorian() -> NaiveDate {
    NaiveDate::from_ymd_opt(1900, 4, 30).expect("valid Umm al-Qura epoch")
}

/// 183 Umm al-Qura year month-length bitmasks for 1318 AH ..= 1500 AH.
/// Bit `i` (0..12) = 1 means month `i + 1` has 30 days, 0 means 29 days.
const MONTH_MASKS: [u16; 183] = [
    0x2EA, 0x6E9, 0xED2, 0xEA4, 0xD4A, 0xA96, 0x536, 0xAB5, 0xDAA, 0xBA4, 0xB49, 0xA93,
    0x52B, 0xA57, 0x4B6, 0xAB5, 0x5AA, 0xD55, 0xD2A, 0xA56, 0x4AE, 0x95D, 0x2EC, 0x6D5,
    0x6AA, 0x555, 0x4AB, 0x95B, 0x2BA, 0x575, 0xBB2, 0x764, 0x749, 0x655, 0x2AB, 0x55B,
    0xADA, 0x6D4, 0xEC9, 0xD92, 0xD25, 0xA4D, 0x2AD, 0x56D, 0xB6A, 0xB52, 0xAA5, 0xA4B,
    0x497, 0x937, 0x2B6, 0x575, 0xD6A, 0xD52, 0xA96, 0x92D, 0x25D, 0x4DD, 0xADA, 0x5D4,
    0xDA9, 0xD52, 0xAAA, 0x4D6, 0x9B6, 0x374, 0x769, 0x752, 0x6A5, 0x54B, 0xAAB, 0x55A,
    0xAD5, 0xDD2, 0xDA4, 0xD49, 0xA95, 0x52D, 0xA5D, 0x55A, 0xAD5, 0x6AA, 0x695, 0x52B,
    0xA57, 0x4AE, 0x976, 0x56C, 0xB55, 0xAAA, 0xA55, 0x4AD, 0x95D, 0x2DA, 0x5D9, 0xDB2,
    0xBA4, 0xB4A, 0xA55, 0x2B5, 0x575, 0xB6A, 0xBD2, 0xBC4, 0xB89, 0xA95, 0x52D, 0x5AD,
    0xB6A, 0x6D4, 0xDC9, 0xD92, 0xAA6, 0x956, 0x2AE, 0x56D, 0x36A, 0xB55, 0xAAA, 0x94D,
    0x49D, 0x95D, 0x2BA, 0x5B5, 0x5AA, 0xD55, 0xA9A, 0x92E, 0x26E, 0x55D, 0xADA, 0x6D4,
    0x6A5, 0x54B, 0xA97, 0x54E, 0xAAE, 0x5AC, 0xBA9, 0xD92, 0xB25, 0x64B, 0xCAB, 0x55A,
    0xB55, 0x6D2, 0xEA5, 0xE4A, 0xA95, 0x52D, 0xAAD, 0x36C, 0x759, 0x6D2, 0x695, 0x52D,
    0xA5B, 0x4BA, 0x9BA, 0x3B4, 0xB69, 0xB52, 0xAA6, 0x4B6, 0x96D, 0x2EC, 0x6D9, 0xEB2,
    0xD54, 0xD2A, 0xA56, 0x4AE, 0x96D, 0xD6A, 0xB54, 0xB29, 0xA93, 0x52B, 0xA57, 0x536,
    0xAB5, 0x6AA, 0xE93,
];

/// A date in the Umm al-Qura Hijri calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct HijriDate {
    pub year: i32,
    /// Month 1..=12 (1 = Muharram, 9 = Ramadan, 12 = Dhu al-Hijjah).
    pub month: u8,
    /// Day of month 1..=30.
    pub day: u8,
}

/// Days in a given Umm al-Qura `(year, month)` (`month` 1..=12).
#[cfg(test)]
pub fn days_in_month(year: i32, month: u8) -> Option<u8> {
    if !(MIN_HIJRI_YEAR..=MAX_HIJRI_YEAR).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let mask = MONTH_MASKS[(year - MIN_HIJRI_YEAR) as usize];
    Some(if (mask & (1u16 << (month - 1))) != 0 { 30 } else { 29 })
}

/// Total days in an Umm al-Qura year (354 or 355).
#[cfg(test)]
pub fn days_in_year(year: i32) -> Option<u32> {
    if !(MIN_HIJRI_YEAR..=MAX_HIJRI_YEAR).contains(&year) {
        return None;
    }
    let mask = MONTH_MASKS[(year - MIN_HIJRI_YEAR) as usize];
    Some(12 * 29 + mask.count_ones())
}

/// Converts a Gregorian `NaiveDate` to an Umm al-Qura `HijriDate`.
/// Returns `None` outside 1900-04-30 ..= 2077-11-16.
pub fn from_gregorian(date: NaiveDate) -> Option<HijriDate> {
    let mut rem = (date - epoch_gregorian()).num_days();
    if rem < 0 {
        return None;
    }
    for (idx, &mask) in MONTH_MASKS.iter().enumerate() {
        let year_days = (12 * 29 + mask.count_ones()) as i64;
        if rem < year_days {
            let year = MIN_HIJRI_YEAR + idx as i32;
            for m in 1u8..=12 {
                let mdays = if (mask & (1u16 << (m - 1))) != 0 { 30 } else { 29 };
                if rem < mdays {
                    return Some(HijriDate {
                        year,
                        month: m,
                        day: (rem + 1) as u8,
                    });
                }
                rem -= mdays;
            }
        }
        rem -= year_days;
    }
    None
}

/// Converts an Umm al-Qura `HijriDate` back to a Gregorian `NaiveDate`.
#[cfg(test)]
pub fn to_gregorian(hijri: HijriDate) -> Option<NaiveDate> {
    let mdays = days_in_month(hijri.year, hijri.month)?;
    if hijri.day == 0 || hijri.day > mdays {
        return None;
    }
    let mut offset: i64 = 0;
    for y in MIN_HIJRI_YEAR..hijri.year {
        offset += days_in_year(y)? as i64;
    }
    let mask = MONTH_MASKS[(hijri.year - MIN_HIJRI_YEAR) as usize];
    for m in 1u8..hijri.month {
        offset += if (mask & (1u16 << (m - 1))) != 0 { 30 } else { 29 };
    }
    offset += (hijri.day - 1) as i64;
    Some(epoch_gregorian() + Duration::days(offset))
}

const AR_MONTHS: [&str; 12] = [
    "محرم",
    "صفر",
    "ربيع الأول",
    "ربيع الآخر",
    "جمادى الأولى",
    "جمادى الآخرة",
    "رجب",
    "شعبان",
    "رمضان",
    "شوال",
    "ذو القعدة",
    "ذو الحجة",
];

const EN_MONTHS_SHORT: [&str; 12] = [
    "Muh",
    "Saf",
    "Rab I",
    "Rab II",
    "Jum I",
    "Jum II",
    "Raj",
    "Sha",
    "Ram",
    "Shaw",
    "Dhu Q",
    "Dhu H",
];

const EN_MONTHS_FULL: [&str; 12] = [
    "Muharram",
    "Safar",
    "Rabi' al-Awwal",
    "Rabi' al-Thani",
    "Jumada al-Ula",
    "Jumada al-Akhirah",
    "Rajab",
    "Sha'ban",
    "Ramadan",
    "Shawwal",
    "Dhu al-Qa'dah",
    "Dhu al-Hijjah",
];

/// Localized Hijri month name (Arabic full name or compact English abbreviation).
pub fn month_short(month: u8, lang: Lang) -> &'static str {
    let idx = month.saturating_sub(1).min(11) as usize;
    match lang {
        Lang::Ar => AR_MONTHS[idx],
        Lang::En => EN_MONTHS_SHORT[idx],
    }
}

/// Localized full Hijri month name.
pub fn month_full(month: u8, lang: Lang) -> &'static str {
    let idx = month.saturating_sub(1).min(11) as usize;
    match lang {
        Lang::Ar => AR_MONTHS[idx],
        Lang::En => EN_MONTHS_FULL[idx],
    }
}

/// Compact Hijri label for a calendar day cell. Shows the month name on the 1st
/// of a Hijri month or when `show_month` is true (e.g., first visible cell),
/// and otherwise shows just the Hijri day number so month cells stay uncluttered.
pub fn format_cell(date: NaiveDate, show_month: bool) -> String {
    let Some(h) = from_gregorian(date) else {
        return String::new();
    };
    let lang = crate::i18n::current_lang();
    if show_month || h.day == 1 {
        format!("{} {}", h.day, month_short(h.month, lang))
    } else {
        h.day.to_string()
    }
}

/// Full localized Hijri date for accessibility labels and headers (e.g. `"4 Rajab 1448 AH"` / `"4 رجب 1448 هـ"`).
pub fn format_long(date: NaiveDate) -> String {
    let Some(h) = from_gregorian(date) else {
        return String::new();
    };
    let lang = crate::i18n::current_lang();
    match lang {
        Lang::Ar => format!("{} {} {} هـ", h.day, month_full(h.month, lang), h.year),
        Lang::En => format!("{} {} {} AH", h.day, month_full(h.month, lang), h.year),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn known_umm_al_qura_dates_match_official_table() {
        let cases = [
            // Epoch and boundaries
            (g(1900, 4, 30), HijriDate { year: 1318, month: 1, day: 1 }),
            (g(1937, 3, 14), HijriDate { year: 1356, month: 1, day: 2 }),
            // Recent & upcoming Ramadan, Eid al-Fitr, and Islamic New Year dates
            (g(2024, 3, 11), HijriDate { year: 1445, month: 9, day: 1 }),
            (g(2024, 4, 10), HijriDate { year: 1445, month: 10, day: 1 }),
            (g(2025, 3, 1), HijriDate { year: 1446, month: 9, day: 1 }),
            (g(2025, 3, 30), HijriDate { year: 1446, month: 10, day: 1 }),
            (g(2025, 6, 26), HijriDate { year: 1447, month: 1, day: 1 }),
            (g(2026, 2, 18), HijriDate { year: 1447, month: 9, day: 1 }),
            (g(2026, 3, 20), HijriDate { year: 1447, month: 10, day: 1 }),
            (g(2026, 6, 16), HijriDate { year: 1448, month: 1, day: 1 }),
            (g(2026, 12, 13), HijriDate { year: 1448, month: 7, day: 4 }),
            (g(2027, 2, 8), HijriDate { year: 1448, month: 9, day: 1 }),
            (g(2077, 11, 16), HijriDate { year: 1500, month: 12, day: 30 }),
        ];
        for (greg, want) in cases {
            assert_eq!(from_gregorian(greg), Some(want), "from_gregorian({greg})");
            assert_eq!(to_gregorian(want), Some(greg), "to_gregorian({want:?})");
        }
        assert_eq!(from_gregorian(g(1900, 4, 29)), None);
        assert_eq!(from_gregorian(g(2077, 11, 17)), None);
    }

    #[test]
    fn round_trip_every_day_in_table_range() {
        let mut cur = g(1900, 4, 30);
        let end = g(2077, 11, 16);
        let mut count = 0usize;
        while cur <= end {
            let h = from_gregorian(cur).expect("in-range date converts");
            assert_eq!(to_gregorian(h), Some(cur), "round-trip failed for {cur} -> {h:?}");
            cur += Duration::days(1);
            count += 1;
        }
        assert_eq!(count, 64_850);
    }
}
