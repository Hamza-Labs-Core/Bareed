//! The calendar in the window: repeating events, the hour grid by pointer and
//! keyboard, time zones, meeting links, shared calendars and the directory.
use super::*;
use crate::i18n::{test_support::ScopedLang, Lang};

fn at(v: &View, key: &str) -> usize {
    v.w.fields
        .iter()
        .position(|f| f.key == key)
        .unwrap_or_else(|| panic!("no field {key}"))
}
fn has(v: &View, key: &str) -> bool {
    v.w.fields.iter().any(|f| f.key == key)
}
fn edit(v: &mut View, key: &str, value: &str) {
    let i = at(v, key);
    v.w.edit_field(i, value.into(), &v.ui);
}
fn save(v: &mut View, item: Value) {
    v.store.save_item("a", "calendar", item).unwrap();
}
/// Opens the week of `day` in the hour grid.
fn week(v: &mut View, day: &str) {
    v.command("Calendar").unwrap();
    v.run(Lane::List);
    v.w.anchor = day.parse().unwrap();
    v.w.day = day.parse().unwrap();
    v.w.set_calendar_view(CalendarView::Week, &v.ui).unwrap();
    v.run(Lane::List);
}
/// An event at an hour of this computer's clock.
fn event(id: &str, day: &str, from: u32, to: u32) -> Value {
    let time = |hour: u32| {
        let wall = day
            .parse::<NaiveDate>()
            .unwrap()
            .and_hms_opt(hour, 0, 0)
            .unwrap();
        let at = wall.and_local_timezone(Local).earliest().unwrap();
        json!({"dateTime":at.naive_utc().format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":"UTC"})
    };
    json!({"id":id,"subject":"Design","start":time(from),"end":time(to)})
}
fn hours(job: &Value) -> (String, String) {
    let one = |key: &str| {
        chrono::DateTime::parse_from_rfc3339(job["body"][key].as_str().unwrap())
            .unwrap()
            .with_timezone(&Local)
            .format("%m-%d %H:%M")
            .to_string()
    };
    (one("start"), one("end"))
}

#[test]
fn a_new_event_repeats_on_picked_weekdays_or_a_day_of_the_month() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = View::new(false, &[]);
    week(&mut v, "2026-12-07");
    v.command("New event").unwrap();
    v.w.edit_field(0, "Standup".into(), &v.ui);
    v.w.edit_field(1, "2026-12-07".into(), &v.ui);
    assert!(!has(&v, "Repeat on") && !has(&v, "Day in the month"));
    edit(&mut v, "Repeat", "Weekly");
    let days = at(&v, "Repeat on");
    assert_eq!(v.w.fields[days].choices.row_count(), 7);
    for day in ["WE", "FR"] {
        v.w.edit_field(days, day.into(), &v.ui);
    }
    let rule = v.w.event_data().unwrap()["recurrence"]["pattern"].clone();
    assert_eq!(rule["daysOfWeek"], json!(["monday", "wednesday", "friday"]));
    // Pressed again a day goes, but never the last one.
    for day in ["WE", "FR", "MO"] {
        v.w.edit_field(days, day.into(), &v.ui);
    }
    let rule = v.w.event_data().unwrap()["recurrence"]["pattern"].clone();
    assert_eq!(rule["daysOfWeek"], json!(["monday"]));

    edit(&mut v, "Repeat", "Monthly");
    assert!(!has(&v, "Repeat on"));
    edit(&mut v, "Day in the month", "last");
    let days = at(&v, "Repeat on");
    v.w.edit_field(days, "FR".into(), &v.ui);
    v.w.edit_field(days, "MO".into(), &v.ui);
    let event = v.w.event_data().unwrap();
    assert_eq!(event["recurrence"]["pattern"]["type"], "relativeMonthly");
    assert_eq!(event["recurrence"]["pattern"]["index"], "last");
    // The series starts on the first day its rule names.
    assert_eq!(event["recurrence"]["range"]["startDate"], "2026-12-25");
}

fn series(v: &mut View) {
    save(
        v,
        json!({"id":"s","subject":"Sync",
            "start":{"dateTime":"2026-12-07T10:00:00","timeZone":"UTC"},
            "end":{"dateTime":"2026-12-07T11:00:00","timeZone":"UTC"},
            "recurrence":{"pattern":{"type":"daily","interval":1},
                "range":{"type":"numbered","startDate":"2026-12-07","numberOfOccurrences":5,"recurrenceTimeZone":"UTC"}}}),
    );
}
fn shown(v: &View) -> Vec<String> {
    v.w.cal_range
        .as_ref()
        .unwrap()
        .days
        .iter()
        .flat_map(|d| &d.events)
        .map(|e| e.start.date().to_string())
        .collect()
}
fn delete(v: &mut View, day: &str, scope: &str) {
    v.w.pick_calendar_event(&format!("s@{day}"), day, &v.ui)
        .unwrap();
    v.command("Delete").unwrap();
    assert_eq!(v.ui.get_form(), "Delete recurring event");
    v.w.edit_field(0, scope.into(), &v.ui);
    let job = v.w.submit("Delete", &v.ui).unwrap().unwrap();
    v.w.close_form(&v.ui);
    crate::jobs::execute(&v.store, "a", job).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
}

#[test]
fn one_occurrence_the_following_or_the_series_is_deleted() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = View::new(false, &[]);
    series(&mut v);
    week(&mut v, "2026-12-09");
    assert_eq!(shown(&v).len(), 5);
    delete(&mut v, "2026-12-08", "This occurrence");
    let left = shown(&v);
    assert_eq!(left.len(), 4, "{left:?}");
    assert!(!left.contains(&"2026-12-08".to_owned()));
    delete(&mut v, "2026-12-10", "This and following");
    assert_eq!(shown(&v), ["2026-12-07", "2026-12-09"]);
    delete(&mut v, "2026-12-09", "Entire series");
    assert!(shown(&v).is_empty());
    assert!(v.store.events("a").unwrap().is_empty());
}

#[test]
fn an_edit_of_this_and_the_following_makes_a_series_of_its_own() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = View::new(false, &[]);
    series(&mut v);
    week(&mut v, "2026-12-09");
    v.w.pick_calendar_event("s@2026-12-09", "2026-12-09", &v.ui)
        .unwrap();
    v.command("Edit").unwrap();
    v.w.edit_field(0, "This and following".into(), &v.ui);
    let ask = v.w.submit("Continue", &v.ui).unwrap().unwrap();
    assert_eq!(ask["op"], "calendar-master");
    let master = v
        .store
        .record_if_present("a", "calendar", "s")
        .unwrap()
        .unwrap();
    v.w.edit_calendar_master(master, &v.ui);
    assert_eq!(v.ui.get_form(), "Event");
    v.w.edit_field(0, "Late sync".into(), &v.ui);
    let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "series-split");
    v.w.close_form(&v.ui);
    crate::jobs::execute(&v.store, "a", job).unwrap();
    let events = v.store.events("a").unwrap();
    let count = |title: &str| events.iter().filter(|e| e["subject"] == title).count();
    assert_eq!((count("Sync"), count("Late sync")), (1, 1));
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(shown(&v).len(), 5, "each date once: {:?}", shown(&v));
}

#[test]
fn a_moved_date_splits_its_series_without_losing_or_doubling_one() {
    let _lang = ScopedLang::new(Lang::En);
    // The 9th was moved earlier, later, or to another day.
    for start in [
        "2026-12-09T08:00:00",
        "2026-12-09T12:00:00",
        "2026-12-12T10:00:00",
    ] {
        let mut v = View::new(false, &[]);
        series(&mut v);
        let end = start.replace(":00:00", ":30:00");
        save(
            &mut v,
            json!({"id":"s@2026-12-09","type":"exception","seriesMasterId":"s","subject":"Sync",
                "originalStart":{"dateTime":"2026-12-09T10:00:00","timeZone":"UTC"},
                "start":{"dateTime":start,"timeZone":"UTC"},"end":{"dateTime":end,"timeZone":"UTC"}}),
        );
        week(&mut v, "2026-12-09");
        v.w.pick_calendar_event("s@2026-12-09", &start[..10], &v.ui)
            .unwrap();
        v.command("Edit").unwrap();
        v.w.edit_field(0, "This and following".into(), &v.ui);
        v.w.submit("Continue", &v.ui).unwrap().unwrap();
        let master = v.store.record_if_present("a", "calendar", "s").unwrap();
        v.w.edit_calendar_master(master.unwrap(), &v.ui);
        let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
        v.w.close_form(&v.ui);
        crate::jobs::execute(&v.store, "a", job).unwrap();
        v.w.refresh(&v.ui).unwrap();
        v.run(Lane::List);
        let mut days = shown(&v);
        days.sort();
        assert_eq!(
            days,
            [
                "2026-12-07",
                "2026-12-08",
                "2026-12-09",
                "2026-12-10",
                "2026-12-11"
            ],
            "{start}"
        );
    }
}

#[test]
fn a_dragged_event_moves_whole_and_its_edge_changes_only_the_end() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = View::new(false, &[]);
    save(&mut v, event("e", "2026-12-08", 10, 11));
    week(&mut v, "2026-12-08");
    let moved =
        v.w.move_event("e", "2026-12-08", 1, 47, false, &v.ui)
            .unwrap()
            .unwrap();
    assert_eq!(hours(&moved), ("12-09 10:45".into(), "12-09 11:45".into()));
    assert!(v.ui.get_form().is_empty(), "nothing to confirm");
    crate::jobs::execute(&v.store, "a", moved).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);

    v.w.pick_calendar_event("e", "2026-12-09", &v.ui).unwrap();
    let back = v.command("Undo move").unwrap().unwrap();
    assert_eq!(hours(&back), ("12-08 10:00".into(), "12-08 11:00".into()));
    crate::jobs::execute(&v.store, "a", back).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);

    let longer =
        v.w.move_event("e", "2026-12-08", 0, 30, true, &v.ui)
            .unwrap()
            .unwrap();
    assert_eq!(hours(&longer), ("12-08 10:00".into(), "12-08 11:30".into()));
}

#[test]
fn a_meeting_with_guests_is_moved_through_the_form() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = View::new(false, &[]);
    let mut meeting = event("e", "2026-12-08", 10, 11);
    meeting["isOrganizer"] = json!(true);
    meeting["attendees"] = json!([{"emailAddress":{"address":"ann@x.test"},"type":"required"}]);
    save(&mut v, meeting);
    week(&mut v, "2026-12-08");
    let job =
        v.w.move_event("e", "2026-12-08", 0, 30, false, &v.ui)
            .unwrap();
    assert!(job.is_none());
    assert_eq!(v.ui.get_form(), "Event");
}

#[test]
fn the_arrow_keys_walk_the_hours_and_enter_opens_or_makes_an_event() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = View::new(false, &[]);
    save(&mut v, event("e", "2026-12-08", 10, 11));
    week(&mut v, "2026-12-08");
    assert_eq!(v.ui.get_cal_slot_col(), -1);
    v.w.shortcut("Slot down", &v.ui).unwrap();
    let start = v.ui.get_cal_slot_min();
    assert!(v.ui.get_cal_slot_col() >= 0);
    v.w.shortcut("Slot down", &v.ui).unwrap();
    assert_eq!(v.ui.get_cal_slot_min(), start + 30);
    v.w.shortcut("Slot up", &v.ui).unwrap();
    for _ in 0..48 {
        if v.ui.get_cal_slot_min() == 600 {
            break;
        }
        let key = if v.ui.get_cal_slot_min() < 600 {
            "Slot down"
        } else {
            "Slot up"
        };
        v.w.shortcut(key, &v.ui).unwrap();
    }
    assert_eq!(v.w.selected_id, "e", "the event in the slot is picked");
    assert!(v.ui.get_cal_slot_label().contains("Design"));
    v.w.shortcut("Slot open", &v.ui).unwrap();
    assert_eq!(v.ui.get_form(), "Event");
    assert_eq!(v.w.form_value(0), "Design");
    v.w.close_form(&v.ui);

    let col = v.ui.get_cal_slot_col();
    v.w.shortcut("Slot next day", &v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.ui.get_cal_slot_col(), col + 1);
    assert_eq!(v.w.selected_id, "");
    v.w.shortcut("Slot open", &v.ui).unwrap();
    assert_eq!(v.ui.get_form(), "Event");
    assert_eq!(v.w.form_value(0), "");
    assert_eq!(v.w.form_value(1), "2026-12-09");
}

#[test]
fn the_grid_keys_follow_the_reading_direction_and_leave_forms_alone() {
    let key = |key: slint::platform::Key, form: &str, shift: bool| {
        let text = char::from(key).to_string();
        let press = crate::shortcuts::Press {
            text: &text,
            ctrl: false,
            shift,
            alt: false,
        };
        let context = crate::shortcuts::Context {
            mode: "Calendar",
            form,
            typing: false,
            searching: false,
            selecting: false,
            help: false,
            mac: false,
        };
        crate::shortcuts::in_grid(&press, &context)
    };
    use slint::platform::Key;
    {
        let _lang = ScopedLang::new(Lang::En);
        assert_eq!(key(Key::DownArrow, "", false), Some("Slot down"));
        assert_eq!(key(Key::RightArrow, "", false), Some("Slot next day"));
        assert_eq!(key(Key::Return, "", false), Some("Slot open"));
        assert_eq!(key(Key::DownArrow, "Event", false), None);
        assert_eq!(key(Key::DownArrow, "", true), None);
    }
    let _lang = ScopedLang::new(Lang::Ar);
    assert_eq!(key(Key::LeftArrow, "", false), Some("Slot next day"));
}

#[test]
fn four_named_time_zones_stand_beside_the_days() {
    let prefs = calendar::editor::Preferences {
        label: "Here".into(),
        second: "Asia/Dubai".into(),
        third: "America/New_York".into(),
        third_label: "Client".into(),
        fourth: "Asia/Tokyo".into(),
        ..Default::default()
    };
    let day = "2026-12-08".parse().unwrap();
    let columns = calendar_grid::gutters(&prefs, day);
    let labels: Vec<_> = columns.iter().map(|c| c.label.to_string()).collect();
    assert_eq!(labels, ["Tokyo", "Client", "Dubai", "Here"]);
    assert!(columns.iter().all(|c| c.hours.row_count() == 24));
    assert!(columns[3].main && columns.iter().filter(|c| c.main).count() == 1);
    // Tokyo is five hours ahead of Dubai at the same moment.
    let at = "2026-12-08T08:00:00Z".parse().unwrap();
    let text = calendar_grid::elsewhere(&prefs, at);
    assert!(text.contains("Client") && text.contains("Tokyo"), "{text}");
    // A single zone needs no name above it.
    let one = calendar_grid::gutters(&Default::default(), day);
    assert_eq!(one.len(), 1);
}

#[test]
fn a_meeting_link_is_seen_and_changed_in_the_form() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = View::new(false, &[]);
    let zoom = "https://zoom.us/j/1";
    let mut meeting = event("e", "2026-12-08", 10, 11);
    meeting["location"] = json!({"displayName":zoom});
    save(&mut v, meeting);
    week(&mut v, "2026-12-08");
    v.w.pick_calendar_event("e", "2026-12-08", &v.ui).unwrap();
    v.run(Lane::Detail);
    assert_eq!(v.ui.get_cal_service(), "Zoom");
    v.command("Edit").unwrap();
    assert_eq!(v.w.form_value(at(&v, "Meeting link")), zoom);
    edit(&mut v, "Meeting link", "http://zoom.us/j/2");
    assert!(v.w.event_data().is_err(), "only a secure link");
    let meet = "https://meet.google.com/abc-defg-hij";
    edit(&mut v, "Meeting link", meet);
    assert_eq!(v.w.event_data().unwrap()["meetingLink"], meet);
}

#[test]
fn people_and_groups_of_the_organization_open_in_one_panel() {
    for lang in [Lang::En, Lang::Ar] {
        let _lang = ScopedLang::new(lang);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.w.show_directory(
            json!({"refused":false,"matches":[
                {"displayName":"Ann Lee","mail":"ann@x.test","kind":"person"},
                {"id":"g","displayName":"Team","mail":"team@x.test","kind":"distribution"}]}),
            &v.ui,
        );
        assert_eq!(v.ui.get_directory_rows().row_count(), 1);
        assert_eq!(
            v.ui.get_directory_rows().row_data(0).unwrap().initials,
            "AL"
        );
        v.w.directory_command("groups", "", &v.ui).unwrap();
        let group = v.ui.get_directory_rows().row_data(0).unwrap();
        assert!(group.group);
        assert_eq!(group.kind, crate::i18n::tr("Distribution list"));
        let job =
            v.w.directory_command("members", "g", &v.ui)
                .unwrap()
                .unwrap();
        assert_eq!(job, json!({"op":"directory-members","body":{"group":"g"}}));
        v.w.show_members(
            &json!({"members":[{"displayName":"Bob","mail":"bob@x.test"}],"more":true}),
            &v.ui,
        );
        assert_eq!(v.ui.get_directory_members().row_count(), 1);
        assert!(!v.ui.get_directory_note().is_empty());
        let add =
            v.w.directory_command("add", "bob@x.test", &v.ui)
                .unwrap()
                .unwrap();
        assert_eq!(add["body"]["email"], "bob@x.test");
    }
}

#[test]
fn google_accounts_are_asked_for_their_tasks_only_when_the_user_wants_it() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = View::new(false, &[]);
    v.command("Tasks").unwrap();
    v.run(Lane::List);
    assert!(!v.tools().contains(&"Sync Google Tasks".to_owned()));
    let mut cfg = v.store.config("a").unwrap();
    cfg["google"] = json!(true);
    cfg["oauth"] = json!({"scope":"https://mail.google.com/ openid email"});
    v.store.save_config("a", &cfg).unwrap();
    v.w.accounts[0] = v.store.accounts().unwrap().remove(0);
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert!(v.tools().contains(&"Sync Google Tasks".to_owned()));
    let job = v.command("Sync Google Tasks").unwrap().unwrap();
    assert_eq!(job["body"]["tasksConsent"], true);
}
