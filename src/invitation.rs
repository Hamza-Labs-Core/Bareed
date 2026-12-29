//! Meeting mail as calendar files carry it (iCalendar, RFC 5545, and its
//! scheduling messages, RFC 5546): reading an invitation, an update or a
//! cancellation, and writing the answer, a proposed new time, an invitation
//! or a cancellation. Pure text in and out: nothing here sends or stores.
//!
//! What an answer must repeat (the meeting's ID, its version, its times and
//! their time zone) is copied from the invitation as written, so the
//! organizer's calendar finds its own meeting.
use crate::store::val;
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Utc, Weekday};
use serde_json::{json, Value};

/// The largest calendar file read, and the most lines kept of one part.
pub const MAX_FILE: usize = 1 << 20;
const MAX_LINES: usize = 20_000;
/// People and left-out dates kept from one meeting.
const MAX_PEOPLE: usize = 500;
const MAX_LEFT_OUT: usize = 200;

/// One line of a calendar file, with its continuation lines joined.
#[derive(Clone, Debug, Default, PartialEq)]
struct Line {
    name: String,
    params: Vec<(String, String)>,
    value: String,
    /// The line as written, for repeating it.
    raw: String,
}
impl Line {
    fn read(raw: &str) -> Option<Self> {
        let raw: String = raw.chars().filter(|c| !c.is_control() || *c == '\t').collect();
        let (mut quoted, mut colon) = (false, None);
        let mut cuts = vec![];
        for (i, c) in raw.char_indices() {
            match c {
                '"' => quoted = !quoted,
                ';' if !quoted => cuts.push(i),
                ':' if !quoted => {
                    colon = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let colon = colon?;
        let mut pieces = vec![];
        let mut from = 0;
        for cut in cuts.into_iter().chain([colon]) {
            pieces.push(&raw[from..cut]);
            from = cut + 1;
        }
        let name = pieces.first()?.trim().to_ascii_uppercase();
        if name.is_empty() {
            return None;
        }
        let params = pieces[1..]
            .iter()
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().trim_matches('"').to_owned()))
            .collect();
        Some(Self { name, params, value: raw[colon + 1..].to_owned(), raw })
    }
    fn param(&self, name: &str) -> &str {
        self.params.iter().find(|p| p.0 == name).map_or("", |p| p.1.as_str())
    }
}

/// A person a meeting names.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Person {
    pub name: String,
    pub address: String,
    /// "required", "optional" or "resource".
    pub kind: &'static str,
    /// As Bareed's calendar writes a response: "accepted" and so on.
    pub response: &'static str,
}
impl Person {
    fn of(line: &Line) -> Option<Self> {
        let address = mail_address(&line.value).or_else(|| mail_address(line.param("EMAIL")))?;
        Some(Self {
            name: line.param("CN").trim().to_owned(),
            address,
            kind: match (line.param("CUTYPE"), line.param("ROLE")) {
                ("RESOURCE" | "ROOM", _) => "resource",
                (_, "OPT-PARTICIPANT" | "NON-PARTICIPANT") => "optional",
                _ => "required",
            },
            response: match line.param("PARTSTAT").to_ascii_uppercase().as_str() {
                "ACCEPTED" => "accepted",
                "TENTATIVE" => "tentativelyAccepted",
                "DECLINED" => "declined",
                _ => "none",
            },
        })
    }
    fn to_json(&self) -> Value {
        json!({"emailAddress":{"name":self.name,"address":self.address}})
    }
}
/// The address in `mailto:ann@example.com?subject=…`.
fn mail_address(value: &str) -> Option<String> {
    let value = value.trim();
    let bare = match value.get(..7) {
        Some(head) if head.eq_ignore_ascii_case("mailto:") => &value[7..],
        _ => value,
    };
    let bare = bare.split('?').next().unwrap_or("");
    let text = percent_encoding::percent_decode_str(bare).decode_utf8().ok()?.trim().to_owned();
    let fine = text.contains('@') && !text.contains(|c: char| c.is_whitespace() || c.is_control() || "<>,;\"".contains(c));
    fine.then_some(text)
}

/// A date or time a meeting names, in the zone it was written in.
#[derive(Clone, Debug, PartialEq)]
pub struct Moment {
    pub at: NaiveDateTime,
    /// An IANA or Windows zone name, or the rules of a zone only its file
    /// knows; empty for a time without one, which means the reader's own zone.
    pub zone: String,
    pub all_day: bool,
}
impl Moment {
    pub fn instant(&self) -> Option<DateTime<Utc>> {
        if self.zone.is_empty() {
            crate::zones::instant_in(self.at, &crate::zones::local())
        } else {
            crate::zones::instant(self.at, &self.zone)
        }
    }
    fn to_json(&self) -> Value {
        // All-day events keep their written dates, as the calendar stores
        // them; a time without a zone is one of the reader's own clock.
        let floating = (self.zone.is_empty() && !self.all_day).then(|| self.instant()).flatten();
        let at = floating.map_or(self.at, |t| t.naive_utc());
        let zone = if self.all_day || self.zone.is_empty() { "UTC" } else { self.zone.as_str() };
        json!({"dateTime":at.format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":zone})
    }
    fn plus(&self, by: Duration) -> Option<Self> {
        if self.all_day {
            return Some(Self { at: self.at.checked_add_signed(by)?, ..self.clone() });
        }
        // An exact length, so a meeting across a clock change keeps it.
        let end = self.instant()?.checked_add_signed(by)?;
        let at = if self.zone.is_empty() {
            crate::zones::wall_clock_in(end, &crate::zones::local())?
        } else {
            crate::zones::wall_clock(end, &self.zone)?
        };
        Some(Self { at, ..self.clone() })
    }
}

/// A meeting as its mail describes it.
#[derive(Clone, Debug, Default)]
pub struct Meeting {
    /// REQUEST, CANCEL, REPLY, COUNTER, or empty for a plain calendar file.
    pub method: String,
    pub uid: String,
    pub sequence: i64,
    /// The occurrence this is about, when it is one of a series.
    pub occurrence: Option<Moment>,
    pub subject: String,
    pub location: String,
    pub comment: String,
    pub start: Option<Moment>,
    pub end: Option<Moment>,
    pub organizer: Option<Person>,
    pub attendees: Vec<Person>,
    pub cancelled: bool,
    pub repeats: bool,
    /// The organizer said not to propose other times.
    pub no_counter: bool,
    /// When this was written: of two answers of one person, the later counts.
    pub stamp: Option<DateTime<Utc>>,
    /// The occurrences the same file moves or takes out.
    pub changed: Vec<Meeting>,
    /// The organizer added dates the rule doesn't name.
    pub extra_dates: bool,
    rule: String,
    left_out: Vec<Moment>,
    lines: Vec<Line>,
    zones: Vec<String>,
}
impl Meeting {
    /// The same meeting, about this occurrence of it, or about all of them.
    pub fn about(&self, occurrence: Option<Moment>) -> Meeting {
        Meeting { occurrence, ..self.clone() }
    }
}

/// `text` with its line breaks and marks as a calendar file escapes them.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(other) => out.push(other),
                None => {}
            },
            c => out.push(c),
        }
    }
    out
}
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        match c {
            '\\' | ';' | ',' => {
                out.push('\\');
                out.push(c);
            }
            '\n' | '\r' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}
/// A name as a parameter's value: quoted, without what would end the quote.
fn quoted(text: &str) -> String {
    let clean: String = text.chars().filter(|c| !c.is_control() && *c != '"').collect();
    format!("\"{}\"", clean.trim())
}

fn date(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text.get(..8)?, "%Y%m%d").ok()
}
fn clock(text: &str) -> Option<NaiveDateTime> {
    let text = text.trim_end_matches(['Z', 'z']);
    NaiveDateTime::parse_from_str(text, "%Y%m%dT%H%M%S")
        .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y%m%dT%H%M"))
        .ok()
}
/// `P1DT2H30M` and the like.
fn length(text: &str) -> Option<Duration> {
    let text = text.trim();
    let (sign, text) = match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.trim_start_matches('+')),
    };
    let mut total = Duration::zero();
    let mut digits = String::new();
    let mut any = false;
    for c in text.strip_prefix('P')?.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if c == 'T' && digits.is_empty() {
            continue;
        }
        let n: i64 = digits.parse().ok().filter(|n| *n <= 1_000_000)?;
        digits.clear();
        any = true;
        total = total.checked_add(&match c {
            'W' => Duration::weeks(n),
            'D' => Duration::days(n),
            'H' => Duration::hours(n),
            'M' => Duration::minutes(n),
            'S' => Duration::seconds(n),
            _ => return None,
        })?;
    }
    (any && digits.is_empty()).then(|| total * sign)
}

/// A zone a calendar file describes itself.
#[derive(Clone, Debug, Default)]
struct OwnZone {
    id: String,
    location: String,
    /// Daylight saving time, minutes from UTC, and when it starts each year.
    rules: Vec<ZoneRule>,
}
#[derive(Clone, Debug, Default)]
struct ZoneRule {
    offset: i32,
    daylight: bool,
    /// The years it holds for.
    from: NaiveDateTime,
    until: Option<NaiveDateTime>,
    month: u32,
    /// Which weekday of the month; none means the date itself.
    day: Option<(i32, Weekday)>,
    date: u32,
    time: NaiveTime,
}
fn offset(text: &str) -> Option<i32> {
    let (sign, digits) = match text.trim().split_at_checked(1)? {
        ("+", d) => (1, d),
        ("-", d) => (-1, d),
        _ => return None,
    };
    let hours: i32 = digits.get(..2)?.parse().ok()?;
    let minutes: i32 = digits.get(2..4)?.parse().ok()?;
    (hours <= 14 && minutes < 60).then_some(sign * (hours * 60 + minutes))
}
fn weekday(text: &str) -> Option<Weekday> {
    Some(match text {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}
/// `2TU` as the second Tuesday; the number is 0 when there is none.
fn numbered_day(text: &str) -> Option<(i32, Weekday)> {
    let split = text.len().checked_sub(2)?;
    let day = weekday(text.get(split..)?)?;
    let n = text.get(..split)?;
    Some((if n.is_empty() { 0 } else { n.parse().ok().filter(|n: &i32| (-5..=5).contains(n))? }, day))
}
fn parts(rule: &str) -> impl Fn(&str) -> String + '_ {
    move |name| {
        rule.split(';')
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_ascii_uppercase())
            .unwrap_or_default()
    }
}
/// The `n`th `day` of a month, counted from its end when negative.
fn nth(year: i32, month: u32, n: i32, day: Weekday) -> Option<NaiveDate> {
    if n > 0 {
        return NaiveDate::from_weekday_of_month_opt(year, month, day, n as u8);
    }
    (1..=5).rev().filter_map(|k| NaiveDate::from_weekday_of_month_opt(year, month, day, k)).nth((-n - 1).max(0) as usize)
}
impl ZoneRule {
    fn starts(&self, year: i32) -> Option<NaiveDateTime> {
        let day = match self.day {
            Some((n, day)) => nth(year, self.month, n, day)?,
            None => NaiveDate::from_ymd_opt(year, self.month, self.date)?,
        };
        Some(day.and_time(self.time))
    }
}
impl ZoneRule {
    /// The day it starts each year, as a POSIX zone writes it.
    fn posix(&self) -> Option<String> {
        let day = match self.day {
            Some((n, day)) => {
                let week = match n {
                    1..=4 => n,
                    5 | -1 => 5,
                    _ => return None,
                };
                format!("M{}.{week}.{}", self.month, day.num_days_from_sunday())
            }
            // The day's number in a year without 29 February.
            None => format!("J{}", NaiveDate::from_ymd_opt(2023, self.month, self.date)?.ordinal()),
        };
        Some(format!("{day}/{}", self.time.format("%-H:%M:%S")))
    }
}
impl OwnZone {
    /// The zone's own rules around `at` as a name `zones::zone` reads, so a
    /// series keeps its hour across a clock change.
    fn posix(&self, at: NaiveDateTime) -> Option<String> {
        let holds = |r: &ZoneRule| r.from <= at && r.until.is_none_or(|u| at <= u);
        let rule = |daylight: bool| {
            let of = || self.rules.iter().filter(move |r| r.daylight == daylight);
            of().filter(|r| holds(r)).max_by_key(|r| r.from).or_else(|| of().max_by_key(|r| r.from))
        };
        let written = |r: &ZoneRule| {
            let (h, m) = (r.offset.abs() / 60, r.offset.abs() % 60);
            // POSIX counts west of UTC as positive.
            let (name, sign) = if r.offset < 0 { ('-', "") } else { ('+', "-") };
            format!("<{name}{h:02}{m:02}>{sign}{h}:{m:02}")
        };
        let (standard, daylight) = (rule(false), rule(true));
        let text = match (standard, daylight) {
            (Some(s), Some(d)) if s.offset != d.offset && holds(d) => format!("{}{},{},{}", written(s), written(d), d.posix()?, s.posix()?),
            (Some(only), _) | (None, Some(only)) => written(only),
            (None, None) => return None,
        };
        crate::zones::zone(&text).is_some().then_some(text)
    }
    /// The zone's name when Bareed knows it.
    fn known(&self) -> Option<String> {
        known_zone(&self.id).or_else(|| known_zone(&self.location))
    }
    /// How far the zone is from UTC at `at`, by its own rules.
    fn offset(&self, at: NaiveDateTime) -> Option<i32> {
        self.rules
            .iter()
            .flat_map(|r| [at.year() - 1, at.year()].into_iter().filter_map(move |y| Some((r.starts(y)?, r.offset))))
            .filter(|(start, _)| *start <= at)
            .max_by_key(|(start, _)| *start)
            .map(|(_, o)| o)
            .or_else(|| self.rules.first().map(|r| r.offset))
    }
}
/// A zone name as calendar programs write it: an IANA or Windows name,
/// sometimes with the program's own path before it.
fn known_zone(name: &str) -> Option<String> {
    let name = name.trim().trim_matches('"');
    if name.is_empty() {
        return None;
    }
    let mut rest = name.trim_start_matches('/');
    loop {
        if crate::zones::zone(rest).is_some() {
            return Some(rest.to_owned());
        }
        rest = rest.split_once('/')?.1;
    }
}

fn moment(line: &Line, zones: &[OwnZone]) -> Option<Moment> {
    moment_of(line.value.trim(), line.param("TZID"), line.param("VALUE").eq_ignore_ascii_case("DATE"), zones)
}
fn moment_of(value: &str, tzid: &str, date_only: bool, zones: &[OwnZone]) -> Option<Moment> {
    if date_only || value.len() == 8 {
        return Some(Moment { at: date(value)?.and_time(NaiveTime::MIN), zone: String::new(), all_day: true });
    }
    let at = clock(value)?;
    if value.ends_with(['Z', 'z']) {
        return Some(Moment { at, zone: "UTC".into(), all_day: false });
    }
    if tzid.is_empty() {
        return Some(Moment { at, zone: String::new(), all_day: false });
    }
    let own = zones.iter().find(|z| z.id == tzid);
    if let Some(zone) = known_zone(tzid).or_else(|| own.and_then(OwnZone::known)) {
        return Some(Moment { at, zone, all_day: false });
    }
    // A zone only this file knows ("Customized Time Zone"): by its rules.
    if let Some(zone) = own.and_then(|z| z.posix(at)) {
        return Some(Moment { at, zone, all_day: false });
    }
    let away = own?.offset(at)?;
    Some(Moment { at: at.checked_sub_signed(Duration::minutes(away.into()))?, zone: "UTC".into(), all_day: false })
}

/// The calendar file among a message's attachments, decoded.
pub fn file(attachments: &Value) -> Option<Vec<u8>> {
    use base64::Engine;
    attachments
        .as_array()?
        .iter()
        .filter(|f| is_calendar(&val(f, "/contentType"), &val(f, "/name")))
        .find_map(|f| {
            let bytes = f["contentBytes"].as_str().filter(|b| b.len() <= MAX_FILE * 2)?;
            base64::engine::general_purpose::STANDARD.decode(bytes).ok()
        })
}
pub fn is_calendar(content_type: &str, name: &str) -> bool {
    let kind = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    matches!(kind.as_str(), "text/calendar" | "application/ics" | "text/x-vcalendar") || name.trim().to_ascii_lowercase().ends_with(".ics")
}

/// Reads the meeting in a calendar file; none when it holds no event.
type CalendarParts = (String, Vec<Vec<Line>>, Vec<(OwnZone, Vec<String>)>);
fn parse_parts(bytes: &[u8], strict: bool) -> Option<CalendarParts> {
    if bytes.len() > MAX_FILE {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_start_matches('\u{feff}');
    let mut joined: Vec<String> = vec![];
    for line in text.split('\n').map(|l| l.trim_end_matches('\r')) {
        match (line.strip_prefix([' ', '\t']), joined.last_mut()) {
            (Some(more), Some(last)) => last.push_str(more),
            _ => {
                if joined.len() >= MAX_LINES {
                    if strict { return None; }
                    break;
                }
                joined.push(line.to_owned());
            }
        }
    }
    let mut stack: Vec<String> = vec![];
    let mut method = String::new();
    let (mut events, mut event): (Vec<Vec<Line>>, Option<Vec<Line>>) = (vec![], None);
    let mut zones: Vec<(OwnZone, Vec<String>)> = vec![];
    let mut zone: Option<(OwnZone, Vec<String>)> = None;
    let mut calendar = false;
    for line in joined.iter().filter_map(|l| Line::read(l)) {
        let what = line.value.trim().to_ascii_uppercase();
        if line.name == "BEGIN" {
            // A second calendar in one file is another message.
            if what == "VCALENDAR" && calendar {
                if strict { return None; }
                break;
            }
            calendar |= what == "VCALENDAR";
            if stack.len() >= 8 {
                return None;
            }
            match what.as_str() {
                "VEVENT" if stack.last().is_some_and(|s| s == "VCALENDAR") => event = Some(vec![]),
                "VTIMEZONE" => zone = Some(Default::default()),
                "STANDARD" | "DAYLIGHT" => {
                    if let Some((z, _)) = &mut zone {
                        z.rules.push(ZoneRule { daylight: what == "DAYLIGHT", ..Default::default() });
                    }
                }
                _ => {}
            }
            stack.push(what.clone());
        }
        let inside = stack.last().cloned().unwrap_or_default();
        if let Some((z, raw)) = &mut zone {
            raw.push(line.raw.clone());
            match (inside.as_str(), line.name.as_str()) {
                ("VTIMEZONE", "TZID") => z.id = line.value.trim().to_owned(),
                ("VTIMEZONE", "X-LIC-LOCATION") => z.location = line.value.trim().to_owned(),
                ("STANDARD" | "DAYLIGHT", name) => {
                    if let Some(rule) = z.rules.last_mut() {
                        zone_line(rule, name, &line);
                    }
                }
                _ => {}
            }
        }
        if line.name == "END" {
            if stack.pop().is_none_or(|open| open != what) {
                if strict { return None; }
                break;
            }
            match what.as_str() {
                "VEVENT" => events.extend(event.take()),
                "VTIMEZONE" if zones.len() < 20 => zones.extend(zone.take()),
                _ => {}
            }
            continue;
        }
        if inside == "VCALENDAR" && line.name == "METHOD" {
            method = what;
        } else if inside == "VEVENT" && line.name != "BEGIN" {
            if let Some(event) = &mut event {
                event.push(line);
            }
        }
    }
    if strict && (!calendar || !stack.is_empty()) { return None; }
    Some((method, events, zones))
}

/// Import every UID and exception using the invitation reader's time-zone rules.
pub(crate) fn calendar_items(bytes: &[u8]) -> Option<Vec<Meeting>> {
    let (method, events, zones) = parse_parts(bytes, true)?;
    let own = zones.into_iter().map(|(zone,_)| zone).collect::<Vec<_>>();
    Some(events.into_iter().map(|lines| meeting(method.clone(), lines, &own, vec![])).collect())
}

pub fn read(bytes: &[u8]) -> Option<Meeting> {
    let (method, mut events, zones) = parse_parts(bytes, false)?;
    let single = |e: &Vec<Line>| e.iter().any(|l| l.name == "RECURRENCE-ID");
    // The series itself when the file also lists its changed occurrences.
    let at = events.iter().position(|e| !single(e)).unwrap_or(0);
    let lines = (at < events.len()).then(|| events.remove(at))?;
    let (own, raw): (Vec<OwnZone>, Vec<Vec<String>>) = zones.into_iter().unzip();
    let mut whole = meeting(method.clone(), lines, &own, raw.into_iter().map(|l| l.join("\r\n")).collect());
    whole.changed = events
        .into_iter()
        .filter(single)
        .take(MAX_LEFT_OUT)
        .map(|lines| meeting(method.clone(), lines, &own, vec![]))
        .filter(|m| m.uid == whole.uid && m.occurrence.is_some())
        .map(|m| Meeting { organizer: m.organizer.clone().or_else(|| whole.organizer.clone()), ..m })
        .collect();
    Some(whole)
}
fn zone_line(rule: &mut ZoneRule, name: &str, line: &Line) {
    match name {
        "TZOFFSETTO" => rule.offset = offset(&line.value).unwrap_or(0),
        "DTSTART" => {
            if let Some(at) = clock(line.value.trim()) {
                rule.from = at;
                rule.time = at.time();
                rule.date = at.day();
                if rule.month == 0 {
                    rule.month = at.month();
                }
            }
        }
        "RRULE" => {
            let part = parts(&line.value);
            if let Ok(month) = part("BYMONTH").parse::<u32>() {
                rule.month = month.clamp(1, 12);
            }
            rule.until = clock(&part("UNTIL"));
            // "The Sunday on or after the 8th" is the second one.
            let on = part("BYMONTHDAY").split(',').filter_map(|d| d.trim().parse::<i32>().ok()).filter(|d| (1..=31).contains(d)).min();
            rule.day = numbered_day(&part("BYDAY")).and_then(|(n, day)| match (n, on) {
                (0, Some(first)) if first > 22 => Some((-1, day)),
                (0, Some(first)) => Some(((first - 1) / 7 + 1, day)),
                (0, None) => None,
                _ => Some((n, day)),
            });
        }
        _ => {}
    }
}
fn meeting(method: String, lines: Vec<Line>, zones: &[OwnZone], raw_zones: Vec<String>) -> Meeting {
    let first = |name: &str| lines.iter().find(|l| l.name == name);
    let text = |name: &str| first(name).map(|l| unescape(&l.value).trim().to_owned()).unwrap_or_default();
    let when = |name: &str| first(name).and_then(|l| moment(l, zones));
    let start = when("DTSTART");
    let end = when("DTEND")
        .or_else(|| start.as_ref()?.plus(length(&first("DURATION")?.value)?))
        .or_else(|| {
            let start = start.as_ref()?;
            start.plus(if start.all_day { Duration::days(1) } else { Duration::zero() })
        });
    let left_out = lines
        .iter()
        .filter(|l| l.name == "EXDATE")
        .flat_map(|l| {
            let (zone, only) = (l.param("TZID"), l.param("VALUE").eq_ignore_ascii_case("DATE"));
            l.value.split(',').filter_map(move |v| moment_of(v.trim(), zone, only, zones)).collect::<Vec<_>>()
        })
        .take(MAX_LEFT_OUT)
        .collect();
    let rule = first("RRULE").map(|l| l.value.clone()).unwrap_or_default();
    Meeting {
        uid: first("UID").map(|l| l.value.trim().chars().take(1000).collect()).unwrap_or_default(),
        sequence: first("SEQUENCE").and_then(|l| l.value.trim().parse().ok()).unwrap_or(0),
        occurrence: when("RECURRENCE-ID"),
        subject: text("SUMMARY"),
        location: text("LOCATION"),
        comment: text("COMMENT"),
        organizer: first("ORGANIZER").and_then(Person::of),
        attendees: lines.iter().filter(|l| l.name == "ATTENDEE").filter_map(Person::of).take(MAX_PEOPLE).collect(),
        cancelled: method == "CANCEL" || text("STATUS").eq_ignore_ascii_case("CANCELLED"),
        repeats: !rule.is_empty() || lines.iter().any(|l| l.name == "RDATE"),
        extra_dates: lines.iter().any(|l| l.name == "RDATE"),
        stamp: when("DTSTAMP").as_ref().and_then(Moment::instant),
        changed: vec![],
        no_counter: text("X-MICROSOFT-DISALLOW-COUNTER").eq_ignore_ascii_case("TRUE"),
        zones: raw_zones,
        method,
        start,
        end,
        rule,
        left_out,
        lines,
    }
}

/// The user's reply to an invitation, as calendar programs name it.
pub fn part_stat(response: &str) -> &'static str {
    match response {
        "accept" => "ACCEPTED",
        "tentativelyAccept" => "TENTATIVE",
        _ => "DECLINED",
    }
}

impl Meeting {
    /// An invitation the user can answer: it asks, names its organizer and
    /// its time, and isn't the user's own.
    pub fn invites(&self, own: &[String]) -> bool {
        (self.method == "REQUEST" || self.method.is_empty() && self.invited(own).is_some())
            && !self.cancelled
            && !self.uid.is_empty()
            && self.start.is_some()
            && self.organizer.as_ref().is_some_and(|o| !is_own(&o.address, own))
    }
    /// The address of the user's this meeting was sent to.
    pub fn invited(&self, own: &[String]) -> Option<&Person> {
        self.attendees.iter().find(|a| is_own(&a.address, own))
    }
    /// CalDAV stores the same agenda, privacy and availability fields as the event editor.
    pub(crate) fn calendar_record(&self) -> Value {
        let mut v = self.to_json();
        for line in &self.lines {
            match line.name.as_str() {
                "DESCRIPTION" => v["body"] = json!({"contentType":"text","content":unescape(&line.value)}),
                "CLASS" if line.value.eq_ignore_ascii_case("PRIVATE") => v["sensitivity"] = json!("private"),
                "CLASS" if line.value.eq_ignore_ascii_case("CONFIDENTIAL") => v["sensitivity"] = json!("confidential"),
                "TRANSP" if line.value.eq_ignore_ascii_case("TRANSPARENT") => v["showAs"] = json!("free"),
                _ => {}
            }
        }
        v
    }

    /// The meeting as the reading pane and the calendar take it.
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "method":self.method,"iCalUId":self.uid,"sequence":self.sequence,"subject":self.subject,
            "location":{"displayName":self.location},"isAllDay":self.start.as_ref().is_some_and(|s| s.all_day),
            "isCancelled":self.cancelled,"repeats":self.repeats,"allowNewTimeProposals":!self.no_counter,
            "attendees":self.attendees.iter().map(|a| {
                let mut p = a.to_json();
                p["type"] = json!(a.kind);
                p["status"] = json!({"response":a.response});
                p
            }).collect::<Vec<_>>(),
        });
        for (name, at) in [("start", &self.start), ("end", &self.end), ("originalStart", &self.occurrence)] {
            if let Some(at) = at {
                v[name] = at.to_json();
            }
        }
        if let Some(o) = &self.organizer {
            v["organizer"] = o.to_json();
        }
        v
    }
    /// The calendar's own form of the series' rule; none for a rule the
    /// calendar can't draw, which then shows its first meeting only.
    pub fn recurrence(&self) -> Option<Value> {
        let start = self.start.as_ref()?;
        if self.rule.is_empty() {
            return None;
        }
        let part = parts(&self.rule);
        let days = |list: &str| -> Option<Vec<(i32, Weekday)>> { list.split(',').filter(|d| !d.is_empty()).map(numbered_day).collect() };
        let by_day = days(&part("BYDAY"))?;
        let names = |days: &[(i32, Weekday)]| -> Vec<&'static str> { days.iter().map(|d| day_name(d.1)).collect() };
        let single = |name: &str| -> Option<Option<i64>> {
            let text = part(name);
            if text.is_empty() { Some(None) } else { text.parse().ok().map(Some) }
        };
        if ["BYYEARDAY", "BYWEEKNO", "BYHOUR", "BYMINUTE", "BYSECOND"].iter().any(|p| !part(p).is_empty()) {
            return None;
        }
        let (month_day, month) = (single("BYMONTHDAY")?, single("BYMONTH")?);
        let position = single("BYSETPOS")?;
        if month_day.is_some_and(|d| !(1..=31).contains(&d)) || month.is_some_and(|m| !(1..=12).contains(&m)) {
            return None;
        }
        let interval = part("INTERVAL").parse::<i64>().unwrap_or(1).clamp(1, 10_000);
        let index = || -> Option<&'static str> {
            let n = position.or(by_day.first().filter(|d| d.0 != 0).map(|d| d.0.into()))?;
            if by_day.len() > 1 && by_day.iter().any(|d| d.0 != 0) {
                return None;
            }
            Some(match n {
                1 => "first",
                2 => "second",
                3 => "third",
                4 => "fourth",
                -1 => "last",
                _ => return None,
            })
        };
        let date = start.at.date();
        let mut pattern = match (part("FREQ").as_str(), by_day.is_empty()) {
            ("DAILY", true) => json!({"type":"daily"}),
            // "Every weekday" is written as days of a daily rule too.
            ("DAILY", false) if interval == 1 => json!({"type":"weekly","daysOfWeek":names(&by_day)}),
            ("WEEKLY", _) => {
                let days = if by_day.is_empty() { vec![day_name(date.weekday())] } else { names(&by_day) };
                let first = weekday(&part("WKST")).unwrap_or(Weekday::Mon);
                json!({"type":"weekly","daysOfWeek":days,"firstDayOfWeek":day_name(first)})
            }
            ("MONTHLY", true) => json!({"type":"absoluteMonthly","dayOfMonth":month_day.unwrap_or(date.day().into())}),
            ("MONTHLY", false) if month_day.is_none() => json!({"type":"relativeMonthly","daysOfWeek":names(&by_day),"index":index()?}),
            ("YEARLY", true) => json!({"type":"absoluteYearly","month":month.unwrap_or(date.month().into()),
                "dayOfMonth":month_day.unwrap_or(date.day().into())}),
            ("YEARLY", false) if month_day.is_none() => json!({"type":"relativeYearly","month":month.unwrap_or(date.month().into()),
                "daysOfWeek":names(&by_day),"index":index()?}),
            _ => return None,
        };
        // A month named in a daily, weekly or monthly rule leaves others out.
        if month.is_some() && part("FREQ") != "YEARLY" {
            return None;
        }
        pattern["interval"] = json!(interval);
        let mut range = json!({"type":"noEnd","startDate":date.to_string()});
        if !start.zone.is_empty() {
            range["recurrenceTimeZone"] = json!(start.zone);
        }
        let (count, until) = (part("COUNT"), part("UNTIL"));
        if !count.is_empty() {
            range["type"] = json!("numbered");
            range["numberOfOccurrences"] = json!(count.parse::<u64>().ok()?.max(1));
        } else if !until.is_empty() {
            let last = match clock(&until) {
                Some(at) if until.ends_with('Z') && !start.zone.is_empty() => {
                    crate::zones::wall_clock(at.and_utc(), &start.zone)?.date()
                }
                Some(at) => at.date(),
                None => self::date(&until)?,
            };
            range["type"] = json!("endDate");
            range["endDate"] = json!(last.to_string());
        }
        Some(json!({"pattern":pattern,"range":range}))
    }
    /// The occurrences the organizer took out of the series.
    pub fn left_out(&self) -> &[Moment] {
        &self.left_out
    }

    /// The lines an answer repeats, as the organizer wrote them.
    fn repeated<'a>(&'a self, names: &'a [&str]) -> impl Iterator<Item = String> + 'a {
        self.lines.iter().filter(|l| names.contains(&l.name.as_str())).map(|l| l.raw.clone())
    }
    /// The answer `me` gives: one REPLY naming only them.
    pub fn reply(&self, me: &Person, response: &str, comment: &str, now: DateTime<Utc>) -> String {
        let one = |m: &Meeting| {
            let mut event: Vec<String> = m.repeated(&["UID", "RECURRENCE-ID", "ORGANIZER", "DTSTART", "DTEND", "DURATION", "SUMMARY", "LOCATION"]).collect();
            event.push(format!("SEQUENCE:{}", m.sequence));
            event.push(format!("DTSTAMP:{}", stamp(now)));
            event.push(attendee(me, part_stat(response), false));
            event.extend(comment_line(comment));
            event
        };
        let mut event = one(self);
        // An answer to the series covers its occurrences; several without
        // the series are answered one by one.
        for other in self.changed.iter().filter(|m| self.occurrence.is_some() && !m.cancelled) {
            event.extend(["END:VEVENT".to_owned(), "BEGIN:VEVENT".to_owned()]);
            event.extend(one(other));
        }
        envelope("REPLY", &self.zones, &event)
    }
    /// Another time for the meeting, in the zone it was planned in, with
    /// the organizer and everyone invited as they were.
    pub fn counter(&self, me: &Person, response: &str, start: DateTime<Utc>, end: DateTime<Utc>, comment: &str, now: DateTime<Utc>) -> String {
        let mut event: Vec<String> = self.repeated(&["UID", "RECURRENCE-ID", "ORGANIZER", "SUMMARY", "LOCATION"]).collect();
        event.push(format!("SEQUENCE:{}", self.sequence));
        event.push(format!("DTSTAMP:{}", stamp(now)));
        let tzid = self.lines.iter().find(|l| l.name == "DTSTART").map(|l| l.param("TZID")).unwrap_or("");
        let zone = self.start.as_ref().map(|s| s.zone.as_str()).unwrap_or("");
        let written = |name: &str, at: DateTime<Utc>| {
            // Its own zone's name goes back only when its rules came with it.
            let known = !tzid.is_empty() && !zone.is_empty() && zone != "UTC" && !tzid.contains('"');
            match crate::zones::wall_clock(at, zone).filter(|_| known) {
                Some(local) => format!("{name};TZID={}:{}", quoted_if(tzid), local.format("%Y%m%dT%H%M%S")),
                None => format!("{name}:{}", stamp(at)),
            }
        };
        event.push(written("DTSTART", start));
        event.push(written("DTEND", end));
        for (name, at) in [("X-MS-OLK-ORIGINALSTART", &self.start), ("X-MS-OLK-ORIGINALEND", &self.end)] {
            if let Some(at) = at.as_ref().filter(|m| !m.all_day).and_then(Moment::instant) {
                event.push(format!("{name}:{}", stamp(at)));
            }
        }
        event.extend(
            self.lines
                .iter()
                .filter(|l| l.name == "ATTENDEE")
                .filter(|l| !Person::of(l).is_some_and(|p| p.address.eq_ignore_ascii_case(&me.address)))
                .map(|l| l.raw.clone()),
        );
        event.push(attendee(me, part_stat(response), false));
        event.extend(comment_line(comment));
        envelope("COUNTER", &self.zones, &event)
    }
}
fn day_name(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "monday",
        Weekday::Tue => "tuesday",
        Weekday::Wed => "wednesday",
        Weekday::Thu => "thursday",
        Weekday::Fri => "friday",
        Weekday::Sat => "saturday",
        Weekday::Sun => "sunday",
    }
}
pub fn is_own(address: &str, own: &[String]) -> bool {
    own.iter().any(|a| a.trim().eq_ignore_ascii_case(address.trim()))
}
fn stamp(at: DateTime<Utc>) -> String {
    at.format("%Y%m%dT%H%M%SZ").to_string()
}
fn quoted_if(text: &str) -> String {
    if text.contains([':', ';', ',']) { format!("\"{text}\"") } else { text.to_owned() }
}
fn comment_line(comment: &str) -> Option<String> {
    let comment = comment.trim();
    (!comment.is_empty()).then(|| format!("COMMENT:{}", escape(comment)))
}
fn attendee(p: &Person, status: &str, ask: bool) -> String {
    let name = if p.name.trim().is_empty() { String::new() } else { format!(";CN={}", quoted(&p.name)) };
    let role = if p.kind == "optional" { "OPT-PARTICIPANT" } else { "REQ-PARTICIPANT" };
    let ask = if ask { ";RSVP=TRUE" } else { "" };
    format!("ATTENDEE;ROLE={role};PARTSTAT={status}{ask}{name}:mailto:{}", p.address)
}
/// A whole calendar file with lines no longer than the format allows.
fn envelope(method: &str, zones: &[String], event: &[String]) -> String {
    let mut out = String::new();
    let method = format!("METHOD:{method}");
    let head = ["BEGIN:VCALENDAR", "PRODID:-//Hamza Labs//Bareed//EN", "VERSION:2.0", "CALSCALE:GREGORIAN", &method];
    let lines = head
        .into_iter()
        .chain(zones.iter().flat_map(|z| z.split("\r\n")))
        .chain(["BEGIN:VEVENT"])
        .chain(event.iter().map(String::as_str))
        .chain(["END:VEVENT", "END:VCALENDAR"]);
    for line in lines {
        let mut room = 75;
        for c in line.chars() {
            if c.len_utf8() > room {
                out.push_str("\r\n ");
                room = 74;
            }
            room -= c.len_utf8();
            out.push(c);
        }
        out.push_str("\r\n");
    }
    out
}

/// The user's own meeting as mail: an invitation (or its update), or its
/// cancellation. `event` is the calendar's record of it, whose times are UTC
/// unless it lasts whole days.
pub fn organize(event: &Value, me: &Person, people: &[Person], cancel: bool, now: DateTime<Utc>) -> Option<String> {
    render_event(event, Some(me), people, cancel, now)
}

/// A forwarded file is a separate appointment, never an organizer request.
pub fn forward_file(event: &Value) -> Option<String> {
    let mut copy = event.clone();
    copy["iCalUId"] = json!(format!("{}@bareed.localhost", crate::store::uid()));
    copy["sequence"] = json!(0);
    render_event(&copy, None, &[], false, Utc::now())
}

pub(crate) fn calendar_file(event: &Value) -> Option<String> {
    Some(render_event(event, None, &[], false, Utc::now())?.replace("METHOD:PUBLISH\r\n", ""))
}

/// Exports a slice of calendar event records into a single RFC 5545 `.ics`
/// file, stripping untrusted bidi controls from user-visible text fields.
pub(crate) fn calendar_export(events: &[Value]) -> Option<String> {
    if events.is_empty() {
        return None;
    }
    let now = Utc::now();
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "PRODID:-//Hamza Labs//Bareed//EN".to_owned(),
        "VERSION:2.0".to_owned(),
        "CALSCALE:GREGORIAN".to_owned(),
    ];
    let mut rendered = 0usize;
    for event in events.iter().take(5_000) {
        let mut clean = event.clone();
        if let Some(subj) = clean["subject"].as_str() {
            clean["subject"] = json!(crate::bidi::strip_bidi_controls(subj));
        }
        if let Some(loc) = clean.pointer("/location/displayName").and_then(Value::as_str) {
            clean["location"]["displayName"] = json!(crate::bidi::strip_bidi_controls(loc));
        }
        let Some(single) = render_event(&clean, None, &[], false, now) else {
            continue;
        };
        let mut inside = false;
        for line in single.split("\r\n") {
            if line == "BEGIN:VEVENT" {
                inside = true;
            }
            if inside {
                lines.push(line.to_owned());
            }
            if line == "END:VEVENT" {
                break;
            }
        }
        if inside {
            rendered += 1;
        }
    }
    if rendered == 0 {
        return None;
    }
    lines.push("END:VCALENDAR".to_owned());
    let mut out = String::new();
    for line in lines {
        let mut room = 75;
        for c in line.chars() {
            if c.len_utf8() > room {
                out.push_str("\r\n ");
                room = 74;
            }
            room -= c.len_utf8();
            out.push(c);
        }
        out.push_str("\r\n");
    }
    tracing::info!(event = "calendar.exported", count = rendered, bytes = out.len());
    Some(out)
}

fn render_event(
    event: &Value,
    me: Option<&Person>,
    people: &[Person],
    cancel: bool,
    now: DateTime<Utc>,
) -> Option<String> {
    let at = |field: &str| -> Option<String> {
        let text = val(event, &format!("/{field}/dateTime"));
        let time = NaiveDateTime::parse_from_str(text.get(..19)?, "%Y-%m-%dT%H:%M:%S").ok()?;
        if event["isAllDay"] == true {
            return Some(format!(";VALUE=DATE:{}", time.format("%Y%m%d")));
        }
        let zone = val(event, &format!("/{field}/timeZone"));
        let moment = Moment { at: time, zone, all_day: false };
        Some(format!(":{}", stamp(moment.instant()?)))
    };
    let mut lines = vec![
        format!("UID:{}", val(event, "/iCalUId")),
        format!("SEQUENCE:{}", event["sequence"].as_i64().unwrap_or(0)),
        format!("DTSTAMP:{}", stamp(now)),
        format!("DTSTART{}", at("start")?),
        format!("DTEND{}", at("end")?),
        format!("SUMMARY:{}", escape(&val(event, "/subject"))),
        format!("STATUS:{}", if cancel { "CANCELLED" } else { "CONFIRMED" }),
        if event["showAs"] == "free" { "TRANSP:TRANSPARENT" } else { "TRANSP:OPAQUE" }.into(),
    ];
    match event["sensitivity"].as_str() {
        Some("private" | "personal") => lines.push("CLASS:PRIVATE".into()),
        Some("confidential") => lines.push("CLASS:CONFIDENTIAL".into()),
        _ => {}
    }
    let agenda = crate::calendar::editor::agenda(event);
    if !agenda.is_empty() {
        lines.push(format!("DESCRIPTION:{}", escape(&agenda)));
    }
    let place = val(event, "/location/displayName");
    if !place.trim().is_empty() {
        lines.push(format!("LOCATION:{}", escape(&place)));
    }
    let Some(me) = me else {
        return Some(envelope("PUBLISH", &[], &lines));
    };
    if cancel {
        lines.extend(comment_line(&val(event, "/cancelNote")));
    }
    let name = if me.name.trim().is_empty() { String::new() } else { format!(";CN={}", quoted(&me.name)) };
    lines.push(format!("ORGANIZER{name}:mailto:{}", me.address));
    lines.extend(people.iter().map(|p| {
        let status = match p.response {
            "accepted" => "ACCEPTED",
            "tentativelyAccepted" => "TENTATIVE",
            "declined" => "DECLINED",
            _ => "NEEDS-ACTION",
        };
        attendee(p, status, !cancel && status == "NEEDS-ACTION")
    }));
    Some(envelope(if cancel { "CANCEL" } else { "REQUEST" }, &[], &lines))
}
/// The people an event record invites.
pub fn people(event: &Value) -> Vec<Person> {
    event["attendees"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some(Person {
                name: val(a, "/emailAddress/name"),
                address: mail_address(&val(a, "/emailAddress/address"))?,
                kind: match a["type"].as_str() {
                    Some("optional") => "optional",
                    Some("resource") => "resource",
                    _ => "required",
                },
                response: match a["status"]["response"].as_str() {
                    Some("accepted") => "accepted",
                    Some("tentativelyAccepted") => "tentativelyAccepted",
                    Some("declined") => "declined",
                    _ => "none",
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVITE: &str = "BEGIN:VCALENDAR\r\nPRODID:-//Example//EN\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
        BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nBEGIN:STANDARD\r\nDTSTART:19701025T030000\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
        BEGIN:VEVENT\r\nUID:plan-1@example.test\r\nSEQUENCE:2\r\nDTSTAMP:20261201T080000Z\r\n\
        DTSTART;TZID=Europe/Berlin:20261215T100000\r\nDTEND;TZID=Europe/Berlin:20261215T113000\r\n\
        SUMMARY:Plan\\, part two\r\nLOCATION:Room 4\\; upstairs\r\n\
        ORGANIZER;CN=\"Lee, Ann\":mailto:ann@example.test\r\n\
        ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Sam:mailto:sam@exam\r\n ple.test\r\n\
        ATTENDEE;PARTSTAT=ACCEPTED;ROLE=OPT-PARTICIPANT:MAILTO:kim@example.test\r\n\
        BEGIN:VALARM\r\nACTION:DISPLAY\r\nSUMMARY:Alarm\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn own() -> Vec<String> {
        vec!["SAM@example.test".into()]
    }
    fn now() -> DateTime<Utc> {
        "2026-12-02T09:00:00Z".parse().unwrap()
    }

    #[test]
    fn an_invitation_gives_its_time_place_and_people() {
        let m = read(INVITE.as_bytes()).unwrap();
        assert!(m.invites(&own()));
        assert_eq!((m.uid.as_str(), m.sequence, m.subject.as_str(), m.location.as_str()), ("plan-1@example.test", 2, "Plan, part two", "Room 4; upstairs"));
        assert_eq!(m.organizer.as_ref().unwrap().name, "Lee, Ann");
        assert_eq!(m.invited(&own()).unwrap().address, "sam@example.test", "a line folded inside an address is joined");
        assert_eq!((m.attendees[1].kind, m.attendees[1].response), ("optional", "accepted"));
        let start = m.start.clone().unwrap();
        assert_eq!(start.zone, "Europe/Berlin");
        assert_eq!(start.instant().unwrap().to_rfc3339(), "2026-12-15T09:00:00+00:00");
        assert_eq!(m.to_json()["end"]["dateTime"], "2026-12-15T11:30:00");
        assert!(!m.invites(&["ann@example.test".into()]), "nobody answers their own meeting");
    }

    #[test]
    fn a_reply_repeats_the_meeting_and_names_only_the_one_answering() {
        let m = read(INVITE.as_bytes()).unwrap();
        let me = m.invited(&own()).unwrap().clone();
        let text = m.reply(&me, "accept", "See you; then", now());
        let r = read(text.as_bytes()).unwrap();
        assert_eq!((r.method.as_str(), r.uid.as_str(), r.sequence), ("REPLY", "plan-1@example.test", 2));
        assert_eq!(r.attendees.len(), 1);
        assert_eq!((r.attendees[0].address.as_str(), r.attendees[0].response), ("sam@example.test", "accepted"));
        assert_eq!(r.organizer, m.organizer);
        assert_eq!(r.start, m.start, "the original time zone is kept");
        assert_eq!(r.comment, "See you; then");
        assert!(text.contains("BEGIN:VTIMEZONE") && text.contains("DTSTART;TZID=Europe/Berlin:20261215T100000"));
        assert!(text.split("\r\n").all(|l| l.len() <= 75), "no line is longer than the format allows");
    }

    #[test]
    fn a_proposed_time_keeps_the_zone_the_organizer_and_everyone_invited() {
        let m = read(INVITE.as_bytes()).unwrap();
        let me = m.invited(&own()).unwrap().clone();
        let at = |t: &str| t.parse::<DateTime<Utc>>().unwrap();
        let text = m.counter(&me, "tentativelyAccept", at("2026-12-16T13:00:00Z"), at("2026-12-16T14:30:00Z"), "", now());
        let c = read(text.as_bytes()).unwrap();
        assert_eq!((c.method.as_str(), c.uid.as_str()), ("COUNTER", "plan-1@example.test"));
        assert!(text.contains("DTSTART;TZID=Europe/Berlin:20261216T140000"), "{text}");
        assert_eq!(c.organizer, m.organizer);
        let mut people: Vec<_> = c.attendees.iter().map(|a| (a.address.as_str(), a.response)).collect();
        people.sort_unstable();
        assert_eq!(people, [("kim@example.test", "accepted"), ("sam@example.test", "tentativelyAccepted")]);
    }

    #[test]
    fn an_update_and_a_cancellation_name_the_same_meeting() {
        let update = INVITE.replace("SEQUENCE:2", "SEQUENCE:3").replace("20261215T1", "20261217T1");
        let cancel = INVITE.replace("METHOD:REQUEST", "METHOD:CANCEL").replace("SEQUENCE:2", "SEQUENCE:4");
        let (a, b, c) = (read(INVITE.as_bytes()).unwrap(), read(update.as_bytes()).unwrap(), read(cancel.as_bytes()).unwrap());
        assert!(a.uid == b.uid && b.uid == c.uid && a.sequence < b.sequence && b.sequence < c.sequence);
        assert!(b.invites(&own()) && !c.invites(&own()) && c.cancelled);
        assert_ne!(a.start, b.start);
    }

    #[test]
    fn zones_are_known_by_windows_names_paths_or_their_own_rules() {
        let zoned = |id: &str| INVITE.replace("Europe/Berlin", id);
        for id in ["W. Europe Standard Time", "/freeassociation.example/Europe/Berlin"] {
            let m = read(zoned(id).as_bytes()).unwrap();
            assert_eq!(m.start.unwrap().instant().unwrap().to_rfc3339(), "2026-12-15T09:00:00+00:00", "{id}");
        }
        // Only the file knows this one, with summer time: a series in it keeps
        // its hour across the change, and the zone's own name goes back.
        let custom = zoned("Customized Time Zone").replace(
            "END:STANDARD\r\n",
            "END:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:19700329T020000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\n",
        );
        let at = |text: &str| read(text.as_bytes()).unwrap().start.unwrap().instant().unwrap().to_rfc3339();
        assert_eq!(at(&custom), "2026-12-15T09:00:00+00:00");
        assert_eq!(at(&custom.replace("20261215T", "20260715T")), "2026-07-15T08:00:00+00:00");
        let m = read(custom.as_bytes()).unwrap();
        let zone = m.start.clone().unwrap().zone;
        let hour = |day: &str| crate::zones::instant(NaiveDateTime::parse_from_str(day, "%Y-%m-%dT%H:%M").unwrap(), &zone).unwrap().to_rfc3339();
        assert_eq!(hour("2027-03-27T10:00"), "2027-03-27T09:00:00+00:00");
        assert_eq!(hour("2027-03-28T10:00"), "2027-03-28T08:00:00+00:00", "{zone}");
        assert_eq!(hour("2027-10-31T10:00"), "2027-10-31T09:00:00+00:00", "{zone}");
        // One without summer time, half an hour off, and west of UTC.
        let fixed = zoned("Own").replace("TZOFFSETTO:+0100", "TZOFFSETTO:-0330");
        assert_eq!(at(&fixed), "2026-12-15T13:30:00+00:00");
    }

    #[test]
    fn a_file_with_a_moved_and_a_cancelled_occurrence_keeps_both() {
        let one = |id: &str, start: &str, more: &str| {
            format!("BEGIN:VEVENT\r\nUID:plan-1@example.test\r\nSEQUENCE:2\r\nRECURRENCE-ID;TZID=Europe/Berlin:{id}\r\nDTSTART;TZID=Europe/Berlin:{start}\r\nDURATION:PT1H\r\nSUMMARY:Moved\r\n{more}END:VEVENT\r\n")
        };
        let extra = one("20261222T100000", "20261223T150000", "") + &one("20261229T100000", "20261229T100000", "STATUS:CANCELLED\r\n");
        let whole = INVITE.replace("SUMMARY:Plan", "RRULE:FREQ=WEEKLY\r\nSUMMARY:Plan").replace("END:VCALENDAR", &(extra.clone() + "END:VCALENDAR"));
        let m = read(whole.as_bytes()).unwrap();
        assert!(m.occurrence.is_none() && m.repeats && !m.cancelled);
        assert_eq!(m.changed.len(), 2);
        assert_eq!(m.changed[0].start.as_ref().unwrap().instant().unwrap().to_rfc3339(), "2026-12-23T14:00:00+00:00");
        assert_eq!(m.changed[0].organizer, m.organizer, "it names the series' organizer");
        assert!(m.changed[1].cancelled && !m.changed[0].cancelled);
        // Someone else's meeting in the same file isn't an occurrence of this one.
        assert!(read(whole.replace("UID:plan-1@example.test\r\nSEQUENCE:2\r\nRECURRENCE", "UID:x\r\nSEQUENCE:2\r\nRECURRENCE").as_bytes()).unwrap().changed.is_empty());
        // The answer to the series is one; two occurrences get two.
        let me = m.invited(&own()).unwrap().clone();
        assert_eq!(m.reply(&me, "accept", "", now()).matches("BEGIN:VEVENT").count(), 1);
        let two = extra.replace("STATUS:CANCELLED\r\n", "");
        let alone = read(format!("BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\n{two}END:VCALENDAR\r\n").as_bytes()).unwrap();
        let answer = read(alone.reply(&me, "accept", "", now()).as_bytes()).unwrap();
        assert_eq!((answer.changed.len(), answer.changed[0].attendees.len()), (1, 1));
        assert_eq!(answer.stamp, Some(now()));
    }

    #[test]
    fn whole_days_and_lengths() {
        let days = INVITE.replace("DTSTART;TZID=Europe/Berlin:20261215T100000", "DTSTART;VALUE=DATE:20261215").replace("DTEND;TZID=Europe/Berlin:20261215T113000\r\n", "");
        let v = read(days.as_bytes()).unwrap().to_json();
        assert_eq!((v["isAllDay"].clone(), v["end"]["dateTime"].clone()), (json!(true), json!("2026-12-16T00:00:00")));
        let long = INVITE.replace("DTEND;TZID=Europe/Berlin:20261215T113000", "DURATION:PT1H45M");
        assert_eq!(read(long.as_bytes()).unwrap().to_json()["end"]["dateTime"], "2026-12-15T11:45:00");
        assert!(length("P").is_none() && length("PT").is_none() && length("P1X").is_none());
        assert_eq!(length("P1DT2H"), Some(Duration::hours(26)));
    }

    #[test]
    fn rules_the_calendar_can_draw_are_translated_and_others_are_left() {
        let rule = |r: &str| read(INVITE.replace("SUMMARY:Plan", &format!("RRULE:{r}\r\nSUMMARY:Plan")).as_bytes()).unwrap().recurrence();
        let weekly = rule("FREQ=WEEKLY;INTERVAL=2;BYDAY=TU,TH;UNTIL=20270131T225900Z").unwrap();
        assert_eq!(weekly["pattern"]["daysOfWeek"], json!(["tuesday", "thursday"]));
        assert_eq!((weekly["pattern"]["interval"].clone(), weekly["range"]["endDate"].clone()), (json!(2), json!("2027-01-31")));
        assert_eq!(rule("FREQ=MONTHLY;BYDAY=3TU;COUNT=6").unwrap()["pattern"]["index"], "third");
        assert_eq!(rule("FREQ=MONTHLY;BYDAY=-1FR").unwrap()["pattern"]["index"], "last");
        assert_eq!(rule("FREQ=YEARLY").unwrap()["pattern"]["dayOfMonth"], 15);
        assert!(rule("FREQ=MONTHLY;BYMONTHDAY=1,15").is_none());
        assert!(rule("FREQ=HOURLY").is_none());
    }

    #[test]
    fn forwarding_uses_an_independent_uid_and_drops_attendees_and_notes() {
        let event = json!({"iCalUId":"original","sequence":9,"subject":"Review\nATTENDEE:fake","isAllDay":true,
            "start":{"dateTime":"2027-02-01T00:00:00"},"end":{"dateTime":"2027-02-03T00:00:00"},
            "attendees":[{"emailAddress":{"address":"secret@example.test"}}],"cancelNote":"internal"});
        let file = forward_file(&event).unwrap();
        assert!(file.contains("METHOD:PUBLISH") && file.contains("DTEND;VALUE=DATE:20270203"));
        for private in ["original", "secret@", "internal", "ORGANIZER:", "\nATTENDEE:"] {
            assert!(!file.contains(private));
        }
        assert_ne!(file, forward_file(&event).unwrap());
        assert_eq!(event["sequence"], 9);
    }

    #[test]
    fn an_own_meeting_becomes_an_invitation_and_a_cancellation() {
        let event = json!({"iCalUId":"new-1@example.test","sequence":0,"subject":"Lunch; soon","isAllDay":false,
            "start":{"dateTime":"2026-12-20T11:00:00","timeZone":"UTC"},"end":{"dateTime":"2026-12-20T12:00:00","timeZone":"UTC"},
            "location":{"displayName":"مطعم الواحة"},"attendees":[{"emailAddress":{"name":"Kim","address":"kim@example.test"},"type":"required"}]});
        let me = Person { name: "سامي \"S\"".into(), address: "sam@example.test".into(), ..Default::default() };
        let guests = people(&event);
        let m = read(organize(&event, &me, &guests, false, now()).unwrap().as_bytes()).unwrap();
        assert!(m.invites(&["kim@example.test".into()]));
        assert_eq!((m.subject.as_str(), m.location.as_str()), ("Lunch; soon", "مطعم الواحة"));
        assert_eq!(m.organizer.unwrap().name, "سامي S");
        let gone = read(organize(&event, &me, &guests, true, now()).unwrap().as_bytes()).unwrap();
        assert!(gone.cancelled && gone.method == "CANCEL" && gone.uid == "new-1@example.test");
    }

    #[test]
    fn damaged_and_hostile_files_are_refused_or_read_as_far_as_they_go() {
        for text in ["", "BEGIN:VCALENDAR", "END:VEVENT", "BEGIN:VEVENT\r\nUID:x", ":::", "\u{0}\u{0}", "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nEND:VCALENDAR"] {
            assert!(read(text.as_bytes()).is_none(), "{text:?}");
        }
        assert!(read("BEGIN:X\r\n".repeat(50_000).as_bytes()).is_none());
        assert!(read(&vec![b'A'; MAX_FILE + 1]).is_none());
        // Cut anywhere, even inside a letter, it never panics.
        let bytes = INVITE.replace("Plan", "خطة").into_bytes();
        for cut in 0..bytes.len() {
            let _ = read(&bytes[..cut]);
        }
        // A line break hidden in a name can't add a line to the answer.
        let me = Person { name: "a\r\nATTENDEE:mailto:x@example.test".into(), address: "sam@example.test".into(), ..Default::default() };
        let r = read(read(INVITE.as_bytes()).unwrap().reply(&me, "decline", "a\r\nUID:other", now()).as_bytes()).unwrap();
        assert_eq!((r.attendees.len(), r.uid.as_str()), (1, "plan-1@example.test"));
        assert_eq!(mail_address("mailto:a@example.test,b@example.test"), None);
        assert_eq!(mail_address("mailto:a@example.test?subject=x").as_deref(), Some("a@example.test"));
    }

    #[test]
    fn calendar_export_produces_valid_multi_event_ics_round_trip() {
        let events = vec![
            json!({
                "iCalUId": "exp-1@example.test",
                "sequence": 0,
                "subject": "Sprint\u{202E} Planning",
                "isAllDay": false,
                "start": {"dateTime": "2026-12-20T09:00:00", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-20T10:00:00", "timeZone": "UTC"},
                "location": {"displayName": "Room A"}
            }),
            json!({
                "iCalUId": "exp-2@example.test",
                "sequence": 0,
                "subject": "مراجعة المشروع",
                "isAllDay": false,
                "start": {"dateTime": "2026-12-21T13:00:00", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-21T14:00:00", "timeZone": "UTC"}
            }),
        ];
        let ics = calendar_export(&events).unwrap();
        assert!(!ics.chars().any(crate::bidi::is_bidi_control));
        let parsed = calendar_items(ics.as_bytes()).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].subject, "Sprint Planning");
        assert_eq!(parsed[1].subject, "مراجعة المشروع");
        assert!(calendar_export(&[]).is_none());
    }
}
