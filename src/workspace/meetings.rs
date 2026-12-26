//! Invitations in the reading pane: what the card says about a meeting, and
//! the form that proposes another time.
use super::*;
use chrono::{DateTime, Utc};

pub(super) const PROPOSE: &str = "Propose new time";
pub(super) const REMOVE: &str = "Remove from calendar";

/// "10:00 – 11:00", each hour a piece of its own: an Arabic line then has the
/// earlier one on the right, where reading starts.
fn hours(from: &str, to: &str) -> String {
    format!("{} – {}", crate::bidi::isolate_ltr(from), crate::bidi::isolate_ltr(to))
}

/// The local times of a meeting as text: the day once when it ends the same day.
fn span(meeting: &Value) -> Option<(DateTime<Local>, DateTime<Local>, String)> {
    use crate::i18n::{format_short_weekday_date, tr1, tr2};
    if meeting["isAllDay"] == true {
        let day = |f: &str| NaiveDate::parse_from_str(val(meeting, &format!("/{f}/dateTime")).get(..10)?, "%Y-%m-%d").ok();
        let (first, end) = (day("start")?, day("end")?);
        let last = (end - chrono::Duration::days(1)).max(first);
        let text = if last == first {
            tr1("{}, all day", &format_short_weekday_date(first))
        } else {
            tr2("{} to {}, all day", &format_short_weekday_date(first), &format_short_weekday_date(last))
        };
        let local = |d: NaiveDate| Local.from_local_datetime(&d.and_time(chrono::NaiveTime::MIN)).earliest();
        return Some((local(first)?, local(end)?, text));
    }
    let (start, end) = calendar::instants(&Utc, meeting)?;
    let (start, end) = (start.with_timezone(&Local), end.with_timezone(&Local));
    let clock = |t: &DateTime<Local>| t.format("%H:%M").to_string();
    // Whole dates are pieces of their own, as the hours are.
    let comma = crate::i18n::tr(", ");
    let day = |t: &DateTime<Local>| format_short_weekday_date(t.date_naive());
    let text = if start.date_naive() == end.date_naive() {
        format!("{}{comma}{}", day(&start), hours(&clock(&start), &clock(&end)))
    } else {
        let one = |t: &DateTime<Local>| crate::bidi::isolate_auto(&format!("{}{comma}{}", day(t), clock(t)));
        format!("{} – {}", one(&start), one(&end))
    };
    Some((start, end, text))
}

/// How often a series repeats and how long, as in "Every 2 weeks: Tuesday,
/// Thursday, until Jan 31, 2027".
fn repeats(m: &Value) -> Option<String> {
    use crate::i18n::{tr, tr1, tr_n};
    let (pattern, range) = (&m["recurrence"]["pattern"], &m["recurrence"]["range"]);
    let kind = val(pattern, "/type");
    let every = pattern["interval"].as_i64().unwrap_or(1);
    let often = match kind.as_str() {
        "daily" => tr_n("Every day", "Every {} days", every),
        "weekly" => tr_n("Every week", "Every {} weeks", every),
        "absoluteMonthly" | "relativeMonthly" => tr_n("Every month", "Every {} months", every),
        "absoluteYearly" | "relativeYearly" => tr_n("Every year", "Every {} years", every),
        _ => return None,
    };
    let names: Vec<&str> = pattern["daysOfWeek"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str()?.parse().ok())
        .map(crate::i18n::weekday_name)
        .collect();
    let names = names.join(tr(", "));
    let on = match (kind.as_str(), val(pattern, "/index").as_str()) {
        ("weekly", _) => names,
        ("absoluteMonthly", _) => tr1("day {}", &pattern["dayOfMonth"]),
        (_, "first") => tr1("the first {}", &names),
        (_, "second") => tr1("the second {}", &names),
        (_, "third") => tr1("the third {}", &names),
        (_, "fourth") => tr1("the fourth {}", &names),
        (_, "last") => tr1("the last {}", &names),
        _ => String::new(),
    };
    let mut text = if on.is_empty() { often } else { format!("{often}: {on}") };
    let last = NaiveDate::parse_from_str(&val(range, "/endDate"), "%Y-%m-%d").ok();
    let until = match (last, range["numberOfOccurrences"].as_i64()) {
        (Some(last), _) => tr1("until {}", &crate::i18n::format_short_month_day_year(last)),
        (_, Some(n)) => tr_n("{} time", "{} times", n),
        _ => return Some(text),
    };
    text.push_str(tr(", "));
    text.push_str(&until);
    Some(text)
}

/// A line of the card that may begin with a name or a time standing on its own.
/// Those say nothing about the direction of the line, so it starts with a mark
/// that does: without it, an Arabic line would run from left to right.
fn line(text: String) -> String {
    match text.is_empty() {
        true => text,
        false => format!("{}{text}", if crate::i18n::is_rtl() { '\u{200F}' } else { '\u{200E}' }),
    }
}

/// The card for a message that carries a meeting; an empty one for any other.
pub(super) fn card(v: &Value, junk: bool) -> crate::MeetingInfo {
    use crate::i18n::{tr, tr1, tr_n, tr_n_fmt};
    let m = &v["meeting"];
    if junk || !m.is_object() {
        return Default::default();
    }
    let Some((start, end, when)) = span(m) else { return Default::default() };
    let safe = |text: &str| crate::bidi::isolate_auto(&crate::bidi::strip_bidi_controls(text).chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>());
    let invitation = confirmed_invitation(v);
    let state = val(m, "/state");
    let who = safe(&val(m, "/from"));
    let mut note = match (state.as_str(), val(m, "/response").as_str()) {
        ("cancelled", _) => tr("This meeting was cancelled.").to_owned(),
        ("outdated", _) => tr("This invitation is out of date: a newer one is already in your calendar.").to_owned(),
        ("reply", "accepted") => tr1("{} accepted.", &who),
        ("reply", "tentativelyAccepted") => tr1("{} answered tentatively.", &who),
        ("reply", "declined") => tr1("{} declined.", &who),
        ("counter", _) => tr1("{} proposes this time.", &who),
        _ => String::new(),
    };
    if note.is_empty() {
        note = match (val(m, "/answered").as_str(), m["proposed"].is_object()) {
            ("", _) if state == "update" => tr("This changes a meeting in your calendar. Answer it again to update your calendar.").to_owned(),
            (_, true) => {
                let asked = json!({"start":{"dateTime":m["proposed"]["start"]},"end":{"dateTime":m["proposed"]["end"]}});
                span(&asked).map(|(_, _, t)| tr1("You proposed {}.", &t)).unwrap_or_default()
            }
            ("accept", _) => tr("You accepted this meeting.").to_owned(),
            ("tentativelyAccept", _) => tr("You answered tentatively.").to_owned(),
            ("decline", _) => tr("You declined this meeting.").to_owned(),
            _ => String::new(),
        };
    }
    let mut lines = vec![];
    if m["repeats"] == true {
        lines.push(repeats(m).unwrap_or_else(|| tr("Repeats").to_owned()));
    }
    if let Some(n) = m["changedDates"].as_i64().filter(|n| *n > 0) {
        lines.push(tr_n("{} date changed", "{} dates changed", n));
    }
    // The organizer's own clock, when it shows another time than this one.
    let zone = val(m, "/start/timeZone");
    if m["isAllDay"] != true && !zone.is_empty() && !matches!(zone.as_str(), "UTC" | "Etc/UTC") {
        let there = |t: DateTime<Local>| crate::zones::wall_clock(t.with_timezone(&Utc), &zone);
        if let (Some(a), Some(b)) = (there(start), there(end)) {
            if a != start.naive_local() {
                let times = hours(&a.format("%H:%M").to_string(), &b.format("%H:%M").to_string());
                lines.push(format!("{times} ({})", if zone.starts_with('<') { tr("the organizer's time").to_owned() } else { crate::bidi::isolate_ltr(&zone.replace('_', " ")) }));
            }
        }
    }
    let clashes: Vec<String> = m["conflicts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| if s.trim().is_empty() { tr("(No title)").to_owned() } else { safe(s) })
        .collect();
    let past = end < Local::now();
    let conflict = match clashes.len() {
        0 if invitation && !past && m["isAllDay"] != true => tr("You're free at this time.").to_owned(),
        0 => String::new(),
        n if n > 3 => tr1("Conflicts with {} and more.", &clashes[..3].join(crate::i18n::tr(", "))),
        _ => tr1("Conflicts with {}.", &clashes.join(crate::i18n::tr(", "))),
    };
    // What to know before answering.
    let mut warnings = vec![];
    if let Some(by) = m["sentBy"].as_str() {
        warnings.push(tr1("This was sent by {}, not by the organizer. Be careful if you don't know this address.", &crate::bidi::isolate_ltr(by)));
    }
    if invitation {
        if let Some(me) = m["silent"].as_str() {
            warnings.push(crate::jobs::meetings::proton_sender(&val(m, "/account"), me));
        }
        if m["repeats"] == true && m.get("recurrence").is_some() {
            if m["recurrence"].is_null() {
                warnings.push(tr("Bareed can't show how this meeting repeats. Only its first date goes into your calendar.").to_owned());
            } else if m["extraDates"] == true {
                warnings.push(tr("The organizer added single dates that Bareed can't show. Your calendar gets only the regular ones.").to_owned());
            }
        }
    }
    // Everyone else the organizer asked, by name.
    let organizer = val(m, "/organizer/emailAddress/address");
    let others: Vec<String> = m["attendees"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|_| !matches!(state.as_str(), "reply" | "counter"))
        .filter(|a| a["type"] != "resource" && a["me"] != true && !val(a, "/emailAddress/address").eq_ignore_ascii_case(&organizer))
        .map(|a| match val(a, "/emailAddress/name") {
            name if name.trim().is_empty() => crate::bidi::isolate_ltr(&val(a, "/emailAddress/address")),
            name => safe(&name),
        })
        .collect();
    const NAMED: usize = 6;
    let mut people = others[..others.len().min(NAMED)].join(tr(", "));
    if others.len() > NAMED {
        let more = (others.len() - NAMED) as i64;
        people = tr_n_fmt("{0} and {1} more", "{0} and {1} more", more, &[&people, &more]);
    }
    let (name, address) = (val(m, "/organizer/emailAddress/name"), val(m, "/organizer/emailAddress/address"));
    crate::MeetingInfo {
        shown: true,
        when: line(when).into(),
        zone: line(lines.join("   ·   ")).into(),
        warning: warnings.join(" ").into(),
        people: line(people).into(),
        place: safe(&val(m, "/location/displayName")).into(),
        organizer: if address.is_empty() { Default::default() } else { line(crate::bidi::format_person(&name, &address, crate::i18n::is_rtl())).into() },
        note: note.into(),
        conflict: conflict.into(),
        can_propose: invitation && m["silent"].is_null() && !past && m["allowNewTimeProposals"] != false && m["repeats"] != true,
        can_remove: state == "cancelled" && m["kept"] == true,
    }
}

impl Workspace {
    /// Asks for the parts of a message's meeting that aren't on this
    /// computer yet: its calendar file, or an attendee's answer that the
    /// user's own meeting doesn't show yet.
    pub(super) fn check_meeting(&mut self, v: &Value) {
        let provider = self.current().provider.clone();
        if matches!(provider.as_str(), "outlook" | "sample" | "") {
            return;
        }
        let candidate = provider == "proton-native" && v["attachmentsCached"] == false && v["hasAttachments"] == true && invitation_candidate(v, true);
        if !(candidate || v["meeting"]["unrecorded"] == true) {
            return;
        }
        let shown = self.selected_id.clone();
        if let Some(request) = invitation_check(&mut self.invitation_checks, &shown) {
            if !crate::background(&self.current().id.clone(), request) {
                self.invitation_checks.remove(&shown);
            }
        }
    }
    /// Whether the picked event can be answered here: by Microsoft, or by
    /// mail through the invitation it came from.
    pub(super) fn can_answer_event(&self, event: &Value) -> bool {
        self.current().provider == "outlook" || !val(event, "/invitationMessage").is_empty()
    }
    /// The form that proposes another time for the invitation shown.
    pub(super) fn propose_time(&mut self, ui: &Desktop) -> Result<()> {
        let info = card(&self.selected, self.in_junk());
        if !info.can_propose {
            return Err(crate::i18n::tr("The organizer of this meeting doesn't take other times.").into());
        }
        let Some((start, end, _)) = span(&self.selected["meeting"]) else {
            return Err(crate::i18n::tr("Select a meeting invitation first.").into());
        };
        let (day, clock) = ("%Y-%m-%d", "%H:%M");
        let end = if self.selected["meeting"]["isAllDay"] == true { start + chrono::Duration::hours(1) } else { end };
        let id = self.selected_id.clone();
        self.dialog(
            ui,
            PROPOSE,
            vec![
                field("Start date (YYYY-MM-DD)", start.format(day).to_string()),
                field("Starts (HH:MM)", start.format(clock).to_string()),
                field("End date (YYYY-MM-DD)", end.format(day).to_string()),
                field("Ends (HH:MM)", end.format(clock).to_string()),
                choose("Response", &["Tentative", "Decline"]),
                field("Comment (optional)", String::new()),
            ],
            None,
            &["Cancel", "Send"],
        );
        self.draft_base = json!({"message":id});
        Ok(())
    }
    /// The request the form makes; its times are this computer's.
    pub(super) fn proposal(&self, f: &dyn Fn(usize) -> String) -> Result<Value> {
        let (start, end) = event_times(&f(0), &f(1), &f(2), &f(3), false)?;
        let mut body = self.draft_base.clone();
        body["response"] = json!(if f(4) == "Decline" { "decline" } else { "tentativelyAccept" });
        body["comment"] = json!(f(5));
        body["proposed"] = json!({"start":start,"end":end});
        Ok(json!({"op":"rsvp","body":body}))
    }
}
