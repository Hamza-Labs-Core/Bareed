//! Calendars of other people shown beside the user's own. The ID one has here
//! names whose it is, so everything done to its events goes to that mailbox
//! and never to the user's own calendar.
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
