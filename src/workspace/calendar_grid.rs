//! The hour grid of the calendar: events moved with the pointer, the slot the
//! arrow keys are on, and the columns of hours in other time zones.
use super::*;
use crate::calendar::{
    editor::{self, Boundary, Preferences},
    grid::{self, Slot},
};
use crate::i18n::{tr, tr1, tr_fmt};
use chrono::Timelike;

/// Start and end moved together on the clock of the calendar. The length
/// stays, also when the clocks change in between.
pub(super) fn placed(v: &Value, days: i32, minutes: i32) -> Result<(Boundary, Boundary)> {
    let invalid = || tr("Check the event's dates.");
    if v["isAllDay"] == true {
        return event_form::moved_times(v, days, 0);
    }
    let (mut start, end) = editor::boundaries(v).ok_or_else(invalid)?;
    let from = start.instant().ok_or_else(invalid)?;
    let length = end.instant().ok_or_else(invalid)? - from;
    let viewer = editor::viewer();
    let shown = crate::zones::wall_clock_in(from, &viewer).ok_or_else(invalid)?;
    let minutes = grid::snapped((shown.hour() * 60 + shown.minute()) as i32, minutes);
    let to = shown
        .checked_add_signed(grid::shift(days, minutes))
        .and_then(|wall| crate::zones::instant_in(wall, &viewer))
        .ok_or_else(invalid)?;
    start.wall = crate::zones::wall_clock(to, &start.zone).ok_or_else(invalid)?;
    let end = start.shifted(length, &end.zone).ok_or_else(invalid)?;
    Ok((start, end))
}

/// The change that gives an event other times and leaves the rest alone.
fn times_body(v: &Value, start: &Boundary, end: &Boundary, all_day: bool) -> Option<Value> {
    let text = |b: &Boundary, extra: i64| -> Option<String> {
        if all_day {
            let day = b.wall.date() + chrono::Duration::days(extra);
            return Some(day.and_hms_opt(0, 0, 0)?.and_utc().to_rfc3339());
        }
        Some(b.instant()?.to_rfc3339())
    };
    let mut body = json!({"id":v["id"],"title":val(v, "/subject"),
        "location":val(v, "/location/displayName"),"allDay":all_day,"keepTimes":false,
        "start":text(start, 0)?,"end":text(end, 1)?,"startZone":start.zone,"endZone":end.zone});
    let etag = calendar::revision(v);
    if !etag.is_null() {
        body["etag"] = etag;
    }
    Some(body)
}

impl Workspace {
    /// An event was dragged in the hour grid: moved as a whole, or with
    /// `resize` given another end. A plain event is saved at once. Where other
    /// people are told, or a part of a series changes, the form opens first.
    #[allow(clippy::too_many_arguments)]
    pub fn move_event(
        &mut self,
        id: &str,
        date: &str,
        days: i32,
        minutes: i32,
        resize: bool,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        if !self.cal_range_matches() || self.section != "Calendar" || !ui.get_form().is_empty() {
            return Ok(None);
        }
        self.pick_calendar_event(id, date, ui)?;
        let offered = |name: &str| ui.get_cal_actions().iter().any(|a| a == name);
        if self.selected_id != id || !offered("Edit") {
            return Err(tr("This event is read-only.").into());
        }
        let v = self.selected.clone();
        let (start, end) = if resize {
            event_form::moved_times(&v, days, minutes)?
        } else {
            placed(&v, days, minutes)?
        };
        let part = v["seriesMasterId"].is_string();
        if part || !crate::invitation::people(&v).is_empty() {
            self.edit_calendar_event(v, ui)?;
            self.prefill_times(start, end, ui);
            return Ok(None);
        }
        if !offered("Reschedule") {
            return Err(tr("This event is read-only.").into());
        }
        let all_day = v["isAllDay"] == true;
        self.save_times(&v, &start, &end, all_day).map(Some)
    }

    /// The job that saves other times of the picked event, kept for Undo move.
    fn save_times(
        &mut self,
        v: &Value,
        start: &Boundary,
        end: &Boundary,
        all_day: bool,
    ) -> Result<Value> {
        let invalid = || tr("Check the event's dates.");
        let body = times_body(v, start, end, all_day).ok_or_else(invalid)?;
        let old = calendar::event_in(&chrono::Utc, v.clone()).ok_or_else(invalid)?;
        let key = |field: &str| -> Result<String> {
            let at = chrono::DateTime::parse_from_rfc3339(&val(&body, field))?;
            Ok(at.naive_utc().format("%Y-%m-%d %H:%M").to_string())
        };
        self.last_move = Some((
            self.current().id.clone(),
            old.id.clone(),
            old,
            key("/start")?,
            key("/end")?,
        ));
        self.moved_at_once = true;
        Ok(json!({"op":"item","kind":"calendar","body":body}))
    }

    /// Puts an event back that a drag moved without asking.
    pub(super) fn undo_move_at_once(&mut self) -> Result<Option<Value>> {
        if !self.moved_at_once {
            return Ok(None);
        }
        let Some(old) = self.undo_event().cloned() else {
            return Ok(None);
        };
        let (start, mut end) =
            editor::boundaries(&old.raw).ok_or(tr("Check the event's dates."))?;
        let all_day = old.raw["isAllDay"] == true;
        if all_day {
            end.wall -= chrono::Duration::days(1);
        }
        let now = self.selected.clone();
        let job = self.save_times(&now, &start, &end, all_day)?;
        self.last_move = None;
        self.moved_at_once = false;
        Ok(Some(job))
    }

    /// The keys that move through the hour grid, and Enter on a slot.
    pub(super) fn slot_command(&mut self, command: &str, ui: &Desktop) -> Result<()> {
        if !self.cal_view.is_time_grid() || !self.cal_range_matches() {
            return Ok(());
        }
        let Some(slot) = self.cal_slot else {
            // The first key shows where the keyboard is: on the picked event,
            // else where the day's work starts.
            let start = self
                .events_of(self.day)
                .into_iter()
                .find(|(id, ..)| *id == self.selected_id)
                .map_or(
                    editor::preferences().work_start as i32 * 60,
                    |(_, from, _)| from,
                );
            return self.place_slot(Slot::new(self.day, start), ui);
        };
        match command {
            "Slot up" => self.place_slot(slot.later(-1), ui),
            "Slot down" => self.place_slot(slot.later(1), ui),
            "Slot next day" | "Slot previous day" => {
                self.day = slot.day;
                let day = if command == "Slot next day" {
                    "Next day"
                } else {
                    "Previous day"
                };
                self.command(day, ui)?;
                self.place_slot(Slot::new(self.day, slot.minute), ui)
            }
            "Slot open" => {
                if self.day == slot.day && !self.selected_id.is_empty() {
                    if ui.get_cal_actions().iter().any(|a| a == "Edit") {
                        self.command("Edit", ui)?;
                    }
                    return Ok(());
                }
                self.day = slot.day;
                self.new_event_slot = Some((slot.day, slot.minute as u32));
                self.command("New", ui).map(|_| ())
            }
            _ => {
                self.cal_slot = None;
                self.draw_slot(ui);
                Ok(())
            }
        }
    }
    /// The timed events of a day in the grid: ID, first and last minute.
    fn events_of(&self, day: NaiveDate) -> Vec<(String, i32, i32)> {
        let midnight = day.and_time(chrono::NaiveTime::MIN);
        let minute =
            |at: chrono::NaiveDateTime| (at - midnight).num_minutes().clamp(0, 1440) as i32;
        self.cal_range
            .as_ref()
            .and_then(|r| r.day(day))
            .into_iter()
            .flat_map(|d| &d.events)
            .filter(|e| !calendar::is_all_day_strip(e))
            .map(|e| (e.id.clone(), minute(e.start), minute(e.end)))
            .collect()
    }
    fn place_slot(&mut self, slot: Slot, ui: &Desktop) -> Result<()> {
        self.cal_slot = Some(slot);
        self.day = slot.day;
        let here = self
            .events_of(slot.day)
            .into_iter()
            .find(|(_, from, to)| slot.holds(*from, *to));
        self.selected_id = here.map(|(id, ..)| id).unwrap_or_default();
        self.draw_calendar(ui);
        self.show_day(ui);
        Ok(())
    }
    /// Shows the slot the keyboard is on, if its day is on screen.
    pub(super) fn draw_slot(&self, ui: &Desktop) {
        let place = self
            .cal_slot
            .filter(|_| self.cal_view.is_time_grid())
            .and_then(|slot| {
                let days = &self.cal_range.as_ref()?.days;
                Some((slot, days.iter().position(|d| d.date == slot.day)?))
            });
        let Some((slot, col)) = place else {
            ui.set_cal_slot_col(-1);
            return;
        };
        let prefs = editor::preferences();
        let at = slot.day.and_hms_opt(slot.hour(), slot.past_hour(), 0);
        let time = at.map(|t| prefs.clock(t)).unwrap_or_default();
        let day = crate::i18n::format_accessible_date(slot.day);
        let event = self
            .cal_range
            .as_ref()
            .and_then(|r| r.day(slot.day))
            .and_then(|d| d.events.iter().find(|e| e.id == self.selected_id))
            .map(|e| crate::bidi::safe_identity(&e.subject));
        let label = match event {
            Some(title) => tr_fmt("{}, {}: {}", &[&day, &time, &title]),
            None => tr_fmt("{}, {}: free. Enter adds an event.", &[&day, &time]),
        };
        ui.set_cal_slot_col(col as i32);
        ui.set_cal_slot_min(slot.minute);
        ui.set_cal_slot_label(label.into());
    }
}

/// The column names and hours of up to four time zones. The calendar's own is
/// last, beside the days.
pub(super) fn gutters(p: &Preferences, day: NaiveDate) -> Vec<crate::CalGutter> {
    let own = editor::viewer();
    let city = |zone: &str| {
        let place = zone.rsplit('/').next().unwrap_or(zone);
        place.replace('_', " ")
    };
    let others = [
        (&p.fourth, &p.fourth_label),
        (&p.third, &p.third_label),
        (&p.second, &p.second_label),
    ];
    let mut out: Vec<_> = others
        .into_iter()
        .filter_map(|(name, label)| {
            let zone = crate::zones::zone(name)?;
            let hours = (0..24)
                .map(|h| {
                    day.and_hms_opt(h, 0, 0)
                        .and_then(|wall| crate::zones::instant_in(wall, &own))
                        .and_then(|at| crate::zones::wall_clock_in(at, &zone))
                        .map(|t| p.clock(t))
                        .unwrap_or_default()
                        .into()
                })
                .collect();
            Some(crate::CalGutter {
                label: if label.is_empty() {
                    city(name)
                } else {
                    label.clone()
                }
                .into(),
                zone: name.into(),
                hours: model(hours),
                main: false,
            })
        })
        .collect();
    let hours = (0..24)
        .filter_map(|h| day.and_hms_opt(h, 0, 0))
        .map(|t| p.clock(t).into())
        .collect();
    let name = p.zone_name();
    let label = match (p.label.is_empty(), out.is_empty()) {
        (false, _) => p.label.clone(),
        (true, true) => String::new(),
        (true, false) => city(&name),
    };
    out.push(crate::CalGutter {
        label: label.into(),
        zone: name.into(),
        hours: model(hours),
        main: true,
    });
    out
}
/// The same moment in the other time zones shown, for a suggested time.
pub(super) fn elsewhere(p: &Preferences, at: chrono::DateTime<chrono::Utc>) -> String {
    let named = [
        (&p.second, &p.second_label),
        (&p.third, &p.third_label),
        (&p.fourth, &p.fourth_label),
    ];
    let times: Vec<_> = named
        .into_iter()
        .filter_map(|(zone, label)| {
            let wall = crate::zones::wall_clock_in(at, &crate::zones::zone(zone)?)?;
            let place = zone.rsplit('/').next().unwrap_or(zone).replace('_', " ");
            let name = if label.is_empty() { &place } else { label };
            Some(format!(
                "{} {}",
                crate::bidi::safe_identity(name),
                p.clock(wall)
            ))
        })
        .collect();
    if times.is_empty() {
        String::new()
    } else {
        tr1("Elsewhere: {}", &times.join(" · "))
    }
}
