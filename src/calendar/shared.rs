//! Calendars of other people shown beside the user's own. The ID one has here
//! names whose it is, so everything done to its events goes to that mailbox
//! and never to the user's own calendar.
use crate::store::val;
use serde_json::{json, Value};

const MARK: &str = "shared:";

/// The ID here of the calendar `calendar` in the mailbox of `owner`.
pub fn id(owner: &str, calendar: &str) -> String {
    format!("{MARK}{}/{calendar}", owner.to_lowercase())
}
/// The mailbox and the calendar an ID names, if it is someone else's.
pub fn parts(id: &str) -> Option<(&str, &str)> {
    id.strip_prefix(MARK)?
        .split_once('/')
        .filter(|(owner, calendar)| !owner.is_empty() && !calendar.is_empty())
}
/// Whether an event, or a calendar's record, is in someone else's calendar.
pub fn is_shared(id: &str) -> bool {
    id.starts_with(MARK)
}
/// What is kept of an event its owner marked private: when it is, and nothing
/// of what it is about, where, or with whom.
const OF_PRIVATE: [&str; 21] = [
    "id",
    "changeKey",
    "@odata.etag",
    "start",
    "end",
    "isAllDay",
    "originalStart",
    "originalStartTimeZone",
    "originalEndTimeZone",
    "recurrence",
    "seriesMasterId",
    "type",
    "isCancelled",
    "showAs",
    "sensitivity",
    "isReminderOn",
    "reminderMinutesBeforeStart",
    "calendarId",
    "calendarName",
    "calendarColor",
    "bareedExpanded",
];
/// Whether the owner of a calendar lets this account see private events in
/// it. Not being told means no.
pub fn shows_private(calendar: &Value) -> bool {
    !is_shared(&val(calendar, "/id")) || calendar["canViewPrivateItems"] == true
}
/// Whether an event still tells what its owner keeps private.
pub fn tells_private(event: &Value) -> bool {
    event["sensitivity"] == "private" && event["concealed"] != true
}
/// Leaves of a private event only when it is. It can't be changed from here:
/// what is hidden would be written over.
pub fn conceal(event: &mut Value) {
    if !tells_private(event) {
        return;
    }
    if let Some(fields) = event.as_object_mut() {
        fields.retain(|field, _| OF_PRIVATE.contains(&field.as_str()));
    }
    event["subject"] = json!(crate::i18n::tr("Private appointment"));
    event["concealed"] = json!(true);
    event["davReadOnly"] = json!(true);
    event["responseRequested"] = json!(false);
}
