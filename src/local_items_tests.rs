//! What was made on this computer before a mailbox was connected stays in
//! view beside the mailbox's own, and hiding a calendar only hides it.
use crate::calendar::{self, CalendarView, LOCAL};
use crate::reader::{read, Data, Query};
use crate::store::Store;
use chrono::TimeZone;
use serde_json::{json, Value};

fn make(s: &Store, account: &str, kind: &str, body: Value) {
    crate::jobs::execute(s, account, json!({"op":"item","kind":kind,"body":body})).unwrap();
}
fn today() -> chrono::NaiveDate {
    chrono::Local::now().date_naive()
}
fn event(title: &str) -> Value {
    let at = |h| chrono::Local.from_local_datetime(&today().and_hms_opt(h, 0, 0).unwrap()).earliest().unwrap().to_rfc3339();
    json!({"title":title,"start":at(9),"end":at(10),"reminder":15})
}
/// A store with one item of each kind from before the mailbox was connected.
fn connected_later() -> (tempfile::TempDir, Store, String) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    make(&s, LOCAL, "calendar", event("Dentist"));
    make(&s, LOCAL, "people", json!({"name":"Ann Lee","email":"ann@example.test","company":""}));
    make(&s, LOCAL, "tasks", json!({"title":"Buy paper","due":"","done":false}));
    let account = s.connect_account(json!({"provider":"imap","email":"me@example.test","folders":[]})).unwrap();
    (dir, s, account)
}
/// The ids and titles listed in Contacts or Tasks with `account` shown.
fn listed(s: &Store, account: &str, kind: &str) -> Vec<(String, String)> {
    let q = Query::List {
        account: account.into(), kind: kind.into(), tab: None, inbox_folder: None, reach: crate::search::Reach::Folder, after: None, page: 0, window: Default::default(),
        label: false, conversations: false, folder: String::new(), query: String::new(), expanded: String::new(),
        sort: crate::list_sort::MailSort::default(), picked: vec![],
    };
    let Ok(Data::List(rows, ..)) = read(s, q, 0, &mut None, || false) else { panic!() };
    rows.into_iter().map(|r| (r.id, r.title)).collect()
}
fn range(s: &Store, account: &str) -> calendar::CalendarRange {
    let day = today();
    let q = Query::CalendarRange {
        account: account.into(), view: CalendarView::Day, anchor: day, start: day, end: day + chrono::Duration::days(1),
        mini_anchor: day, query: String::new(),
    };
    let Ok(Data::CalendarRange(_, _, _, range, ..)) = read(s, q, 0, &mut None, || false) else { panic!() };
    range
}
fn events(s: &Store, account: &str) -> Vec<(String, String)> {
    let mut all: Vec<_> = range(s, account).days.iter().flat_map(|d| &d.events).map(|e| (e.subject.clone(), e.id.clone())).collect();
    all.sort();
    all
}

#[test]
fn items_made_before_a_mailbox_is_connected_stay_listed() {
    let (_dir, s, account) = connected_later();
    let titles = |kind| listed(&s, &account, kind).into_iter().map(|r| r.1).collect::<Vec<_>>();
    assert_eq!(titles("people"), ["Ann Lee"]);
    assert_eq!(titles("tasks"), ["Buy paper"]);
    assert_eq!(events(&s, &account).into_iter().map(|e| e.0).collect::<Vec<_>>(), ["Dentist"]);
}

#[test]
fn hiding_a_calendar_keeps_its_reminders() {
    use crate::reminders::Backend;
    let (_dir, s, account) = connected_later();
    let mut e = json!({"id":"party","subject":"Party","calendarId":"fam","isReminderOn":true,"reminderMinutesBeforeStart":15});
    let at = |h: i64| (chrono::Utc::now() + chrono::Duration::hours(h)).format("%Y-%m-%dT%H:%M:00").to_string();
    e["start"] = json!({"dateTime":at(1),"timeZone":"UTC"});
    e["end"] = json!({"dateTime":at(2),"timeZone":"UTC"});
    s.save_item(&account, "calendar", e).unwrap();
    s.show_calendar(&account, "fam", false).unwrap();
    let due: Vec<String> = Backend::reminders(&s, &account).unwrap().into_iter().map(|d| d.subject).collect();
    assert_eq!(due, ["Party"]);
}

#[test]
fn the_account_form_is_all_arabic() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    for label in [
        "Email", "Username", "Password", "Incoming (IMAP) server", "IMAP port", "IMAP security", "Outgoing (SMTP) server",
        "SMTP port", "SMTP security", "CardDAV address book URL (optional)", "Your name", "Email or username",
        "Bridge password (shown in the Proton Mail Bridge app)", "Bridge certificate (.pem file exported from Bridge)",
    ] {
        assert_ne!(crate::i18n::tr(label), label, "not translated");
    }
}

/// The titles stored under `account`, and whether tasks are done.
fn stored(s: &Store, account: &str, kind: &str) -> Vec<Value> {
    let Ok(rows) = s.items(account, kind, "", 0, &|| false) else { panic!() };
    rows.into_iter().map(|r| s.record(account, kind, &r.id).unwrap()).collect()
}

#[test]
fn changes_to_an_item_made_here_stay_here() {
    let (_dir, s, account) = connected_later();
    make(&s, &account, "tasks", json!({"title":"Call the bank","due":"","done":false}));
    let tasks = listed(&s, &account, "tasks");
    assert_eq!(tasks.iter().map(|t| t.1.as_str()).collect::<Vec<_>>(), ["Call the bank", "Buy paper"]);
    let id = tasks[1].0.clone();
    // The opened item keeps the id it has in the list.
    let q = |id: &str| s.listed_record(&account, "tasks", id).unwrap();
    assert_eq!((q(&id)["id"].as_str().unwrap(), q(&id)["title"].as_str().unwrap()), (id.as_str(), "Buy paper"));
    make(&s, &account, "tasks", json!({"id":id,"title":"Buy paper","keepDue":true,"done":true}));
    let here = stored(&s, LOCAL, "tasks");
    assert_eq!((here.len(), here[0]["status"].as_str()), (1, Some("completed")));
    assert!(!here[0]["id"].as_str().unwrap().starts_with('@'));
    let theirs = stored(&s, &account, "tasks");
    assert_eq!((theirs.len(), theirs[0]["status"].as_str()), (1, Some("notStarted")));

    let person = listed(&s, &account, "people").remove(0).0;
    crate::jobs::execute(&s, &account, json!({"op":"remove-item","kind":"people","id":person})).unwrap();
    assert!(stored(&s, LOCAL, "people").is_empty());
    assert_eq!(stored(&s, LOCAL, "tasks").len(), 1);

    let day = events(&s, &account).remove(0).1;
    crate::jobs::execute(&s, &account, json!({"op":"event-categories","body":{"id":day,"type":"categorize","value":"Health"}})).unwrap();
    assert_eq!(stored(&s, LOCAL, "calendar")[0]["categories"], json!(["Health"]));
    assert!(stored(&s, &account, "calendar").is_empty());
}

#[test]
fn a_new_event_can_be_kept_on_this_computer() {
    let (_dir, s, account) = connected_later();
    let mut e = event("Gym");
    e["calendar"] = json!(crate::store::local::CALENDAR);
    make(&s, &account, "calendar", e);
    assert_eq!(stored(&s, LOCAL, "calendar").len(), 2);
    assert!(stored(&s, &account, "calendar").is_empty());
}

#[test]
fn pages_run_on_from_the_mailbox_to_this_computer() {
    let (_dir, s, account) = connected_later();
    for i in 0..130 {
        s.save_item(&account, "tasks", json!({"id":format!("t{i:03}"),"title":format!("Task {i}")})).unwrap();
    }
    let mut seen = vec![];
    for page in 0.. {
        let rows = s.listed_items(&account, "tasks", "", page, &|| false).unwrap();
        let more = rows.len() > crate::store::PAGE;
        seen.extend(rows.into_iter().take(crate::store::PAGE).map(|r| r.title));
        if !more {
            break;
        }
    }
    assert_eq!((seen.len(), seen.last().map(String::as_str)), (131, Some("Buy paper")));
    let found = s.listed_items(&account, "tasks", "paper", 0, &|| false).unwrap();
    assert_eq!(found.len(), 1);
}

#[test]
fn this_computers_calendar_hides_and_reminds_on_its_own() {
    use crate::reminders::Backend;
    let (_dir, s, account) = connected_later();
    let run = |account: &str, op: &str, body: Value| {
        crate::jobs::execute(&s, account, json!({"op":op,"body":body})).unwrap();
    };
    let here = crate::store::local::CALENDAR;
    let listed = |account: &str| range(&s, account).calendars.into_iter().map(|c| (c.id, c.shown, c.reminds)).collect::<Vec<_>>();
    let due = || Backend::reminders(&s, LOCAL).unwrap().len();
    assert_eq!(listed(&account), [(here.to_owned(), true, true)]);
    assert_eq!(due(), 1);
    run(&account, "calendar-visibility", json!({"id":here,"shown":false}));
    assert!(events(&s, &account).is_empty());
    assert_eq!((listed(&account), due()), (vec![(here.to_owned(), false, true)], 1));
    run(&account, "calendar-reminders", json!({"id":here,"on":false}));
    assert_eq!((listed(&account), due()), (vec![(here.to_owned(), false, false)], 0));
    // Without the mailbox the choice can still be taken back.
    run(&account, "remove-account", json!({}));
    assert_eq!(events(&s, LOCAL).len(), 1);
    assert_eq!(listed(LOCAL), [(here.to_owned(), true, false)]);
    run(LOCAL, "calendar-reminders", json!({"id":here,"on":true}));
    assert_eq!((listed(LOCAL), due()), (vec![], 1));
}

#[test]
fn task_details_smart_lists_and_snooze_survive_restart() {
    use crate::reminders::{to_fire, Backend};
    let (dir, s, account) = connected_later();
    let at = chrono::Utc.with_ymd_and_hms(2027, 1, 2, 10, 0, 0).unwrap();
    make(
        &s,
        &account,
        "tasks",
        json!({"id":"t","title":"موعد 42","due":"2027-01-03","details":{
            "myDay":crate::store::tasks::today(),"steps":[{"title":"Call","done":true}],
            "listName":"Work","importance":"high","categories":["A"],"body":{"content":"Notes"},
            "repeat":"Weekly","isReminderOn":true,"reminderDateTime":{"dateTime":"2027-01-02T10:00:00","timeZone":"UTC"}
        }}),
    );
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    for view in ["My Day", "Planned", "Important", "Active"] {
        let query = format!("{view}\u{1f}Work\u{1f}Due date\u{1f}Notes");
        assert_eq!(s.listed_items(&account, "tasks", &query, 0, &|| false).unwrap()[0].id, "t");
    }
    let due = s.reminders(&account).unwrap();
    assert!(to_fire(&due, &Default::default(), at - chrono::Duration::seconds(1)).is_empty());
    assert_eq!(to_fire(&due, &Default::default(), at).len(), 1);
    crate::jobs::run_at(
        &s,
        &account,
        json!({"op":"item","kind":"tasks","body":{"id":"t","title":"موعد 42","keepDue":true,"snooze":true}}),
        at,
    )
    .unwrap();
    let snoozed = s.reminders(&account).unwrap();
    assert_eq!(snoozed[0].at, at + chrono::Duration::minutes(10));
    assert_ne!(due[0].key, snoozed[0].key);
    let task = s.record(&account, "tasks", "t").unwrap();
    assert_eq!(task["steps"][0]["done"], true);
    crate::jobs::execute(&s, &account, crate::workspace::complete_task("t", &task)).unwrap();
    let next = s.record(&account, "tasks", "t").unwrap();
    assert_eq!(crate::store::tasks::date(&next), "2027-01-10");
    assert_eq!(next["steps"][0]["done"], false);
    crate::jobs::execute(&s, &account, json!({"op":"remove-item","kind":"tasks","id":"t"})).unwrap();
    assert!(s.reminders(&account).unwrap().is_empty());
}

#[test]
fn task_banner_snooze_survives_restart_with_local_calendar_muted() {
    use crate::reminders::{original_key, Backend};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.remind_of_calendar(LOCAL, crate::store::local::CALENDAR, false).unwrap();
    make(&store, LOCAL, "tasks", json!({"title":"Call","due":"2027-01-03"}));
    let task = store.reminders(LOCAL).unwrap().remove(0);
    assert!(task.event_id.is_empty() && task.link.is_empty());
    let at = task.at + chrono::Duration::minutes(15);
    store.snooze(LOCAL, &task.key, at).unwrap();
    drop(store);

    let reopened = Store::open(dir.path()).unwrap();
    let due = reopened.reminders(LOCAL).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].at, at);
    assert_ne!(due[0].key, task.key);
    assert_eq!(original_key(&due[0].key), task.key.as_str());
}
