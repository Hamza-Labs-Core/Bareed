use super::exchange::reaction_available;
use super::*;
use crate::provider::fixtures::http;

fn work() -> Value {
    json!({"provider":"outlook","homeId":"fixture.organization","email":"me@example.test",
        "oauth":{"scope":"Mail.Read.Shared Mail.Send.Shared Calendars.ReadWrite.Shared Place.Read.All GroupMember.Read.All"}})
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

#[test]
fn revoked_access_never_redirects_a_change_to_personal_mail() {
    let (base, seen) = http(|r| {
        if r.path.starts_with("/me/calendar?") {
            return (200, r#"{"id":"personal"}"#.into());
        }
        if r.method == "GET" {
            return (200, r#"{"id":"shared","canEdit":false,"value":[]}"#.into());
        }
        (403, "{}".into())
    });
    let g = client(base);
    let mut cfg = work();
    let mut action = json!({"action":"mailbox","owner":"shared@example.test"});
    g.exchange(&cfg, &action).unwrap();
    action["action"] = json!("addEvent");
    action["event"] = json!({});
    assert!(g.exchange(&cfg, &action).is_err());
    action["action"] = json!("send");
    action["draft"] = json!({"to":"test@example.test","subject":"Meeting","body":"Hello"});
    action["confirmed"] = json!(true);
    cfg["oauth"]["scope"] = json!("Mail.Read.Shared");
    assert!(g.exchange(&cfg, &action).is_err());
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert!(g.exchange(&work(), &action).is_err());
    assert_eq!(
        g.req("GET", "/me/calendar", &[("$select", "id")], None)
            .unwrap()["id"],
        "personal"
    );
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[0]
            .path
            .starts_with("/users/shared%40example.test/mailFolders/inbox/messages")
    );
    assert_eq!(requests[2].path, "/me/sendMail");
    let sent: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(
        sent["message"]["from"]["emailAddress"]["address"],
        "shared@example.test"
    );
    assert!(sent["message"]["sender"].is_null());
}

#[test]
fn sharing_is_owner_only_and_groups_are_memberships() {
    let (base, seen) = http(|r| {
        if r.path.starts_with("/me/memberOf/") {
            return (200,json!({"value":[{"groupTypes":["Unified"],"mail":"team@example.test","displayName":"Team"},
                {"groupTypes":[],"mail":"security@example.test"}]}).to_string());
        }
        if r.method == "GET" {
            return (
                200,
                json!({"canShare":true,"owner":{"address":"me@example.test"}}).to_string(),
            );
        }
        (201, "{}".into())
    });
    let g = client(base);
    for role in ["read", "write", "owner"] {
        let result=g.exchange(&work(),&json!({"action":"share","calendar":"cal","recipient":"guest@example.test","role":role}));
        assert_eq!(result.is_ok(), role != "owner");
    }
    assert!(
        g.exchange(
            &work(),
            &json!({"action":"groups","owner":"team@example.test"})
        )
        .is_err()
    );
    let list = g.exchange(&work(), &json!({"action":"groups"})).unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let requests = seen.lock().unwrap();
    let posts: Vec<_> = requests.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(posts.len(), 2);
    for (r, role) in posts.iter().zip(["read", "write"]) {
        assert_eq!(r.path, "/me/calendars/cal/calendarPermissions");
        assert_eq!(
            serde_json::from_str::<Value>(&r.body).unwrap()["role"],
            role
        );
    }
}

#[test]
fn room_filters_and_last_minute_conflict_block_booking() {
    let (base, seen) = http(|r| {
        if r.method == "GET" {
            return (200,json!({"value":[
                {"emailAddress":"one@example.test","building":"A","capacity":10,"displayName":"One"},
                {"emailAddress":"two@example.test","building":"B","capacity":20},
                {"emailAddress":"three@example.test","building":"A","capacity":4}
            ]}).to_string());
        }
        let b: Value = serde_json::from_str(&r.body).unwrap();
        let busy = b["schedules"].as_array().unwrap().len() == 1;
        (200,json!({"value":[
            {"scheduleId":"one@example.test","availabilityView":if busy {"200000".to_string()} else {"0".repeat(60)}},
            {"scheduleId":"me@example.test","availabilityView":"0".repeat(60)},
            {"scheduleId":"guest@example.test","availabilityView":format!("2{}","0".repeat(59))}
        ]}).to_string())
    });
    let g = client(base);
    let request = json!({"action":"schedule","building":"a","capacity":8,"rooms":true,"people":["guest@example.test"],
        "start":"2026-12-28T10:00:00Z","end":"2026-12-28T10:30:00Z"});
    let result = g.exchange(&work(), &request).unwrap();
    assert_eq!(result["rooms"].as_array().unwrap().len(), 1);
    assert_eq!(result["slots"][0]["states"][0], "busy");
    assert_eq!(result["slots"][1]["states"][0], "free");
    let check = json!({"address":"one@example.test","start":request["start"],"end":request["end"]});
    assert!(
        g.organizer(&json!({"kind":"calendar","calendar":"cal","body":{},"roomCheck":check}))
            .is_err()
    );
    let calls = seen.lock().unwrap();
    assert_eq!(calls.last().unwrap().path, "/me/calendar/getSchedule");
    assert!(!calls.iter().any(|r| r.path.ends_with("/events")));
}

#[test]
fn disallowed_reactions_and_untrusted_web_links_are_hidden() {
    let mut m = json!({"internetMessageHeaders":[],"isDraft":false,"webLink":"https://outlook.office.com/mail/id/abc"});
    assert!(reaction_available(&work(), &m));
    m["internetMessageHeaders"] = json!([{"name":"X-MS-Reactions","value":"Disallow"}]);
    assert!(!reaction_available(&work(), &m));
    m["internetMessageHeaders"] = json!([]);
    assert!(!reaction_available(&json!({"provider":"outlook"}), &m));
    m["webLink"] = json!("https://outlook.office.com.invalid/mail/id/abc");
    assert!(!reaction_available(&work(), &m));
}

#[test]
fn voting_round_trips_including_arabic_and_other_properties() {
    let msg = Graph::message(
        &json!({"voting":"نعم;No;Maybe","messageSensitivity":"Private","sendAt":1800000000}),
    )
    .unwrap();
    assert_eq!(
        msg["singleValueExtendedProperties"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(votes::choices(&msg), ["نعم", "No", "Maybe"]);
    let reply = Graph::message(&json!({"voteResponse":"نعم"})).unwrap();
    assert_eq!(votes::response(&reply), "نعم");
    // Spaces and line breaks around a choice are trimmed, not sent.
    let trimmed = Graph::message(&json!({"voting":" Yes\n; No "})).unwrap();
    assert_eq!(votes::choices(&trimmed), ["Yes", "No"]);
    for bad in ["yes;YES", "yes;", "yes", "ye\ns;no"] {
        assert!(Graph::message(&json!({"voting":bad})).is_err());
    }
}

#[test]
fn check_room_then_submit_a_resource_to_the_specific_calendar() {
    let (base, seen) = http(|r| {
        if r.path == "/me/calendar/getSchedule" {
            return (
                200,
                json!({"value":[{"scheduleId":"room@example.test","availabilityView":"000000"}]})
                    .to_string(),
            );
        }
        (201, json!({"id":"event"}).to_string())
    });
    let g = client(base);
    let draft = json!({"title":"Review","start":"2026-12-28T10:00:00Z","end":"2026-12-28T10:30:00Z",
        "attendees":"person@example.test","optional":"","room":{"address":"room@example.test","name":"Room 1"}});
    let body = crate::calendar::editor::patch(&draft, &Value::Null, true).unwrap();
    let result=g.organizer(&json!({"kind":"calendar","calendar":"work","body":body,
        "roomCheck":{"address":draft["room"]["address"],"start":draft["start"],"end":draft["end"]}})).unwrap();
    assert_eq!(result["id"], "event");
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/me/calendar/getSchedule");
    assert_eq!(requests[1].path, "/me/calendars/work/events");
    let submitted: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(submitted["attendees"][1]["type"], "resource");
    assert_eq!(
        submitted["location"]["locationEmailAddress"],
        "room@example.test"
    );
    assert!(submitted["roomCheck"].is_null());
}

#[test]
fn read_only_or_revoked_mailbox_cannot_supply_group_memberships_or_send() {
    let (base, seen) = http(|_| (403, "{}".into()));
    let g = client(base);
    let mut cfg = work();
    cfg["oauth"]["scope"] = json!("Mail.Read.Shared");
    for action in ["send", "groups", "addEvent"] {
        assert!(
            g.exchange(
                &cfg,
                &json!({"action":action,"owner":"team@example.test","confirmed":true})
            )
            .is_err()
        );
    }
    assert!(seen.lock().unwrap().is_empty());
    for action in ["mailbox", "read"] {
        assert!(
            g.exchange(
                &cfg,
                &json!({"action":action,"owner":"team@example.test","id":"a"})
            )
            .is_err()
        );
    }
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|r| r.path.starts_with("/users/team%40example.test/"))
    );
}

#[test]
fn message_options_follow_remote_headers_and_a_vote_replies_in_thread() {
    let mut sample = Graph::message(&json!({"voting":"Approve;Reject"})).unwrap();
    sample["webLink"] = json!("https://outlook.office.com/owa/?ItemID=msg");
    sample["isDraft"] = json!(false);
    sample["internetMessageHeaders"] = json!([]);
    let (base, seen) = http(move |r| {
        if r.method == "POST" {
            return (202, String::new());
        }
        let mut message = sample.clone();
        if r.path.starts_with("/me/messages/blocked?") {
            message["internetMessageHeaders"] =
                json!([{"name":"x-ms-reactions","value":"disallow"}]);
        }
        (200, message.to_string())
    });
    let g = client(base);
    for id in ["allowed", "blocked"] {
        let result = g
            .exchange(&work(), &json!({"action":"message","remote":id}))
            .unwrap();
        assert_eq!(result["reactions"], id == "allowed");
        assert_eq!(result["choices"], json!(["Approve", "Reject"]));
    }
    g.send(&json!({"replyRemote":"allowed","replyMethod":"reply","to":"person@example.test","voteResponse":"Approve","body":"Approve"})).unwrap();
    let requests = seen.lock().unwrap();
    let reply = requests.last().unwrap();
    assert_eq!(reply.path, "/me/messages/allowed/reply");
    let sent: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(votes::response(&sent["message"]), "Approve");
}

#[test]
fn the_last_answer_of_each_voter_counts() {
    use super::tally::{count, Vote};
    let vote = |address: &str, choice: &str, at: &str| Vote {
        address: address.into(),
        name: address.split('@').next().unwrap().into(),
        choice: choice.into(),
        at: at.into(),
    };
    let options = ["Yes".to_owned(), "No".to_owned()];
    let found = count(
        &options,
        vec![
            vote("Omar@example.test", "yes", "2026-05-02T10:00:00Z"),
            vote("omar@example.test", "No", "2026-05-01T10:00:00Z"),
            vote("nadia@example.test", "Maybe", "2026-05-03T10:00:00Z"),
        ],
        5,
    );
    assert_eq!(
        found["options"],
        json!([{"name":"Yes","count":1},{"name":"No","count":0},{"name":"Maybe","count":1}])
    );
    // The newest answer is first, and an answer that was not offered is shown.
    assert_eq!(found["voters"][0]["choice"], "Maybe");
    assert_eq!(found["voters"][0]["slot"], 2);
    assert_eq!(found["voters"][1]["name"], "Omar");
    assert_eq!(found["asked"], 5);
    let nobody = count(&options, vec![], 0);
    assert_eq!(nobody["voters"], json!([]));
    assert_eq!(nobody["options"].as_array().unwrap().len(), 2);
}

#[test]
fn votes_are_read_from_the_whole_conversation() {
    let message = |draft: Value, from: &str, at: &str| {
        let mut m = json!({"id":from,"conversationId":"it's one","isDraft":false,"receivedDateTime":at,
            "from":{"emailAddress":{"address":format!("{from}@example.test"),"name":from}},
            "toRecipients":[{},{}],"ccRecipients":[{}]});
        votes::apply(&draft, &mut m).unwrap();
        m
    };
    let asked = message(json!({"voting":"Yes;No"}), "me", "2026-05-01T08:00:00Z");
    let mut unsent = message(json!({"voteResponse":"No"}), "me", "2026-05-01T09:00:00Z");
    unsent["isDraft"] = json!(true);
    let all = json!([
        asked,
        message(
            json!({"voteResponse":"Yes"}),
            "nadia",
            "2026-05-01T09:00:00Z"
        ),
        message(json!({"voteResponse":"No"}), "omar", "2026-05-01T09:30:00Z"),
        message(json!({}), "sam", "2026-05-01T10:00:00Z"),
        unsent,
    ]);
    let (base, seen) = http(move |r| {
        if r.path.starts_with("/me/messages/plain?") {
            return (200, json!({"id":"plain","conversationId":"x"}).to_string());
        }
        if r.path.starts_with("/me/messages/") {
            return (200, asked.to_string());
        }
        (200, json!({"value":all}).to_string())
    });
    let g = client(base);
    let reply = g
        .exchange(&work(), &json!({"action":"votes","remote":"m1"}))
        .unwrap();
    let tally = &reply["tally"];
    assert_eq!(
        tally["options"],
        json!([{"name":"Yes","count":1},{"name":"No","count":1}])
    );
    assert_eq!(tally["asked"], 3);
    let reply = g
        .exchange(&work(), &json!({"action":"votes","remote":"plain"}))
        .unwrap();
    assert!(reply["tally"].is_null());
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 3, "a message without a vote asks once");
    assert!(requests.iter().all(|r| r.method == "GET"));
}

#[test]
fn recall_only_opens_the_own_sent_message_in_outlook() {
    let (base, seen) = http(|r| {
        let mut m = json!({"webLink":"https://outlook.office365.com/owa/?ItemID=1","isDraft":false,
            "internetMessageId":"<one@example.test>",
            "from":{"emailAddress":{"address":"ME@example.test"}}});
        if r.path.contains("/other?") {
            m["from"]["emailAddress"]["address"] = json!("boss@example.test");
        }
        if r.path.contains("/draft?") {
            m["isDraft"] = json!(true);
        }
        if r.path.contains("/link?") {
            m["webLink"] = json!("https://outlook.example.test/owa/?ItemID=1");
        }
        (200, m.to_string())
    });
    let g = client(base);
    let ask = |remote: &str, id: &str| json!({"action":"recall","remote":remote,"messageId":id});
    let found = g
        .exchange(&work(), &ask("mine", "<one@example.test>"))
        .unwrap();
    assert_eq!(found["link"], "https://outlook.office365.com/owa/?ItemID=1");
    for refused in [
        ask("other", "<one@example.test>"),
        ask("draft", "<one@example.test>"),
        ask("link", "<one@example.test>"),
        ask("mine", "<two@example.test>"),
    ] {
        assert!(g.exchange(&work(), &refused).is_err(), "{refused}");
    }
    let personal = json!({"provider":"outlook","email":"me@example.test"});
    let before = seen.lock().unwrap().len();
    assert!(g.exchange(&personal, &ask("mine", "")).is_err());
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), before);
    // Nothing is changed on the server, and nothing claims a recall.
    assert!(requests.iter().all(|r| r.method == "GET"));
}

#[test]
fn votes_count_only_for_the_poll_they_answer() {
    use super::tally::{tally, Answer, Poll, Vote};
    let poll = |id: &str, options: [&str; 2], day: u32| Poll {
        id: id.into(),
        options: options.map(str::to_owned).to_vec(),
        at: format!("2026-05-{day:02}T08:00:00Z"),
        asked: 4,
    };
    let answer = |who: &str, choice: &str, day: u32, parents: &[&str]| Answer {
        vote: Vote {
            address: format!("{who}@example.test"),
            name: who.into(),
            choice: choice.into(),
            at: format!("2026-05-{day:02}T09:00:00Z"),
        },
        id: format!("<{who}{day}@example.test>"),
        parents: parents.iter().map(|p| (*p).to_owned()).collect(),
    };
    // Two polls with the same choices, one after the other.
    let polls = [
        poll("<one@example.test>", ["Yes", "No"], 1),
        poll("<two@example.test>", ["Yes", "No"], 5),
    ];
    let answers = vec![
        answer("ann", "Yes", 2, &["<one@example.test>"]),
        answer("bo", "No", 6, &["<one@example.test>"]),
        answer(
            "ann",
            "No",
            7,
            &["<two@example.test>", "<one@example.test>"],
        ),
        // Answers a reply to the second poll.
        answer(
            "cy",
            "Yes",
            8,
            &["<reply@example.test>", "<two@example.test>"],
        ),
        // Says nothing: the last poll sent before it.
        answer("dee", "Yes", 3, &[]),
        answer("eve", "Yes", 9, &[]),
        // Answers a poll that is not in this mailbox.
        answer("fay", "Yes", 9, &["<gone@example.test>"]),
    ];
    let counts = |open: &str| -> Vec<u64> {
        tally(&polls, answers.clone(), open)["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["count"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(counts("<one@example.test>"), [2, 1]);
    assert_eq!(counts("<two@example.test>"), [2, 1]);
    // An open answer shows the poll it is for.
    assert_eq!(counts("<bo6@example.test>"), [2, 1]);
    assert_eq!(counts("<fay9@example.test>"), [1]);
    // An answer can't come before its poll.
    let early = vec![answer("ann", "Yes", 1, &["<two@example.test>"])];
    assert_eq!(
        tally(&polls, early, "<two@example.test>")["voters"],
        json!([])
    );
    // Nor is a choice counted for a poll that never offered it.
    let other = [
        poll("<one@example.test>", ["Yes", "No"], 1),
        poll("<two@example.test>", ["Red", "Blue"], 5),
    ];
    let late = vec![answer("ann", "Yes", 6, &[])];
    assert_eq!(
        tally(&other, late, "<one@example.test>")["options"][0]["count"],
        1
    );
}

#[test]
fn the_tally_reads_what_each_vote_answers() {
    let made = |id: &str, draft: Value, parent: &str, at: &str| {
        let mut m = json!({"id":id,"internetMessageId":format!("<{id}@example.test>"),
            "conversationId":"c","isDraft":false,"receivedDateTime":at,
            "from":{"emailAddress":{"address":format!("{id}@example.test"),"name":id}},
            "toRecipients":[{},{}],"ccRecipients":[]});
        votes::apply(&draft, &mut m).unwrap();
        if !parent.is_empty() {
            let mut kept = m["singleValueExtendedProperties"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            kept.push(json!({"id":"String 0x1042","value":format!("<{parent}@example.test>")}));
            m["singleValueExtendedProperties"] = json!(kept);
        }
        m
    };
    let first = made(
        "first",
        json!({"voting":"Yes;No"}),
        "",
        "2026-05-01T08:00:00Z",
    );
    let all = json!([
        first,
        made(
            "second",
            json!({"voting":"Yes;No"}),
            "",
            "2026-05-02T08:00:00Z"
        ),
        made(
            "ann",
            json!({"voteResponse":"Yes"}),
            "first",
            "2026-05-03T08:00:00Z"
        ),
        made(
            "bo",
            json!({"voteResponse":"No"}),
            "second",
            "2026-05-03T09:00:00Z"
        ),
    ]);
    let (base, _) = http(move |r| {
        if r.path.starts_with("/me/messages/") {
            return (200, first.to_string());
        }
        (200, json!({"value":all}).to_string())
    });
    let reply = client(base)
        .exchange(&work(), &json!({"action":"votes","remote":"first"}))
        .unwrap();
    assert_eq!(
        reply["tally"]["options"],
        json!([{"name":"Yes","count":1},{"name":"No","count":0}])
    );
    assert_eq!(reply["tally"]["voters"].as_array().unwrap().len(), 1);
}
