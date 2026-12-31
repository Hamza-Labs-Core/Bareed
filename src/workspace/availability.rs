//! Keep the event editor alive during lookup. Results are keyed by the
//! exact attendees, filters and instants so an edit cannot reuse stale slots.
use super::*;
use crate::{
    bidi::{safe_address, safe_identity},
    calendar::{availability::Window, horizon},
    i18n::{tr, tr1, tr2},
    provider::mime,
};

const BUILDING: &str = "Building";
const CAPACITY: &str = "Minimum capacity";
const ROOMS: &str = "Find rooms";
const DETAILS: &str = "Availability by time";
pub(super) const PICKS: &str = "Suggested time and room";
const DAYS: &str = "Days to search";
const HOURS: &str = "Hours to search";
/// The most times to choose from, and lines of the list behind them.
const MOST_PICKS: usize = 150;
const MOST_LINES: usize = 300;
/// The times and rooms the board has room for.
const BOARD_TIMES: usize = 8;
const BOARD_ROOMS: usize = 6;

impl Workspace {
    pub(super) fn schedule_fields(&self, fields: &mut Vec<Field>) -> bool {
        if !self.microsoft_work() || !fields.iter().any(|f| f.key == INVITE) {
            return false;
        }
        fields.extend([
            choose(ROOMS, &["No", "Yes"]),
            field(BUILDING, String::new()),
            field(CAPACITY, String::new()),
        ]);
        let days: Vec<_> = horizon::REACH
            .iter()
            .map(|(key, n)| {
                let label = match n {
                    0 => tr("Close to the entered time").to_owned(),
                    1 => tr("The same day").to_owned(),
                    n => crate::i18n::tr_n("{} day", "{} days", *n),
                };
                ((*key).to_owned(), label)
            })
            .collect();
        fields.push(choose_mapped(DAYS, &days));
        // The working week of the reader comes first.
        let mut hours = vec![
            "Working hours, Monday to Friday",
            "Working hours, Sunday to Thursday",
        ];
        if crate::i18n::is_rtl() {
            hours.reverse();
        }
        hours.extend(["Working hours, every day", "Any hour"]);
        fields.push(choose(HOURS, &hours));
        true
    }

    fn schedule_field(&self, key: &str) -> String {
        self.fields
            .iter()
            .find(|f| f.key == key)
            .map(canonical_field_value)
            .unwrap_or_default()
    }

    fn availability_query(&self, event: &Value) -> Result<Value> {
        if !self.microsoft_work()
            || event["allDay"] == true
            || !self.fields.iter().any(|f| f.key == INVITE)
        {
            return Err(tr("Choose a timed meeting of up to 24 hours.").into());
        }
        Window::parse(event)?;
        let mut people = Vec::new();
        for label in [INVITE, "Optional attendees"] {
            for (_, address) in mime::recipients(&self.schedule_field(label))? {
                people.push(address)
            }
        }
        let seats = self.schedule_field(CAPACITY);
        let capacity = if seats.is_empty() {
            0
        } else {
            seats
                .parse::<u32>()
                .map_err(|_| tr("Enter a whole number for capacity."))?
        };
        let building = self.schedule_field(BUILDING);
        let rooms = self.schedule_field(ROOMS) == "Yes" || !building.is_empty() || capacity > 0;
        let calendar = if event["calendar"].is_string() {
            &event["calendar"]
        } else {
            &self.draft_base["calendarId"]
        };
        let mut query = json!({"action":"schedule","start":event["start"],"end":event["end"],"people":people,"rooms":rooms,
            "building":building,"capacity":capacity,"calendar":calendar,"zone":event["startZone"],"startZone":event["startZone"],"endZone":event["endZone"]});
        let days = self.schedule_field(DAYS).parse::<i64>().unwrap_or(0);
        if days > 0 {
            query["days"] = json!(days);
            let hours = self.schedule_field(HOURS);
            if hours != "Any hour" {
                let prefs = calendar::editor::preferences();
                query["workStart"] = json!(prefs.work_start);
                query["workEnd"] = json!(prefs.work_end);
                query["restDays"] = match hours.as_str() {
                    "Working hours, Sunday to Thursday" => json!(["FR", "SA"]),
                    "Working hours, every day" => json!(["none"]),
                    _ => json!(["SA", "SU"]),
                };
            }
        }
        let repeats = horizon::occurrences(event);
        if !repeats.is_empty() {
            query["occurrences"] = json!(repeats);
        }
        if let Some(last) = horizon::checked_until(event) {
            query["checkedUntil"] = json!(last.to_string());
        }
        Ok(query)
    }

    pub(super) fn find_times(&mut self) -> Result<Value> {
        let query = self.availability_query(&self.event_data()?)?;
        self.draft_base["pendingSchedule"] = query.clone();
        Ok(self.exchange_job(query))
    }

    pub(super) fn show_availability(&mut self, reply: &Value, ui: &Desktop) {
        if ui.get_form() != "Event" {
            return;
        }
        let query = self.draft_base["pendingSchedule"].take();
        if self
            .event_data()
            .and_then(|event| self.availability_query(&event))
            .ok()
            .as_ref()
            != Some(&query)
        {
            ui.set_form_message(tr("Meeting details changed. Find times again.").into());
            return;
        }
        let prefs = calendar::editor::preferences();
        let people = reply["people"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let rooms = reply["rooms"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut choices = vec![(
            "keep".to_string(),
            tr("Keep the entered time and location").to_owned(),
        )];
        let mut details = Vec::new();
        let mut candidates = Vec::new();
        let mut board = Vec::new();
        let mut more = false;
        let zone = val(&query, "/startZone");
        // Every time someone can pick comes before any room at it, so that a
        // time on the board always has its option.
        let slots = reply["slots"].as_array().map(Vec::as_slice);
        let everyone = |slot: &Value| (0..people.len()).all(|i| slot["states"][i] == "free");
        let open = slots.unwrap_or_default().iter().filter(|s| everyone(s));
        let mut for_rooms = MOST_PICKS.saturating_sub(open.count());
        for slot in reply["slots"].as_array().into_iter().flatten() {
            let Ok(w) = Window::parse(slot) else { continue };
            let wall = |instant| {
                crate::zones::wall_clock(instant, &zone)
                    .map(|date| format!("{} {}", prefs.date_label(date.date()), prefs.clock(date)))
            };
            let (Some(from), Some(to)) = (wall(w.start), wall(w.end)) else {
                continue;
            };
            let mut when = crate::bidi::isolate_ltr(&format!("{from} – {to} {zone}"));
            let other = calendar_grid::elsewhere(&prefs, w.start);
            if !other.is_empty() {
                when = format!("{when} · {other}");
            }
            let state = |i: usize| match slot["states"][i].as_str() {
                Some("free") => tr("Free").to_owned(),
                Some("busy") => match (slot["conflicts"][i].as_u64(), slot["of"].as_u64()) {
                    (Some(busy), Some(all)) => tr2("Busy on {} of {} dates", &busy, &all),
                    _ => tr("Busy").to_owned(),
                },
                _ => tr("Unknown availability").to_owned(),
            };
            let available = everyone(slot);
            for (i, person) in people.iter().enumerate() {
                if details.len() < MOST_LINES {
                    details.push(format!(
                        "{} · {} · {}",
                        state(i),
                        safe_address(person.as_str().unwrap_or_default()),
                        when
                    ));
                }
            }
            let wall = crate::zones::wall_clock(w.start, &zone);
            let day = wall.map(|t| t.date());
            let status = |i: usize| match slot["kinds"][i].as_str() {
                // Of a series, on how many of its dates.
                _ if slot["of"].is_number() => state(i),
                Some("tentative") => tr("Tentative").to_owned(),
                Some("oof") => tr("Out of office").to_owned(),
                Some("workingElsewhere") => tr("Working elsewhere").to_owned(),
                _ => state(i),
            };
            let said: Vec<_> = (0..people.len() + rooms.len().min(BOARD_ROOMS))
                .map(status)
                .collect();
            let bookable = available && candidates.len() < MOST_PICKS;
            board.push(json!({"key":if bookable { json!(candidates.len().to_string()) } else { Value::Null },
                "when":crate::bidi::isolate_ltr(&format!("{from} – {to}")),"said":said,
                "time":wall.map(|t| prefs.clock(t)),
                "day":day.map(|d| format!("{} {}", crate::i18n::weekday_short(d.weekday()), d.day())),
                "states":slot["states"]}));
            let mut add = |name: String, room: &Value| {
                let full = room.is_object() && for_rooms == 0;
                if full || candidates.len() >= MOST_PICKS {
                    more = true;
                    return;
                }
                if room.is_object() {
                    for_rooms -= 1;
                }
                choices.push((candidates.len().to_string(), name));
                candidates.push(json!({"start":slot["start"],"end":slot["end"],"room":room}));
            };
            if available {
                add(when.clone(), &Value::Null)
            }
            for (i, room) in rooms.iter().enumerate() {
                let idx = people.len() + i;
                let name = format!(
                    "{} · {} · {} · {}",
                    safe_identity(&val(room, "/name")),
                    safe_identity(&val(room, "/building")),
                    crate::bidi::isolate_ltr(
                        &room["capacity"]
                            .as_u64()
                            .map_or_else(|| "—".into(), |n| n.to_string())
                    ),
                    safe_address(&val(room, "/address"))
                );
                if details.len() < MOST_LINES {
                    details.push(format!("{} · {} · {}", state(idx), name, when));
                }
                if available && slot["states"][idx] == "free" {
                    add(format!("{when} · {name}"), room)
                }
            }
        }
        let mut rows: Vec<_> = people
            .iter()
            .enumerate()
            .map(|(i, p)| json!({"i":i,"name":safe_address(p.as_str().unwrap_or_default()),"detail":"","room":false}))
            .collect();
        for (i, room) in rooms.iter().take(BOARD_ROOMS).enumerate() {
            let seats = room["capacity"]
                .as_u64()
                .map(|n| crate::i18n::tr_n("{} seat", "{} seats", n as i64));
            rows.push(
                json!({"i":people.len()+i,"name":safe_identity(&val(room, "/name")),
                "detail":seats.unwrap_or_default(),"room":true}),
            );
        }
        // Times everyone is free at first, still in the order of the day.
        let mut shown: Vec<usize> = (0..board.len()).collect();
        shown.sort_by_key(|i| (board[*i]["key"].is_null(), *i));
        shown.truncate(BOARD_TIMES);
        shown.sort_unstable();
        let times: Vec<_> = shown.into_iter().map(|i| board[i].take()).collect();
        self.draft_base["board"] = json!({"times":times,"rows":rows});
        self.draft_base["schedule"] = json!({"query":query,"candidates":candidates});
        self.fields.retain(|f| f.key != DETAILS && f.key != PICKS);
        let index = self.fields.len();
        self.fields.push(choose_mapped(PICKS, &choices));
        self.fields
            .push(multiline_field(DETAILS, details.join("\n")));
        ui.set_fields(model(self.fields.clone()));
        let note = if query["rooms"] == true && rooms.is_empty() {
            tr("No rooms matched the building and capacity.").to_owned()
        } else if candidates.is_empty() {
            tr("No time is confirmed free for everyone.").to_owned()
        } else if more {
            tr1(
                "The first {} options are shown. Search fewer days to see others.",
                &candidates.len(),
            )
        } else {
            tr1("Available options: {}", &candidates.len())
        };
        let mut notes = vec![note];
        if reply["moreRooms"] == true && !rooms.is_empty() {
            notes.push(tr1(
                "Only the first {} rooms were compared. Enter a building or a capacity to see others.",
                &rooms.len(),
            ));
        }
        if let Ok(last) = val(&query, "/checkedUntil").parse::<NaiveDate>() {
            notes.push(tr1(
                "Dates up to {} were compared, not later ones.",
                &prefs.date_label(last),
            ));
        }
        let note = notes.join(" ");
        self.show_schedule_board(ui);
        ui.set_form_message(note.as_str().into());
        ui.set_status(note.into());
        ui.set_form_focus_target(format!("field-{index}").into());
        ui.set_form_focus_tick(ui.get_form_focus_tick().wrapping_add(1));
    }

    /// The board of free and busy times under the form, while its times are
    /// those of the form.
    pub(super) fn show_schedule_board(&self, ui: &Desktop) {
        let board = &self.draft_base["board"];
        let times = board["times"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if times.is_empty() && ui.get_schedule_slots().row_count() == 0 {
            return;
        }
        let picked = self.schedule_field(PICKS);
        let slots = times
            .iter()
            .map(|t| crate::ScheduleSlot {
                key: val(t, "/key").into(),
                label: val(t, "/time").into(),
                day: val(t, "/day").into(),
                open: t["key"].is_string(),
                picked: t["key"] == picked.as_str(),
            })
            .collect();
        let rows = board["rows"].as_array().into_iter().flatten();
        let rows = rows
            .map(|r| {
                let i = r["i"].as_u64().unwrap_or(0) as usize;
                crate::ScheduleRow {
                    name: val(r, "/name").into(),
                    detail: val(r, "/detail").into(),
                    room: r["room"] == true,
                    spoken: model(
                        times
                            .iter()
                            .map(|t| {
                                let said = val(t, &format!("/said/{i}"));
                                format!("{}, {}, {said}", val(r, "/name"), val(t, "/when")).into()
                            })
                            .collect(),
                    ),
                    cells: model(
                        times
                            .iter()
                            .map(|t| t["states"][i].as_str().unwrap_or("unknown").into())
                            .collect(),
                    ),
                }
            })
            .collect();
        ui.set_schedule_slots(model(slots));
        ui.set_schedule_rows(model(rows));
    }
    /// A time of the board was picked.
    pub fn pick_schedule(&mut self, key: &str, ui: &Desktop) {
        if let Some(i) = self.fields.iter().position(|f| f.key == PICKS) {
            self.edit_field(i, key.into(), ui);
        }
    }

    pub(super) fn apply_slot(&self, event: &mut Value) -> Result<()> {
        let key = self.schedule_field(PICKS);
        if key.is_empty() || key == "keep" {
            return Ok(());
        }
        let result = &self.draft_base["schedule"];
        let stale = tr("Meeting details changed. Find times again.");
        if result["query"] != self.availability_query(event)? {
            return Err(stale.into());
        }
        let slot = key
            .parse::<usize>()
            .ok()
            .and_then(|n| result["candidates"].get(n))
            .ok_or(stale)?;
        event["start"] = slot["start"].clone();
        event["end"] = slot["end"].clone();
        event["keepTimes"] = json!(false);
        if slot["room"].is_object() {
            if event["calendar"] == crate::store::local::CALENDAR {
                return Err(tr("Choose a Microsoft calendar to book a room.").into());
            }
            event["room"] = slot["room"].clone();
        }
        Ok(())
    }
}
