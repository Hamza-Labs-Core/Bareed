//! Keep the event editor alive during lookup. Results are keyed by the
//! exact attendees, filters and instants so an edit cannot reuse stale slots.
use super::*;
use crate::{
    bidi::{safe_address, safe_identity},
    calendar::availability::Window,
    i18n::{tr, tr1},
    provider::mime,
};

const BUILDING: &str = "Building";
const CAPACITY: &str = "Minimum capacity";
const ROOMS: &str = "Find rooms";
const DETAILS: &str = "Availability by time";
const PICKS: &str = "Suggested time and room";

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
        Ok(
            json!({"action":"schedule","start":event["start"],"end":event["end"],"people":people,"rooms":rooms,
            "building":building,"capacity":capacity,"calendar":event["calendar"],"startZone":event["startZone"],"endZone":event["endZone"]}),
        )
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
        let zone = val(&query, "/startZone");
        for slot in reply["slots"].as_array().into_iter().flatten() {
            let Ok(w) = Window::parse(slot) else { continue };
            let wall = |instant| {
                crate::zones::wall_clock(instant, &zone)
                    .map(|date| format!("{} {}", prefs.date_label(date.date()), prefs.clock(date)))
            };
            let (Some(from), Some(to)) = (wall(w.start), wall(w.end)) else {
                continue;
            };
            let when = crate::bidi::isolate_ltr(&format!("{from} – {to} {zone}"));
            let state = |i: usize| match slot["states"][i].as_str() {
                Some("free") => tr("Free"),
                Some("busy") => tr("Busy"),
                _ => tr("Unknown availability"),
            };
            let mut available = true;
            for (i, person) in people.iter().enumerate() {
                available &= slot["states"][i] == "free";
                details.push(format!(
                    "{} · {} · {}",
                    state(i),
                    safe_address(person.as_str().unwrap_or_default()),
                    when
                ));
            }
            let mut add = |name: String, room: &Value| {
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
                details.push(format!("{} · {} · {}", state(idx), name, when));
                if available && slot["states"][idx] == "free" {
                    add(format!("{when} · {name}"), room)
                }
            }
        }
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
        } else {
            tr1("Available options: {}", &candidates.len())
        };
        ui.set_form_message(note.as_str().into());
        ui.set_status(note.into());
        ui.set_form_focus_target(format!("field-{index}").into());
        ui.set_form_focus_tick(ui.get_form_focus_tick().wrapping_add(1));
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
        if event["recurrence"].is_object() {
            return Err(tr("Choose a single meeting to book a suggested time.").into());
        }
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
