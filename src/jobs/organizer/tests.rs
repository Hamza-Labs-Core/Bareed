use super::*;
use std::collections::BTreeSet;

fn event(id: &str, subject: &str, day: u32) -> Value {
    json!({
        "id": id,
        "iCalUId": format!("{id}@example.test"),
        "subject": subject,
        "isAllDay": false,
        "start": {"dateTime": format!("2026-12-{day:02}T09:00:00"), "timeZone": "UTC"},
        "end": {"dateTime": format!("2026-12-{day:02}T10:00:00"), "timeZone": "UTC"},
        "location": {"displayName": "قاعة السرّ"}
    })
}
fn export(s: &Store, path: &std::path::Path) -> Result<Value> {
    action(s, LOCAL, &json!({"action":"export-ics","path":path}), 0)
}
fn uids(file: &str) -> Vec<&str> {
    file.lines()
        .filter_map(|l| l.strip_prefix("UID:"))
        .collect()
}

#[test]
fn a_calendar_past_five_thousand_events_exports_whole() {
    const EVENTS: usize = 5_205;
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    {
        let _batch = s.calendar_batch();
        for i in 0..EVENTS {
            let item = event(&format!("e{i:05}"), "موعد", 1 + (i % 28) as u32);
            s.save_item(LOCAL, "calendar", item).unwrap();
        }
    }
    let path = tmp.path().join("calendar.ics");
    let done = export(&s, &path).unwrap();
    assert_eq!(done["note"], tr("Calendar exported."));
    let file = std::fs::read_to_string(&path).unwrap();
    assert!(file.starts_with("BEGIN:VCALENDAR\r\n") && file.ends_with("END:VCALENDAR\r\n"));
    assert_eq!(file.matches("BEGIN:VEVENT\r\n").count(), EVENTS);
    assert_eq!(file.matches("END:VEVENT\r\n").count(), EVENTS);
    let ids: BTreeSet<&str> = uids(&file).into_iter().collect();
    assert_eq!(ids.len(), EVENTS);
    assert!(ids.contains("e00000@example.test") && ids.contains("e05204@example.test"));
}

#[test]
fn events_left_out_of_the_file_are_counted_for_the_user_and_the_log() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    for i in 0..3 {
        let item = event(&format!("ok{i}"), "Private review", 10 + i);
        s.save_item(LOCAL, "calendar", item).unwrap();
    }
    let mut undated = event("undated", "Private undated", 20);
    undated["start"] = Value::Null;
    s.save_item(LOCAL, "calendar", undated).unwrap();
    s.put_raw(&["record", LOCAL, "calendar", "damaged"], b"damaged")
        .unwrap();

    let path = tmp.path().join("private-calendar.ics");
    let sub = crate::diagnostics::RedactedFileSubscriber::for_profile(tmp.path()).unwrap();
    let done = tracing::subscriber::with_default(sub, || export(&s, &path)).unwrap();
    let note = val(&done, "/note");
    assert_ne!(note, tr("Calendar exported."));
    assert!(note.contains('3') && note.contains('2'), "{note}");
    let file = std::fs::read_to_string(&path).unwrap();
    assert_eq!(uids(&file).len(), 3);

    let log = std::fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap();
    for expected in [
        "event=calendar.ics_export",
        "exported=\"3\"",
        "unreadable=\"1\"",
        "unrendered=\"1\"",
        "duration_ms=",
    ] {
        assert!(log.contains(expected), "no {expected}: {log}");
    }
    for leaked in ["Private", "السرّ", "example.test", "private-calendar"] {
        assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
    }
}

#[test]
fn an_export_with_nothing_readable_fails_and_keeps_the_old_file() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let path = tmp.path().join("calendar.ics");
    std::fs::write(&path, "last good copy").unwrap();
    let empty = export(&s, &path).unwrap_err().to_string();
    assert_eq!(empty, tr("No events to export."));
    s.put_raw(&["record", LOCAL, "calendar", "damaged"], b"damaged")
        .unwrap();
    let failed = export(&s, &path).unwrap_err().to_string();
    assert_eq!(failed, tr("Could not export the calendar file."));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "last good copy");
}

#[test]
fn repeats_cancellations_and_shared_identifiers_are_not_hidden() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut series = event("series", "Weekly", 7);
    series["recurrence"] = json!({
        "pattern": {"type":"weekly","interval":1,"daysOfWeek":["monday"]},
        "range": {"type":"noEnd","startDate":"2026-12-07"}
    });
    s.save_item(LOCAL, "calendar", series).unwrap();
    let mut gone = event("gone", "Weekly", 14);
    gone["iCalUId"] = json!("series@example.test");
    gone["isCancelled"] = json!(true);
    s.save_item(LOCAL, "calendar", gone).unwrap();
    // Events made on this computer can have no calendar identifier.
    let mut own = event("own", "Own", 15);
    own.as_object_mut().unwrap().remove("iCalUId");
    s.save_item(LOCAL, "calendar", own).unwrap();

    let path = tmp.path().join("calendar.ics");
    let note = val(&export(&s, &path).unwrap(), "/note");
    assert!(
        note.contains(&tr1("Repeating events saved as single events: {}", &1)),
        "{note}"
    );
    let file = std::fs::read_to_string(&path).unwrap();
    assert_eq!(file.matches("STATUS:CANCELLED").count(), 1);
    let ids = uids(&file);
    assert!(ids.iter().all(|id| !id.trim().is_empty()));
    assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), 3);
}
