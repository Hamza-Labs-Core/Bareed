//! Changing a calendar file in place: only the lines a change is about are
//! written anew, and every other line stays as its author wrote it, in the
//! same order and folded the same way.
use crate::zones;
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};

/// One content line: as written, folds included, and joined.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    raw: String,
    pub text: String,
}
impl Row {
    /// A new line, folded where the format wants it.
    pub fn new(text: &str) -> Self {
        let mut raw = String::new();
        let mut room = 75;
        for c in text.chars().filter(|c| !matches!(c, '\r' | '\n')) {
            if c.len_utf8() > room {
                raw.push_str("\r\n ");
                room = 74;
            }
            room -= c.len_utf8();
            raw.push(c);
        }
        raw.push_str("\r\n");
        Self {
            raw,
            text: text.to_owned(),
        }
    }
    /// Where the value starts: the first colon outside quotes.
    fn colon(&self) -> usize {
        let mut quoted = false;
        for (i, c) in self.text.char_indices() {
            match c {
                '"' => quoted = !quoted,
                ':' if !quoted => return i,
                _ => {}
            }
        }
        self.text.len()
    }
    pub fn name(&self) -> String {
        let head = &self.text[..self.colon()];
        head.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase()
    }
    /// The parameters as written, each with its semicolon.
    pub fn params(&self) -> &str {
        let head = &self.text[..self.colon()];
        head.find(';').map_or("", |i| &head[i..])
    }
    pub fn param(&self, name: &str) -> Option<String> {
        let mut quoted = false;
        self.params()
            .split(|c| {
                if c == '"' {
                    quoted = !quoted;
                }
                c == ';' && !quoted
            })
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().trim_matches('"').to_owned())
    }
    pub fn value(&self) -> &str {
        self.text.get(self.colon() + 1..).unwrap_or_default()
    }
    fn is(&self, what: &str) -> bool {
        self.text.trim().eq_ignore_ascii_case(what)
    }
}

/// A calendar file as its lines.
#[derive(Clone, Debug)]
pub struct File {
    pub rows: Vec<Row>,
}
/// The lines of one event, from its BEGIN to its END.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub from: usize,
    pub to: usize,
}

impl File {
    pub fn read(raw: &str) -> Self {
        let mut rows: Vec<Row> = vec![];
        for line in raw.trim_start_matches('\u{feff}').split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            match (line.strip_prefix([' ', '\t']), rows.last_mut()) {
                (Some(more), Some(last)) => {
                    last.raw.push_str(line);
                    last.raw.push_str("\r\n");
                    last.text.push_str(more);
                }
                _ if line.is_empty() => {}
                _ => rows.push(Row {
                    raw: format!("{line}\r\n"),
                    text: line.to_owned(),
                }),
            }
        }
        Self { rows }
    }
    pub fn write(&self) -> String {
        self.rows.iter().map(|r| r.raw.as_str()).collect()
    }
    /// Every `component` of the calendar itself, such as VEVENT.
    pub fn spans(&self, component: &str) -> Vec<Span> {
        let (begin, end) = (format!("BEGIN:{component}"), format!("END:{component}"));
        let mut out = vec![];
        let mut from = None;
        for (i, row) in self.rows.iter().enumerate() {
            if from.is_none() && row.is(&begin) {
                from = Some(i);
            } else if let Some(start) = from.filter(|_| row.is(&end)) {
                out.push(Span { from: start, to: i });
                from = None;
            }
        }
        out
    }
    /// The lines of the component itself, without those of its alarms.
    pub fn own(&self, span: Span) -> Vec<usize> {
        let mut depth = 0;
        let mut out = vec![];
        for i in span.from + 1..span.to {
            match self.rows[i].name().as_str() {
                "BEGIN" => depth += 1,
                "END" => depth -= 1,
                _ if depth == 0 => out.push(i),
                _ => {}
            }
        }
        out
    }
    pub fn find(&self, span: Span, name: &str) -> Option<usize> {
        self.own(span)
            .into_iter()
            .find(|i| self.rows[*i].name() == name)
    }
    /// The series, not one of its changed occurrences.
    pub fn master(&self, component: &str) -> Option<Span> {
        self.spans(component)
            .into_iter()
            .find(|s| self.find(*s, "RECURRENCE-ID").is_none())
    }
    /// Takes every line called `name` out of the component.
    pub fn remove(&mut self, span: Span, name: &str) -> Span {
        let gone: Vec<usize> = self
            .own(span)
            .into_iter()
            .filter(|i| self.rows[*i].name() == name)
            .collect();
        for i in gone.iter().rev() {
            self.rows.remove(*i);
        }
        Span {
            from: span.from,
            to: span.to - gone.len(),
        }
    }
    /// Writes one line in place of the one called the same, or adds it.
    pub fn set(&mut self, span: Span, text: &str) -> Span {
        let row = Row::new(text);
        match self.find(span, &row.name()) {
            Some(i) => {
                self.rows[i] = row;
                span
            }
            None => self.add(span, text),
        }
    }
    /// Adds a line before the alarms of the component.
    pub fn add(&mut self, span: Span, text: &str) -> Span {
        let at = (span.from + 1..=span.to)
            .find(|i| *i == span.to || self.rows[*i].name() == "BEGIN")
            .unwrap_or(span.to);
        self.rows.insert(at, Row::new(text));
        Span {
            from: span.from,
            to: span.to + 1,
        }
    }
    pub fn drop_span(&mut self, span: Span) {
        self.rows.drain(span.from..=span.to);
    }
}

/// How a date or a time is written in this file, taken from a DTSTART.
#[derive(Clone, Debug)]
pub enum Form {
    Date,
    Utc,
    /// On whichever clock reads it.
    Floating,
    /// The TZID parameter as written.
    Zoned(String),
}
/// One date of a series: its day on the clock of the series, and the instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub day: NaiveDate,
    pub at: Option<DateTime<Utc>>,
}
fn digits(value: &str) -> Option<NaiveDateTime> {
    let value = value.trim().trim_end_matches(['Z', 'z']);
    NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S")
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(value.get(..8)?, "%Y%m%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })
}
impl Form {
    pub fn of(row: &Row) -> Self {
        let value = row.value().trim();
        let whole = row
            .param("VALUE")
            .is_some_and(|v| v.eq_ignore_ascii_case("DATE"));
        if whole || value.len() == 8 {
            Self::Date
        } else if value.ends_with(['Z', 'z']) {
            Self::Utc
        } else if let Some(zone) = row.param("TZID") {
            Self::Zoned(zone)
        } else {
            Self::Floating
        }
    }
    /// `at` as the parameters and value of a line.
    pub fn write(&self, at: NaiveDateTime) -> String {
        match self {
            Self::Date => format!(";VALUE=DATE:{}", at.format("%Y%m%d")),
            Self::Utc => format!(":{}Z", at.format("%Y%m%dT%H%M%S")),
            Self::Floating => format!(":{}", at.format("%Y%m%dT%H%M%S")),
            Self::Zoned(zone) => {
                let quote = if zone.contains([':', ';', ',']) {
                    "\""
                } else {
                    ""
                };
                format!(";TZID={quote}{zone}{quote}:{}", at.format("%Y%m%dT%H%M%S"))
            }
        }
    }
}

impl File {
    /// When the occurrence starts, on the clock and in the form of the series.
    pub fn slot(&self, master: Span, slot: Slot) -> Option<(Form, NaiveDateTime)> {
        let start = &self.rows[self.find(master, "DTSTART")?];
        let form = Form::of(start);
        let day = match (&form, slot.at) {
            // The calendar keeps these in UTC, whose date may be another.
            (Form::Floating, Some(at)) => zones::wall_clock_in(at, &zones::local())?.date(),
            _ => slot.day,
        };
        Some((form, day.and_time(digits(start.value())?.time())))
    }
    fn dates(row: &Row) -> Vec<NaiveDateTime> {
        row.value().split(',').filter_map(digits).collect()
    }
    /// The changed occurrence kept for that start, if there is one.
    pub fn changed(&self, component: &str, at: NaiveDateTime) -> Option<Span> {
        self.spans(component).into_iter().find(|s| {
            self.find(*s, "RECURRENCE-ID")
                .is_some_and(|i| self.names(&self.rows[i], at))
        })
    }
    /// Whether the line names that start, written in UTC or as the series is.
    fn names(&self, row: &Row, at: NaiveDateTime) -> bool {
        let same_form = |own: NaiveDateTime| match Form::of(row) {
            Form::Date => own.date() == at.date(),
            _ => own == at,
        };
        if Self::dates(row).into_iter().any(same_form) {
            return true;
        }
        // Some programs name occurrences in UTC whatever the series is in.
        let zone = self
            .master("VEVENT")
            .and_then(|m| self.find(m, "DTSTART"))
            .map(|i| Form::of(&self.rows[i]));
        match (Form::of(row), zone) {
            (Form::Utc, Some(Form::Zoned(zone))) => {
                let wall = zones::instant(at, &zone).map(|t| t.naive_utc());
                Self::dates(row).into_iter().any(|own| Some(own) == wall)
            }
            _ => false,
        }
    }

    /// Takes one occurrence out of the series.
    pub fn exclude(&mut self, slot: Slot) -> Option<()> {
        let master = self.master("VEVENT")?;
        let (form, at) = self.slot(master, slot)?;
        if let Some(changed) = self.changed("VEVENT", at) {
            self.drop_span(changed);
        }
        let master = self.master("VEVENT")?;
        let there = self
            .own(master)
            .into_iter()
            .any(|i| self.rows[i].name() == "EXDATE" && self.names(&self.rows[i], at));
        if !there {
            let i = self.find(master, "DTSTART")?;
            self.rows
                .insert(i + 1, Row::new(&format!("EXDATE{}", form.write(at))));
        }
        Some(())
    }

    /// The event that stands for one occurrence, made from the series when
    /// there is none yet. Its own fields are the caller's to change.
    pub fn occurrence(&mut self, slot: Slot) -> Option<Span> {
        let master = self.master("VEVENT")?;
        let (form, at) = self.slot(master, slot)?;
        if let Some(changed) = self.changed("VEVENT", at) {
            return Some(changed);
        }
        let start = digits(self.rows[self.find(master, "DTSTART")?].value())?;
        let end = self.find(master, "DTEND").and_then(|i| {
            let row = &self.rows[i];
            let end = digits(row.value())? + (at - start);
            Some(format!("DTEND{}", Form::of(row).write(end)))
        });
        let copy: Vec<Row> = self.rows[master.from..=master.to].to_vec();
        let mut one = File { rows: copy };
        let mut span = Span {
            from: 0,
            to: one.rows.len() - 1,
        };
        for name in ["RRULE", "RDATE", "EXDATE", "EXRULE"] {
            span = one.remove(span, name);
        }
        span = one.set(span, &format!("DTSTART{}", form.write(at)));
        if let Some(end) = end {
            span = one.set(span, &end);
        }
        one.set(span, &format!("RECURRENCE-ID{}", form.write(at)));
        // After the last event, where the file lists its others.
        let place = self.spans("VEVENT").last()?.to + 1;
        let length = one.rows.len();
        self.rows.splice(place..place, one.rows);
        Some(Span {
            from: place,
            to: place + length - 1,
        })
    }

    /// Ends the series before an occurrence. `false` when none would be left.
    pub fn end_before(&mut self, slot: Slot) -> Option<bool> {
        let master = self.master("VEVENT")?;
        let (form, at) = self.slot(master, slot)?;
        let start = digits(self.rows[self.find(master, "DTSTART")?].value())?;
        if at <= start {
            return Some(false);
        }
        let last = at - Duration::seconds(1);
        let until = match &form {
            Form::Date => format!("{}", (at.date() - Duration::days(1)).format("%Y%m%d")),
            Form::Floating => format!("{}", last.format("%Y%m%dT%H%M%S")),
            Form::Utc => format!("{}Z", last.format("%Y%m%dT%H%M%S")),
            Form::Zoned(zone) => {
                let end = slot
                    .at
                    .map(|t| t - Duration::seconds(1))
                    .or_else(|| zones::instant(last, zone))?;
                format!("{}", end.format("%Y%m%dT%H%M%SZ"))
            }
        };
        let rule = self.find(master, "RRULE")?;
        let kept: Vec<&str> = self.rows[rule]
            .value()
            .split(';')
            .filter(|p| {
                let key = p.split('=').next().unwrap_or_default().trim();
                !key.is_empty()
                    && !key.eq_ignore_ascii_case("UNTIL")
                    && !key.eq_ignore_ascii_case("COUNT")
            })
            .collect();
        self.rows[rule] = Row::new(&format!("RRULE:{};UNTIL={until}", kept.join(";")));
        for span in self.spans("VEVENT").into_iter().rev() {
            let later = self.find(span, "RECURRENCE-ID").is_some_and(|i| {
                let row = &self.rows[i];
                Self::dates(row)
                    .into_iter()
                    .any(|own| in_form(own, &Form::of(row), &form).date() >= at.date())
            });
            if later {
                self.drop_span(span);
            }
        }
        Some(true)
    }

    /// Moves what the file says of single occurrences along with a series
    /// that starts at another hour now, `from` its old start.
    pub fn follow_start(&mut self, from: &Row) -> Option<()> {
        let master = self.master("VEVENT")?;
        let start = self.rows[self.find(master, "DTSTART")?].clone();
        let (old, new) = (digits(from.value())?, digits(start.value())?);
        if old == new && from.params() == start.params() {
            return Some(());
        }
        let (was, form) = (Form::of(from), Form::of(&start));
        let same_kind = matches!(
            (&was, &form),
            (Form::Date, Form::Date)
                | (Form::Utc, Form::Utc)
                | (Form::Floating, Form::Floating)
                | (Form::Zoned(_), Form::Zoned(_))
        );
        for i in 0..self.rows.len() {
            let name = self.rows[i].name();
            if !matches!(name.as_str(), "EXDATE" | "RECURRENCE-ID") {
                continue;
            }
            if !same_kind {
                continue;
            }
            let mut line = String::new();
            for at in Self::dates(&self.rows[i]) {
                let moved = form.write(at.date().and_time(new.time()));
                if line.is_empty() {
                    line = format!("{name}{moved}");
                } else if let Some((_, value)) = moved.rsplit_once(':') {
                    line = format!("{line},{value}");
                }
            }
            if !line.is_empty() {
                self.rows[i] = Row::new(&line);
            }
        }
        Some(())
    }

    /// Describes `zone` when the file doesn't yet.
    pub fn name_zone(&mut self, zone: &str, around: NaiveDate) {
        let known = self.spans("VTIMEZONE").into_iter().any(|s| {
            self.find(s, "TZID")
                .is_some_and(|i| self.rows[i].value().trim() == zone)
        });
        let Some(place) = self
            .rows
            .iter()
            .position(|r| r.name() == "BEGIN" && !r.is("BEGIN:VCALENDAR"))
            .filter(|_| !known)
        else {
            return;
        };
        let rows = zone_lines(zone, around).unwrap_or_default();
        self.rows
            .splice(place..place, rows.iter().map(|l| Row::new(l)));
    }
}

/// A time written one way as the clock of another shows it: some programs name
/// occurrences in UTC whatever the series is in, and its date may differ.
fn in_form(at: NaiveDateTime, from: &Form, to: &Form) -> NaiveDateTime {
    let moment = match from {
        Form::Utc => Some(at.and_utc()),
        Form::Zoned(zone) => zones::instant(at, zone),
        Form::Date | Form::Floating => None,
    };
    let there = moment.and_then(|moment| match to {
        Form::Zoned(zone) => zones::wall_clock(moment, zone),
        Form::Utc => Some(moment.naive_utc()),
        Form::Date | Form::Floating => None,
    });
    there.unwrap_or(at)
}

/// Adds to a plain meeting's file what repeats: the rule of a series, or
/// which date of its series a single occurrence stands for.
pub fn with_series(text: String, event: &serde_json::Value) -> String {
    use crate::store::val;
    let rule = &event["recurrence"];
    let part = !val(event, "/seriesMasterId").is_empty() && !event["originalStart"].is_null();
    if !rule.is_object() && !part {
        return text;
    }
    let mut file = File::read(&text);
    let whole = event["isAllDay"] == true;
    let zone = super::recurrence_tz_name(event).unwrap_or_default();
    let iana = zones::iana(&zone).filter(|z| *z != "UTC" && !whole);
    if let Some(iana) = iana.filter(|_| rule.is_object()) {
        let Some(span) = file.spans("VEVENT").first().copied() else {
            return text;
        };
        let mut day = None;
        for name in ["DTSTART", "DTEND"] {
            let Some(i) = file.find(span, name) else {
                continue;
            };
            let wall =
                digits(file.rows[i].value()).and_then(|t| zones::wall_clock(t.and_utc(), iana));
            if let Some(wall) = wall {
                day = day.or(Some(wall.date()));
                file.rows[i] = Row::new(&format!("{name}{}", Form::Zoned(iana.into()).write(wall)));
            }
        }
        if let Some(day) = day {
            file.name_zone(iana, day);
        }
    }
    let Some(span) = file.spans("VEVENT").first().copied() else {
        return text;
    };
    if rule.is_object() {
        if let Some(rule) = super::recurrence::rrule(rule, whole, &zone) {
            file.add(span, &format!("RRULE:{rule}"));
        }
    } else {
        let at = &event["originalStart"];
        let written = at
            .as_str()
            .map_or_else(|| val(at, "/dateTime"), str::to_owned);
        let named = val(at, "/timeZone");
        let wall = written
            .get(..19)
            .and_then(|t| NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S").ok())
            .or_else(|| {
                written
                    .get(..10)?
                    .parse::<NaiveDate>()
                    .ok()?
                    .and_hms_opt(0, 0, 0)
            });
        let line = wall.and_then(|wall| {
            Some(if whole {
                Form::Date.write(wall)
            } else {
                let named = if named.is_empty() { "UTC" } else { &named };
                Form::Utc.write(zones::instant(wall, named)?.naive_utc())
            })
        });
        if let Some(line) = line {
            file.add(span, &format!("RECURRENCE-ID{line}"));
        }
    }
    file.write()
}

/// The rules of a zone around a date as the format describes zones: how far
/// from UTC it is, and the days in the year its clocks change.
fn zone_lines(zone: &str, around: NaiveDate) -> Option<Vec<String>> {
    let tz = zones::zone(zone)?;
    let away = |at: DateTime<Utc>| -> Option<i64> {
        Some((zones::wall_clock_in(at, &tz)? - at.naive_utc()).num_minutes())
    };
    let written = |minutes: i64| {
        let sign = if minutes < 0 { '-' } else { '+' };
        format!("{sign}{:02}{:02}", minutes.abs() / 60, minutes.abs() % 60)
    };
    let year = NaiveDate::from_ymd_opt(around.year(), 1, 1)?
        .and_hms_opt(0, 0, 0)?
        .and_utc();
    let mut changes = vec![];
    for day in 0..366 {
        let (mut low, mut high) = (year + Duration::days(day), year + Duration::days(day + 1));
        let (before, after) = (away(low)?, away(high)?);
        if before == after {
            continue;
        }
        while high - low > Duration::minutes(1) {
            let middle = low + Duration::minutes((high - low).num_minutes() / 2);
            if away(middle)? == before {
                low = middle;
            } else {
                high = middle;
            }
        }
        changes.push((high, before, after));
    }
    let mut out = vec!["BEGIN:VTIMEZONE".to_owned(), format!("TZID:{zone}")];
    if changes.len() != 2 {
        let now = away(around.and_hms_opt(12, 0, 0)?.and_utc())?;
        out.extend([
            "BEGIN:STANDARD".into(),
            "DTSTART:19700101T000000".into(),
            format!("TZOFFSETFROM:{}", written(now)),
            format!("TZOFFSETTO:{}", written(now)),
            "END:STANDARD".into(),
        ]);
    } else {
        for (at, before, after) in changes {
            let wall = at.naive_utc() + Duration::minutes(before);
            let kind = if after > before {
                "DAYLIGHT"
            } else {
                "STANDARD"
            };
            let next = wall.date().checked_add_signed(Duration::days(7))?;
            let week = if next.month() == wall.month() {
                i64::from((wall.day() - 1) / 7 + 1)
            } else {
                -1
            };
            let day = super::recurrence::code(wall.weekday());
            out.extend([
                format!("BEGIN:{kind}"),
                format!("DTSTART:{}", wall.format("%Y%m%dT%H%M%S")),
                format!(
                    "RRULE:FREQ=YEARLY;BYMONTH={};BYDAY={week}{day}",
                    wall.month()
                ),
                format!("TZOFFSETFROM:{}", written(before)),
                format!("TZOFFSETTO:{}", written(after)),
                format!("END:{kind}"),
            ]);
        }
    }
    out.push("END:VTIMEZONE".into());
    Some(out)
}
