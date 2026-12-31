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

/// The address the test server goes by, for links to a next page.
fn host(headers: &str) -> String {
    headers
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("host:")
                .map(|h| h.trim().to_owned())
        })
        .unwrap_or_default()
}

#[test]
fn a_private_event_of_someone_else_tells_only_when_it_is() {
    for open in [false, true] {
        let (base, seen) = http(move |r| {
            if r.path.starts_with("/me/calendars?") {
                return (200, json!({"value":[{"id":"own"}]}).to_string());
            }
            if r.path.contains("/calendarView") {
                return (200, json!({"value":[
                    {"id":"p","subject":"Salary review","sensitivity":"private","body":{"content":"Numbers"},
                        "location":{"displayName":"Clinic"},"attendees":[{"emailAddress":{"address":"hr@example.test"}}],
                        "onlineMeeting":{"joinUrl":"https://teams.microsoft.com/l/meetup-join/1"},"categories":["Health"],
                        "start":{"dateTime":"2026-12-08T09:00:00","timeZone":"UTC"},"end":{"dateTime":"2026-12-08T10:00:00","timeZone":"UTC"}},
                    {"id":"n","subject":"Stand-up","sensitivity":"normal"}]}).to_string());
            }
            let mut calendar = json!({"id":"c1","name":"Lead","canEdit":true});
            if open {
                calendar["canViewPrivateItems"] = json!(true);
            }
            (200, calendar.to_string())
        });
        let lines = listed(&client(base), json!([{"id":shared(),"name":"Lead"}]));
        let of = |calendar: &str, id: &str| {
            let one = lines
                .iter()
                .find(|l| l["item"]["calendarId"] == calendar && l["item"]["id"] == id);
            one.unwrap()["item"].clone()
        };
        let theirs = of(&shared(), "p");
        let text = theirs.to_string();
        let words = [
            "Salary",
            "Numbers",
            "Clinic",
            "hr@example.test",
            "meetup-join",
            "Health",
        ];
        for word in words {
            assert_eq!(text.contains(word), open, "{word}: {text}");
        }
        assert_eq!(theirs["start"]["dateTime"], "2026-12-08T09:00:00");
        assert_eq!(of(&shared(), "n")["subject"], "Stand-up");
        // The user's own are the user's.
        assert_eq!(of("own", "p")["subject"], "Salary review");
        assert!(seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.path.contains("canViewPrivateItems")));
    }
}

#[test]
fn access_taken_back_is_told_apart_from_a_server_in_trouble() {
    for (status, revoked) in [(403, true), (404, true), (500, false)] {
        // Refused at once, or only once its events are asked for.
        for at_once in [true, false] {
            let (base, _) = http(move |r| {
                if r.path.starts_with("/me/calendars?") {
                    return (200, json!({"value":[{"id":"own"}]}).to_string());
                }
                if r.path.starts_with("/users/") && (at_once || r.path.contains("/calendarView")) {
                    return (status, "{}".into());
                }
                (200, json!({"id":"c1","value":[]}).to_string())
            });
            let lines = listed(&client(base), json!([{"id":shared(),"canEdit":true}]));
            let failed = lines.iter().find(|l| l["calendarFailed"].is_string());
            assert_eq!(failed.unwrap()["revoked"], revoked, "{status} {at_once}");
        }
    }
}

#[test]
fn a_directory_that_never_ends_is_left_after_some_pages() {
    for circle in [true, false] {
        let answers = std::sync::atomic::AtomicU32::new(0);
        let (base, seen) = http(move |r| {
            let page = r
                .path
                .split_once("skip=")
                .map_or(0, |(_, n)| n.parse::<u32>().unwrap());
            // Nobody on it has an address. It does end, so a test can fail.
            let mut answer = json!({"value":[{"displayName":"No mail"}]});
            if answers.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 90 {
                let next = if circle && page == 2 { 1 } else { page + 1 };
                answer["@odata.nextLink"] =
                    json!(format!("http://{}/users?skip={next}", host(&r.headers)));
            }
            (200, answer.to_string())
        });
        let found = client(base).search_directory("ann", true, false).unwrap();
        assert!(found["matches"].as_array().unwrap().is_empty());
        let asked = seen.lock().unwrap().len();
        assert!(asked <= if circle { 4 } else { 40 }, "{asked}");
    }
}

#[test]
fn a_time_is_looked_for_with_the_owner_of_the_calendar_and_no_more_rooms_than_fit() {
    let (base, seen) = http(|r| {
        if r.method == "GET" {
            let page = r
                .path
                .split_once("skip=")
                .map_or(0, |(_, n)| n.parse::<usize>().unwrap());
            let rooms: Vec<_> = (0..100)
                .map(|n| json!({"displayName":"Room","emailAddress":format!("room{page}x{n}@example.test"),"capacity":4}))
                .collect();
            let mut answer = json!({"value":rooms});
            if page < 4 {
                answer["@odata.nextLink"] = json!(format!(
                    "http://{}/places/microsoft.graph.room?skip={}",
                    host(&r.headers),
                    page + 1
                ));
            }
            return (200, answer.to_string());
        }
        (200, json!({"value":[]}).to_string())
    });
    let g = client(base);
    let ask = json!({"action":"schedule","people":["guest@example.test"],"rooms":true,"calendar":shared(),
        "start":"2026-12-07T10:00:00Z","end":"2026-12-07T11:00:00Z"});
    let found = g.exchange(&work(), &ask).unwrap();
    assert_eq!(
        found["people"],
        json!(["guest@example.test", "lead@example.test"])
    );
    assert_eq!(found["rooms"].as_array().unwrap().len(), 200);
    assert_eq!(found["moreRooms"], true);
    assert!(!seen
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.body.contains("me@example.test")));
    // In the user's own calendar it is the user.
    let mut own = ask;
    own["calendar"] = json!("cal");
    own["rooms"] = json!(false);
    let found = g.exchange(&work(), &own).unwrap();
    assert_eq!(
        found["people"],
        json!(["guest@example.test", "me@example.test"])
    );
}

#[test]
fn the_calendar_says_what_kind_of_busy_someone_is() {
    let (base, _) = http(|_| {
        let one = |who: &str, code: &str| json!({"scheduleId":format!("{who}@example.test"),"availabilityView":code.repeat(100)});
        (
            200,
            json!({"value":[one("a", "1"), one("b", "2"), one("c", "3"), one("d", "4"), one("me", "0")]})
                .to_string(),
        )
    });
    let found = client(base)
        .exchange(
            &work(),
            &json!({"action":"schedule","people":["a@example.test","b@example.test","c@example.test","d@example.test","e@example.test"],
                "start":"2026-12-07T10:00:00Z","end":"2026-12-07T11:00:00Z"}),
        )
        .unwrap();
    let slot = &found["slots"][0];
    assert_eq!(
        slot["kinds"],
        json!([
            "tentative",
            "busy",
            "oof",
            "workingElsewhere",
            "unknown",
            "free"
        ])
    );
    assert_eq!(
        slot["states"],
        json!(["busy", "busy", "busy", "unknown", "unknown", "free"])
    );
}
