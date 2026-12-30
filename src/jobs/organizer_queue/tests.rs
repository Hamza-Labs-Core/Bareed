//! The queue of offline changes against a server that answers late, not at
//! all, or with a newer version.
use super::*;

const NOW: i64 = 1_800_000_000;
const KINDS: [&str; 3] = ["calendar", "people", "tasks"];

/// A Microsoft account whose server can't be reached.
fn offline() -> (tempfile::TempDir, Store) {
    let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","provider":"outlook","email":"me@example.test","homeId":"fixture.organization","folders":[],
            "clientId":"5182090e-0573-4349-9975-bb5106527f51",
            "oauth":{"accessToken":"live","refreshToken":"r","expiresAt":Utc::now().timestamp() + 3600},
            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}}),
    )
    .unwrap();
    (dir, s)
}
fn titled(kind: &str) -> &'static str {
    match kind {
        "calendar" => "subject",
        "people" => "displayName",
        _ => "title",
    }
}
/// An item as the server gave it, at its first version.
fn item(kind: &str, id: &str, title: &str) -> Value {
    let mut v = json!({"id":id,"@odata.etag":"W/\"1\""});
    v[titled(kind)] = json!(title);
    if kind == "calendar" {
        v["start"] = json!({"dateTime":"2027-03-01T09:00:00","timeZone":"UTC"});
        v["end"] = json!({"dateTime":"2027-03-01T10:00:00","timeZone":"UTC"});
    }
    v
}
fn versioned(mut v: Value, tag: &str) -> Value {
    v["@odata.etag"] = json!(format!("W/\"{tag}\""));
    v
}
/// The form's request for an item: a new one without an ID.
fn form(kind: &str, id: &str, title: &str) -> Value {
    let mut body = match kind {
        "calendar" => {
            json!({"title":title,"start":"2027-03-01T09:00:00Z","end":"2027-03-01T10:00:00Z"})
        }
        "people" => json!({"name":title,"email":"ann@example.test"}),
        _ => json!({"title":title,"due":"2027-03-01"}),
    };
    if !id.is_empty() {
        body["id"] = json!(id);
    }
    json!({"op":"item","kind":kind,"body":body})
}
fn queue(s: &Store) -> Vec<OrganizerMutation> {
    s.organizer_queue("a").unwrap()
}
fn title_of(s: &Store, kind: &str, id: &str) -> Option<String> {
    s.record_if_present("a", kind, id)
        .unwrap()
        .map(|v| val(&v, &format!("/{}", titled(kind))))
}
/// Puts an edit of a stored item in line without asking the server.
fn edited(s: &Store, kind: &str, id: &str, title: &str) -> OrganizerMutation {
    let before = item(kind, id, "Before");
    s.save_item("a", kind, before.clone()).unwrap();
    let mut body = json!({});
    body[titled(kind)] = json!(title);
    let mut now = before.clone();
    now[titled(kind)] = json!(title);
    let request = json!({"op":"organizer","kind":kind,"id":id,"remove":false,"body":body});
    s.queue_organizer(
        waiting("a", kind, &request, &before, false).unwrap(),
        Some(now),
    )
    .unwrap();
    queue(s).into_iter().find(|m| m.local_id == id).unwrap()
}
fn created(s: &Store, kind: &str, title: &str, sent: bool) -> OrganizerMutation {
    let mut body = json!({});
    body[titled(kind)] = json!(title);
    let request = json!({"op":"organizer","kind":kind,"id":"","remove":false,"body":body});
    let shown = s
        .queue_organizer(
            waiting("a", kind, &request, &Value::Null, sent).unwrap(),
            Some(body),
        )
        .unwrap();
    queue(s)
        .into_iter()
        .find(|m| shown["id"] == m.local_id.as_str())
        .unwrap()
}
/// One round against a server that answers `answer`; what it was asked.
fn round(s: &Store, now: i64, mut answer: impl FnMut(&Value) -> Value) -> Vec<Value> {
    let mut asked = vec![];
    let _ = drain_with(s, "a", &OrganizerKind::ALL, now, &mut |request| {
        let told = answer(&request);
        asked.push(request);
        Ok(told)
    });
    asked
}
/// A server whose copy is `theirs`, whatever is written.
fn newer(theirs: Value) -> impl FnMut(&Value) -> Value {
    move |request| {
        if request["current"] == true {
            json!({"item":theirs})
        } else {
            json!({"conflict":412})
        }
    }
}

#[test]
fn offline_crud_survives_process_restart() {
    let (dir, s) = offline();
    for kind in KINDS {
        for id in ["edited", "deleted"] {
            s.save_item("a", kind, item(kind, id, "Before")).unwrap();
        }
        for request in [
            form(kind, "", "New"),
            form(kind, "edited", "After"),
            json!({"op":"remove-item","kind":kind,"id":"deleted"}),
        ] {
            let answer = execute(&s, "a", request).unwrap();
            assert_eq!(answer["queued"], true, "{kind}: {answer}");
        }
    }
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    let queued = queue(&s);
    assert_eq!(queued.len(), 9);
    for kind in KINDS {
        let of: Vec<_> = queued
            .iter()
            .filter(|m| m.collection.name() == kind)
            .collect();
        let operations: Vec<_> = of.iter().map(|m| m.operation).collect();
        assert_eq!(
            operations,
            [
                MutationKind::Create,
                MutationKind::Update,
                MutationKind::Delete
            ],
            "{kind}"
        );
        assert_eq!(
            title_of(&s, kind, &of[0].local_id).as_deref(),
            Some("New"),
            "{kind}"
        );
        assert_eq!(
            title_of(&s, kind, "edited").as_deref(),
            Some("After"),
            "{kind}"
        );
        assert_eq!(title_of(&s, kind, "deleted"), None, "{kind}");
        assert_eq!(of[1].base_revision.as_deref(), Some("W/\"1\""), "{kind}");
        assert_eq!(
            of[1].base.as_ref().unwrap()[titled(kind)],
            "Before",
            "{kind}"
        );
    }
}

#[test]
fn optimistic_record_and_queue_commit_atomically() {
    let (_dir, s) = offline();
    let entry = created(&s, "tasks", "Pay rent", false);
    assert_eq!(
        s.record("a", "tasks", &entry.local_id).unwrap(),
        entry.local.unwrap()
    );
    // A write that can't be queued leaves no record behind.
    let request = json!({"id":"","body":{"title":"Lost"}});
    let mut change = waiting("gone", "tasks", &request, &Value::Null, false).unwrap();
    change.local_id = "lost".into();
    assert!(s
        .queue_organizer(change, Some(json!({"title":"Lost"})))
        .is_err());
    assert!(s
        .record_if_present("gone", "tasks", "lost")
        .unwrap()
        .is_none());
    assert!(s.organizer_queue("gone").unwrap().is_empty());
}

#[test]
fn refresh_preserves_pending_local_edits_and_tombstones() {
    let (_dir, s) = offline();
    for kind in KINDS {
        edited(&s, kind, "edited", "Mine");
        s.save_item("a", kind, item(kind, "deleted", "Before"))
            .unwrap();
        execute(
            &s,
            "a",
            json!({"op":"remove-item","kind":kind,"id":"deleted"}),
        )
        .unwrap();
        let version = s.organizer_version("a", kind).unwrap();
        for id in ["edited", "deleted", "other"] {
            s.cache_organizer("a", kind, &version, id, Some(&item(kind, id, "Theirs")))
                .unwrap();
        }
        assert_eq!(
            title_of(&s, kind, "edited").as_deref(),
            Some("Mine"),
            "{kind}"
        );
        assert_eq!(title_of(&s, kind, "deleted"), None, "{kind}");
        assert_eq!(
            title_of(&s, kind, "other").as_deref(),
            Some("Theirs"),
            "{kind}"
        );
        // Nor does a list without it take it away.
        s.cache_organizer("a", kind, &version, "edited", None)
            .unwrap();
        assert_eq!(
            title_of(&s, kind, "edited").as_deref(),
            Some("Mine"),
            "{kind}"
        );
    }
}

#[test]
fn create_ack_remaps_pending_dependent_operations() {
    let (_dir, s) = offline();
    let first = created(&s, "tasks", "Plan", false);
    let request = json!({"op":"organizer","kind":"tasks","id":"","remove":false,"body":{"title":"Follow up","linked":first.local_id}});
    let mut second = waiting("a", "tasks", &request, &Value::Null, false).unwrap();
    second.depends_on = Some(first.operation_id.clone());
    s.queue_organizer(
        second,
        Some(json!({"title":"Follow up","linked":first.local_id})),
    )
    .unwrap();
    let mut n = 0;
    let asked = round(&s, NOW, |request| {
        n += 1;
        json!({"id":format!("server-{n}"),"title":request["body"]["title"],"@odata.etag":"W/\"1\""})
    });
    let titles: Vec<_> = asked.iter().map(|r| val(r, "/body/title")).collect();
    assert_eq!(titles, ["Plan", "Follow up"]);
    assert_eq!(asked[1]["body"]["linked"], "server-1");
    assert_eq!(
        s.organizer_id("a", "tasks", &first.local_id).unwrap(),
        "server-1"
    );
    assert!(s
        .record_if_present("a", "tasks", &first.local_id)
        .unwrap()
        .is_none());
    assert_eq!(
        s.record("a", "tasks", "server-2").unwrap()["linked"],
        "server-1"
    );
    assert!(queue(&s).is_empty());
    // A form opened before still finds the item by the ID it had then.
    let (body, id) = follow(
        &s,
        "a",
        "tasks",
        &json!({"id":first.local_id}),
        &first.local_id,
    )
    .unwrap();
    assert_eq!(
        (body["id"].as_str(), id.as_str()),
        (Some("server-1"), "server-1")
    );
}

#[test]
fn lost_create_response_does_not_duplicate_item() {
    for kind in KINDS {
        let (dir, s) = offline();
        let entry = created(&s, kind, "Once", false);
        let first = round(
            &s,
            NOW,
            |_| json!({"error":"The connection was lost","unreachable":true}),
        );
        assert_eq!(first.len(), 1, "{kind}");
        assert_eq!(first[0]["operation"], entry.operation_id.as_str(), "{kind}");
        drop(s);
        let s = Store::open(dir.path()).unwrap();
        let asked = round(&s, NOW + 7200, |request| {
            assert_eq!(
                request["probe"], true,
                "{kind}: looks before it creates again"
            );
            json!({"item":item(kind, "server", "Once")})
        });
        assert_eq!(asked.len(), 1, "{kind}");
        assert!(queue(&s).is_empty(), "{kind}");
        assert_eq!(
            title_of(&s, kind, "server").as_deref(),
            Some("Once"),
            "{kind}"
        );
        assert_eq!(title_of(&s, kind, &entry.local_id), None, "{kind}");
    }
}

#[test]
fn a_crash_in_the_middle_of_a_create_looks_before_it_sends_again() {
    let (dir, s) = offline();
    let entry = created(&s, "people", "Ann", false);
    s.begin_organizer("a", entry.sequence).unwrap().unwrap();
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(queue(&s)[0].state, MutationState::InFlight);
    // It is not there: now it may be made.
    let asked = round(&s, NOW, |request| {
        if request["probe"] == true {
            json!({"item":null})
        } else {
            item("people", "server", "Ann")
        }
    });
    assert_eq!(asked.len(), 2);
    assert!(asked[1]["probe"].is_null());
    assert_eq!(title_of(&s, "people", "server").as_deref(), Some("Ann"));
}

#[test]
fn etag_412_persists_three_versions() {
    for kind in KINDS {
        let (dir, s) = offline();
        edited(&s, kind, "x", "Mine");
        let theirs = versioned(item(kind, "x", "Theirs"), "2");
        let asked = round(&s, NOW, newer(theirs.clone()));
        assert_eq!(asked[0]["etag"], "W/\"1\"", "{kind}");
        drop(s);
        let s = Store::open(dir.path()).unwrap();
        let kept = s.organizer_conflicts("a").unwrap().remove(0);
        let name = |v: &Option<Value>| val(v.as_ref().unwrap(), &format!("/{}", titled(kind)));
        assert_eq!(
            (name(&kept.base), name(&kept.local), name(&kept.server)),
            ("Before".into(), "Mine".into(), "Theirs".into()),
            "{kind}"
        );
        assert!(!kept.server_deleted);
        // The user's version shows until they choose, and nothing is sent meanwhile.
        assert_eq!(title_of(&s, kind, "x").as_deref(), Some("Mine"), "{kind}");
        assert!(round(&s, NOW + 86400, newer(theirs)).is_empty(), "{kind}");
    }
}

#[test]
fn remote_404_sets_server_deleted() {
    let (_dir, s) = offline();
    edited(&s, "tasks", "x", "Mine");
    let gone = |request: &Value| {
        if request["current"] == true {
            json!({"missing":true})
        } else {
            json!({"conflict":404})
        }
    };
    round(&s, NOW, gone);
    let kept = s.organizer_conflicts("a").unwrap().remove(0);
    assert!(kept.server_deleted && kept.server.is_none());
    // Kept, it is made anew: the old item can't come back.
    s.resolve_organizer("a", &kept.operation_id, Resolution::Local)
        .unwrap();
    let asked = round(&s, NOW, |_| item("tasks", "again", "Mine"));
    assert_eq!(
        (asked[0]["id"].as_str(), asked[0]["body"]["title"].as_str()),
        (Some(""), Some("Mine"))
    );
    assert_eq!(title_of(&s, "tasks", "x"), None);
    assert_eq!(title_of(&s, "tasks", "again").as_deref(), Some("Mine"));
    // A deletion of what is already gone is done.
    s.save_item("a", "tasks", item("tasks", "y", "Old"))
        .unwrap();
    execute(&s, "a", json!({"op":"remove-item","kind":"tasks","id":"y"})).unwrap();
    round(&s, NOW, gone);
    assert!(queue(&s).is_empty());
}

#[test]
fn keep_local_uses_latest_server_etag() {
    let (_dir, s) = offline();
    let entry = edited(&s, "calendar", "x", "Mine");
    round(
        &s,
        NOW,
        newer(versioned(item("calendar", "x", "Theirs"), "2")),
    );
    s.resolve_organizer("a", &entry.operation_id, Resolution::Local)
        .unwrap();
    let asked = round(&s, NOW, |_| versioned(item("calendar", "x", "Mine"), "3"));
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["etag"], "W/\"2\"");
    assert_eq!(
        asked[0]["body"],
        json!({"subject":"Mine"}),
        "only what the user changed"
    );
    assert_eq!(
        s.record("a", "calendar", "x").unwrap()["@odata.etag"],
        "W/\"3\""
    );
    assert!(queue(&s).is_empty());
}

#[test]
fn keep_server_discards_only_selected_mutation() {
    let (_dir, s) = offline();
    let ids = ["x", "y", "z"].map(|id| edited(&s, "people", id, "Mine").operation_id);
    round(&s, NOW, |request| {
        if request["current"] == true {
            json!({"item":versioned(item("people", &val(request, "/id"), "Theirs"), "2")})
        } else {
            json!({"conflict":412})
        }
    });
    assert_eq!(s.organizer_conflicts("a").unwrap().len(), 3);
    s.resolve_organizer("a", &ids[0], Resolution::Server)
        .unwrap();
    assert_eq!(title_of(&s, "people", "x").as_deref(), Some("Theirs"));
    assert_eq!(title_of(&s, "people", "y").as_deref(), Some("Mine"));
    assert_eq!(s.organizer_conflicts("a").unwrap().len(), 2);
    assert!(
        s.resolve_organizer("a", &ids[0], Resolution::Server)
            .is_err(),
        "it is settled once"
    );
    // A copy leaves the server's version and adds the user's as a new item.
    s.resolve_organizer("a", &ids[1], Resolution::Copy).unwrap();
    assert_eq!(title_of(&s, "people", "y").as_deref(), Some("Theirs"));
    let copy = queue(&s)
        .into_iter()
        .find(|m| m.operation == MutationKind::Create)
        .unwrap();
    assert_eq!(copy.request["body"]["displayName"], "Mine");
    assert_ne!(copy.operation_id, ids[1]);
    assert_eq!(
        title_of(&s, "people", &copy.local_id).as_deref(),
        Some("Mine")
    );
}

#[test]
fn the_choice_on_the_panel_reaches_the_queue() {
    let (_dir, s) = offline();
    let entry = edited(&s, "tasks", "x", "Mine");
    round(&s, NOW, newer(versioned(item("tasks", "x", "Theirs"), "2")));
    let choose = |choice: &str| {
        execute(
            &s,
            "a",
            json!({"op":"resolve-conflict","body":{"operation":entry.operation_id,"choice":choice}}),
        )
    };
    assert!(choose("both").is_err());
    assert_eq!(s.organizer_conflicts("a").unwrap().len(), 1);
    // Offline the choice is kept, and sent later.
    assert_eq!(choose("local").unwrap()["resolved"], true);
    assert!(s.organizer_conflicts("a").unwrap().is_empty());
    assert_eq!(queue(&s).len(), 1);
}

#[test]
fn second_412_preserves_newer_server_version() {
    let (_dir, s) = offline();
    let entry = edited(&s, "tasks", "x", "Mine");
    round(&s, NOW, newer(versioned(item("tasks", "x", "Second"), "2")));
    s.resolve_organizer("a", &entry.operation_id, Resolution::Local)
        .unwrap();
    round(&s, NOW, newer(versioned(item("tasks", "x", "Third"), "3")));
    let kept = s.organizer_conflicts("a").unwrap().remove(0);
    assert_eq!(kept.server.unwrap()["title"], "Third");
    assert_eq!(kept.base.unwrap()["title"], "Second");
    assert_eq!(kept.local.unwrap()["title"], "Mine");
}

#[test]
fn an_edit_of_a_waiting_item_joins_it() {
    let (_dir, s) = offline();
    let entry = created(&s, "tasks", "Draft", false);
    execute(&s, "a", form("tasks", &entry.local_id, "Final")).unwrap();
    assert_eq!(queue(&s).len(), 1);
    let asked = round(&s, NOW, |_| item("tasks", "server", "Final"));
    assert_eq!(
        (asked.len(), asked[0]["body"]["title"].as_str()),
        (1, Some("Final"))
    );
    // One that was made and deleted offline never reaches the server.
    let entry = created(&s, "tasks", "Never mind", false);
    execute(
        &s,
        "a",
        json!({"op":"remove-item","kind":"tasks","id":entry.local_id}),
    )
    .unwrap();
    assert!(queue(&s).is_empty());
    assert!(round(&s, NOW, |_| json!({"ok":true})).is_empty());
}

#[test]
fn calendar_category_jobs_survive_queue_upgrade() {
    let (dir, s) = offline();
    // A rename queued the way every version so far has queued it.
    s.create_category("a", "Red", "preset0", Some("1")).unwrap();
    for id in ["plain", "waiting"] {
        let mut event = item("calendar", id, "Before");
        event["categories"] = json!(["Red"]);
        s.save_item("a", "calendar", event).unwrap();
    }
    execute(&s, "a", form("calendar", "waiting", "Mine")).unwrap();
    s.rename_category("a", "1", "Blue", None, None).unwrap();
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    let old = s.pending_calendar("a").unwrap();
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].1["event"], "plain");
    // The event that waits takes the new name along instead.
    assert_eq!(queue(&s)[0].request["body"]["categories"], json!(["Blue"]));
}

#[test]
fn contact_merge_never_deletes_duplicate_before_verification() {
    let (_dir, s) = offline();
    for id in ["1", "2"] {
        let contact = json!({"id":id,"@odata.etag":"W/\"1\"","displayName":"Ann","emailAddresses":[{"address":format!("ann{id}@example.test")}]});
        s.save_item("a", "people", contact).unwrap();
    }
    let record = |id: &str| s.record("a", "people", id).unwrap();
    let (primary, source) = (record("1"), record("2"));
    let contact = crate::contacts::merge_records(&primary, &source);
    let body = json!({"id":"1","contact":contact,"mergePrimary":primary,"mergeSource":source});
    assert!(execute(&s, "a", json!({"op":"item","kind":"people","body":body})).is_err());
    assert!(
        queue(&s).is_empty(),
        "a merge needs the server between its two writes"
    );
    assert_eq!((record("1"), record("2")), (primary, source));
}

#[test]
fn what_needs_an_answer_now_is_never_queued() {
    let plain = Value::Null;
    for b in [
        json!({"recurrence":{"pattern":{}}}),
        json!({"seriesMasterId":"m"}),
        json!({"cancelNote":"Sorry"}),
        json!({"room":{"address":"oak@example.test"}}),
        json!({"teams":true}),
    ] {
        assert!(!deferrable(&b, &plain), "{b}");
    }
    assert!(!deferrable(&json!({}), &json!({"seriesMasterId":"m"})));
    assert!(deferrable(&json!({"title":"Lunch"}), &plain));
}

#[test]
fn retry_after_and_auth_failure_do_not_starve_other_items() {
    let (_dir, s) = offline();
    for id in ["busy", "denied", "fine"] {
        edited(&s, "people", id, "Mine");
    }
    let asked = round(&s, NOW, |request| match request["id"].as_str() {
        Some("busy") => json!({"error":"Too many requests","status":429}),
        Some("denied") => json!({"error":"Access denied","status":403}),
        _ => versioned(item("people", "fine", "Mine"), "2"),
    });
    assert_eq!(asked.len(), 3);
    let left = queue(&s);
    let state = |id: &str| left.iter().find(|m| m.local_id == id).map(|m| m.state);
    assert_eq!(
        (state("busy"), state("denied"), state("fine")),
        (
            Some(MutationState::Pending),
            Some(MutationState::Blocked),
            None
        )
    );
    assert!(left.iter().all(|m| m.retry_after.unwrap() > NOW));
    // Nothing is asked again before its time, and everything is after it.
    assert!(round(&s, NOW + 1, |_| json!({"ok":true})).is_empty());
    assert_eq!(
        round(&s, NOW + 86400, |r| versioned(
            item("people", &val(r, "/id"), "Mine"),
            "2"
        ))
        .len(),
        2
    );
    assert!(queue(&s).is_empty());
}

#[test]
fn account_deletion_removes_all_organizer_queue_keys() {
    let (_dir, s) = offline();
    created(&s, "tasks", "Sent", false);
    round(&s, NOW, |_| item("tasks", "server", "Sent"));
    edited(&s, "calendar", "x", "Mine");
    round(
        &s,
        NOW,
        newer(versioned(item("calendar", "x", "Theirs"), "2")),
    );
    created(&s, "people", "Waits", false);
    s.save_item("a", "people", item("people", "deleted", "Before"))
        .unwrap();
    execute(
        &s,
        "a",
        json!({"op":"remove-item","kind":"people","id":"deleted"}),
    )
    .unwrap();
    assert_eq!(queue(&s).len(), 3);
    assert_ne!(s.all_keys_for_account("a"), 0);
    s.remove_account("a").unwrap();
    assert_eq!(s.all_keys_for_account("a"), 0);
    assert!(queue(&s).is_empty());
}
