//! An invitation in the reading pane, and the form that proposes another time.
use super::super::website_shots::save;
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    use base64::Engine;
    let (title, room, who, text) = if theme.starts_with("ar") {
        ("مراجعة صور المعرض", "المرسم، الطابق الثاني", "ريم الورقي", "نراجع الصور معاً قبل الطباعة.")
    } else {
        ("Exhibition print review", "Studio, second floor", "Mira Alderfen", "Let us go through the prints before they are framed.")
    };
    let day = (chrono::Utc::now().date_naive() + chrono::Duration::days(3)).format("%Y%m%d");
    let file = |more: &str| format!(
        "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:prints@example.com\r\nSEQUENCE:0\r\nDTSTART:{day}T100000Z\r\nDTEND:{day}T110000Z\r\n\
         {more}SUMMARY:{title}\r\nLOCATION:{room}\r\nORGANIZER;CN={who}:mailto:photos@example.com\r\nATTENDEE;RSVP=TRUE:mailto:hi@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    // One that repeats, with people and a sender who isn't the organizer.
    let guests = if theme.starts_with("ar") { ["نور السعدي", "سامي حداد"] } else { ["Noor Vance", "Theo Marsh"] };
    let more = format!("RRULE:FREQ=WEEKLY;INTERVAL=2;COUNT=6\r\nATTENDEE;CN={}:mailto:noor@example.com\r\nATTENDEE;CN={}:mailto:theo@example.com\r\n", guests[0], guests[1]);
    let next = (chrono::Utc::now().date_naive() + chrono::Duration::days(4)).format("%Y%m%d");
    for (id, from, more) in [("series", "office@example.com", more.as_str()), ("dates", "photos@example.com", ""), ("invite", "photos@example.com", "")] {
        let mut file = file(more);
        if id == "dates" {
            file = file.replace(&format!("DTEND:{day}"), &format!("DTEND:{next}"));
        }
        let mut mail = message(title, who, "2026-05-12T19:30:00Z", &format!("<{id}@example.com>"), "");
        mail["from"]["emailAddress"]["address"] = json!(from);
        mail["body"]["content"] = json!(text);
        mail["hasAttachments"] = json!(true);
        mail["attachments"] = json!([{"name":"invite.ics","contentType":"text/calendar",
            "contentBytes":base64::engine::general_purpose::STANDARD.encode(file)}]);
        v.store.ingest("a", id, mail, &[]).unwrap();
        v.w.refresh(&v.ui).unwrap();
        v.run(Lane::List);
        let at = v.w.entries.iter().position(|e| e.id == id).unwrap();
        v.w.pick(at, &v.ui).unwrap();
        v.run(Lane::Detail);
        assert!(v.ui.get_meeting().shown);
        save(v.ui.window(), out, &format!("{}-{theme}", match id { "series" => "invitation-series", "dates" => "invitation-dates", _ => "invitation" }));
    }
    v.command("Propose new time").unwrap();
    assert_eq!(v.ui.get_form(), "Propose new time");
    save(v.ui.window(), out, &format!("propose-time-{theme}"));
}
