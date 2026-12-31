//! Repeating events in the window: the days they fall on, the part of a series
//! a change is for, and the online meeting of an event.
use super::*;
use crate::calendar::{meeting_link, recurrence};
use crate::i18n::tr;
use slint::Model;

const REPEAT: &str = "Repeat";
const UNTIL: &str = "Repeat until (YYYY-MM-DD, optional)";
/// The weekdays an event repeats on: any of them, side by side.
const DAYS: &str = "Repeat on";
const PLACE: &str = "Day in the month";
const ONLINE: &str = "Online meeting";
const LINK: &str = "Meeting link";
pub(super) const EDIT_SERIES: &str = "Edit recurring event";
pub(super) const DELETE_SERIES: &str = "Delete recurring event";
const NOTE: &str = "Note to attendees";

const THIS: &str = "This occurrence";
const FOLLOWING: &str = "This and following";
const SERIES: &str = "Entire series";

/// The days of a week in the order of the reader, some of them picked.
fn days_field(days: &str) -> Field {
    let picked: Vec<_> = days.split(',').collect();
    let mut day = crate::i18n::first_weekday();
    let (mut keys, mut names, mut marks) = (vec![], vec![], vec![]);
    for _ in 0..7 {
        let code = recurrence::code(day);
        keys.push(code.into());
        names.push(crate::i18n::weekday_short(day).into());
        marks.push(if picked.contains(&code) { "on" } else { "" }.into());
        day = day.succ();
    }
    Field {
        value: days.into(),
        value_key: days.into(),
        choices: model(names),
        choice_keys: model(keys),
        suggestions: model(marks),
        ..field(DAYS, String::new())
    }
}
fn place_field(place: &str) -> Field {
    let pairs: Vec<_> = recurrence::PLACES
        .iter()
        .map(|(key, label)| (key.to_string(), crate::i18n::tr_str(label)))
        .collect();
    choose_mapped_value(PLACE, &pairs, place)
}
/// The meeting the calendar's own service keeps, which a link can't replace.
fn hosted(v: &Value) -> bool {
    v["isOnlineMeeting"] == true
        || ["/onlineMeeting/joinUrl", "/hangoutLink"]
            .iter()
            .any(|p| !val(v, p).is_empty())
        || v["conferenceData"].is_object()
}

impl Workspace {
    fn named_field(&self, key: &str) -> Option<String> {
        self.fields
            .iter()
            .find(|f| f.key == key)
            .map(canonical_field_value)
    }

    /// Keeps the days the rule of `v` names for when the form asks for them.
    pub(super) fn remember_rule(&mut self, v: &Value) {
        let pattern = &v["recurrence"]["pattern"];
        let place = if val(pattern, "/type").starts_with("relative") {
            val(pattern, "/index")
        } else {
            "date".into()
        };
        self.draft_base["repeatDays"] = json!(recurrence::picked_days(&v["recurrence"]));
        self.draft_base["repeatPlace"] = json!(place);
    }

    /// Shows the weekdays and the place in the month only where the rule
    /// picked in the form needs them.
    fn show_rule_parts(&mut self, ui: &Desktop) {
        let choice = self.named_field(REPEAT).unwrap_or_default();
        let place = self
            .named_field(PLACE)
            .unwrap_or_else(|| val(&self.draft_base, "/repeatPlace"));
        let mut days = self
            .named_field(DAYS)
            .unwrap_or_else(|| val(&self.draft_base, "/repeatDays"));
        if days.is_empty() {
            if let Ok(day) = self.form_value(1).parse::<NaiveDate>() {
                days = recurrence::code(day.weekday()).into();
            }
        }
        // A part hidden for a moment comes back as it was.
        self.draft_base["repeatDays"] = json!(days);
        self.draft_base["repeatPlace"] = json!(place);
        let monthly = matches!(choice.as_str(), "Monthly" | "Yearly");
        let mut wanted = vec![];
        if monthly {
            wanted.push(place_field(&place));
        }
        if choice == "Weekly" || monthly && place != "date" {
            wanted.push(days_field(&days));
        }
        let old: Vec<_> = (0..self.fields.len())
            .filter(|i| matches!(self.fields[*i].key.as_str(), DAYS | PLACE))
            .collect();
        let same = old.len() == wanted.len()
            && old
                .iter()
                .zip(&wanted)
                .all(|(i, f)| self.fields[*i].key == f.key);
        if same {
            return;
        }
        let rows = ui.get_fields();
        // Rows changed one by one leave the keyboard where it is.
        let rows = rows
            .as_any()
            .downcast_ref::<slint::VecModel<Field>>()
            .filter(|rows| rows.row_count() == self.fields.len());
        for i in old.into_iter().rev() {
            self.fields.remove(i);
            if let Some(rows) = rows {
                rows.remove(i);
            }
        }
        let Some(at) = self.fields.iter().position(|f| f.key == UNTIL) else {
            return;
        };
        for (n, part) in wanted.into_iter().enumerate() {
            self.fields.insert(at + 1 + n, part.clone());
            if let Some(rows) = rows {
                rows.insert(at + 1 + n, part);
            }
        }
        if rows.is_none() {
            ui.set_fields(model(self.fields.clone()));
        }
    }

    /// A weekday was pressed: it joins the picked ones, or leaves them. The
    /// last one stays.
    pub(super) fn toggle_weekday(&mut self, i: usize, value: &str, ui: &Desktop) -> bool {
        if !self.fields.get(i).is_some_and(|f| f.key == DAYS) {
            return false;
        }
        let known = |code: &str| recurrence::DAYS.iter().any(|(short, _)| *short == code);
        let now = canonical_field_value(&self.fields[i]);
        let mut days: Vec<&str> = now.split(',').filter(|d| known(d)).collect();
        if known(value) {
            if days.contains(&value) {
                if days.len() > 1 {
                    days.retain(|d| *d != value);
                }
            } else {
                days.push(value);
            }
        } else {
            let whole: Vec<_> = value
                .split(',')
                .map(str::trim)
                .filter(|d| known(d))
                .collect();
            if !whole.is_empty() {
                days = whole;
            }
        }
        let days: Vec<_> = recurrence::DAYS
            .iter()
            .map(|(short, _)| *short)
            .filter(|short| days.contains(short))
            .collect();
        self.set_days(i, &days.join(","), ui);
        true
    }
    fn set_days(&mut self, i: usize, days: &str, ui: &Desktop) {
        let fresh = days_field(days);
        let old = &mut self.fields[i];
        // The names stay the same model, so the pressed one keeps the keyboard.
        old.value = fresh.value;
        old.value_key = fresh.value_key;
        old.suggestions = fresh.suggestions;
        self.draft_base["repeatDays"] = json!(days);
        ui.get_fields().set_row_data(i, self.fields[i].clone());
    }

    /// The start moved to another day: a weekly event on just the old weekday
    /// follows it.
    pub(super) fn follow_weekday(&mut self, from: NaiveDate, to: NaiveDate, ui: &Desktop) {
        let (from, to) = (
            recurrence::code(from.weekday()),
            recurrence::code(to.weekday()),
        );
        if from == to {
            return;
        }
        if let Some(i) = self.fields.iter().position(|f| f.key == DAYS) {
            if canonical_field_value(&self.fields[i]) == from {
                self.set_days(i, to, ui);
            }
        } else if self.draft_base["repeatDays"] == from {
            self.draft_base["repeatDays"] = json!("");
        }
    }

    pub(super) fn event_field_changed(&mut self, i: usize, ui: &Desktop) {
        let key = self.fields.get(i).map(|f| f.key.to_string());
        if matches!(key.as_deref(), Some(REPEAT | PLACE)) {
            self.show_rule_parts(ui);
        }
        if key.as_deref() == Some(availability::PICKS) {
            self.show_schedule_board(ui);
        }
    }

    /// The rule the form describes, and the start on the first day it names.
    pub(super) fn new_rule(&self, event: &mut Value, choice: &str, every: &str) -> Result<()> {
        let day = self.form_value(1).trim().parse::<NaiveDate>()?;
        let until = self.named_field(UNTIL).unwrap_or_default();
        let days = self.named_field(DAYS).unwrap_or_default();
        let place = self.named_field(PLACE).unwrap_or_default();
        let rule = recurrence::rule(choice, every, day, &until, &days, &place)?;
        let bad = || tr("Check the event's dates.");
        let first = recurrence::first_day(&rule, day).ok_or_else(bad)?;
        event["recurrence"] = if first == day {
            rule
        } else {
            for (key, zone) in [("start", "startZone"), ("end", "endZone")] {
                let later = recurrence::later(
                    event[key].as_str().unwrap_or_default(),
                    event[zone].as_str().unwrap_or_default(),
                    (first - day).num_days(),
                    event["allDay"] == true,
                );
                event[key] = json!(later.ok_or_else(bad)?);
            }
            event["keepTimes"] = json!(false);
            recurrence::rule(choice, every, first, &until, &days, &place)?
        };
        Ok(())
    }

    /// The ways into an online meeting: Teams where the calendar has it and
    /// the event is not online yet, or the link of any service.
    pub(super) fn online_fields(&mut self, v: &Value, fields: &mut Vec<Field>) {
        if hosted(v) {
            return;
        }
        let calendars = self.cal_range.as_ref().map(|r| r.calendars.as_slice());
        let teams = self.current().provider == "outlook"
            && !self.editing.is_empty()
            && v["isOrganizer"] != false
            && calendars
                .unwrap_or_default()
                .iter()
                .any(|c| c.teams && v["calendarId"] == c.id.as_str());
        if teams {
            fields.push(choose(ONLINE, &["No", "Microsoft Teams"]));
        }
        let link = meeting_link::find(v).map(|l| l.url).unwrap_or_default();
        self.draft_base["meetingLink"] = json!(link);
        fields.push(field(LINK, link));
    }
    pub(super) fn online_data(&self, event: &mut Value) -> Result<()> {
        if self.named_field(ONLINE).is_some_and(|v| v != "No") {
            event["teams"] = json!(true);
        }
        if let Some(link) = self.named_field(LINK) {
            if self.draft_base["meetingLink"] != link {
                // A link that can't be opened is said here, before the form closes.
                meeting_link::attach(&mut json!({}), &json!({}), &link)?;
                event["meetingLink"] = json!(link);
            }
        }
        Ok(())
    }

    /// Asks which part of the series a change or a deletion is for.
    pub(super) fn ask_series(&mut self, v: Value, delete: bool, ui: &Desktop) {
        let mine = v["isOrganizer"] != false;
        let mut scopes = vec![THIS];
        // What follows is a series of its own then, which only its organizer makes.
        if mine {
            scopes.push(FOLLOWING);
        }
        scopes.push(SERIES);
        let told = delete && v["isOrganizer"] == true && !crate::invitation::people(&v).is_empty();
        self.draft_base = v;
        let mut fields = vec![choose("Apply changes to", &scopes)];
        if told {
            fields.push(multiline_field(NOTE, String::new()));
        }
        let (form, button) = if delete {
            (DELETE_SERIES, "Delete")
        } else {
            (EDIT_SERIES, "Continue")
        };
        self.dialog(ui, form, fields, None, &["Cancel", button]);
    }
    fn visible_days(&self) -> Value {
        let (from, to) = self.cal_view.visible_range(self.anchor, self.agenda_days);
        json!({"start":from.to_string(),"end":to.to_string()})
    }
    pub(super) fn submit_series(&mut self, form: &str, ui: &Desktop) -> Result<Option<Value>> {
        let scope = self.form_value(0);
        let one = self.draft_base.clone();
        if form == DELETE_SERIES {
            let note = self.named_field(NOTE);
            if scope == THIS
                && self.current().provider == "outlook"
                && !calendar::is_expanded_occurrence(&one)
            {
                let mut job = json!({"op":"remove-item","kind":"calendar","id":one["id"]});
                if let Some(note) = note {
                    job["body"] = json!({"cancelNote":note});
                }
                return Ok(Some(job));
            }
            let mut body = json!({"scope":match scope.as_str() {
                    THIS => "this", FOLLOWING => "following", _ => "series" },
                "seriesMasterId":one["seriesMasterId"],"calendar":one["calendarId"],
                "occurrence":one,"visible":self.visible_days()});
            if let Some(note) = note {
                body["cancelNote"] = json!(note);
            }
            return Ok(Some(json!({"op":"series-remove","body":body})));
        }
        if scope == THIS {
            self.edit_calendar_event(one, ui)?;
            return Ok(None);
        }
        self.draft_base["following"] = json!(scope == FOLLOWING);
        Ok(Some(
            json!({"op":"calendar-master","id":one["seriesMasterId"],"calendar":one["calendarId"]}),
        ))
    }

    /// Opens the rest of a series as a series of its own, starting with the
    /// occurrence that was picked.
    pub(super) fn edit_following(&mut self, master: &Value, ui: &Desktop) -> Result<bool> {
        let mut one = self.draft_base.clone();
        crate::store::remove_field(&mut one, "following");
        let day = recurrence::occurrence_day(master, &one).ok_or(tr("Check the event's dates."))?;
        let rule = &master["recurrence"];
        if recurrence::ended_before(rule, day).is_none() {
            // Nothing comes before it: this is the whole series.
            return Ok(false);
        }
        let mut rest = master.clone();
        let done = if rule["range"]["type"] == "numbered" {
            recurrence::before(master, &one)
        } else {
            0
        };
        rest["recurrence"] = recurrence::continued_from(rule, day, done);
        for key in [
            "start",
            "end",
            "originalStartTimeZone",
            "originalEndTimeZone",
        ] {
            rest[key] = one[key].clone();
        }
        if let Some((start, end)) = recurrence::unmoved(master, &one) {
            (rest["start"], rest["end"]) = (start, end);
        }
        crate::store::remove_field(&mut rest, "id");
        let split = json!({"seriesMasterId":one["seriesMasterId"],"calendar":one["calendarId"],
            "visible":self.visible_days(),"occurrence":one});
        self.edit_calendar_event(rest, ui)?;
        self.draft_base["split"] = split;
        self.draft_base["splitTeams"] = json!(hosted(master));
        // It is saved as a new series: what it has is sent, not what changed.
        for key in ["attendees", "optional", "agenda", "meetingLink"] {
            self.draft_base[key] = json!("");
        }
        Ok(true)
    }
    /// The job of the form when it holds the rest of a series.
    pub(super) fn split_job(&self, mut event: Value) -> Value {
        for key in ["keepSchedule", "previousStart", "previousEnd", "etag"] {
            crate::store::remove_field(&mut event, key);
        }
        if self.draft_base["splitTeams"] == true && self.current().provider == "outlook" {
            event["teams"] = json!(true);
        }
        json!({"op":"series-split","body":{"body":event,"split":self.draft_base["split"]}})
    }
}
