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
        account: account.into(), kind: kind.into(), tab: None, inbox_folder: None, all_folders: false, after: None, page: 0,
        label: false, conversations: false, folder: String::new(), query: String::new(), expanded: String::new(),
        sort: crate::list_sort::MailSort::default(),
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
