//! Single occurrences, meetings and tasks on a CalDAV server.
use super::*;
use crate::provider::fixtures;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

type Files = Arc<Mutex<BTreeMap<String, (u32, String)>>>;

const SERIES: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Other//EN\r\nBEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20261207T090000Z\r\nDTEND:20261207T100000Z\r\nRRULE:FREQ=DAILY;COUNT=5\r\nSUMMARY:Sync\r\nORGANIZER:mailto:me@example.test\r\nATTENDEE;PARTSTAT=ACCEPTED;X-SEEN=1:mailto:ann@example.test\r\nX-KEEP:yes\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
const TODO: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Other//EN\r\nBEGIN:VTODO\r\nUID:t1\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:Pack\r\nDESCRIPTION:Bags\r\nDUE;VALUE=DATE:20261220\r\nX-KEEP:yes\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";

fn step(uid: &str, title: &str) -> String {
    TODO.replace("UID:t1", &format!("UID:{uid}\r\nRELATED-TO:t1"))
        .replace("SUMMARY:Pack", &format!("SUMMARY:{title}"))
}

/// A server with a calendar and a task list whose versions count up.
fn server() -> (tempfile::TempDir, Store, Files, String) {
    let files: Files = Arc::default();
    let own = files.clone();
    let (url, _) = fixtures::http_with_headers(move |r| {
        let mut files = own.lock().unwrap();
        let headers = r.headers.to_ascii_lowercase();
        let tag = |n: u32| format!("\"v{n}\"");
        let now = files.get(&r.path).cloned();
        let matches = now
            .as_ref()
            .is_some_and(|(n, _)| headers.contains(&format!("if-match: {}", tag(*n))));
        let fresh = now.is_none() && headers.contains("if-none-match: *");
        match r.method.as_str() {
            "PROPFIND" => {
                let rows = [("cal", "VEVENT"), ("todo", "VTODO")].map(|(id, holds)| format!(r#"<response><href>/home/{id}/</href><propstat><prop><resourcetype><c:calendar/></resourcetype><displayname>{id}</displayname><c:supported-calendar-component-set><c:comp name="{holds}"/></c:supported-calendar-component-set><current-user-privilege-set><privilege><write/></privilege></current-user-privilege-set></prop><status>HTTP/1.1 200 OK</status></propstat></response>"#)).concat();
                (
                    207,
                    vec![],
                    format!(
                        r#"<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">{rows}</multistatus>"#
                    ),
                )
            }
            "REPORT" => {
                let rows: String = files
                    .iter()
                    .filter(|(path, _)| path.starts_with(r.path.as_str()))
                    .map(|(path, (n, data))| format!("<response><href>{path}</href><propstat><prop><getetag>{}</getetag><c:calendar-data><![CDATA[{data}]]></c:calendar-data></prop><status>HTTP/1.1 200 OK</status></propstat></response>", tag(*n)))
                    .collect();
                (
                    207,
                    vec![],
                    format!(
                        r#"<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">{rows}</multistatus>"#
                    ),
                )
            }
            "GET" => match now {
                Some((n, data)) => (200, vec![("ETag".into(), tag(n))], data),
                None => (404, vec![], String::new()),
            },
            "PUT" if matches || fresh => {
                let n = now.map_or(1, |(n, _)| n + 1);
                files.insert(r.path.clone(), (n, r.body.clone()));
                (204, vec![], String::new())
            }
            "DELETE" if matches => {
                files.remove(&r.path);
                (204, vec![], String::new())
            }
            _ => (412, vec![], String::new()),
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","provider":"imap","email":"me@example.test","folders":[]}),
    )
    .unwrap();
    s.save_dav_settings(
        "a",
        &json!({"url":format!("{url}/home/"),"user":"u","password":"p"}),
    )
    .unwrap();
    (tmp, s, files, url)
}
fn put(files: &Files, path: &str, data: &str) {
    files.lock().unwrap().insert(path.into(), (1, data.into()));
}
fn text(files: &Files, path: &str) -> String {
    files.lock().unwrap()[path].1.clone()
}
/// A request about the occurrence of 9 December, as the queue sends it.
fn about(url: &str, etag: &str, scope: &str) -> Value {
    let master = format!("dav:{url}/home/cal/s.ics");
    json!({"provider":"caldav","kind":"calendar","id":format!("{master}@2026-12-09"),
        "calendar":format!("dav:{url}/home/cal/"),"etag":etag,
        "occurrence":{"master":master,"day":"2026-12-09","at":"2026-12-09T09:00:00Z","scope":scope}})
}

#[test]
fn an_occurrence_is_cancelled_and_changed_inside_the_file_of_its_series() {
    let (_tmp, s, files, url) = server();
    put(&files, "/home/cal/s.ics", SERIES);
    crate::jobs::execute(&s, "a", json!({"op":"refresh-organizer","kind":"calendar"})).unwrap();

    let mut change = about(&url, "\"v1\"", "this");
    change["body"] = json!({"subject":"Moved sync"});
    let saved = dispatch(&s, "a", &change).unwrap();
    assert_eq!(saved["subject"], "Moved sync", "{saved}");
    let now = text(&files, "/home/cal/s.ics");
    assert!(now.contains("RECURRENCE-ID:20261209T090000Z"), "{now}");
    assert!(now.contains("SUMMARY:Moved sync") && now.contains("SUMMARY:Sync\r\n"));
    assert_eq!(now.matches("X-KEEP:yes").count(), 2);
    assert_eq!(now.matches("X-SEEN=1").count(), 2);

    // Another version of the file is never written over.
    assert_eq!(dispatch(&s, "a", &change).unwrap()["conflict"], 412);

    let mut gone = about(&url, "\"v2\"", "this");
    gone["remove"] = json!(true);
    dispatch(&s, "a", &gone).unwrap();
    let now = text(&files, "/home/cal/s.ics");
    assert!(now.contains("EXDATE:20261209T090000Z"), "{now}");
    assert!(!now.contains("RECURRENCE-ID") && now.contains("X-KEEP:yes"));

    let mut rest = about(&url, "\"v3\"", "following");
    rest["remove"] = json!(true);
    dispatch(&s, "a", &rest).unwrap();
    let now = text(&files, "/home/cal/s.ics");
    assert!(now.contains("UNTIL=20261209T085959Z"), "{now}");
}

#[test]
fn changing_who_is_invited_keeps_answers_and_unknown_lines() {
    let (_tmp, s, files, url) = server();
    put(&files, "/home/cal/s.ics", SERIES);
    crate::jobs::execute(&s, "a", json!({"op":"refresh-organizer","kind":"calendar"})).unwrap();
    let who = |a: &str| json!({"emailAddress":{"address":a,"name":""},"type":"required"});
    let request = json!({"provider":"caldav","kind":"calendar","id":format!("dav:{url}/home/cal/s.ics"),
        "calendar":format!("dav:{url}/home/cal/"),"etag":"\"v1\"",
        "body":{"attendees":[who("ann@example.test"),who("bob@example.test")]}});
    let saved = dispatch(&s, "a", &request).unwrap();
    assert!(saved["error"].is_null(), "{saved}");
    // Long lines are folded.
    let now = text(&files, "/home/cal/s.ics").replace("\r\n ", "");
    assert!(
        now.contains("ATTENDEE;PARTSTAT=ACCEPTED;X-SEEN=1:mailto:ann@example.test"),
        "{now}"
    );
    assert!(now.contains("mailto:bob@example.test"));
    assert!(now.contains("X-KEEP:yes") && now.contains("ORGANIZER:mailto:me@example.test"));
}

#[test]
fn tasks_of_a_server_come_with_their_steps_and_go_back() {
    let (_tmp, s, files, url) = server();
    put(&files, "/home/todo/t.ics", TODO);
    put(&files, "/home/todo/one.ics", &step("t2", "Shoes"));
    let settings = s.dav_settings("a").unwrap().unwrap();
    vtodo::refresh(&s, "a", &settings).unwrap();
    let id = format!("dav:{url}/home/todo/t.ics");
    let task = s.record_if_present("a", "tasks", &id).unwrap().unwrap();
    let step = format!("dav:{url}/home/todo/one.ics");
    assert!(
        s.record_if_present("a", "tasks", &step).unwrap().is_none(),
        "a step is not a task"
    );
    assert_eq!(task["title"], "Pack");
    assert_eq!(task["body"]["content"], "Bags");
    assert_eq!(task["dueDateTime"]["dateTime"], "2026-12-20T00:00:00");
    assert_eq!(task["steps"][0]["title"], "Shoes");
    assert_eq!(s.task_lists("a").unwrap().len(), 1);

    let mut steps = task["steps"].clone();
    steps[0]["done"] = json!(true);
    steps
        .as_array_mut()
        .unwrap()
        .push(json!({"title":"Socks","done":false}));
    let saved = vtodo::dispatch(
        &s,
        "a",
        &json!({"id":id,"listId":task["listId"],"listName":"todo","etag":"\"v1\"","conditional":true,
            "base":{"steps":task["steps"]},
            "body":{"status":"completed","title":"Pack, then go","steps":steps}}),
    )
    .unwrap();
    assert!(
        saved["error"].is_null() && saved["conflict"].is_null(),
        "{saved}"
    );
    let now = text(&files, "/home/todo/t.ics");
    assert!(
        now.contains("STATUS:COMPLETED") && now.contains("PERCENT-COMPLETE:100"),
        "{now}"
    );
    assert!(now.contains("SUMMARY:Pack\\, then go") && now.contains("X-KEEP:yes"));
    assert!(text(&files, "/home/todo/one.ics").contains("STATUS:COMPLETED"));
    assert_eq!(files.lock().unwrap().len(), 3, "the new step has its file");
    assert_eq!(saved["steps"].as_array().unwrap().len(), 2);

    // The version it began with is gone by now.
    let late = json!({"id":id,"listId":task["listId"],"etag":"\"v1\"","conditional":true,"body":{"title":"Late"}});
    assert_eq!(vtodo::dispatch(&s, "a", &late).unwrap()["conflict"], 412);
}

#[test]
fn a_new_task_is_made_once_and_deleted_with_its_steps() {
    let (_tmp, s, files, url) = server();
    let operation = uuid::Uuid::new_v4().to_string();
    let new = json!({"operation":operation,"body":{"title":"Call","steps":[{"title":"Find the number","done":false}]}});
    let saved = vtodo::dispatch(&s, "a", &new).unwrap();
    assert_eq!(
        saved["id"],
        format!("dav:{url}/home/todo/{operation}.ics"),
        "{saved}"
    );
    assert_eq!(files.lock().unwrap().len(), 2);
    let gone = json!({"id":saved["id"],"listId":saved["listId"],"remove":true});
    assert_eq!(vtodo::dispatch(&s, "a", &gone).unwrap()["ok"], true);
    assert!(files.lock().unwrap().is_empty());
}
