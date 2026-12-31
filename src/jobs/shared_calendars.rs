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
            if val(mount, "/name").is_empty() {
                mount["lastName"] = last["name"].clone();
            }
        }
    }
    Ok(json!(list))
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
