//! Repeat rules, single occurrences in calendar files, meeting links, the
//! hour grid and the search for a time.
use super::{
    grid::{self, Slot},
    horizon::{self, Answer, Search},
    ics::{self, File},
    meeting_link::{self, Service},
    recurrence, shared,
};
use chrono::{NaiveDate, Utc};
use serde_json::{json, Value};

fn day(text: &str) -> NaiveDate {
    text.parse().unwrap()
}
fn series(rule: Value, first: &str) -> Value {
    json!({"id":"s","subject":"Sync","start":{"dateTime":format!("{first}T09:00:00"),"timeZone":"UTC"},
        "end":{"dateTime":format!("{first}T10:00:00"),"timeZone":"UTC"},"recurrence":rule})
}
fn days_of(rule: Value, first: &str, until: &str) -> Vec<String> {
    let event = super::event_in(&Utc, series(rule, first)).unwrap();
    super::expand_recurrence_in(&Utc, &event, day(first), day(until))
        .iter()
        .map(|e| e.start.date().to_string())
        .collect()
}

#[test]
fn a_weekly_rule_names_several_days_for_microsoft_and_icalendar() {
    let monday = day("2026-12-07");
    let rule = recurrence::rule("Weekly", "2", monday, "", "FR,MO,WE", "").unwrap();
    assert_eq!(
        rule["pattern"]["daysOfWeek"],
        json!(["monday", "wednesday", "friday"])
    );
    assert_eq!(rule["pattern"]["interval"], 2);
    let text = recurrence::rrule(&rule, false, "UTC").unwrap();
    assert!(
        text.starts_with("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE,FR"),
        "{text}"
    );
    assert_eq!(recurrence::picked_days(&rule), "MO,WE,FR");
    let every = recurrence::rule("Weekly", "1", monday, "", "MO,WE,FR", "").unwrap();
    assert_eq!(
        days_of(every, "2026-12-07", "2026-12-14"),
        ["2026-12-07", "2026-12-09", "2026-12-11"]
    );
    // Without a pick it is the day of the event.
    let own = recurrence::rule("Weekly", "1", monday, "", "", "").unwrap();
    assert_eq!(own["pattern"]["daysOfWeek"], json!(["monday"]));
}

#[test]
fn a_month_or_a_year_has_a_second_tuesday_and_a_last_friday() {
    let start = day("2026-12-01");
    let second = recurrence::rule("Monthly", "1", start, "", "TU", "second").unwrap();
    assert_eq!(second["pattern"]["type"], "relativeMonthly");
    assert_eq!(second["pattern"]["index"], "second");
    assert_eq!(
        recurrence::rrule(&second, false, "UTC").unwrap(),
        "FREQ=MONTHLY;BYDAY=2TU"
    );
    assert_eq!(
        recurrence::first_day(&second, start),
        Some(day("2026-12-08"))
    );
    assert_eq!(
        days_of(second, "2026-12-08", "2027-02-28"),
        ["2026-12-08", "2027-01-12", "2027-02-09"]
    );

    let last = recurrence::rule("Monthly", "1", start, "", "FR", "last").unwrap();
    assert_eq!(
        recurrence::rrule(&last, false, "UTC").unwrap(),
        "FREQ=MONTHLY;BYDAY=-1FR"
    );
    let workday = recurrence::rule("Monthly", "1", start, "", "MO,TU,WE,TH,FR", "last").unwrap();
    assert_eq!(
        recurrence::rrule(&workday, false, "UTC").unwrap(),
        "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1"
    );
    assert_eq!(
        recurrence::first_day(&workday, start),
        Some(day("2026-12-31"))
    );

    let yearly = recurrence::rule("Yearly", "1", start, "", "FR", "first").unwrap();
    assert_eq!(yearly["pattern"]["type"], "relativeYearly");
    assert_eq!(yearly["pattern"]["month"], 12);
    assert_eq!(
        recurrence::rrule(&yearly, false, "UTC").unwrap(),
        "FREQ=YEARLY;BYMONTH=12;BYDAY=1FR"
    );
    assert!(recurrence::rule("Monthly", "1", start, "", "FR", "sixth").is_err());
}

#[test]
fn a_series_ends_before_a_day_and_goes_on_from_it() {
    let rule = json!({"pattern":{"type":"daily","interval":1},
        "range":{"type":"numbered","startDate":"2026-12-07","numberOfOccurrences":10}});
    assert!(recurrence::ended_before(&rule, day("2026-12-07")).is_none());
    let ended = recurrence::ended_before(&rule, day("2026-12-10")).unwrap();
    assert_eq!(ended["range"]["type"], "endDate");
    assert_eq!(ended["range"]["endDate"], "2026-12-09");
    assert!(ended["range"]["numberOfOccurrences"].is_null());
    let whole = series(rule.clone(), "2026-12-07");
    let one = series(Value::Null, "2026-12-10");
    assert_eq!(recurrence::before(&whole, &one), 3);
    let rest = recurrence::continued_from(&rule, day("2026-12-10"), 3);
    assert_eq!(rest["range"]["startDate"], "2026-12-10");
    assert_eq!(rest["range"]["numberOfOccurrences"], 7);
}

/// A series as another program writes it, with lines Bareed knows nothing of.
const FOREIGN: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Other//EN\r\nX-WR-CALNAME:Team\r\nBEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20261207T090000Z\r\nDTEND:20261207T100000Z\r\nRRULE:FREQ=WEEKLY;COUNT=8;BYDAY=MO,WE\r\nSUMMARY:Sync\r\nX-OTHER-THING;X-P=1:a very long value that the other program folded over\r\n  two lines\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nDESCRIPTION:Soon\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

fn slot(text: &str) -> ics::Slot {
    ics::Slot {
        day: day(&text[..10]),
        at: Some(text.parse().unwrap()),
    }
}

#[test]
fn a_file_read_and_written_keeps_every_byte() {
    assert_eq!(File::read(FOREIGN).write(), FOREIGN);
}

#[test]
fn one_occurrence_is_left_out_once_and_nothing_else_changes() {
    let mut file = File::read(FOREIGN);
    file.exclude(slot("2026-12-09T09:00:00Z")).unwrap();
    file.exclude(slot("2026-12-09T09:00:00Z")).unwrap();
    let text = file.write();
    assert_eq!(text.matches("EXDATE:20261209T090000Z").count(), 1, "{text}");
    assert_eq!(text.replace("EXDATE:20261209T090000Z\r\n", ""), FOREIGN);
}

#[test]
fn an_occurrence_of_its_own_names_its_date_and_keeps_unknown_lines() {
    let mut file = File::read(FOREIGN);
    let one = file.occurrence(slot("2026-12-09T09:00:00Z")).unwrap();
    let line = |file: &File, name: &str| {
        file.find(one, name)
            .map(|i| file.rows[i].text.clone())
            .unwrap_or_default()
    };
    assert_eq!(
        line(&file, "RECURRENCE-ID"),
        "RECURRENCE-ID:20261209T090000Z"
    );
    assert_eq!(line(&file, "DTSTART"), "DTSTART:20261209T090000Z");
    assert_eq!(line(&file, "DTEND"), "DTEND:20261209T100000Z");
    assert_eq!(line(&file, "RRULE"), "");
    assert!(line(&file, "X-OTHER-THING").contains("two lines"));
    assert_eq!(file.spans("VEVENT").len(), 2);
    // Asked for again, it is the same one.
    assert_eq!(file.occurrence(slot("2026-12-09T09:00:00Z")), Some(one));
    // Left out, the changed copy goes too.
    file.exclude(slot("2026-12-09T09:00:00Z")).unwrap();
    assert_eq!(file.spans("VEVENT").len(), 1);
}

#[test]
fn a_file_ends_its_series_before_an_occurrence() {
    let mut file = File::read(FOREIGN);
    file.occurrence(slot("2026-12-16T09:00:00Z")).unwrap();
    assert_eq!(file.end_before(slot("2026-12-14T09:00:00Z")), Some(true));
    let text = file.write();
    assert!(
        text.contains("RRULE:FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20261214T085959Z\r\n"),
        "{text}"
    );
    assert!(!text.contains("COUNT="));
    assert!(!text.contains("RECURRENCE-ID"));
    let mut whole = File::read(FOREIGN);
    assert_eq!(whole.end_before(slot("2026-12-07T09:00:00Z")), Some(false));
}

#[test]
fn a_meeting_is_found_wherever_its_service_puts_it() {
    let found = |v: Value| meeting_link::find(&v).map(|l| (l.service, l.url));
    let meet = "https://meet.google.com/abc-defg-hij";
    let zoom = "https://us02web.zoom.us/j/123456?pwd=a&from=b";
    assert_eq!(
        found(json!({"conferenceData":{"entryPoints":[
            {"entryPointType":"phone","uri":"tel:+1"},{"entryPointType":"video","uri":meet}]}})),
        Some((Service::Meet, meet.into()))
    );
    assert_eq!(
        found(json!({"hangoutLink":meet})),
        Some((Service::Meet, meet.into()))
    );
    assert_eq!(
        found(json!({"location":{"displayName":zoom}})),
        Some((Service::Zoom, zoom.into()))
    );
    assert_eq!(
        found(
            json!({"body":{"contentType":"html","content":"<a href=\"https://us02web.zoom.us/j/123456?pwd=a&amp;from=b\">Join</a>"}})
        ),
        Some((Service::Zoom, zoom.into()))
    );
    // Another site, or one that only looks like the service, is no meeting.
    assert_eq!(
        found(
            json!({"body":{"content":"https://example.test/j/1 https://zoom.us.example.test/j/1"}})
        ),
        None
    );
}

#[test]
fn a_meeting_link_is_added_replaced_and_kept() {
    let zoom = "https://zoom.us/j/1";
    let meet = "https://meet.google.com/abc-defg-hij";
    let mut event = json!({});
    meeting_link::attach(&mut event, &json!({}), zoom).unwrap();
    assert_eq!(event["location"]["displayName"], zoom);

    let old = json!({"location":{"displayName":"HQ"},
        "body":{"contentType":"html","content":format!("<p>Hi</p><a href=\"{zoom}\">{zoom}</a>")}});
    let mut event = json!({});
    meeting_link::attach(&mut event, &old, meet).unwrap();
    let text = event["body"]["content"].as_str().unwrap();
    assert!(text.contains(meet) && !text.contains(zoom), "{text}");
    assert!(event["location"].is_null());

    assert!(meeting_link::attach(&mut json!({}), &json!({}), "http://zoom.us/j/1").is_err());

    // A new agenda doesn't lose the way in.
    let mut event = json!({"body":{"contentType":"html","content":"<p>New agenda</p>"}});
    meeting_link::keep(&mut event, &old);
    assert!(event["body"]["content"].as_str().unwrap().contains(zoom));
}

#[test]
fn the_grid_moves_by_half_hours_and_drags_by_quarters() {
    let slot = Slot::new(day("2026-12-07"), 9 * 60 + 10);
    assert_eq!(slot.minute, 540);
    assert_eq!(slot.later(1).minute, 570);
    assert_eq!(slot.later(-100).minute, 0);
    assert_eq!(slot.later(100).minute, 1410);
    assert!(slot.holds(560, 620) && !slot.holds(570, 620));
    assert_eq!(grid::snapped(540, 22), 15);
    assert_eq!(grid::snapped(540, 23), 30);
    // The start stays on its day.
    assert_eq!(grid::snapped(30, -90), -30);
    assert_eq!(grid::snapped(1380, 300), 45);
    assert_eq!(grid::shift(-1, 45).num_minutes(), -1395);
}

#[test]
fn a_search_covers_the_working_hours_of_several_days() {
    // A Friday; the weekend is left out.
    let ask = json!({"start":"2026-12-04T10:00:00Z","end":"2026-12-04T11:00:00Z","days":7,
        "zone":"UTC","workStart":9,"workEnd":17,"restDays":["SA","SU"]});
    let search = Search::parse(&ask).unwrap();
    let starts: Vec<String> = search
        .candidates
        .iter()
        .map(|c| c.window.start.format("%m-%d %H:%M").to_string())
        .collect();
    assert_eq!(starts.first().unwrap(), "12-04 10:00");
    assert!(starts.contains(&"12-07 09:00".into()) && starts.contains(&"12-10 16:00".into()));
    assert!(!starts.iter().any(|s| s.ends_with("16:30")
        || s.starts_with("12-05")
        || s.starts_with("12-06")
        || s.starts_with("12-11")));
    // Asked for nothing more, it is the nine half hours it was.
    let near = json!({"start":"2026-12-04T10:00:00Z","end":"2026-12-04T11:00:00Z"});
    assert_eq!(Search::parse(&near).unwrap().candidates.len(), 9);
}

#[test]
fn a_repeating_meeting_is_free_only_when_all_its_dates_are() {
    let ask = json!({"start":"2026-12-07T10:00:00Z","end":"2026-12-07T10:30:00Z",
        "occurrences":[{"start":"2026-12-14T10:00:00Z","end":"2026-12-14T10:30:00Z"}]});
    let search = Search::exact(&ask).unwrap();
    let spans = search.spans();
    assert_eq!(spans.len(), 1, "both dates in one request");
    let steps = ((spans[0].end - spans[0].start).num_minutes() / 5) as usize;
    let mut view = vec!['0'; steps];
    let answers = |view: String| {
        vec![Answer {
            span: spans[0],
            results: vec![json!({"scheduleId":"a@example.test","availabilityView":view})],
        }]
    };
    let state = |view: &[char], who: &str| {
        horizon::state(&search.candidates[0], &answers(view.iter().collect()), who)
    };
    assert_eq!(state(&view, "a@example.test"), ("free", 0));
    assert_eq!(state(&view, "b@example.test").0, "unknown");
    let last = steps - 1;
    view[last] = '2';
    assert_eq!(state(&view, "a@example.test"), ("busy", 1));
}

#[test]
fn a_shared_calendar_names_its_owner() {
    let id = shared::id("Lead@Example.test", "AAMk/1=");
    assert_eq!(shared::parts(&id), Some(("lead@example.test", "AAMk/1=")));
    assert!(shared::parts("AAMk/1=").is_none() && !shared::is_shared("AAMk/1="));
}

#[test]
fn a_moved_occurrence_is_counted_by_its_place_in_the_series() {
    let rule = json!({"pattern":{"type":"daily","interval":1},
        "range":{"type":"numbered","startDate":"2026-12-07","numberOfOccurrences":10}});
    let whole = series(rule, "2026-12-07");
    let own = json!({"dateTime":"2026-12-10T09:00:00","timeZone":"UTC"});
    // Earlier, later, and to days on either side; the original start as an
    // object, and as the one string Microsoft writes.
    for start in [
        "2026-12-10T08:00:00",
        "2026-12-10T10:00:00",
        "2026-12-08T09:00:00",
        "2026-12-14T09:00:00",
    ] {
        for original in [own.clone(), json!("2026-12-10T09:00:00Z")] {
            let one = json!({"id":"o","type":"exception","originalStart":original,
                "start":{"dateTime":start,"timeZone":"UTC"},"end":{"dateTime":start,"timeZone":"UTC"}});
            assert_eq!(recurrence::before(&whole, &one), 3, "{start}");
            assert_eq!(
                recurrence::occurrence_day(&whole, &one),
                Some(day("2026-12-10"))
            );
        }
    }
}

#[test]
fn a_changed_occurrence_named_in_utc_ends_with_the_right_half() {
    // Half past eight in the evening in New York is the next day in UTC.
    let one = |id: &str, title: &str| {
        format!("BEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20261201T000000Z\r\nRECURRENCE-ID:{id}\r\nDTSTART:{id}\r\nSUMMARY:{title}\r\nEND:VEVENT\r\n")
    };
    let raw = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20261201T000000Z\r\nDTSTART;TZID=America/New_York:20261207T203000\r\nDTEND;TZID=America/New_York:20261207T213000\r\nRRULE:FREQ=DAILY;COUNT=5\r\nSUMMARY:Sync\r\nEND:VEVENT\r\n{}{}END:VCALENDAR\r\n",
        one("20261209T013000Z", "Eighth"), one("20261210T013000Z", "Ninth"));
    let mut file = File::read(&raw);
    let ninth = ics::Slot {
        day: day("2026-12-09"),
        at: Some("2026-12-10T01:30:00Z".parse().unwrap()),
    };
    assert_eq!(file.end_before(ninth), Some(true));
    let text = file.write();
    assert!(text.contains("SUMMARY:Eighth"), "it comes before: {text}");
    assert!(!text.contains("SUMMARY:Ninth"), "{text}");
}

#[test]
fn every_date_of_a_series_is_compared_for_a_year() {
    let event = |range: Value| {
        json!({"start":"2026-12-07T10:00:00Z","end":"2026-12-07T11:00:00Z","startZone":"UTC",
            "recurrence":{"pattern":{"type":"weekly","interval":1,"daysOfWeek":["monday"]},"range":range}})
    };
    let numbered = event(
        json!({"type":"numbered","startDate":"2026-12-07","numberOfOccurrences":12,"recurrenceTimeZone":"UTC"}),
    );
    let dates = horizon::occurrences(&numbered);
    assert_eq!(dates.len(), 11);
    // Busy in the tenth week only.
    let mut ask = numbered.clone();
    ask["occurrences"] = json!(dates);
    let search = Search::exact(&ask).unwrap();
    let busy: chrono::DateTime<Utc> = "2027-02-08T10:00:00Z".parse().unwrap();
    let spans = search.spans();
    assert!(spans.len() > 1, "more than Microsoft answers at once");
    let answers: Vec<Answer> = spans
        .into_iter()
        .map(|span| {
            let steps = ((span.end - span.start).num_minutes() / 5) as usize;
            let mut view = vec!['0'; steps];
            let at = (busy - span.start).num_minutes() / 5;
            if let Some(step) = usize::try_from(at).ok().and_then(|at| view.get_mut(at)) {
                *step = '2';
            }
            let view: String = view.into_iter().collect();
            Answer {
                span,
                results: vec![json!({"scheduleId":"room@example.test","availabilityView":view})],
            }
        })
        .collect();
    assert_eq!(
        horizon::state(&search.candidates[0], &answers, "room@example.test"),
        ("busy", 1)
    );
    // Without an end it stops somewhere, but not before a year.
    let endless =
        event(json!({"type":"noEnd","startDate":"2026-12-07","recurrenceTimeZone":"UTC"}));
    let dates = horizon::occurrences(&endless);
    assert!((51..=53).contains(&dates.len()), "{}", dates.len());
}

#[test]
fn a_link_of_any_service_comes_back_as_it_was_entered() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let jitsi = "https://meet.jit.si/Team?a=1&b=2";
    let other = "https://call.example.test/room/7";
    let found = |v: &Value| meeting_link::find(v).map(|l| (l.service, l.url));
    let merged = |old: &Value, change: &Value| {
        let mut now = old.clone();
        for (field, value) in change.as_object().unwrap() {
            now[field] = value.clone();
        }
        now
    };
    for old in [
        json!({}),
        json!({"location":{"displayName":"HQ"},"body":{"contentType":"html","content":"<p>See https://docs.example.test/plan</p>"}}),
        json!({"location":{"displayName":"HQ"},"body":{"contentType":"text","content":"Agenda"}}),
    ] {
        let mut change = json!({});
        meeting_link::attach(&mut change, &old, jitsi).unwrap();
        let saved = merged(&old, &change);
        assert_eq!(
            found(&saved),
            Some((Service::Other, jitsi.into())),
            "{saved}"
        );
        // Entered once more it changes nothing.
        let mut again = json!({});
        meeting_link::attach(&mut again, &saved, jitsi).unwrap();
        assert_eq!(found(&merged(&saved, &again)), found(&saved));

        let mut change = json!({});
        meeting_link::attach(&mut change, &saved, other).unwrap();
        let moved = merged(&saved, &change);
        assert_eq!(found(&moved), Some((Service::Other, other.into())));
        assert!(!moved.to_string().contains("jit.si"), "{moved}");

        let mut change = json!({});
        meeting_link::attach(&mut change, &moved, "").unwrap();
        let gone = merged(&moved, &change);
        assert_eq!(found(&gone), None, "{gone}");
        assert!(!gone.to_string().contains("Meeting link"), "{gone}");
    }
    // Written in Arabic and read in English, and as the text of a calendar file.
    for text in [
        "رابط الاجتماع: https://meet.jit.si/Team",
        "Agenda\nMeeting link: [https://meet.jit.si/Team](https://meet.jit.si/Team)",
        "<p>Meeting link:&nbsp;<a href=\"https://meet.jit.si/Team\" target=\"_blank\">https://meet.jit.si/Team</a></p>",
    ] {
        let v = json!({"body":{"content":text}});
        assert_eq!(
            found(&v),
            Some((Service::Other, "https://meet.jit.si/Team".into())),
            "{text}"
        );
    }
    let plain =
        json!({"body":{"content":"Meeting link: none yet. Notes: https://docs.example.test"}});
    assert_eq!(found(&plain), None);
}

#[test]
fn a_busy_time_stands_out_from_what_is_under_it() {
    let source = include_str!("../ui/calendar.slint");
    let colours = |name: &str| -> Vec<[f64; 3]> {
        let from = source.split_once(&format!("<color> {name}:")).unwrap().1;
        let row = from.split_once(';').unwrap().0;
        row.split('#')
            .skip(1)
            .map(|hex| {
                [0, 2, 4].map(|i| {
                    let c = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap()) / 255.;
                    if c <= 0.04045 {
                        c / 12.92
                    } else {
                        ((c + 0.055) / 1.055).powf(2.4)
                    }
                })
            })
            .collect()
    };
    let light = |[r, g, b]: [f64; 3]| 0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05;
    let (back, lines) = (colours("hatch"), colours("hatch-line"));
    assert_eq!((back.len(), lines.len()), (2, 2), "dark and light");
    for (back, line) in back.into_iter().zip(lines) {
        let (a, b) = (light(back), light(line));
        assert!(a.max(b) / a.min(b) >= 3., "{}", a.max(b) / a.min(b));
    }
}

#[test]
fn a_link_that_goes_on_from_the_old_one_is_put_in_once() {
    let (room, longer) = (
        "https://call.example.test/room",
        "https://call.example.test/room2",
    );
    let named = format!("<p>Meeting link: <a href=\"{room}\">{room}</a></p>");
    for (kind, text, times) in [
        ("text", format!("Join {room} now, or {room}"), 2),
        ("html", named, 2),
    ] {
        let old =
            json!({"location":{"displayName":room},"body":{"contentType":kind,"content":text}});
        let mut change = json!({});
        meeting_link::attach(&mut change, &old, longer).unwrap();
        assert_eq!(change["location"]["displayName"], longer);
        let body = change["body"]["content"].as_str().unwrap();
        assert_eq!(body.matches(longer).count(), times, "{body}");
        assert!(!body.contains("room22"), "{body}");
        // And back to the shorter one.
        let mut back = json!({});
        meeting_link::attach(&mut back, &change, room).unwrap();
        assert_eq!(back["location"]["displayName"], room);
        assert!(!back.to_string().contains("room2"), "{back}");
    }
}
