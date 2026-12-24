//! The calendar list with its reminder switches, and the fields of an account
//! set up by hand.
use super::super::website_shots::{calendar_week, save};
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    calendar_week(v, theme.starts_with("ar"));
    // One calendar is hidden and still reminds; the other is shown and does not.
    let ids: Vec<String> = v.ui.get_cal_sources().iter().map(|c| c.id.to_string()).collect();
    v.w.toggle_calendar(&ids[0], &v.ui).unwrap();
    v.w.toggle_calendar_reminders(&ids[1], &v.ui).unwrap();
    save(v.ui.window(), out, &format!("calendar-reminders-{theme}"));
    v.command("Add account").unwrap();
    v.w.submit("Advanced setup", &v.ui).unwrap();
    v.w.fields[0].value = "IMAP / SMTP".into();
    v.w.submit("Continue", &v.ui).unwrap();
    assert_eq!(v.ui.get_form(), "IMAP / SMTP");
    save(v.ui.window(), out, &format!("account-fields-{theme}"));
}
