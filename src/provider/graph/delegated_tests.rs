//! Calendars of other people, the directory, and searches past one page.
use super::*;
use crate::provider::fixtures::http;
use std::sync::{Arc, Mutex};

const OWNER: &str = "/users/lead%40example.test/calendars/c1";

struct Sink(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn work() -> Value {
    json!({"provider":"outlook","homeId":"fixture.organization","email":"me@example.test",
        "oauth":{"scope":"Calendars.ReadWrite.Shared GroupMember.Read.All Place.Read.All"}})
}
fn client(base: String) -> Graph {
    Graph::new(
        &uuid::Uuid::new_v4().to_string(),
        &Env {
            graph: base,
            https_only: false,
            ..Default::default()
        },
    )
}
fn shared() -> String {
    crate::calendar::shared::id("lead@example.test", "c1")
}
fn listed(g: &Graph, mounted: Value) -> Vec<Value> {
    let out = Arc::new(Mutex::new(vec![]));
    let mut io = Io::new(std::io::Cursor::new(vec![]), Sink(out.clone()));
    let data = json!({"kind":"calendar","config":work(),"mounted":mounted});
    g.list_calendars(
        &mut io,
        "2026-12-01T00:00:00Z",
        "2026-12-31T00:00:00Z",
        &data,
    )
    .unwrap();
    let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn a_mounted_calendar_is_read_page_by_page_beside_the_own_one() {
    let (base, seen) = http(|r| {
        let host = r
            .headers
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("host:")
                    .map(|h| h.trim().to_owned())
            })
            .unwrap_or_default();
        if r.path.starts_with("/me/calendars?") {
            return (
                200,
                json!({"value":[{"id":"own","name":"Calendar","canEdit":true}]}).to_string(),
            );
        }
        if r.path.contains("skip=1") {
            return (
                200,
                json!({"value":[{"id":"e2","subject":"Two"}]}).to_string(),
            );
        }
        if r.path.starts_with(&format!("{OWNER}/calendarView")) {
            return (
                200,
                json!({"value":[{"id":"e1","subject":"One"}],
                    "@odata.nextLink":format!("http://{host}{OWNER}/calendarView?skip=1")})
                .to_string(),
            );
        }
        if r.path.starts_with(OWNER) {
            return (
                200,
                json!({"id":"c1","name":"Lead","canEdit":true}).to_string(),
            );
        }
        (200, json!({"value":[]}).to_string())
    });
    let lines = listed(
        &client(base),
        json!([{"id":shared(),"name":"Team lead","color":"lightGreen"}]),
    );
    let calendars = lines[0]["calendars"].as_array().unwrap();
    assert_eq!(calendars.len(), 2);
    assert_eq!(calendars[1]["id"], shared());
    assert_eq!(calendars[1]["name"], "Team lead");
    assert_eq!(calendars[1]["canEdit"], true);
    let items: Vec<_> = lines.iter().filter(|l| l["item"].is_object()).collect();
    assert_eq!(items.len(), 2, "{lines:?}");
    assert!(items.iter().all(|l| l["item"]["calendarId"] == shared()));
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.path.contains("startDateTime=2026-12-01")));
}

#[test]
fn a_calendar_no_longer_shared_says_so_and_stops_no_other() {
    let (base, _) = http(|r| {
        if r.path.starts_with("/me/calendars?") {
            return (
                200,
                json!({"value":[{"id":"own","name":"Calendar","canEdit":true}]}).to_string(),
            );
        }
        if r.path.starts_with("/users/") {
            return (403, "{}".into());
        }
        (
            200,
            json!({"value":[{"id":"mine","subject":"Mine"}]}).to_string(),
        )
    });
    let lines = listed(
        &client(base),
        json!([{"id":shared(),"name":"Lead","canEdit":true}]),
    );
    assert_eq!(lines[0]["calendars"][1]["canEdit"], false);
    let failed = lines
        .iter()
        .find(|l| l["calendarFailed"].is_string())
        .unwrap();
    assert_eq!(failed["calendarFailed"], shared());
    assert!(failed["reason"].as_str().unwrap().contains("permission"));
    assert!(lines.iter().any(|l| l["item"]["id"] == "mine"));
}

#[test]
fn changes_go_to_the_owner_and_never_to_the_own_calendar() {
    let (base, seen) = http(|r| match r.method.as_str() {
        "PATCH" => (403, "{}".into()),
        "DELETE" => (204, String::new()),
        _ => (201, json!({"id":"e1","@odata.etag":"W/\"1\""}).to_string()),
    });
    let g = client(base);
    let request = |extra: Value| {
        let mut v = json!({"kind":"calendar","calendar":shared(),"body":{"subject":"Plan"}});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    };
    assert_eq!(g.organizer(&request(json!({}))).unwrap()["id"], "e1");
    let refused = g
        .organizer(&request(json!({"id":"e1","etag":"W/\"1\""})))
        .unwrap_err();
    assert!(refused.to_string().contains("permission"), "{refused}");
    assert_eq!(status_of(refused.as_ref()), Some(403));
    g.organizer(&request(json!({"id":"e1","etag":"W/\"1\"","remove":true})))
        .unwrap();
    g.respond(&json!({"event":"e1","calendar":shared(),"response":"accept"}))
        .unwrap();
    let paths: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.path.clone())
        .collect();
    assert!(!paths.is_empty());
    for path in paths {
        assert!(path.starts_with(&format!("{OWNER}/events")), "{path}");
    }
}

#[test]
fn the_directory_is_searched_past_its_first_page_with_groups() {
    let (base, seen) = http(|r| {
        let host = r
            .headers
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("host:")
                    .map(|h| h.trim().to_owned())
            })
            .unwrap_or_default();
        let people = |from: usize| -> Vec<Value> {
            (from..from + 100)
                .map(|n| json!({"displayName":format!("Ann {n}"),"mail":format!("ann{n}@example.test")}))
                .collect()
        };
        if r.path.contains("%24search") || r.path.contains("$search") {
            return (400, "{}".into());
        }
        if r.path.contains("/members") {
            return (
                200,
                json!({"value":[{"displayName":"Bob","mail":"bob@example.test"}]}).to_string(),
            );
        }
        if r.path.starts_with("/groups") {
            return (200, json!({"value":[
                {"id":"g1","displayName":"All","mail":"all@example.test","groupTypes":["Unified"],"mailEnabled":true},
                {"id":"g2","displayName":"List","mail":"list@example.test","groupTypes":[],"mailEnabled":true,"securityEnabled":false},
                {"id":"g3","displayName":"Sec","mail":"sec@example.test","groupTypes":[],"mailEnabled":true,"securityEnabled":true},
                {"id":"g4","displayName":"No mail","groupTypes":[],"mailEnabled":false,"securityEnabled":true}
            ]}).to_string());
        }
        if r.path.contains("skip=1") {
            return (200, json!({"value":people(100)}).to_string());
        }
        (
            200,
            json!({"value":people(0),"@odata.nextLink":format!("http://{host}/users?skip=1")})
                .to_string(),
        )
    });
    let g = client(base);
    let found = g.search_directory("ann", true, true).unwrap();
    let matches = found["matches"].as_array().unwrap();
    let kinds = |kind: &str| matches.iter().filter(|m| m["kind"] == kind).count();
    assert_eq!(kinds("person"), 200);
    assert_eq!(
        (
            kinds("microsoft365"),
            kinds("distribution"),
            kinds("security")
        ),
        (1, 1, 1)
    );
    {
        let seen = seen.lock().unwrap();
        assert!(seen.iter().all(|r| r
            .headers
            .to_ascii_lowercase()
            .contains("consistencylevel: eventual")));
        assert!(seen.iter().any(|r| r.path.contains("startswith")));
    }
    // A field that completes an address still gets a handful, without groups.
    let few = g.search_directory("ann", false, false).unwrap();
    assert_eq!(few["matches"].as_array().unwrap().len(), 10);
    let members = g.group_members("g1").unwrap();
    assert_eq!(members["members"][0]["mail"], "bob@example.test");
    assert_eq!(members["more"], false);
}

#[test]
fn more_than_a_hundred_rooms_are_compared_on_every_date_of_a_series() {
    let (base, seen) = http(|r| {
        let host = r
            .headers
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("host:")
                    .map(|h| h.trim().to_owned())
            })
            .unwrap_or_default();
        let rooms = |from: usize| -> Vec<Value> {
            (from..from + 100)
                .map(|n| json!({"displayName":format!("Room {n}"),"emailAddress":format!("room{n}@example.test"),"building":"North Tower","capacity":10}))
                .collect()
        };
        if r.method == "GET" {
            let mut page = json!({"value":rooms(if r.path.contains("skip=1") { 100 } else { 0 })});
            if !r.path.contains("skip=1") {
                page["@odata.nextLink"] =
                    json!(format!("http://{host}/places/microsoft.graph.room?skip=1"));
            }
            return (200, page.to_string());
        }
        let b: Value = serde_json::from_str(&r.body).unwrap();
        // Everyone is busy on the last date asked for.
        let value: Vec<_> = b["schedules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let at = |k: &str| {
                    chrono::NaiveDateTime::parse_from_str(
                        b[k]["dateTime"].as_str().unwrap(),
                        "%Y-%m-%dT%H:%M:%S",
                    )
                    .unwrap()
                };
                let steps = ((at("endTime") - at("startTime")).num_minutes() / 5) as usize;
                let mut view = "0".repeat(steps - 1);
                view.push('2');
                json!({"scheduleId":s,"availabilityView":view})
            })
            .collect();
        (200, json!({"value":value}).to_string())
    });
    let found = client(base)
        .exchange(
            &work(),
            &json!({"action":"schedule","people":[],"rooms":true,"building":"north","capacity":8,
                "start":"2026-12-07T10:00:00Z","end":"2026-12-07T11:00:00Z","days":1,"zone":"UTC",
                "workStart":9,"workEnd":17,
                "occurrences":[{"start":"2026-12-14T10:00:00Z","end":"2026-12-14T11:00:00Z"}]}),
        )
        .unwrap();
    assert_eq!(found["rooms"].as_array().unwrap().len(), 200);
    let slots = found["slots"].as_array().unwrap();
    assert_eq!(slots.first().unwrap()["start"], "2026-12-07T10:00:00Z");
    assert_eq!(slots.first().unwrap()["states"][1], "free");
    let last = slots.last().unwrap();
    assert_eq!(last["start"], "2026-12-07T16:00:00Z");
    assert_eq!(last["states"][1], "busy");
    assert_eq!((&last["conflicts"][1], &last["of"]), (&json!(1), &json!(2)));
    let asked = seen.lock().unwrap();
    assert!(asked.iter().filter(|r| r.method == "POST").count() >= 10);
}
