//! Time zone names as Microsoft Graph gives them (Windows names such as
//! "Pacific Standard Time", or IANA names such as "Europe/Berlin") read as
//! real time zones, so a wall-clock time in one becomes an exact instant,
//! daylight saving time included.
//!
//! The rules come from the IANA time zone database bundled in Bareed
//! (`jiff-tzdb`), never from the system, so every platform reads a time the
//! same way and recent changes (such as Canada's and Morocco's in 2026) are
//! known even where the system's copy is old.
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Timelike, Utc};
use jiff::tz::{TimeZone, TimeZoneDatabase};
use std::sync::LazyLock;

pub fn names() -> Vec<String> {
    let mut names: Vec<_> = DATABASE.available().map(|name| name.to_string()).collect();
    names.sort_unstable();
    names
}

static DATABASE: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

/// Windows time zone names and the IANA zone each stands for: CLDR's
/// windowsZones primary ("001") mappings, plus the retired names Exchange
/// may still return.
const WINDOWS: &[(&str, &str)] = &[
    ("Dateline Standard Time", "Etc/GMT+12"),
    ("UTC-11", "Etc/GMT+11"),
    ("Aleutian Standard Time", "America/Adak"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Marquesas Standard Time", "Pacific/Marquesas"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("UTC-09", "Etc/GMT+9"),
    ("Pacific Standard Time (Mexico)", "America/Tijuana"),
    ("UTC-08", "Etc/GMT+8"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("British Columbia Standard Time", "America/Vancouver"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("Mountain Standard Time (Mexico)", "America/Mazatlan"),
    ("Mountain Standard Time", "America/Denver"),
    ("Alberta Standard Time", "America/Edmonton"),
    ("Yukon Standard Time", "America/Whitehorse"),
    ("Central America Standard Time", "America/Guatemala"),
    ("Central Standard Time", "America/Chicago"),
    ("Manitoba Standard Time", "America/Winnipeg"),
    ("Easter Island Standard Time", "Pacific/Easter"),
    ("Central Standard Time (Mexico)", "America/Mexico_City"),
    ("Canada Central Standard Time", "America/Regina"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("Eastern Standard Time (Mexico)", "America/Cancun"),
    ("Eastern Standard Time", "America/New_York"),
    ("Haiti Standard Time", "America/Port-au-Prince"),
    ("Cuba Standard Time", "America/Havana"),
    ("US Eastern Standard Time", "America/Indiana/Indianapolis"),
    ("Turks And Caicos Standard Time", "America/Grand_Turk"),
    ("Paraguay Standard Time", "America/Asuncion"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("Venezuela Standard Time", "America/Caracas"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("SA Western Standard Time", "America/La_Paz"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("Tocantins Standard Time", "America/Araguaina"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("Argentina Standard Time", "America/Argentina/Buenos_Aires"),
    ("Greenland Standard Time", "America/Nuuk"),
    ("Montevideo Standard Time", "America/Montevideo"),
    ("Magallanes Standard Time", "America/Punta_Arenas"),
    ("Saint Pierre Standard Time", "America/Miquelon"),
    ("Bahia Standard Time", "America/Bahia"),
    ("UTC-02", "Etc/GMT+2"),
    ("Mid-Atlantic Standard Time", "Etc/GMT+2"),
    ("Azores Standard Time", "Atlantic/Azores"),
    ("Cape Verde Standard Time", "Atlantic/Cape_Verde"),
    ("UTC", "Etc/UTC"),
    ("Coordinated Universal Time", "Etc/UTC"),
    ("GMT Standard Time", "Europe/London"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("Sao Tome Standard Time", "Africa/Sao_Tome"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("Jordan Standard Time", "Asia/Amman"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("West Bank Standard Time", "Asia/Hebron"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("FLE Standard Time", "Europe/Kyiv"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("South Sudan Standard Time", "Africa/Juba"),
    ("Kaliningrad Standard Time", "Europe/Kaliningrad"),
    ("Sudan Standard Time", "Africa/Khartoum"),
    ("Libya Standard Time", "Africa/Tripoli"),
    ("Namibia Standard Time", "Africa/Windhoek"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Belarus Standard Time", "Europe/Minsk"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("Volgograd Standard Time", "Europe/Volgograd"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Astrakhan Standard Time", "Europe/Astrakhan"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Russia Time Zone 3", "Europe/Samara"),
    ("Mauritius Standard Time", "Indian/Mauritius"),
    ("Saratov Standard Time", "Europe/Saratov"),
    ("Georgian Standard Time", "Asia/Tbilisi"),
    ("Caucasus Standard Time", "Asia/Yerevan"),
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("Qyzylorda Standard Time", "Asia/Qyzylorda"),
    ("Ekaterinburg Standard Time", "Asia/Yekaterinburg"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("India Standard Time", "Asia/Kolkata"),
    ("Sri Lanka Standard Time", "Asia/Colombo"),
    ("Nepal Standard Time", "Asia/Kathmandu"),
    ("Central Asia Standard Time", "Asia/Bishkek"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("Omsk Standard Time", "Asia/Omsk"),
    ("Myanmar Standard Time", "Asia/Yangon"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("Altai Standard Time", "Asia/Barnaul"),
    ("W. Mongolia Standard Time", "Asia/Hovd"),
    ("North Asia Standard Time", "Asia/Krasnoyarsk"),
    ("N. Central Asia Standard Time", "Asia/Novosibirsk"),
    ("Tomsk Standard Time", "Asia/Tomsk"),
    ("China Standard Time", "Asia/Shanghai"),
    ("North Asia East Standard Time", "Asia/Irkutsk"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("Ulaanbaatar Standard Time", "Asia/Ulaanbaatar"),
    ("Aus Central W. Standard Time", "Australia/Eucla"),
    ("Transbaikal Standard Time", "Asia/Chita"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("North Korea Standard Time", "Asia/Pyongyang"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Yakutsk Standard Time", "Asia/Yakutsk"),
    ("Cen. Australia Standard Time", "Australia/Adelaide"),
    ("AUS Central Standard Time", "Australia/Darwin"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("West Pacific Standard Time", "Pacific/Port_Moresby"),
    ("Tasmania Standard Time", "Australia/Hobart"),
    ("Vladivostok Standard Time", "Asia/Vladivostok"),
    ("Lord Howe Standard Time", "Australia/Lord_Howe"),
    ("Bougainville Standard Time", "Pacific/Bougainville"),
    ("Russia Time Zone 10", "Asia/Srednekolymsk"),
    ("Magadan Standard Time", "Asia/Magadan"),
    ("Norfolk Standard Time", "Pacific/Norfolk"),
    ("Sakhalin Standard Time", "Asia/Sakhalin"),
    ("Central Pacific Standard Time", "Pacific/Guadalcanal"),
    ("Russia Time Zone 11", "Asia/Kamchatka"),
    ("Kamchatka Standard Time", "Asia/Kamchatka"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("UTC+12", "Etc/GMT-12"),
    ("Fiji Standard Time", "Pacific/Fiji"),
    ("Chatham Islands Standard Time", "Pacific/Chatham"),
    ("UTC+13", "Etc/GMT-13"),
    ("Tonga Standard Time", "Pacific/Tongatapu"),
    ("Samoa Standard Time", "Pacific/Apia"),
    ("Line Islands Standard Time", "Pacific/Kiritimati"),
];

/// The IANA name of a Windows or IANA zone, as other calendars know it.
pub fn iana(name: &str) -> Option<&str> {
    let name = name.trim();
    if name.starts_with('<') || zone(name).is_none() {
        return None;
    }
    let windows = WINDOWS.iter().find(|(w, _)| w.eq_ignore_ascii_case(name));
    Some(windows.map_or(name, |(_, iana)| iana))
}

/// The time zone a Windows or IANA name stands for; None when Bareed
/// doesn't know the name.
pub fn zone(name: &str) -> Option<TimeZone> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    // A zone only one calendar file knows, as its own rules (see `invitation`).
    if name.starts_with('<') {
        return TimeZone::posix(name).ok();
    }
    let iana = WINDOWS
        .iter()
        .find(|(w, _)| w.eq_ignore_ascii_case(name))
        .map_or(name, |(_, iana)| iana);
    DATABASE.get(iana).ok()
}

/// A wall-clock time in `tz` as an exact instant. In a daylight saving gap it
/// is read with the offset from before the gap (02:30 on a spring-forward day
/// is 03:30); in a repeated hour, it is the first of the two.
pub fn instant_in(local: NaiveDateTime, tz: &TimeZone) -> Option<DateTime<Utc>> {
    let civil = jiff::civil::DateTime::new(
        local.year().try_into().ok()?,
        local.month() as i8,
        local.day() as i8,
        local.hour() as i8,
        local.minute() as i8,
        local.second() as i8,
        local.nanosecond().try_into().ok()?,
    )
    .ok()?;
    let at = tz.to_ambiguous_timestamp(civil).compatible().ok()?;
    DateTime::from_timestamp(at.as_second(), at.subsec_nanosecond().try_into().ok()?)
}

/// A wall-clock time in the named zone as an exact instant. In a daylight
/// saving gap it is read with the offset from before the gap (02:30 on a
/// spring-forward day is 03:30); in a repeated hour, it is the first of the two.
pub fn instant(local: NaiveDateTime, name: &str) -> Option<DateTime<Utc>> {
    instant_in(local, &zone(name)?)
}

/// This computer's time zone, with its rules from the bundled database;
/// a fixed offset (the one in effect now) if the system names a zone the
/// database lacks.
pub fn local() -> TimeZone {
    iana_time_zone::get_timezone()
        .ok()
        .and_then(|name| zone(&name))
        .unwrap_or_else(|| {
            let seconds = chrono::Local::now().offset().local_minus_utc();
            jiff::tz::Offset::from_seconds(seconds)
                .map(TimeZone::fixed)
                .unwrap_or(TimeZone::UTC)
        })
}

/// This computer's time zone by name, or UTC when Bareed doesn't know it.
pub fn local_name() -> String {
    iana_time_zone::get_timezone()
        .ok()
        .filter(|name| zone(name).is_some())
        .unwrap_or_else(|| "UTC".into())
}

/// The first instant of a day in `tz`, as microseconds since the epoch:
/// local midnight, or where a daylight saving change skips midnight (as in
/// Santiago or Havana), the first time the clocks show that day. When
/// midnight happens twice, the first one.
pub fn day_start(tz: &TimeZone, day: NaiveDate) -> Option<i64> {
    let civil = jiff::civil::date(
        day.year().try_into().ok()?,
        day.month() as i8,
        day.day() as i8,
    )
    .to_datetime(jiff::civil::Time::midnight());
    // `compatible` reads a time in a gap as the instant the gap ends, and a
    // repeated time as its first occurrence.
    let at = tz.to_ambiguous_timestamp(civil).compatible().ok()?;
    Some(at.as_microsecond())
}

/// An instant as wall-clock time in `tz`.
pub fn wall_clock_in(at: DateTime<Utc>, tz: &TimeZone) -> Option<NaiveDateTime> {
    let stamp =
        jiff::Timestamp::new(at.timestamp(), at.timestamp_subsec_nanos().try_into().ok()?).ok()?;
    let t = tz.to_datetime(stamp);
    NaiveDate::from_ymd_opt(t.year().into(), t.month() as u32, t.day() as u32)?.and_hms_nano_opt(
        t.hour() as u32,
        t.minute() as u32,
        t.second() as u32,
        t.subsec_nanosecond() as u32,
    )
}

/// An instant as wall-clock time in the named zone.
pub fn wall_clock(at: DateTime<Utc>, name: &str) -> Option<NaiveDateTime> {
    wall_clock_in(at, &zone(name)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").unwrap()
    }
    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().to_utc()
    }

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }
    fn start(zone_name: &str, d: &str) -> DateTime<Utc> {
        let micros = day_start(&zone(zone_name).unwrap(), day(d)).unwrap();
        DateTime::from_timestamp_micros(micros).unwrap()
    }
    fn hours(zone_name: &str, d: &str) -> i64 {
        let next = (day(d) + chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        (start(zone_name, &next) - start(zone_name, d)).num_minutes() / 60
    }

    #[test]
    fn a_day_starts_at_its_first_real_instant_even_when_midnight_is_skipped() {
        // Santiago springs forward at midnight (00:00 -> 01:00, 2026-09-06):
        // that day starts at 01:00 -03, the instant the gap ends, not at a
        // UTC guess; it is 23 hours long.
        assert_eq!(
            start("America/Santiago", "2026-09-06"),
            utc("2026-09-06T04:00:00Z")
        );
        assert_eq!(
            wall_clock(start("America/Santiago", "2026-09-06"), "America/Santiago"),
            Some(local("2026-09-06T01:00"))
        );
        assert_eq!(hours("America/Santiago", "2026-09-06"), 23);
        // It falls back at midnight (2026-04-05 00:00 -03 -> 2026-04-04
        // 23:00 -04): the day before runs 25 hours and the 5th starts at
        // the only midnight it has, 00:00 -04.
        assert_eq!(hours("America/Santiago", "2026-04-04"), 25);
        assert_eq!(
            start("America/Santiago", "2026-04-05"),
            utc("2026-04-05T04:00:00Z")
        );
        // Havana springs forward at midnight too (2026-03-08).
        assert_eq!(
            start("America/Havana", "2026-03-08"),
            utc("2026-03-08T05:00:00Z")
        );
        assert_eq!(hours("America/Havana", "2026-03-08"), 23);
        // A zone that falls back from 01:00 to midnight shows midnight
        // twice (2026-11-01 here): the day starts at the first.
        let doubled = TimeZone::posix("CST5CDT,M3.2.0/0,M11.1.0/1").unwrap();
        let at = |d: &str| day_start(&doubled, day(d)).unwrap();
        assert_eq!(
            DateTime::from_timestamp_micros(at("2026-11-01")).unwrap(),
            utc("2026-11-01T04:00:00Z")
        );
        assert_eq!((at("2026-11-02") - at("2026-11-01")) / 3_600_000_000, 25);
        assert_eq!((at("2026-03-09") - at("2026-03-08")) / 3_600_000_000, 23);
        // Changes at 02:00 leave midnight alone: 23- and 25-hour days.
        assert_eq!(
            start("America/New_York", "2026-03-08"),
            utc("2026-03-08T05:00:00Z")
        );
        assert_eq!(hours("America/New_York", "2026-03-08"), 23);
        assert_eq!(hours("America/New_York", "2026-11-01"), 25);
        assert_eq!(hours("America/New_York", "2026-06-01"), 24);
        assert_eq!(start("UTC", "2026-06-01"), utc("2026-06-01T00:00:00Z"));
        // The system's zone always resolves to something usable.
        assert!(day_start(&super::local(), day("2026-06-01")).is_some());
    }

    #[test]
    fn every_windows_name_maps_to_a_known_zone() {
        for (windows, iana) in WINDOWS {
            assert!(DATABASE.get(iana).is_ok(), "{windows} -> {iana}");
        }
    }

    #[test]
    fn windows_and_iana_names_resolve_with_daylight_saving_time() {
        // Winter and summer in the same Windows zone.
        assert_eq!(
            instant(local("2026-12-20T08:00"), "Pacific Standard Time"),
            Some(utc("2026-12-20T16:00:00Z"))
        );
        assert_eq!(
            instant(local("2026-07-20T08:00"), "Pacific Standard Time"),
            Some(utc("2026-07-20T15:00:00Z"))
        );
        assert_eq!(
            instant(local("2026-07-20T08:00"), "W. Europe Standard Time"),
            Some(utc("2026-07-20T06:00:00Z"))
        );
        assert_eq!(
            instant(local("2026-12-20T08:00"), "india standard time"),
            Some(utc("2026-12-20T02:30:00Z"))
        );
        assert_eq!(
            instant(local("2026-12-20T08:00"), "Europe/Berlin"),
            Some(utc("2026-12-20T07:00:00Z"))
        );
        assert_eq!(
            instant(local("2026-12-20T08:00"), "UTC"),
            Some(utc("2026-12-20T08:00:00Z"))
        );
        // 02:30 doesn't exist on the spring-forward day in Los Angeles.
        assert_eq!(
            instant(local("2026-03-08T02:30"), "Pacific Standard Time"),
            Some(utc("2026-03-08T10:30:00Z"))
        );
        // 01:30 happens twice in the fall: the first one.
        assert_eq!(
            instant(local("2026-11-01T01:30"), "Pacific Standard Time"),
            Some(utc("2026-11-01T08:30:00Z"))
        );
        assert_eq!(
            wall_clock(utc("2026-12-20T16:00:00Z"), "Tokyo Standard Time"),
            Some(local("2026-12-21T01:00"))
        );
        assert!(zone("tzone://Microsoft/Custom").is_none());
        assert!(zone("").is_none());
        assert!(instant(local("2026-12-20T08:00"), "Mars Standard Time").is_none());
    }

    #[test]
    fn the_bundled_time_zone_data_is_from_2026e_or_later() {
        // tzdb 2026e (Manitoba) is the oldest release with every 2026 rule
        // the tests below rely on. Versions sort as text ("2026e" < "2026f").
        assert!(
            jiff_tzdb::VERSION >= "2026e",
            "bundled tzdb {}",
            jiff_tzdb::VERSION
        );
        assert!(!DATABASE.is_definitively_empty());
    }

    #[test]
    fn the_2026_changes_in_canada_and_morocco_are_known() {
        // tzdb NEWS: British Columbia permanent -07 (2026b), Alberta
        // permanent -06 (2026c), Manitoba permanent -05 (2026e), each
        // modelled from 2026-11-01 02:00; Morocco permanent +00 from
        // 2026-09-20 (2026c). Older data has -08, -07, -06 and +01 here.
        let noon = local("2026-12-20T12:00");
        assert_eq!(
            instant(noon, "America/Vancouver"),
            Some(utc("2026-12-20T19:00:00Z"))
        );
        assert_eq!(
            instant(noon, "British Columbia Standard Time"),
            Some(utc("2026-12-20T19:00:00Z"))
        );
        assert_eq!(
            instant(noon, "America/Edmonton"),
            Some(utc("2026-12-20T18:00:00Z"))
        );
        assert_eq!(
            instant(noon, "Alberta Standard Time"),
            Some(utc("2026-12-20T18:00:00Z"))
        );
        assert_eq!(
            instant(noon, "America/Winnipeg"),
            Some(utc("2026-12-20T17:00:00Z"))
        );
        assert_eq!(
            instant(noon, "Manitoba Standard Time"),
            Some(utc("2026-12-20T17:00:00Z"))
        );
        assert_eq!(
            instant(noon, "Africa/Casablanca"),
            Some(utc("2026-12-20T12:00:00Z"))
        );
        assert_eq!(
            instant(noon, "Morocco Standard Time"),
            Some(utc("2026-12-20T12:00:00Z"))
        );
        assert_eq!(
            wall_clock(utc("2026-12-20T12:00:00Z"), "America/Vancouver"),
            Some(local("2026-12-20T05:00"))
        );
        assert_eq!(
            wall_clock(utc("2026-12-20T12:00:00Z"), "Africa/Casablanca"),
            Some(noon)
        );
        // Unchanged neighbours: Los Angeles and Chicago still fall back.
        assert_eq!(
            instant(noon, "Pacific Standard Time"),
            Some(utc("2026-12-20T20:00:00Z"))
        );
        assert_eq!(
            instant(noon, "Central Standard Time"),
            Some(utc("2026-12-20T18:00:00Z"))
        );
    }
}
