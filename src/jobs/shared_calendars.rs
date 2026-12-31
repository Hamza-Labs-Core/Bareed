//! Adding, changing and removing calendars other people share.
use super::*;
use crate::calendar::shared;

/// The mounted calendars for the provider, with what was last known of each:
/// a calendar out of reach for a moment stays as editable as it was.
pub(super) fn mounted(s: &Store, account: &str) -> Result<Value> {
    let known = s.calendars(account)?;
    let mut list = s.mounted_calendars(account)?;
    for mount in &mut list {
        if let Some(last) = known.iter().find(|c| c["id"] == mount["id"]) {
            mount["canEdit"] = last["canEdit"].clone();
            mount["accessLost"] = last["accessLost"].clone();
            if val(mount, "/name").is_empty() {
                mount["lastName"] = last["name"].clone();
            }
        }
    }
    Ok(json!(list))
}

/// Keeps the calendars as the provider lists them now. One whose access was
/// lost stays out of view until its events were read again to the end: that
/// it is listed doesn't say they may be seen. Where the owner says that private
/// events may not be, those saved here stop telling at once, on every date
/// and whether or not the events can be read now.
pub(super) fn listed(s: &Store, account: &str, list: &Value) -> Result<()> {
    let lost = s.lost_calendars(account)?;
    let mut list = list.clone();
    for c in list.as_array_mut().into_iter().flatten() {
        if lost.contains(&val(c, "/id")) {
            c["accessLost"] = json!(true);
        }
    }
    s.set_calendars(account, &list)?;
    for c in list.as_array().into_iter().flatten() {
        let id = val(c, "/id");
        if !shared::is_shared(&id) || c["canViewPrivateItems"] != false {
            continue;
        }
        let concealed = s.conceal_private_events(account, &id)?;
        if concealed > 0 {
            tracing::info!(
                event = "calendar.shared.private_concealed",
                provider = "graph",
                events = concealed
            );
        }
    }
    Ok(())
}

/// Notes that every event of a calendar could be read: it may be seen.
pub(super) fn note_read(s: &Store, account: &str, id: &str) -> Result<()> {
    if !s.lost_calendars(account)?.contains(id) {
        return Ok(());
    }
    let mut list = s.calendars(account)?;
    for c in list.iter_mut().filter(|c| c["id"] == id) {
        crate::store::remove_field(c, "accessLost");
    }
    s.set_calendars(account, &json!(list))
}

/// Notes that a calendar may no longer be seen, and takes away what is here
/// of it, also what was read a moment before the access ended. The calendar
/// itself stays until the user removes it.
pub(super) fn note_access_lost(s: &Store, account: &str, id: &str) -> Result<()> {
    let mut list = s.calendars(account)?;
    for c in list.iter_mut().filter(|c| c["id"] == id) {
        c["canEdit"] = json!(false);
        c["accessLost"] = json!(true);
    }
    // Out of view first: this holds even if taking the events away fails.
    s.set_calendars(account, &json!(list))?;
    let removed = s.forget_calendar_events(account, id)?;
    tracing::warn!(
        event = "calendar.shared.access_lost",
        provider = "graph",
        events = removed
    );
    Ok(())
}

/// Hides what a private event in someone else's calendar is about, unless
/// they let this account see it.
pub(super) fn discreet(s: &Store, account: &str, event: &mut Value) -> Result<()> {
    let id = val(event, "/calendarId");
    if shared::is_shared(&id)
        && !s
            .calendars(account)?
            .iter()
            .any(|c| val(c, "/id") == id && shared::shows_private(c))
    {
        shared::conceal(event);
    }
    Ok(())
}

/// Checks that the owner lets this account see the calendar, then keeps it in
/// the calendar list.
pub(super) fn open(s: &Store, account: &str, config: &Value, b: &Value) -> Result<Value> {
    let started = std::time::Instant::now();
    let found = call(
        s,
        config,
        json!({"op":"exchange","body":{"action":"calendar","owner":b["owner"]}}),
    )?;
    let id = shared::id(
        &required(&found, "/owner")?,
        &required(&found, "/calendar/id")?,
    );
    if s.mount_calendar(account, &id)? {
        // Other people's meetings don't remind until the user asks for it.
        s.remind_of_calendar(account, &id, false)?;
    }
    s.show_calendar(account, &id, true)?;
    let name = val(b, "/name");
    if !name.trim().is_empty() {
        s.change_mounted_calendar(account, &id, &json!({"name":name.trim()}))?;
    }
    let refreshed = refresh_organizer_range(s, account, "calendar", b.get("visible"));
    tracing::info!(
        event = "calendar.shared.mounted",
        provider = "graph",
        editable = found["edit"] == true,
        refreshed = refreshed.is_ok(),
        elapsed_ms = started.elapsed().as_millis() as u64
    );
    Ok(json!({"action":"mountCalendar","edit":found["edit"]==true,"refreshed":refreshed.is_ok()}))
}

/// Renames, recolours or removes one here; its owner's calendar never changes.
pub(super) fn change(
    s: &Store,
    account: &str,
    id: &str,
    action: &str,
    props: &Value,
) -> Result<Value> {
    match action {
        "remove" => s.unmount_calendar(account, id)?,
        "update" => s.change_mounted_calendar(account, id, props)?,
        _ => return Err(crate::i18n::tr("This calendar cannot be changed.").into()),
    }
    tracing::info!(
        event = "calendar.shared.changed",
        provider = "graph",
        removed = action == "remove"
    );
    if refresh_organizer(s, account, "calendar").is_err() {
        return Ok(
            json!({"note":crate::i18n::tr("Calendar changed. Refresh to reload your calendars.")}),
        );
    }
    Ok(json!({"note":crate::i18n::tr("Calendars refreshed.")}))
}
