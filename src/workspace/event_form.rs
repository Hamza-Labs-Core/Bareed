//! Event form choices use canonical keys independently of the display locale.
use super::*;
use crate::calendar::editor::{self, Boundary, Preferences};
use crate::i18n::{tr, tr1};
use chrono::{Duration, NaiveDateTime};
use slint::Model;

const OPTIONAL: &str = "Optional attendees";
pub(super) const AGENDA: &str = "Agenda (Markdown: **bold**, [link](https://…))";
const START_ZONE: &str = "Start time zone";
const END_ZONE: &str = "End time zone";
fn zone_field(label: &str, current: &str, empty: Option<&'static str>) -> Field {
    let mut names = crate::zones::names();
    if !current.is_empty() && !names.iter().any(|s| s == current) {
        names.insert(0, current.into());
    }
    let mut pairs = Vec::new();
    if let Some(option) = empty {
        pairs.push(("default".into(), tr(option).to_owned()));
    }
    pairs.extend(names.into_iter().map(|n| (n.clone(), n)));
    choose_mapped_value(
        label,
        &pairs,
        if current.is_empty() {
            "default"
        } else {
            current
        },
    )
}
fn day_field(label: &str, day: NaiveDate, p: &Preferences) -> Field {
    let days: Vec<_> = (-366..=366)
        .filter_map(|n| day.checked_add_signed(Duration::days(n)))
        .map(|d| (d.to_string(), p.date_label(d)))
        .collect();
    choose_mapped_value(label, &days, &day.to_string())
}
fn clock_field(label: &str, wall: NaiveDateTime, p: &Preferences) -> Field {
    let midnight = wall.date().and_time(chrono::NaiveTime::MIN);
    let times: Vec<_> = (0..1440)
        .map(|i| midnight + Duration::minutes(i))
        .map(|t| (t.format("%H:%M").to_string(), p.clock(t)))
        .collect();
    choose_mapped_value(label, &times, &wall.format("%H:%M").to_string())
}
fn reminder(label: &str, minutes: i64) -> Field {
    let mut choices: Vec<_> = calendar::REMINDERS
        .iter()
        .map(|(key, m)| (m.to_string(), tr(key).to_owned()))
        .collect();
    if !calendar::REMINDERS.iter().any(|r| r.1 == minutes) {
        choices.push((minutes.to_string(), calendar::reminder_label(minutes)));
    }
    choose_mapped_value(label, &choices, &minutes.to_string())
}
fn minutes(label: &str, values: &[i64], current: i64) -> Field {
    let choices: Vec<_> = values
        .iter()
        .map(|n| (n.to_string(), tr1("{} minutes", n)))
        .collect();
    choose_mapped_value(label, &choices, &current.to_string())
}

/// Drag in the displayed calendar zone, then show each boundary in its
/// original zone. A day move preserves elapsed time across DST transitions.
pub(super) fn moved_times(v: &Value, days: i32, minutes: i32) -> Result<(Boundary, Boundary)> {
    let invalid = tr("Check the event's dates.");
    let (mut start, mut end) = editor::boundaries(v).ok_or(invalid)?;
    let shift = Duration::days(i64::from(days));
    if v["isAllDay"] == true {
        start.wall = start.wall.checked_add_signed(shift).ok_or(invalid)?;
        end.wall = end
            .wall
            .checked_add_signed(shift - Duration::days(1))
            .ok_or(invalid)?;
    } else {
        let from = start.instant().ok_or(invalid)?;
        let duration = end.instant().ok_or(invalid)? - from + Duration::minutes(i64::from(minutes));
        if duration <= Duration::zero() {
            return Err(tr("End must follow start.").into());
        }
        if days != 0 {
            let viewer = editor::viewer();
            let shown = crate::zones::wall_clock_in(from, &viewer).ok_or(invalid)?;
            let moved =
                crate::zones::instant_in(shown.checked_add_signed(shift).ok_or(invalid)?, &viewer)
                    .ok_or(invalid)?;
            start.wall = crate::zones::wall_clock(moved, &start.zone).ok_or(invalid)?;
        }
        end = start.shifted(duration, &end.zone).ok_or(invalid)?;
    }
    Ok((start, end))
}

impl Workspace {
    pub(super) fn prefill_times(&mut self, start: Boundary, end: Boundary, ui: &Desktop) {
        let p = editor::preferences();
        for (i, field) in [
            (1, day_field("Start date", start.wall.date(), &p)),
            (2, clock_field("Start time", start.wall, &p)),
            (3, day_field("End date", end.wall.date(), &p)),
            (4, clock_field("End time", end.wall, &p)),
            (8, zone_field(START_ZONE, &start.zone, None)),
            (9, zone_field(END_ZONE, &end.zone, None)),
        ] {
            self.fields[i] = field;
        }
        ui.set_fields(model(self.fields.clone()));
    }

    pub(super) fn copy_event_fields(&mut self, v: &Value, ui: &Desktop) -> Result<()> {
        // Keep the new event's calendar choices and blank baseline. A duplicate
        // never carries over invitations or response state.
        let (start, end) = moved_times(v, 0, 0)?;
        self.prefill_times(start, end, ui);
        let lead = if v["isReminderOn"] == true {
            v["reminderMinutesBeforeStart"].as_i64().unwrap_or(-1)
        } else {
            -1
        };
        self.fields[7] = reminder("Reminder", lead);
        for (label, key) in [("Privacy", "sensitivity"), ("Availability", "showAs")] {
            if let (Some(i), Some(value)) = (
                self.fields.iter().position(|f| f.key == label),
                v[key].as_str(),
            ) {
                self.edit_field(i, value.into(), ui);
            }
        }
        self.fields[0].value = crate::bidi::strip_bidi_controls(&val(v, "/subject")).into();
        self.fields[5].value =
            crate::bidi::strip_bidi_controls(&val(v, "/location/displayName")).into();
        if v["isAllDay"] == true {
            self.edit_field(6, "Yes".into(), ui);
        }
        if let Some(field) = self.fields.iter_mut().find(|f| f.key == AGENDA) {
            field.value = editor::agenda(v).into();
        }
        ui.set_fields(model(self.fields.clone()));
        Ok(())
    }

    pub(super) fn event_fields(&mut self, v: &Value) -> Result<Vec<Field>> {
        let p = editor::preferences();
        let (day, minute) = self
            .new_event_slot
            .take()
            .unwrap_or((self.day, p.work_start * 60));
        let (start, mut end) = if v.is_null() {
            let start = Boundary {
                wall: day
                    .and_hms_opt(minute / 60, minute % 60, 0)
                    .ok_or(tr("Check the event's dates."))?,
                zone: p.zone_name(),
            };
            let end = start
                .shifted(Duration::minutes(p.duration), &start.zone)
                .ok_or(tr("Check the event's dates."))?;
            (start, end)
        } else {
            editor::boundaries(v).ok_or(tr("Check the event's dates."))?
        };
        let all_day = !v.is_null()
            && v["isAllDay"].as_bool().unwrap_or_else(|| {
                start.wall.time() == chrono::NaiveTime::MIN
                    && end.wall.time() == chrono::NaiveTime::MIN
                    && end.wall > start.wall
            });
        if all_day {
            end.wall -= Duration::days(1);
        }
        let lead = if v.is_null() {
            p.reminder
        } else if v["isReminderOn"] == true {
            v["reminderMinutesBeforeStart"].as_i64().unwrap_or(-1)
        } else {
            -1
        };
        let mut fields = vec![
            field("Subject", val(v, "/subject")),
            day_field("Start date", start.wall.date(), &p),
            clock_field("Start time", start.wall, &p),
            day_field("End date", end.wall.date(), &p),
            clock_field("End time", end.wall, &p),
            field("Location", val(v, "/location/displayName")),
            choose_value(
                "All day",
                &["No", "Yes"],
                if all_day { "Yes" } else { "No" }.into(),
            ),
            reminder("Reminder", lead),
            zone_field(START_ZONE, &start.zone, None),
            zone_field(END_ZONE, &end.zone, None),
        ];
        let required = calendar::attendee_group(v, false);
        let optional = calendar::attendee_group(v, true);
        if v["isOrganizer"] != false {
            fields.push(field(INVITE, required.clone()));
            fields.push(field(OPTIONAL, optional.clone()));
        }
        let mut option = |label: &str, key: &str, choices: &[(&str, &str)], default: &str| {
            let selected = v[key]
                .as_str()
                .filter(|s| choices.iter().any(|a| a.0 == *s))
                .unwrap_or(default);
            let pairs = choices
                .iter()
                .map(|(k, l)| (k.to_string(), crate::i18n::tr_str(l)))
                .collect::<Vec<_>>();
            fields.push(choose_mapped_value(label, &pairs, selected));
            selected.to_owned()
        };
        let show = option("Availability", "showAs", editor::AVAILABILITY, "busy");
        let privacy = option("Privacy", "sensitivity", editor::PRIVACY, "normal");
        let agenda = editor::agenda(v);
        fields.push(multiline_field(AGENDA, agenda.clone()));
        self.draft_base = json!({
            "etag": crate::calendar::revision(v),
            "attendees": required, "optional": optional, "agenda": agenda,
            "showAs": show, "sensitivity": privacy, "lead": lead, "times": time_keys(&fields), "startZone": start.zone
        });
        Ok(fields)
    }

    pub(super) fn edit_event_time(&mut self, i: usize, value: SharedString, ui: &Desktop) {
        let model = ui.get_fields();
        let before = times(&self.fields);
        change_field(&mut self.fields, i, value, model.clone());
        let Some((old_start, old_end)) = before else {
            return;
        };
        let Some((start, end)) = times(&self.fields) else {
            return;
        };
        let all_day = self.form_value(6) == "Yes";
        let moved = match i {
            1 | 2 if all_day => Some(Boundary {
                wall: end.wall + (start.wall.date() - old_start.wall.date()),
                zone: end.zone,
            }),
            1 | 2 => old_end
                .instant()
                .zip(old_start.instant())
                .and_then(|(to, from)| start.shifted(to - from, &end.zone)),
            8 if !all_day => old_start.shifted(Duration::zero(), &start.zone),
            9 if !all_day => old_end.shifted(Duration::zero(), &end.zone),
            _ => None,
        };
        let p = editor::preferences();
        if let Some(boundary) = moved {
            let (idx, date, time) = if i == 8 {
                (1, "Start date", "Start time")
            } else {
                (3, "End date", "End time")
            };
            self.fields[idx] = day_field(date, boundary.wall.date(), &p);
            self.fields[idx + 1] = clock_field(time, boundary.wall, &p);
            for j in [idx, idx + 1] {
                model.set_row_data(j, self.fields[j].clone());
            }
            let shown = format!(
                "{} {} {}",
                p.date_label(boundary.wall.date()),
                p.clock(boundary.wall),
                boundary.zone
            );
            let announcement = if idx == 1 {
                crate::i18n::tr1("Starts {}", &shown)
            } else {
                crate::i18n::tr1("Ends {}", &shown)
            };
            ui.set_status(announcement.into());
        }
        if i == 1 {
            self.follow_weekday(old_start.wall.date(), start.wall.date(), ui);
        }
        // Recenter the sliding date window so keyboard navigation can keep going.
        if matches!(i, 1 | 3) {
            let day = if i == 1 {
                start.wall.date()
            } else {
                end.wall.date()
            };
            self.fields[i] = day_field(if i == 1 { "Start date" } else { "End date" }, day, &p);
            model.set_row_data(i, self.fields[i].clone());
        }
    }

    pub(super) fn event_data(&self) -> Result<Value> {
        let f = |idx| self.form_value(idx);
        let all_day = f(6) == "Yes";
        let (start, end) = if all_day {
            event_times(&f(1), "", &f(3), "", true)?
        } else {
            let (a, mut b) = times(&self.fields).ok_or(tr("Check the event's dates."))?;
            let start = a.instant().ok_or(tr("Choose a valid time zone."))?;
            let mut end = b.instant().ok_or(tr("Choose a valid time zone."))?;
            if end <= start && a.wall.date() == b.wall.date() && a.zone == b.zone {
                b.wall += Duration::days(1);
                end = b.instant().ok_or(tr("Check the event's dates."))?;
            }
            if end <= start {
                return Err(tr("End must follow start.").into());
            }
            (start.to_rfc3339(), end.to_rfc3339())
        };
        let mut event = json!({
            "title": f(0), "start": start, "end": end, "location": f(5), "allDay": all_day,
            "startZone": f(8), "endZone": f(9),
            "keepTimes": !self.editing.is_empty() && self.draft_base["times"] == time_keys(&self.fields)
        });
        let named = |key: &str| {
            self.fields
                .iter()
                .find(|fld| fld.key == key)
                .map(canonical_field_value)
        };
        let lead = f(7).parse::<i64>().ok();
        if self.editing.is_empty() || lead != self.draft_base["lead"].as_i64() {
            event["reminder"] = json!(lead);
        }
        if let Some(line) = named(INVITE) {
            let optional = named(OPTIONAL).unwrap_or_default();
            if self.draft_base["attendees"] != line || self.draft_base["optional"] != optional {
                event["attendees"] = json!(line);
                event["optional"] = json!(optional);
            }
        }
        if let Some(agenda) = self.fields.iter().find(|fld| fld.key == AGENDA) {
            if self.draft_base["agenda"] != agenda.value.as_str() {
                event["agenda"] = json!(agenda.value.as_str());
            }
        }
        if let Some(show) = named("Availability") {
            if self.editing.is_empty()
                || self.draft_base["seriesMasterId"].is_string()
                || self.draft_base["showAs"] != show
            {
                event["showAs"] = json!(show);
            }
        }
        if let Some(privacy) = named("Privacy") {
            if self.editing.is_empty()
                || self.draft_base["seriesMasterId"].is_string()
                || self.draft_base["sensitivity"] != privacy
            {
                event["sensitivity"] = json!(privacy);
            }
        }
        if let Some(picked) = named("Calendar") {
            event["calendar"] = json!(picked_calendar(&self.draft_base, &picked)
                .ok_or(tr("Pick a calendar for the event."))?);
            if self.draft_base["teamsLabels"]
                .as_array()
                .is_some_and(|labels| {
                    labels
                        .iter()
                        .any(|label| label.as_str() == Some(picked.as_str()))
                })
            {
                event["teams"] = json!(true);
            }
        }
        if let Some(choice) = named("Repeat") {
            if choice != "Does not repeat" {
                let day = f(1).trim().parse::<NaiveDate>()?;
                let every = named("Custom interval (every N days, weeks, months or years)")
                    .unwrap_or_default();
                let until = named("Repeat until (YYYY-MM-DD, optional)").unwrap_or_default();
                if choice == "Keep current schedule" {
                    let old = &self.draft_base["recurrence"];
                    let mut rule = old.clone();
                    let validated = calendar::recurrence_rule("Daily", &every, day, &until)?;
                    rule["pattern"]["interval"] = validated["pattern"]["interval"].clone();
                    if f(1).trim() != val(&self.draft_base, "/date") {
                        rule["range"]["startDate"] = json!(day.to_string());
                    }
                    let old_end = if old["range"]["type"] == "endDate" {
                        val(old, "/range/endDate")
                    } else {
                        String::new()
                    };
                    if until.trim() != old_end {
                        rule["range"]["type"] = validated["range"]["type"].clone();
                        if let Some(range) = rule["range"].as_object_mut() {
                            range.remove("numberOfOccurrences");
                            range.remove("endDate");
                        }
                        if !until.trim().is_empty() {
                            rule["range"]["endDate"] = validated["range"]["endDate"].clone();
                        }
                    }
                    if !all_day && self.draft_base["startZone"] != event["startZone"] {
                        rule["range"]["recurrenceTimeZone"] = event["startZone"].clone();
                    }
                    event["keepSchedule"] = json!(&rule == old);
                    event["recurrence"] = rule;
                } else {
                    self.new_rule(&mut event, &choice, &every)?;
                }
            }
            if event["recurrence"].is_object() {
                let (lo, hi) = self.cal_view.visible_range(self.anchor, self.agenda_days);
                if self.calendar_requested.is_some() {
                    event["visible"] = json!({"start":lo.to_string(),"end":hi.to_string()});
                }
                if self.draft_base["recurrence"].is_object() {
                    event["calendar"] = self.draft_base["calendar"].clone();
                    event["previousStart"] = self.draft_base["start"].clone();
                    event["previousEnd"] = self.draft_base["end"].clone();
                }
            }
        } else if self.draft_base["seriesMasterId"].is_string() {
            for key in ["seriesMasterId", "originalStart"] {
                event[key] = self.draft_base[key].clone();
            }
        }
        if !self.editing.is_empty()
            && (self.current().provider == "outlook" || self.draft_base["etag"].is_string())
        {
            event["etag"] = self.draft_base["etag"].clone();
        }
        self.online_data(&mut event)?;
        Ok(event)
    }

    pub(super) fn calendar_settings(&mut self, ui: &Desktop) {
        let p = editor::preferences();
        let day = self.day.and_time(chrono::NaiveTime::MIN);
        let hours = |label: &str, current: u32, first: u32| {
            let choices: Vec<_> = (first..=23 + first)
                .map(|h| (h.to_string(), p.clock(day + Duration::hours(h.into()))))
                .collect();
            choose_mapped_value(label, &choices, &current.to_string())
        };
        self.dialog(
            ui,
            "Calendar settings",
            vec![
                choose_value(
                    "Week starts on",
                    &[
                        "Automatic",
                        "Monday",
                        "Tuesday",
                        "Wednesday",
                        "Thursday",
                        "Friday",
                        "Saturday",
                        "Sunday",
                    ],
                    p.week.clone(),
                ),
                hours("Work day starts", p.work_start, 0),
                hours("Work day ends", p.work_end, 1),
                choose_value(
                    "Week numbers",
                    &["No", "Yes"],
                    if p.numbers { "Yes" } else { "No" }.into(),
                ),
                reminder("Default reminder", p.reminder),
                minutes("Default duration", &[15, 30, 45, 60, 90, 120], p.duration),
                minutes("Time scale", &[15, 30, 60], p.scale.into()),
                choose_value(
                    "Clock format",
                    &["24-hour", "12-hour"],
                    if p.twelve { "12-hour" } else { "24-hour" }.into(),
                ),
                choose_raw_value(
                    "Date style",
                    &["YYYY-MM-DD", "DD/MM/YYYY", "MM/DD/YYYY"],
                    p.date.clone(),
                ),
                zone_field("Default time zone", &p.zone, Some("System time zone")),
                zone_field("Second time zone", &p.second, Some("None")),
                field("Name of the default time zone", p.label.clone()),
                field("Name of the second time zone", p.second_label.clone()),
                zone_field("Third time zone", &p.third, Some("None")),
                field("Name of the third time zone", p.third_label.clone()),
                zone_field("Fourth time zone", &p.fourth, Some("None")),
                field("Name of the fourth time zone", p.fourth_label.clone()),
            ],
            None,
            &["Cancel", "Save"],
        );
    }
    pub(super) fn save_calendar_settings(&mut self, ui: &Desktop) -> Result<()> {
        let f = |i| self.form_value(i);
        let zone = |i| {
            if f(i) == "default" {
                String::new()
            } else {
                f(i)
            }
        };
        // A name longer than its column would only be cut there.
        let name = |i| f(i).trim().chars().take(24).collect::<String>();
        let p = Preferences {
            week: f(0),
            work_start: f(1).parse()?,
            work_end: f(2).parse()?,
            numbers: f(3) == "Yes",
            reminder: f(4).parse()?,
            duration: f(5).parse()?,
            scale: f(6).parse()?,
            twelve: f(7) == "12-hour",
            date: f(8),
            zone: zone(9),
            second: zone(10),
            label: name(11),
            second_label: name(12),
            third: zone(13),
            third_label: name(14),
            fourth: zone(15),
            fourth_label: name(16),
        };
        if p.work_end <= p.work_start {
            return Err(tr("Work hours must end after they start.").into());
        }
        crate::DB.with(|db| {
            db.borrow()
                .as_ref()
                .ok_or(tr("Calendar settings are unavailable."))?
                .set_calendar_preferences(&p)
        })?;
        editor::apply(p);
        self.close_form(ui);
        self.cal_scroll_needed = true;
        self.set_calendar_view(self.cal_view, ui)
    }
}
fn time_keys(fields: &[Field]) -> Value {
    json!([1, 2, 3, 4, 6, 8, 9].map(|i| canonical_field_value(&fields[i])))
}
fn times(fields: &[Field]) -> Option<(Boundary, Boundary)> {
    let at = |i: usize, z: usize| {
        let f = |idx: usize| canonical_field_value(&fields[idx]);
        let wall =
            NaiveDateTime::parse_from_str(&format!("{} {}", f(i), f(i + 1)), "%Y-%m-%d %H:%M")
                .ok()?;
        Some(Boundary { wall, zone: f(z) })
    };
    Some((at(1, 8)?, at(3, 9)?))
}

pub(super) fn draw_preferences(ui: &Desktop, p: &Preferences, day: NaiveDate, anchor: NaiveDate) {
    let mut weekday = crate::i18n::first_weekday();
    let mut names = Vec::new();
    let mut initials = Vec::new();
    for _ in 0..7 {
        let name = crate::i18n::weekday_short(weekday);
        names.push(SharedString::from(name));
        let index = weekday.num_days_from_monday() as usize;
        let initial = if crate::i18n::is_rtl() {
            ["ن", "ث", "ر", "خ", "ج", "س", "ح"][index]
        } else {
            ["M", "T", "W", "T", "F", "S", "S"][index]
        };
        initials.push(SharedString::from(initial));
        weekday = weekday.succ();
    }
    ui.set_cal_weekdays(model(names));
    ui.set_cal_initials(model(initials));
    let first = calendar::grid_start(anchor);
    ui.set_cal_weeks(model(if p.numbers {
        (0..6)
            .map(|n| {
                tr1(
                    "W{}",
                    &(first + Duration::weeks(n) + Duration::days(3))
                        .iso_week()
                        .week(),
                )
                .into()
            })
            .collect()
    } else {
        vec![]
    }));
    ui.set_cal_hour_height(p.hour_height() as f32);
    ui.set_cal_scale(p.scale as i32);
    ui.set_cal_work_start(p.work_start as i32);
    ui.set_cal_work_end(p.work_end as i32);
    ui.set_cal_secondary_zone(p.second.clone().into());
    let zone = editor::viewer();
    let other = crate::zones::zone(&p.second);
    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    for h in 0..24 {
        let wall = day.and_hms_opt(h, 0, 0).unwrap();
        primary.push(p.clock(wall).into());
        if let Some(tz) = &other {
            let converted = crate::zones::instant_in(wall, &zone)
                .and_then(|at| crate::zones::wall_clock_in(at, tz));
            secondary.push(converted.map(|t| p.clock(t)).unwrap_or_default().into());
        }
    }
    ui.set_cal_twelve(p.twelve);
    ui.set_cal_gutters(model(calendar_grid::gutters(p, day)));
    ui.set_cal_hours(model(primary));
    ui.set_cal_secondary_hours(model(secondary));
}
