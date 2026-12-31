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
    s.begin_organizer("a", entry.sequence, NOW)
        .unwrap()
        .unwrap();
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
    let left = queue(&s);
    assert_eq!(left.len(), 2);
    let of = |id: &str| left.iter().find(|m| m.local_id == id).unwrap();
    // One names the version it started from and what it replaces.
    let plain = of("plain");
    assert_eq!(plain.request["body"], json!({"categories":["Blue"]}));
    assert_eq!(plain.base_revision.as_deref(), Some("W/\"1\""));
    assert_eq!(plain.base.as_ref().unwrap()["categories"], json!(["Red"]));
    // The event that waits takes the new name along instead.
    let body = &of("waiting").request["body"];
    assert_eq!(body["categories"], json!(["Blue"]));
    assert_eq!(body["subject"], "Mine");
}

#[test]
fn legacy_cal_pending_migrates_into_org_queue_without_loss() {
    let (dir, s) = offline();
    let ids = ["one", "two", "edited"];
    for id in ids {
        let mut event = item("calendar", id, "Before");
        event["categories"] = json!(["Red"]);
        s.save_item("a", "calendar", event).unwrap();
    }
    execute(&s, "a", form("calendar", "edited", "Mine")).unwrap();
    // As a version before this queue left them: the events renamed, the changes beside them.
    for (sequence, id) in ids.into_iter().chain(["deleted"]).enumerate() {
        if let Some(mut event) = s.record_if_present("a", "calendar", id).unwrap() {
            event["categories"] = json!(["Blue"]);
            s.save_item("a", "calendar", event).unwrap();
        }
        let sequence = sequence as u64 + 1;
        let action = json!({"type":"rename-category","old":"Red","new":"Blue"});
        let job = json!({"event":id,"calendar":"cal","action":action,"sequence":sequence});
        s.queue_legacy_calendar("a", sequence, &job);
    }
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    for _ in 0..2 {
        // The second time there is nothing left to move.
        s.migrate_legacy_calendar_queue("a").unwrap();
        for family in ["cal-pending", "cal-dirty"] {
            assert!(!s.has_keys(family, "a"), "{family}");
        }
        let left = queue(&s);
        assert_eq!(left.len(), 3);
        for id in ids {
            let m = left.iter().find(|m| m.local_id == id).unwrap();
            assert_eq!(m.request["body"]["categories"], json!(["Blue"]), "{id}");
            assert_eq!(m.base_revision.as_deref(), Some("W/\"1\""), "{id}");
            assert_eq!(m.base.as_ref().unwrap()["categories"], json!(["Red"]));
        }
    }
    // They go as one conditional write each, the edit with its new title.
    let asked = round(&s, NOW, |r| {
        let before = item("calendar", &val(r, "/id"), "Before");
        if r["current"] == true {
            return json!({"item":before});
        }
        let mut saved = versioned(before, "2");
        for (field, value) in r["body"].as_object().unwrap() {
            saved[field.as_str()] = value.clone();
        }
        saved
    });
    let writes: Vec<_> = asked.iter().filter(|r| r["conditional"] == true).collect();
    assert_eq!(writes.len(), 3);
    assert!(writes.iter().all(|r| r["etag"] == "W/\"1\""));
    assert!(queue(&s).is_empty());
    assert_eq!(title_of(&s, "calendar", "edited").as_deref(), Some("Mine"));
}

/// Two contacts of one person, and the request that merges the second into
/// the first, made while the server can't be reached.
fn merged_offline() -> (tempfile::TempDir, Store, [Value; 2]) {
    let (dir, s) = offline();
    for id in ["1", "2"] {
        let contact = json!({"id":id,"@odata.etag":"W/\"1\"","displayName":"Ann","emailAddresses":[{"address":format!("ann{id}@example.test")}]});
        s.save_item("a", "people", contact).unwrap();
    }
    let both = ["1", "2"].map(|id| s.record("a", "people", id).unwrap());
    let contact = crate::contacts::merge_records(&both[0], &both[1]);
    let body = json!({"id":"1","contact":contact,"mergePrimary":both[0],"mergeSource":both[1]});
    let answer = execute(&s, "a", json!({"op":"item","kind":"people","body":body})).unwrap();
    assert_eq!(answer["queued"], true, "{answer}");
    (dir, s, both)
}

#[test]
fn offline_contact_merge_uses_depends_on_and_never_deletes_before_verification() {
    let (dir, s, [primary, source]) = merged_offline();
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    let [keep, delete] = queue(&s).try_into().unwrap();
    assert_eq!(
        (keep.operation, keep.local_id.as_str()),
        (MutationKind::Update, "1")
    );
    assert_eq!(
        (delete.operation, delete.local_id.as_str()),
        (MutationKind::Delete, "2")
    );
    assert_eq!(delete.depends_on, Some(keep.operation_id.clone()));
    // Here the two are one already.
    assert_eq!(
        s.record("a", "people", "1").unwrap()["emailAddresses"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(title_of(&s, "people", "2"), None);
    // A server that drops an address has not saved the merge: the duplicate stays there.
    let dropped = versioned(primary.clone(), "2");
    let asked = round(&s, NOW, |r| {
        if r["current"] == true {
            json!({"item":primary})
        } else {
            dropped.clone()
        }
    });
    assert!(asked.iter().all(|r| r["id"] == "1" && r["remove"] != true));
    let conflict = s.organizer_conflicts("a").unwrap().remove(0);
    assert_eq!(conflict.operation_id, keep.operation_id);
    assert!(round(&s, NOW + 86400, |_| json!({"ok":true})).is_empty());
    // Given up, both contacts are there again.
    s.resolve_organizer("a", &keep.operation_id, Resolution::Server)
        .unwrap();
    assert!(queue(&s).is_empty());
    assert_eq!(s.record("a", "people", "2").unwrap(), source);

    // A server that saves all of it is asked to delete the duplicate, after that.
    let (_dir, s, [primary, _]) = merged_offline();
    let asked = round(&s, NOW, |r| {
        if r["current"] == true {
            return json!({"item":primary});
        }
        if r["remove"] == true {
            return json!({"ok":true});
        }
        let mut saved = r["body"].clone();
        saved["id"] = r["id"].clone();
        versioned(saved, "2")
    });
    let writes: Vec<_> = asked
        .iter()
        .filter(|r| r["current"] != true)
        .map(|r| (val(r, "/id"), r["remove"] == true))
        .collect();
    assert_eq!(writes, [("1".to_owned(), false), ("2".to_owned(), true)]);
    assert!(queue(&s).is_empty());
    assert_eq!(title_of(&s, "people", "2"), None);
}

#[test]
fn a_deletion_in_conflict_has_no_copy_to_save() {
    let (_dir, s) = offline();
    for kind in KINDS {
        s.save_item("a", kind, item(kind, "x", "Before")).unwrap();
        execute(&s, "a", json!({"op":"remove-item","kind":kind,"id":"x"})).unwrap();
        round(&s, NOW, newer(versioned(item(kind, "x", "Theirs"), "2")));
        let kept = s.organizer_conflicts("a").unwrap().remove(0);
        assert!(!kept.can_copy(), "{kind}");
        assert!(
            s.resolve_organizer("a", &kept.operation_id, Resolution::Copy)
                .is_err(),
            "{kind}"
        );
        assert_eq!(queue(&s), [kept.clone()], "{kind}: nothing changed");
        s.resolve_organizer("a", &kept.operation_id, Resolution::Server)
            .unwrap();
        assert_eq!(title_of(&s, kind, "x").as_deref(), Some("Theirs"));
    }
}

type Log = std::sync::Arc<std::sync::Mutex<Vec<crate::provider::fixtures::Request>>>;
/// The same account with a server that answers. The handler gets the method,
/// the path with its query, and the body; status 0 loses the connection.
fn online(
    handler: impl Fn(&str, &str, &Value) -> (u16, Value) + std::marker::Send + Sync + 'static,
) -> (tempfile::TempDir, Store, Log) {
    let (url, log) = crate::provider::fixtures::http(move |r| {
        let path = percent_encoding::percent_decode_str(&r.path).decode_utf8_lossy();
        let body = serde_json::from_str(&r.body).unwrap_or(Value::Null);
        let (status, answer) = handler(&r.method, &path, &body);
        (status, answer.to_string())
    });
    let (dir, s) = offline();
    let mut config = s.config("a").unwrap();
    config["testEnv"] = json!({"graph":format!("{url}/v1.0"),"authority":url});
    s.save_config("a", &config).unwrap();
    (dir, s, log)
}

#[test]
fn task_create_edited_title_before_reconciliation_still_matches_by_operation_id() {
    use std::sync::{Arc, Mutex};
    const LIST: &str = "/v1.0/me/todo/lists/L/tasks";
    // Someone else's task has the very title this one gets later.
    let tasks = Arc::new(Mutex::new(vec![
        json!({"id":"other","@odata.etag":"W/\"1\"","title":"Final"}),
    ]));
    let server = tasks.clone();
    let (_dir, s, log) = online(move |method, path, body| {
        let mut tasks = server.lock().unwrap();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        match (method, path) {
            ("POST", LIST) => {
                let mut task = body.clone();
                task["id"] = json!("made");
                task["@odata.etag"] = json!("W/\"1\"");
                tasks.push(task);
                // Saved, but the answer is lost.
                (0, Value::Null)
            }
            ("GET", LIST) => {
                assert!(query.contains("$expand=extensions"), "{query}");
                (200, json!({"value":*tasks}))
            }
            ("GET", "/v1.0/me/todo/lists/L/tasks/made") => (200, tasks[1].clone()),
            ("PATCH", "/v1.0/me/todo/lists/L/tasks/made") => {
                tasks[1]["title"] = body["title"].clone();
                tasks[1]["@odata.etag"] = json!("W/\"2\"");
                (200, tasks[1].clone())
            }
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}})),
        }
    });
    let request = |id: &str, title: &str| json!({"op":"organizer","kind":"tasks","id":id,"listId":"L","remove":false,"body":{"title":title}});
    let change = |id: &str, title: &str| {
        let change = waiting("a", "tasks", &request(id, title), &Value::Null, false).unwrap();
        s.queue_organizer(change, Some(json!({"title":title})))
            .unwrap()
    };
    let id = val(&change("", "Draft"), "/id");
    let _ = drain(&s, "a", &[OrganizerKind::Tasks]);
    assert_eq!(queue(&s)[0].state, MutationState::AwaitingReconciliation);
    change(&id, "Final");
    drain(&s, "a", &[OrganizerKind::Tasks]).unwrap();
    assert!(queue(&s).is_empty());
    let tasks = tasks.lock().unwrap();
    assert_eq!(tasks.len(), 2, "it is made once");
    assert_eq!(tasks[1]["title"], "Final");
    assert_eq!(tasks[0]["@odata.etag"], "W/\"1\"", "the other is untouched");
    assert_eq!(s.organizer_id("a", "tasks", &id).unwrap(), "made");
    let kept = s.record("a", "tasks", "made").unwrap();
    assert_eq!(kept["title"], "Final");
    assert!(kept["extensions"].is_null());
    let log = log.lock().unwrap();
    let sent = |method: &str| -> Vec<Value> {
        log.iter()
            .filter(|r| r.method == method)
            .map(|r| serde_json::from_str(&r.body).unwrap())
            .collect()
    };
    let (posts, patches) = (sent("POST"), sent("PATCH"));
    assert_eq!(posts.len(), 1);
    assert!(!patches.is_empty());
    // The create alone is marked: an edit never sends the mark again.
    assert!(posts[0]["extensions"][0]["operationId"].is_string());
    assert!(
        patches.iter().all(|p| p.get("extensions").is_none()),
        "{patches:?}"
    );
}

#[test]
fn contact_list_selects_change_key() {
    let (_dir, s, log) = online(|method, path, _| {
        if method == "GET" && path.starts_with("/v1.0/me/contacts") {
            // No tag, as some mailboxes answer: the key is all there is.
            return (
                200,
                json!({"value":[{"id":"c","changeKey":"k1","displayName":"Before"}]}),
            );
        }
        (404, json!({"error":{"code":"ErrorItemNotFound"}}))
    });
    execute(&s, "a", json!({"op":"refresh-organizer","kind":"people"})).unwrap();
    let asked = log.lock().unwrap()[0].path.clone();
    assert!(asked.contains("changeKey"), "{asked}");
    let before = s.record("a", "people", "c").unwrap();
    assert_eq!(before["changeKey"], "k1");
    // An edit made offline names that version.
    let request = json!({"id":"c","body":{"displayName":"Mine"}});
    let change = waiting("a", "people", &request, &before, false).unwrap();
    assert_eq!(change.base_revision.as_deref(), Some("W/\"k1\""));
}

/// A server of calendars and contacts that enforces versions.
#[derive(Default)]
struct Dav {
    files: std::collections::BTreeMap<String, (u32, String)>,
    down: bool,
    /// The status every write is answered with, unless it is 0.
    refuse: u16,
    /// The same for deletions alone.
    refuse_delete: u16,
}
type SharedDav = std::sync::Arc<std::sync::Mutex<Dav>>;
/// An account with a CalDAV calendar and a CardDAV address book, each with
/// two items named "Before", and its server's address.
fn dav() -> (tempfile::TempDir, Store, SharedDav, String) {
    let state = SharedDav::default();
    for id in ["edited", "deleted"] {
        let event = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\nBEGIN:VEVENT\r\nUID:{id}\r\nDTSTAMP:20270101T000000Z\r\nDTSTART:20270301T090000Z\r\nDTEND:20270301T100000Z\r\nSUMMARY:Before\r\nX-SERVER:kept\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
        let card = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{id}\r\nFN:Before\r\nEMAIL:ann@example.test\r\nX-SERVER:kept\r\nEND:VCARD\r\n");
        let files = &mut state.lock().unwrap().files;
        files.insert(format!("/home/one/{id}.ics"), (1, event));
        files.insert(format!("/book/{id}.vcf"), (1, card));
    }
    let server = state.clone();
    let (url, _) = crate::provider::fixtures::http_with_headers(move |r| {
        let mut dav = server.lock().unwrap();
        if dav.down {
            return (0, vec![], String::new());
        }
        let tag = |version: u32| format!("\"v{version}\"");
        let headers = r.headers.to_lowercase();
        let current = dav.files.get(&r.path).cloned();
        let matches = current
            .as_ref()
            .is_some_and(|(v, _)| headers.contains(&format!("if-match: {}", tag(*v))));
        let fresh = current.is_none() && headers.contains("if-none-match: *");
        if dav.refuse != 0 && matches!(r.method.as_str(), "PUT" | "DELETE") {
            if fresh && reached(dav.refuse) {
                dav.files.insert(r.path.clone(), (1, r.body.clone()));
            }
            return (dav.refuse, vec![], String::new());
        }
        if dav.refuse_delete != 0 && r.method == "DELETE" {
            return (dav.refuse_delete, vec![], String::new());
        }
        match r.method.as_str() {
            "PROPFIND" => (207, vec![], r#"<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><response><href>/home/one/</href><propstat><prop><resourcetype><c:calendar/></resourcetype><displayname>One</displayname><current-user-privilege-set><privilege><write/></privilege></current-user-privilege-set></prop><status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"#.into()),
            "REPORT" => {
                let (space, name) = if r.path.starts_with("/book/") {
                    ("carddav", "address-data")
                } else {
                    ("caldav", "calendar-data")
                };
                let rows: String = dav
                    .files
                    .iter()
                    .filter(|(path, _)| path.starts_with(r.path.as_str()))
                    .map(|(path, (version, data))| format!("<response><href>{path}</href><propstat><prop><getetag>{}</getetag><c:{name}><![CDATA[{data}]]></c:{name}></prop><status>HTTP/1.1 200 OK</status></propstat></response>", tag(*version)))
                    .collect();
                (207, vec![], format!("<multistatus xmlns=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:{space}\">{rows}</multistatus>"))
            }
            "GET" => match current {
                Some((version, data)) => (200, vec![("ETag".into(), tag(version))], data),
                None => (404, vec![], String::new()),
            },
            "PUT" if matches || fresh => {
                let version = current.map_or(1, |(v, _)| v + 1);
                dav.files.insert(r.path.clone(), (version, r.body.clone()));
                (204, vec![], String::new())
            }
            "DELETE" if matches => {
                dav.files.remove(&r.path);
                (204, vec![], String::new())
            }
            _ => (412, vec![], String::new()),
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","provider":"imap","email":"me@example.test","folders":[],
            "username":"u","password":"p","carddavUrl":format!("{url}/book/")}),
    )
    .unwrap();
    s.save_dav_settings(
        "a",
        &json!({"url":format!("{url}/home/"),"user":"u","password":"p"}),
    )
    .unwrap();
    (dir, s, state, url)
}
fn dav_round_trip(kind: OrganizerKind, place: &str, ending: &str, provider: &str) {
    let name = kind.name();
    let (dir, s, dav, url) = dav();
    execute(&s, "a", json!({"op":"refresh-organizer","kind":name})).unwrap();
    let id = |file: &str| format!("dav:{url}{place}{file}{ending}");
    let path = format!("{place}edited{ending}");
    assert_eq!(title_of(&s, name, &id("edited")).as_deref(), Some("Before"));
    let form = |id: &str, title: &str| {
        let mut form = form(name, id, title);
        if kind == OrganizerKind::Calendar {
            form["body"]["calendar"] = json!(format!("dav:{url}/home/one/"));
        }
        form
    };
    let down = |down: bool| dav.lock().unwrap().down = down;
    let stored = |path: &str| dav.lock().unwrap().files.get(path).cloned();
    // Another device's change.
    let changed_there = |from: &str, to: &str| {
        let mut dav = dav.lock().unwrap();
        let (version, data) = dav.files.get_mut(&path).unwrap();
        *version += 1;
        *data = data.replace(from, to);
    };

    down(true);
    for request in [
        form("", "New"),
        form(&id("edited"), "After"),
        json!({"op":"remove-item","kind":name,"id":id("deleted")}),
    ] {
        let answer = execute(&s, "a", request).unwrap();
        assert_eq!(answer["queued"], true, "{answer}");
    }
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    let waits = queue(&s);
    assert_eq!(waits.len(), 3);
    assert!(waits.iter().all(|m| m.provider == provider));
    assert_eq!(title_of(&s, name, &id("edited")).as_deref(), Some("After"));
    assert_eq!(title_of(&s, name, &id("deleted")), None);
    let new = waits
        .iter()
        .find(|m| m.operation == MutationKind::Create)
        .unwrap();
    assert_eq!(title_of(&s, name, &new.local_id).as_deref(), Some("New"));

    down(false);
    drain(&s, "a", &[kind]).unwrap();
    assert!(queue(&s).is_empty(), "{:?}", queue(&s));
    let made = format!("{place}{}{ending}", new.operation_id);
    assert!(stored(&made).unwrap().1.contains("New"));
    assert_eq!(
        s.organizer_id("a", name, &new.local_id).unwrap(),
        format!("dav:{url}{made}")
    );
    let edited = stored(&path).unwrap().1;
    assert!(edited.contains("After") && edited.contains("X-SERVER:kept"));
    assert!(stored(&format!("{place}deleted{ending}")).is_none());

    // The item changes on both sides.
    down(true);
    let answer = execute(&s, "a", form(&id("edited"), "Mine")).unwrap();
    assert_eq!(answer["queued"], true);
    changed_there("After", "Theirs");
    down(false);
    drain(&s, "a", &[kind]).unwrap();
    let kept = s.organizer_conflicts("a").unwrap().remove(0);
    let shown = |v: Option<Value>| val(&v.unwrap(), &format!("/{}", titled(name)));
    assert_eq!(
        (shown(kept.local), shown(kept.server)),
        ("Mine".into(), "Theirs".into())
    );
    assert!(stored(&path).unwrap().1.contains("Theirs"));
    // Kept, but the server's changes once more before it is sent: it refuses the write.
    let choose = |choice| {
        s.resolve_organizer("a", &kept.operation_id, choice)
            .unwrap()
    };
    choose(Resolution::Local);
    changed_there("Theirs", "Later");
    drain(&s, "a", &[kind]).unwrap();
    let again = s.organizer_conflicts("a").unwrap().remove(0);
    assert_eq!(shown(again.server), "Later");
    assert!(stored(&path).unwrap().1.contains("Later"));
    choose(Resolution::Local);
    drain(&s, "a", &[kind]).unwrap();
    assert!(queue(&s).is_empty(), "{:?}", queue(&s));
    let edited = stored(&path).unwrap().1;
    assert!(edited.contains("Mine") && edited.contains("X-SERVER:kept"));
    assert_eq!(title_of(&s, name, &id("edited")).as_deref(), Some("Mine"));
}

#[test]
fn caldav_offline_crud_and_412_conflict_round_trip() {
    dav_round_trip(OrganizerKind::Calendar, "/home/one/", ".ics", "caldav");
}

#[test]
fn carddav_offline_crud_and_412_conflict_round_trip() {
    dav_round_trip(OrganizerKind::People, "/book/", ".vcf", "carddav");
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

#[test]
fn deleting_primary_before_merge_syncs_restores_duplicate_and_never_deletes_it() {
    let remove = |s: &Store, id: &str| {
        execute(s, "a", json!({"op":"remove-item","kind":"people","id":id})).unwrap()
    };
    // Made here and never sent: nothing of either contact goes out.
    let (_dir, s) = offline();
    let made = created(&s, "people", "Ann", false);
    let contact = json!({"id":"2","@odata.etag":"W/\"1\"","displayName":"Ann","emailAddresses":[{"address":"ann@example.test"}]});
    s.save_item("a", "people", contact).unwrap();
    let primary = s.record("a", "people", &made.local_id).unwrap();
    let source = s.record("a", "people", "2").unwrap();
    let contact = crate::contacts::merge_records(&primary, &source);
    let body =
        json!({"id":made.local_id,"contact":contact,"mergePrimary":primary,"mergeSource":source});
    execute(&s, "a", json!({"op":"item","kind":"people","body":body})).unwrap();
    let [keep, delete] = queue(&s).try_into().unwrap();
    assert_eq!(delete.depends_on, Some(keep.operation_id));
    assert_eq!(title_of(&s, "people", "2"), None);
    remove(&s, &made.local_id);
    assert!(queue(&s).is_empty());
    assert_eq!(title_of(&s, "people", &made.local_id), None);
    assert_eq!(s.record("a", "people", "2").unwrap(), source);
    assert!(round(&s, NOW, |_| json!({"ok":true})).is_empty());
    assert_eq!(s.record("a", "people", "2").unwrap(), source);

    // On the server: only the contact the user deleted is deleted there.
    let (_dir, s, [primary, source]) = merged_offline();
    remove(&s, "1");
    let left: Vec<_> = queue(&s)
        .into_iter()
        .map(|m| (m.operation, m.local_id))
        .collect();
    assert_eq!(left, [(MutationKind::Delete, "1".to_owned())]);
    assert_eq!(s.record("a", "people", "2").unwrap(), source);
    let asked = round(&s, NOW, |r| {
        if r["current"] == true {
            json!({"item":primary})
        } else {
            json!({"ok":true})
        }
    });
    assert!(asked.iter().any(|r| r["remove"] == true && r["id"] == "1"));
    assert!(asked.iter().all(|r| r["id"] == "1"), "{asked:?}");
    assert!(queue(&s).is_empty());
    assert_eq!(title_of(&s, "people", "1"), None);
    assert_eq!(s.record("a", "people", "2").unwrap(), source);
}

#[test]
fn missing_prerequisite_never_unblocks_explicit_dependency() {
    let (_dir, s) = offline();
    let before = item("people", "2", "Ann");
    s.save_item("a", "people", before.clone()).unwrap();
    let request = json!({"id":"2","remove":true});
    let mut change = waiting("a", "people", &request, &before, false).unwrap();
    change.depends_on = Some("missing-op".into());
    s.queue_organizer(change, None).unwrap();
    let kept = queue(&s);
    assert_eq!(kept.len(), 1);
    let due = s.organizer_due("a", OrganizerKind::People, NOW).unwrap();
    assert!(due.is_empty(), "{due:?}");
    let begun = s.begin_organizer("a", kept[0].sequence, NOW).unwrap();
    assert!(begun.is_none(), "{begun:?}");
    assert!(round(&s, NOW, |_| json!({"ok":true})).is_empty());
    assert_eq!(queue(&s), kept);
}

#[test]
fn begin_organizer_rejects_newly_dependent_or_deferred_mutation() {
    let (_dir, s) = offline();
    let due = |id: &str| {
        s.organizer_due("a", OrganizerKind::People, NOW)
            .unwrap()
            .iter()
            .any(|m| m.local_id == id)
    };
    // Found due, then merged into another contact before it was sent.
    let first = item("people", "1", "Ann");
    s.save_item("a", "people", first.clone()).unwrap();
    let source = edited(&s, "people", "2", "Ann B");
    assert!(due("2"));
    let duplicate = s.record("a", "people", "2").unwrap();
    let merged = json!({"id":"1","body":{"displayName":"Ann B"}});
    let keep = waiting("a", "people", &merged, &first, false).unwrap();
    let delete = json!({"id":"2","remove":true,"merged":true});
    let delete = waiting("a", "people", &delete, &duplicate, false).unwrap();
    s.queue_contact_merge(keep, item("people", "1", "Ann B"), delete, &duplicate)
        .unwrap();
    let of = |id: &str| queue(&s).into_iter().find(|m| m.local_id == id).unwrap();
    let (primary, dependent) = (of("1"), of("2"));
    assert_eq!(dependent.sequence, source.sequence);
    assert_eq!(dependent.depends_on, Some(primary.operation_id.clone()));
    let begin = |m: &OrganizerMutation, now: i64| s.begin_organizer("a", m.sequence, now).unwrap();
    assert!(begin(&dependent, NOW).is_none());
    assert_eq!(of("2"), dependent, "it is as it was");
    // The server has the merge: now the duplicate may go.
    begin(&primary, NOW).unwrap();
    let saved = versioned(item("people", "1", "Ann B"), "2");
    s.acknowledge_organizer("a", primary.sequence, Some(&saved))
        .unwrap();
    assert!(due("2"));
    let begun = begin(&dependent, NOW).unwrap();
    assert_eq!(
        (begun.operation, begun.depends_on),
        (MutationKind::Delete, None)
    );
    assert_eq!(of("2").state, MutationState::InFlight);
    assert_eq!(of("2").attempts, dependent.attempts + 1);

    // Found due, then told to wait.
    let later = edited(&s, "people", "3", "Bea");
    assert!(due("3"));
    s.defer_organizer("a", later.sequence, MutationState::Pending, Some(NOW + 60))
        .unwrap();
    let deferred = of("3");
    assert!(begin(&later, NOW).is_none());
    assert_eq!(of("3"), deferred, "it is as it was");
    assert!(begin(&later, NOW + 60).is_some());
}

const TRANSIENT: [u16; 6] = [408, 429, 500, 502, 503, 504];
const REFUSALS: [u16; 3] = [400, 403, 404];
/// Whether a write refused with this status may have been carried out. The
/// servers here do carry out a create then, and only lose the answer.
fn reached(status: u16) -> bool {
    status == 408 || status >= 500
}
/// Adds, edits and deletes an item while the server answers every write with
/// `status`, and checks what is kept here.
fn write_against(s: &Store, kind: &str, status: u16, requests: [Value; 3], ids: [&str; 2]) {
    let [edited, deleted] = ids;
    let told = format!("{kind} {status}");
    let stored = || {
        (
            ids.map(|id| s.record_if_present("a", kind, id).unwrap()),
            s.items("a", kind, "", 0, &|| false).unwrap().len(),
        )
    };
    let before = stored();
    let answers = requests.map(|request| execute(s, "a", request));
    let left: Vec<_> = queue(s)
        .into_iter()
        .filter(|m| m.collection.name() == kind)
        .collect();
    if REFUSALS.contains(&status) {
        assert!(answers.iter().all(Result::is_err), "{told}: {answers:?}");
        assert!(left.is_empty(), "{told}");
        assert_eq!(stored(), before, "{told}");
        return;
    }
    for answer in answers {
        assert_eq!(answer.unwrap()["queued"], true, "{told}");
    }
    let operations: Vec<_> = left.iter().map(|m| m.operation).collect();
    assert_eq!(
        operations,
        [
            MutationKind::Create,
            MutationKind::Update,
            MutationKind::Delete
        ],
        "{told}"
    );
    let state = if reached(status) {
        MutationState::AwaitingReconciliation
    } else {
        MutationState::Pending
    };
    assert!(left.iter().all(|m| m.state == state), "{told}: {left:?}");
    assert_eq!(
        title_of(s, kind, &left[0].local_id).as_deref(),
        Some("New"),
        "{told}"
    );
    assert_eq!(title_of(s, kind, edited).as_deref(), Some("After"));
    assert_eq!(title_of(s, kind, deleted), None, "{told}");
}

#[test]
fn transient_http_errors_queue_initial_organizer_writes_while_4xx_refusals_fail() {
    for status in TRANSIENT.into_iter().chain(REFUSALS) {
        dav_writes_against(status);
        graph_writes_against(status);
    }
}
fn dav_writes_against(status: u16) {
    let (_dir, s, dav, url) = dav();
    let kinds = [
        (OrganizerKind::Calendar, "/home/one/", ".ics"),
        (OrganizerKind::People, "/book/", ".vcf"),
    ];
    for (kind, place, ending) in kinds {
        let name = kind.name();
        dav.lock().unwrap().refuse = 0;
        execute(&s, "a", json!({"op":"refresh-organizer","kind":name})).unwrap();
        let [edited, deleted] =
            ["edited", "deleted"].map(|file| format!("dav:{url}{place}{file}{ending}"));
        let form = |id: &str, title: &str| {
            let mut form = form(name, id, title);
            if kind == OrganizerKind::Calendar {
                form["body"]["calendar"] = json!(format!("dav:{url}/home/one/"));
            }
            form
        };
        dav.lock().unwrap().refuse = status;
        write_against(
            &s,
            name,
            status,
            [
                form("", "New"),
                form(&edited, "After"),
                json!({"op":"remove-item","kind":name,"id":deleted}),
            ],
            [&edited, &deleted],
        );
        dav.lock().unwrap().refuse = 0;
        drain(&s, "a", &[kind]).unwrap();
        assert!(queue(&s).is_empty(), "{name} {status}: {:?}", queue(&s));
        let dav = dav.lock().unwrap();
        let there = |text: &str| {
            dav.files
                .iter()
                .filter(|(path, (_, data))| path.starts_with(place) && data.contains(text))
                .count()
        };
        let sent = usize::from(TRANSIENT.contains(&status));
        assert_eq!(there("New"), sent, "{name} {status}: made once, or never");
        assert_eq!(there("After"), sent, "{name} {status}");
        assert_eq!(there("Before"), 2 - 2 * sent, "{name} {status}");
    }
}
/// What Microsoft has, by path, and the status it answers every write with,
/// unless that is 0.
#[derive(Default)]
struct There {
    items: std::collections::BTreeMap<String, Value>,
    refuse: u16,
}
fn graph_writes_against(status: u16) {
    const CONTACTS: &str = "/v1.0/me/contacts";
    const LIST: &str = "/v1.0/me/todo/lists/L/tasks";
    let kinds = [
        (OrganizerKind::People, CONTACTS),
        (OrganizerKind::Tasks, LIST),
    ];
    let there = std::sync::Arc::new(std::sync::Mutex::new(There::default()));
    for (kind, place) in kinds {
        for id in ["edited", "deleted"] {
            let path = format!("{place}/{id}");
            let before = item(kind.name(), id, "Before");
            there.lock().unwrap().items.insert(path, before);
        }
    }
    let server = there.clone();
    let (_dir, s, _log) = online(move |method, path, body| {
        let mut there = server.lock().unwrap();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let refuse = there.refuse;
        if method != "GET" && refuse != 0 && !(method == "POST" && reached(refuse)) {
            return (refuse, json!({"error":{"code":"Refused"}}));
        }
        match method {
            "GET" if path == "/v1.0/me/todo/lists" => (
                200,
                json!({"value":[{"id":"L","displayName":"Tasks","wellknownListName":"defaultList"}]}),
            ),
            "GET" if path == CONTACTS || path == LIST => {
                let found: Vec<_> = there
                    .items
                    .iter()
                    .filter(|(at, _)| at.starts_with(path))
                    .map(|(_, item)| item)
                    // Contacts are asked for by the change that made them.
                    .filter(|item| {
                        path == LIST
                            || item["singleValueExtendedProperties"][0]["value"]
                                .as_str()
                                .is_some_and(|made_by| query.contains(made_by))
                    })
                    .collect();
                (200, json!({"value":found}))
            }
            "POST" => {
                let id = format!("made-{}", there.items.len());
                let mut made = body.clone();
                made["id"] = json!(id);
                made["@odata.etag"] = json!("W/\"1\"");
                there.items.insert(format!("{path}/{id}"), made.clone());
                if refuse != 0 {
                    return (refuse, json!({"error":{"code":"Refused"}}));
                }
                (201, made)
            }
            "GET" => match there.items.get(path) {
                Some(item) => (200, item.clone()),
                None => (404, json!({"error":{"code":"ErrorItemNotFound"}})),
            },
            "PATCH" => {
                let item = there.items.get_mut(path).unwrap();
                for (field, value) in body.as_object().unwrap() {
                    item[field.as_str()] = value.clone();
                }
                item["@odata.etag"] = json!("W/\"2\"");
                (200, item.clone())
            }
            _ => {
                there.items.remove(path);
                (200, json!({}))
            }
        }
    });
    for (kind, place) in kinds {
        let name = kind.name();
        for id in ["edited", "deleted"] {
            s.save_item("a", name, item(name, id, "Before")).unwrap();
        }
        there.lock().unwrap().refuse = status;
        write_against(
            &s,
            name,
            status,
            [
                form(name, "", "New"),
                form(name, "edited", "After"),
                json!({"op":"remove-item","kind":name,"id":"deleted"}),
            ],
            ["edited", "deleted"],
        );
        there.lock().unwrap().refuse = 0;
        drain(&s, "a", &[kind]).unwrap();
        assert!(queue(&s).is_empty(), "{name} {status}: {:?}", queue(&s));
        let there = there.lock().unwrap();
        let mut titles: Vec<_> = there
            .items
            .iter()
            .filter(|(path, _)| path.starts_with(place))
            .map(|(_, item)| val(item, &format!("/{}", titled(name))))
            .collect();
        titles.sort();
        let expected = if TRANSIENT.contains(&status) {
            ["After", "New"]
        } else {
            ["Before", "Before"]
        };
        assert_eq!(titles, expected, "{name} {status}");
    }
}

#[test]
fn categories_of_an_event_wait_for_a_busy_server_but_not_after_a_refusal() {
    use std::sync::{Arc, Mutex};
    for (status, queued) in [(503, true), (429, true), (403, false)] {
        let refuse = Arc::new(Mutex::new(status));
        let event = Arc::new(Mutex::new(item("calendar", "e", "Lunch")));
        let (asked, server) = (refuse.clone(), event.clone());
        let (_dir, s, _log) = online(move |method, _, body| {
            let mut event = server.lock().unwrap();
            let refuse = *asked.lock().unwrap();
            if method == "PATCH" && refuse != 0 {
                return (refuse, json!({"error":{"code":"Refused"}}));
            }
            if method == "PATCH" {
                event["categories"] = body["categories"].clone();
                event["@odata.etag"] = json!("W/\"2\"");
            }
            (200, event.clone())
        });
        let before = item("calendar", "e", "Lunch");
        s.save_item("a", "calendar", before).unwrap();
        let before = s.record("a", "calendar", "e").unwrap();
        let change =
            json!({"op":"event-categories","body":{"id":"e","type":"categorize","value":"Red"}});
        let answer = execute(&s, "a", change);
        let left = queue(&s);
        if !queued {
            assert!(answer.is_err(), "{status}");
            assert!(left.is_empty(), "{status}");
            assert_eq!(s.record("a", "calendar", "e").unwrap(), before);
            continue;
        }
        assert_eq!(answer.unwrap()["queued"], true, "{status}");
        let state = if reached(status) {
            MutationState::AwaitingReconciliation
        } else {
            MutationState::Pending
        };
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].state, state, "{status}");
        *refuse.lock().unwrap() = 0;
        drain(&s, "a", &[OrganizerKind::Calendar]).unwrap();
        assert!(queue(&s).is_empty(), "{status}");
        assert_eq!(event.lock().unwrap()["categories"], json!(["Red"]));
    }
}

#[test]
fn a_carddav_merge_keeps_the_duplicate_in_line_until_the_server_deletes_it() {
    const KEEP: &str = "/book/edited.vcf";
    const DUPLICATE: &str = "/book/deleted.vcf";
    for (status, state) in [
        (429, MutationState::Pending),
        (503, MutationState::AwaitingReconciliation),
        (403, MutationState::Blocked),
    ] {
        let (_dir, s, dav, url) = dav();
        // Only the duplicate has this address.
        let there = |path: &str| dav.lock().unwrap().files.get(path).cloned();
        let (_, card) = there(DUPLICATE).unwrap();
        let card = card.replace("ann@example.test", "ann.b@example.test");
        dav.lock()
            .unwrap()
            .files
            .insert(DUPLICATE.into(), (1, card));
        execute(&s, "a", json!({"op":"refresh-organizer","kind":"people"})).unwrap();
        let ids = [KEEP, DUPLICATE].map(|path| format!("dav:{url}{path}"));
        let both = ids
            .each_ref()
            .map(|id| s.record("a", "people", id).unwrap());
        let contact = crate::contacts::merge_records(
            &crate::contacts::hydrated(&both[0]),
            &crate::contacts::hydrated(&both[1]),
        );
        let body =
            json!({"id":ids[0],"contact":contact,"mergePrimary":both[0],"mergeSource":both[1]});
        dav.lock().unwrap().down = true;
        let answer = execute(&s, "a", json!({"op":"item","kind":"people","body":body})).unwrap();
        assert_eq!(answer["queued"], true, "{answer}");
        dav.lock().unwrap().down = false;

        // The merged contact is saved, but its duplicate is not deleted yet.
        dav.lock().unwrap().refuse_delete = status;
        let replay = |now: i64| {
            drain_with(&s, "a", &[OrganizerKind::People], now, &mut |request| {
                call_value(&s, &s.config("a")?, request)
            })
            .unwrap()
        };
        replay(NOW);
        let kept = there(KEEP).unwrap().1;
        assert!(kept.contains("ann@example.test") && kept.contains("ann.b@example.test"));
        assert!(there(DUPLICATE).is_some(), "{status}");
        let [delete] = queue(&s).try_into().unwrap();
        assert_eq!(delete.operation, MutationKind::Delete, "{status}");
        assert_eq!((&delete.local_id, delete.state), (&ids[1], state));
        assert_eq!(delete.depends_on, None);
        assert!(
            delete.retry_after.is_some_and(|at| at > NOW),
            "{status}: {:?}",
            delete.retry_after
        );
        assert_eq!(title_of(&s, "people", &ids[1]), None);

        // It is not tried again before its time, and then it goes.
        dav.lock().unwrap().refuse_delete = 0;
        replay(NOW);
        assert!(there(DUPLICATE).is_some(), "{status}");
        assert_eq!(queue(&s).len(), 1, "{status}");
        replay(NOW + 86400);
        assert!(there(DUPLICATE).is_none(), "{status}");
        assert!(there(KEEP).is_some());
        assert!(queue(&s).is_empty(), "{status}: {:?}", queue(&s));
        assert_eq!(title_of(&s, "people", &ids[1]), None);
    }
}

#[test]
fn a_refused_deletion_is_never_taken_for_done() {
    for (refused, status, state) in [
        ("rejected", 503, MutationState::AwaitingReconciliation),
        ("rejected", 403, MutationState::Blocked),
        ("changed", 200, MutationState::AwaitingReconciliation),
    ] {
        let (_dir, s, both) = merged_offline();
        let server = |r: &Value, deletion: Value| {
            if r["current"] == true {
                return json!({"item":both[usize::from(r["id"] == "2")]});
            }
            if r["remove"] == true {
                return deletion;
            }
            let mut saved = r["body"].clone();
            saved["id"] = r["id"].clone();
            versioned(saved, "2")
        };
        round(&s, NOW, |r| {
            server(r, json!({"refused":refused,"status":status}))
        });
        let [delete] = queue(&s).try_into().unwrap();
        assert_eq!(
            (delete.local_id.as_str(), delete.state),
            ("2", state),
            "{refused} {status}"
        );
        assert!(delete.retry_after.is_some_and(|at| at > NOW));
        round(&s, NOW + 86400, |r| server(r, json!({"ok":true})));
        assert!(queue(&s).is_empty(), "{refused} {status}");
    }
}

use crate::provider::todo_fixture::{step, task, told, Todo};
type SharedTodo = std::sync::Arc<std::sync::Mutex<Todo>>;
/// The account with this Microsoft To Do list, read once.
fn with_todo(todo: Todo) -> (tempfile::TempDir, Store, Log, SharedTodo) {
    let there = SharedTodo::new(std::sync::Mutex::new(todo));
    let server = there.clone();
    let (dir, s, log) = online(move |method, path, body| {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let path = path.strip_prefix("/v1.0").unwrap_or(path);
        server.lock().unwrap().answer(method, path, query, body)
    });
    refresh_organizer(&s, "a", "tasks").unwrap();
    (dir, s, log, there)
}
/// Runs `work` while the account's server can't be reached.
fn unplugged(s: &Store, work: impl FnOnce()) {
    let config = s.config("a").unwrap();
    let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let mut cut = config.clone();
    cut["testEnv"] = json!({"graph":format!("{url}/v1.0"),"authority":url});
    s.save_config("a", &cut).unwrap();
    work();
    s.save_config("a", &config).unwrap();
}
/// The task form saved with these steps, "x " before those done.
fn task_form(id: &str, title: &str, steps: &[&str]) -> Value {
    let steps: Vec<_> = steps
        .iter()
        .map(|s| json!({"title":s.strip_prefix("x ").unwrap_or(s),"done":s.starts_with("x ")}))
        .collect();
    let mut body = json!({"title":title,"due":"",
        "details":{"steps":steps,"repeat":"None","listName":"Tasks"}});
    if !id.is_empty() {
        body["id"] = json!(id);
    }
    json!({"op":"item","kind":"tasks","body":body})
}
/// Sends what is due at `now` to the account's own server.
fn sync_at(s: &Store, now: i64) {
    drain_with(s, "a", &[OrganizerKind::Tasks], now, &mut |request| {
        call_value(s, &s.config("a")?, request)
    })
    .unwrap();
}
fn steps_of(s: &Store, id: &str) -> Vec<String> {
    told(&s.record("a", "tasks", id).unwrap()["steps"])
}
/// Requests that write, as "METHOD last-part-of-the-path".
fn sent(log: &Log) -> Vec<String> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| format!("{} {}", r.method, r.path.rsplit('/').next().unwrap()))
        .collect()
}
fn trip() -> Todo {
    Todo::with(vec![task(
        "t",
        "Trip",
        vec![step("a", "Book", false, 1), step("b", "Pack", false, 2)],
    )])
}

#[test]
fn a_saved_task_sends_only_the_steps_that_changed() {
    let (_dir, s, log, there) = with_todo(trip());
    assert_eq!(steps_of(&s, "t"), ["Book", "Pack"]);
    // The same steps: none is sent.
    execute(&s, "a", task_form("t", "Voyage", &["Book", "Pack"])).unwrap();
    assert_eq!(sent(&log), ["PATCH t"]);
    assert_eq!(steps_of(&s, "t"), ["Book", "Pack"]);
    // Ticked, renamed in its place, and one more.
    log.lock().unwrap().clear();
    execute(
        &s,
        "a",
        task_form("t", "Voyage", &["x Book", "Pack bags", "Pay"]),
    )
    .unwrap();
    assert_eq!(
        sent(&log),
        ["PATCH t", "PATCH a", "PATCH b", "POST checklistItems"]
    );
    assert_eq!(
        there.lock().unwrap().steps("t"),
        ["x Book", "Pack bags", "Pay"]
    );
    assert_eq!(steps_of(&s, "t"), ["x Book", "Pack bags", "Pay"]);
    // Completing it keeps them, here and there.
    let done = json!({"op":"item","kind":"tasks","body":{"id":"t","title":"Voyage","keepDue":true,"done":true}});
    execute(&s, "a", done).unwrap();
    assert_eq!(steps_of(&s, "t"), ["x Book", "Pack bags", "Pay"]);
    assert_eq!(
        there.lock().unwrap().steps("t"),
        ["x Book", "Pack bags", "Pay"]
    );
    assert!(queue(&s).is_empty());
}

#[test]
fn steps_edited_offline_join_those_added_elsewhere() {
    let (_dir, s, _, there) = with_todo(trip());
    unplugged(&s, || {
        let answer = execute(&s, "a", task_form("t", "Trip", &["x Book", "Pack", "Pay"])).unwrap();
        assert_eq!(answer["queued"], true, "{answer}");
        // A second edit before the connection is back.
        execute(&s, "a", task_form("t", "Trip", &["x Book", "Pay"])).unwrap();
        execute(&s, "a", task_form("", "New", &["First", "x Second"])).unwrap();
    });
    assert_eq!(steps_of(&s, "t"), ["x Book", "Pay"]);
    {
        // A phone added a step meanwhile, which makes a new version of the task.
        let mut there = there.lock().unwrap();
        let steps = there.tasks[0]["checklistItems"].as_array_mut().unwrap();
        steps.push(step("phone", "Call", false, 3));
        there.tasks[0]["@odata.etag"] = json!("W/\"9\"");
    }
    sync_at(&s, Utc::now().timestamp());
    assert!(queue(&s).is_empty(), "{:?}", queue(&s));
    let there = there.lock().unwrap();
    assert_eq!(there.steps("t"), ["x Book", "Call", "Pay"]);
    let mut here = steps_of(&s, "t");
    here.sort();
    assert_eq!(here, ["Call", "Pay", "x Book"]);
    assert_eq!(there.tasks.len(), 2);
    let made = val(&there.tasks[1], "/id");
    assert_eq!(there.steps(&made), ["First", "x Second"]);
    assert_eq!(steps_of(&s, &made), ["First", "x Second"]);
}

#[test]
fn steps_a_busy_server_did_not_take_go_later_and_once() {
    let mut busy = Todo::default();
    busy.refuse_steps = 503;
    let (_dir, s, log, there) = with_todo(busy);
    execute(&s, "a", task_form("", "Trip", &["Book", "x Pay"])).unwrap();
    let id = val(&there.lock().unwrap().tasks[0], "/id");
    assert_eq!(
        steps_of(&s, &id),
        ["Book", "x Pay"],
        "nothing typed is lost"
    );
    let [waits] = queue(&s).try_into().unwrap();
    assert_eq!(
        (waits.operation, waits.local_id.as_str()),
        (MutationKind::Update, id.as_str())
    );
    assert!(waits.retry_after.is_some());
    there.lock().unwrap().refuse_steps = 0;
    let later = Utc::now().timestamp() + 7200;
    sync_at(&s, later);
    sync_at(&s, later + 7200);
    assert!(queue(&s).is_empty(), "{:?}", queue(&s));
    assert_eq!(
        there.lock().unwrap().tasks.len(),
        1,
        "the task is made once"
    );
    assert_eq!(there.lock().unwrap().steps(&id), ["Book", "x Pay"]);
    let posts = sent(&log).iter().filter(|r| *r == "POST tasks").count();
    assert_eq!(posts, 1);
    assert!(s.record("a", "tasks", &id).unwrap()["steps"][0]["id"].is_string());
}

#[test]
fn steps_microsoft_refuses_stay_here_and_do_not_hold_up_the_task() {
    let (_dir, s, _, there) = with_todo(trip());
    there.lock().unwrap().refuse_steps = 403;
    let answer = execute(&s, "a", task_form("t", "Voyage", &["Book", "Pack", "Pay"])).unwrap();
    assert!(answer["note"].is_string(), "the user is told: {answer}");
    assert_eq!(there.lock().unwrap().tasks[0]["title"], "Voyage");
    assert!(queue(&s).is_empty(), "{:?}", queue(&s));
    assert_eq!(steps_of(&s, "t"), ["Book", "Pack", "Pay"]);
    refresh_organizer(&s, "a", "tasks").unwrap();
    assert_eq!(steps_of(&s, "t"), ["Book", "Pack", "Pay"]);
}

#[test]
fn a_lost_answer_to_an_edit_with_steps_is_no_conflict() {
    let (_dir, s, _, there) = with_todo(trip());
    there.lock().unwrap().lose_edit = true;
    execute(&s, "a", task_form("t", "Voyage", &["x Book", "Pack"])).unwrap();
    sync_at(&s, Utc::now().timestamp() + 7200);
    assert!(queue(&s).is_empty(), "{:?}", queue(&s));
    let there = there.lock().unwrap();
    assert_eq!(there.tasks[0]["title"], "Voyage");
    assert_eq!(there.steps("t"), ["x Book", "Pack"]);
    assert_eq!(steps_of(&s, "t"), ["x Book", "Pack"]);
}

#[test]
fn a_refresh_brings_steps_from_the_server_and_keeps_those_only_here() {
    let (_dir, s, _, there) = with_todo(Todo::with(vec![task(
        "t",
        "Trip",
        vec![step("a", "Book", false, 1), step("b", "Pack", true, 2)],
    )]));
    let mut kept = s.record("a", "tasks", "t").unwrap();
    // From before steps were synced, in an order of their own, one of them
    // since deleted on another device.
    kept["steps"] = json!([{"title":"Old note","done":true},{"id":"b","title":"Pack","done":false},
        {"id":"gone","title":"Gone","done":false}]);
    s.save_item("a", "tasks", kept).unwrap();
    refresh_organizer(&s, "a", "tasks").unwrap();
    assert_eq!(steps_of(&s, "t"), ["x Old note", "x Pack", "Book"]);
    // A mailbox that can't tell its steps takes none away.
    there.lock().unwrap().old_tenant = true;
    refresh_organizer(&s, "a", "tasks").unwrap();
    assert_eq!(steps_of(&s, "t"), ["x Old note", "x Pack", "Book"]);
}

/// The task form as `task_form`, opened while its task had the steps `shown`.
fn open_form(id: &str, title: &str, shown: &Value, steps: &[&str]) -> Value {
    let mut form = task_form(id, title, steps);
    form["body"]["details"]["baseSteps"] = shown.clone();
    form
}
/// Someone else's change to the task `t`: a new version of it.
fn on_a_phone(there: &SharedTodo, change: impl FnOnce(&mut Vec<Value>)) {
    let mut there = there.lock().unwrap();
    let task = &mut there.tasks[0];
    change(task["checklistItems"].as_array_mut().unwrap());
    let tag = val(task, "/@odata.etag");
    let now: u32 = tag
        .trim_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap();
    task["@odata.etag"] = json!(format!("W/\"{}\"", now + 100));
}

#[test]
fn a_lost_create_found_without_its_steps_still_sends_them() {
    let (_dir, s) = offline();
    let steps = json!([{"title":"Book","done":true}]);
    let body = json!({"title":"Trip","steps":steps});
    let request =
        json!({"op":"organizer","kind":"tasks","id":"","listId":"L","remove":false,"body":body});
    s.queue_organizer(
        waiting("a", "tasks", &request, &Value::Null, true).unwrap(),
        Some(body),
    )
    .unwrap();
    let asked = round(&s, NOW, |request| {
        let mut there = item("tasks", "server", "Trip");
        if request["probe"] == true {
            // A mailbox that can't tell the steps: they are unknown, not there.
            return json!({"item":there});
        }
        there["steps"] = json!([{"id":"n","title":"Book","done":true}]);
        there
    });
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!(asked[1]["id"], "server");
    assert_eq!(asked[1]["body"], json!({"steps":steps}), "the steps alone");
    assert!(queue(&s).is_empty(), "{:?}", queue(&s));
    let kept = s.record("a", "tasks", "server").unwrap();
    assert_eq!(kept["steps"][0]["id"], "n");
}

#[test]
fn a_lost_edit_found_without_its_steps_still_sends_them() {
    let (_dir, s) = offline();
    let mut before = item("tasks", "t", "Before");
    before["steps"] = json!([{"id":"a","title":"Book","done":false}]);
    s.save_item("a", "tasks", before.clone()).unwrap();
    let steps = json!([{"id":"a","title":"Book","done":true}]);
    let body = json!({"title":"After","steps":steps});
    let request =
        json!({"op":"organizer","kind":"tasks","id":"t","listId":"L","remove":false,"body":body});
    let mut shown = before.clone();
    shown["title"] = json!("After");
    shown["steps"] = steps.clone();
    s.queue_organizer(
        waiting("a", "tasks", &request, &before, true).unwrap(),
        Some(shown),
    )
    .unwrap();
    let asked = round(&s, NOW, |request| {
        let mut there = versioned(item("tasks", "t", "After"), "2");
        if request["current"] == true {
            return json!({"item":there});
        }
        there["steps"] = steps.clone();
        there
    });
    let last = asked.last().unwrap();
    assert_eq!(last["body"], json!({"steps":steps}), "{asked:?}");
    assert_eq!(last["base"]["steps"], before["steps"]);
    assert!(queue(&s).is_empty(), "{:?}", queue(&s));
    assert_eq!(steps_of(&s, "t"), ["x Book"]);
}

#[test]
fn a_step_synced_while_the_form_was_open_is_not_deleted() {
    for away in [false, true] {
        let (_dir, s, log, there) = with_todo(trip());
        let shown = s.record("a", "tasks", "t").unwrap()["steps"].clone();
        on_a_phone(&there, |steps| {
            steps.push(step("phone", "Call", false, 3));
        });
        refresh_organizer(&s, "a", "tasks").unwrap();
        assert_eq!(steps_of(&s, "t"), ["Book", "Pack", "Call"]);
        // The form still has the two steps it opened with: one is ticked, the
        // other taken away.
        let save = open_form("t", "Trip", &shown, &["x Book"]);
        if away {
            unplugged(&s, || {
                execute(&s, "a", save).unwrap();
            });
            assert_eq!(steps_of(&s, "t"), ["x Book", "Call"], "shown at once");
            sync_at(&s, Utc::now().timestamp());
        } else {
            execute(&s, "a", save).unwrap();
        }
        assert!(queue(&s).is_empty(), "{:?}", queue(&s));
        assert_eq!(
            there.lock().unwrap().steps("t"),
            ["x Book", "Call"],
            "{away}"
        );
        assert_eq!(steps_of(&s, "t"), ["x Book", "Call"], "{away}");
        assert!(!sent(&log).contains(&"DELETE phone".to_owned()));
    }
}

#[test]
fn a_task_opened_before_its_steps_were_known_loses_none() {
    let (_dir, s, _, there) = with_todo(trip());
    execute(&s, "a", open_form("t", "Voyage", &json!([]), &["Pay"])).unwrap();
    assert_eq!(there.lock().unwrap().steps("t"), ["Book", "Pack", "Pay"]);
    let mut here = steps_of(&s, "t");
    here.sort();
    assert_eq!(here, ["Book", "Pack", "Pay"]);
}

#[test]
fn refused_changes_to_steps_outlast_a_refresh_until_they_are_taken() {
    let (_dir, s, _, there) = with_todo(trip());
    there.lock().unwrap().refuse_steps = 403;
    // One step renamed and ticked, the other deleted.
    let answer = execute(&s, "a", task_form("t", "Trip", &["x Book tickets"])).unwrap();
    assert!(answer["note"].is_string(), "the user is told: {answer}");
    on_a_phone(&there, |steps| {
        steps.push(step("phone", "Call", false, 3));
    });
    for _ in 0..2 {
        refresh_organizer(&s, "a", "tasks").unwrap();
        assert_eq!(steps_of(&s, "t"), ["x Book tickets", "Call"]);
    }
    assert_eq!(there.lock().unwrap().steps("t"), ["Book", "Pack", "Call"]);
    // The next change takes everything along.
    there.lock().unwrap().refuse_steps = 0;
    let shown = s.record("a", "tasks", "t").unwrap()["steps"].clone();
    let form = open_form("t", "Trip", &shown, &["x Book tickets", "x Call"]);
    execute(&s, "a", form).unwrap();
    assert_eq!(
        there.lock().unwrap().steps("t"),
        ["x Book tickets", "x Call"]
    );
    assert_eq!(steps_of(&s, "t"), ["x Book tickets", "x Call"]);
    // From here on the server's word counts again.
    on_a_phone(&there, |steps| {
        steps[0]["displayName"] = json!("Book seats");
    });
    refresh_organizer(&s, "a", "tasks").unwrap();
    assert_eq!(steps_of(&s, "t"), ["x Book seats", "x Call"]);
}

#[test]
fn refused_steps_of_one_name_stay_apart_from_one_added_elsewhere() {
    for (ours, all) in [
        // One alone must be the one that is there now.
        (vec!["Milk"], vec!["Milk"]),
        (vec!["Milk", "Milk"], vec!["Milk", "Milk", "Milk"]),
    ] {
        let (_dir, s, _, there) = with_todo(Todo::with(vec![task("t", "Trip", vec![])]));
        there.lock().unwrap().refuse_steps = 403;
        let answer = execute(&s, "a", task_form("t", "Trip", &ours)).unwrap();
        assert!(answer["note"].is_string(), "the user is told: {answer}");
        on_a_phone(&there, |steps| {
            steps.push(step("phone", "Milk", false, 1));
        });
        for _ in 0..2 {
            refresh_organizer(&s, "a", "tasks").unwrap();
            assert_eq!(steps_of(&s, "t"), all);
        }
        // Once they are taken, the server has as many.
        there.lock().unwrap().refuse_steps = 0;
        let shown = s.record("a", "tasks", "t").unwrap()["steps"].clone();
        execute(&s, "a", open_form("t", "Trip", &shown, &all)).unwrap();
        assert_eq!(there.lock().unwrap().steps("t"), all);
        assert_eq!(steps_of(&s, "t"), all);
    }
}

#[test]
fn steps_refused_after_a_reconnection_are_told_and_stay_here() {
    for whole in [false, true] {
        let (_dir, s, _, there) = with_todo(trip());
        unplugged(&s, || {
            execute(&s, "a", task_form("t", "Voyage", &["x Book tickets"])).unwrap();
        });
        there.lock().unwrap().refuse_steps = 403;
        let told = if whole {
            drain_calendar_queue(&s, "a", &s.config("a").unwrap())
        } else {
            refresh_organizer(&s, "a", "tasks")
        };
        let told = told.unwrap_err().to_string();
        assert!(told.contains("didn't accept its steps"), "{told}");
        assert!(queue(&s).is_empty(), "{:?}", queue(&s));
        assert_eq!(there.lock().unwrap().tasks[0]["title"], "Voyage");
        // Told once, and kept.
        refresh_organizer(&s, "a", "tasks").unwrap();
        assert_eq!(steps_of(&s, "t"), ["x Book tickets"]);
        assert_eq!(there.lock().unwrap().steps("t"), ["Book", "Pack"]);
    }
}

#[test]
fn a_task_and_the_steps_it_still_owes_are_saved_in_one_write() {
    use std::sync::atomic::Ordering;
    let (dir, s) = offline();
    let body = json!({"title":"Trip","steps":[{"title":"Book","done":false}]});
    let request =
        json!({"op":"organizer","kind":"tasks","id":"","listId":"L","remove":false,"body":body});
    let shown = s
        .queue_organizer(
            waiting("a", "tasks", &request, &Value::Null, false).unwrap(),
            Some(body),
        )
        .unwrap();
    let mut writes = 0;
    round(&s, NOW, |_| {
        writes = s.revision.load(Ordering::Acquire);
        let mut made = item("tasks", "server", "Trip");
        made["listId"] = json!("L");
        made["stepsLeft"] = json!("wait");
        made
    });
    // A crash between two writes would forget the steps.
    assert_eq!(s.revision.load(Ordering::Acquire), writes + 1);
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    let [later] = queue(&s).try_into().unwrap();
    assert_eq!(
        (later.local_id.as_str(), later.operation),
        ("server", MutationKind::Update)
    );
    assert!(later.only_steps(), "{later:?}");
    assert_eq!(later.request["body"]["steps"][0]["title"], "Book");
    assert_eq!(steps_of(&s, "server"), ["Book"]);
    let old = val(&shown, "/id");
    assert_eq!(s.organizer_id("a", "tasks", &old).unwrap(), "server");
    assert!(s.record_if_present("a", "tasks", &old).unwrap().is_none());
}

#[test]
fn steps_that_went_before_a_failure_are_known_by_their_ids() {
    let mut busy = Todo::default();
    (busy.refuse_steps, busy.take_first) = (503, 1);
    let (_dir, s, _, there) = with_todo(busy);
    execute(&s, "a", task_form("", "Trip", &["Book", "Pack", "Pay"])).unwrap();
    let id = val(&there.lock().unwrap().tasks[0], "/id");
    let known = |s: &Store| {
        let [waits] = queue(s).try_into().unwrap();
        let count = |steps: &Value| {
            let steps = steps.as_array().cloned().unwrap_or_default();
            steps.iter().filter(|s| s["id"].is_string()).count()
        };
        (
            count(&waits.request["body"]["steps"]),
            count(&waits.base.unwrap()["steps"]),
        )
    };
    assert_eq!(known(&s), (1, 1));
    // Renamed and ticked elsewhere before the rest could go.
    on_a_phone(&there, |steps| {
        steps[0]["displayName"] = json!("Book tickets");
        steps[0]["isChecked"] = json!(true);
    });
    // The next try gets one step further, and that is kept too.
    there.lock().unwrap().take_first = 1;
    let later = Utc::now().timestamp() + 7200;
    sync_at(&s, later);
    assert_eq!(known(&s), (2, 2));
    on_a_phone(&there, |steps| {
        steps[1]["displayName"] = json!("Pack bags");
    });
    there.lock().unwrap().refuse_steps = 0;
    sync_at(&s, later + 7200);
    assert!(queue(&s).is_empty(), "{:?}", queue(&s));
    let all = ["x Book tickets", "Pack bags", "Pay"];
    assert_eq!(there.lock().unwrap().steps(&id), all);
    assert_eq!(steps_of(&s, &id), all);
}

#[test]
fn a_lost_create_claims_none_of_two_steps_that_could_be_its_own() {
    let packs = |ids: &[&str]| -> Vec<Value> {
        ids.iter()
            .map(|id| json!({"id":id,"title":"Pack","done":false}))
            .collect()
    };
    let pack = json!({"title":"Pack","done":false});
    let book = json!({"title":"Book","done":true});
    for (sent, found, known) in [
        (
            vec![pack.clone(), book.clone()],
            packs(&["s1", "s2"]),
            vec![],
        ),
        (vec![pack.clone(), pack.clone()], packs(&["s1"]), vec![]),
        (vec![pack, book], packs(&["s1"]), packs(&["s1"])),
    ] {
        let (_dir, s) = offline();
        let body = json!({"title":"Trip","steps":sent});
        let request = json!({"op":"organizer","kind":"tasks","id":"","listId":"L","remove":false,"body":body});
        s.queue_organizer(
            waiting("a", "tasks", &request, &Value::Null, true).unwrap(),
            Some(body),
        )
        .unwrap();
        let asked = round(&s, NOW, |request| {
            let mut there = item("tasks", "server", "Trip");
            if request["probe"] == true {
                there["steps"] = json!(found);
                return json!({"item":there});
            }
            there["steps"] = request["body"]["steps"].clone();
            there
        });
        assert_eq!(asked.len(), 2, "{asked:?}");
        // What is named here and not wanted would be deleted there.
        assert_eq!(asked[1]["base"]["steps"], json!(known));
    }
}

/// A task `t` with these steps on the server, and here with `ours`.
fn known_here_as(steps: Vec<Value>, ours: Value) -> (tempfile::TempDir, Store, Log, SharedTodo) {
    let (dir, s, log, there) = with_todo(Todo::with(vec![task("t", "Trip", steps)]));
    let mut kept = s.record("a", "tasks", "t").unwrap();
    kept["steps"] = ours;
    s.save_item("a", "tasks", kept).unwrap();
    (dir, s, log, there)
}

#[test]
fn a_refresh_pairs_a_step_without_an_id_only_when_it_can_be_no_other() {
    let milk = json!({"title":"Milk","done":false});
    let twice = || vec![step("x", "Milk", false, 1), step("y", "Milk", false, 2)];
    for (steps, ours, shown) in [
        (
            vec![step("x", "Milk", false, 1)],
            json!([milk]),
            vec!["Milk"],
        ),
        (
            vec![step("x", "Milk", true, 1)],
            json!([milk]),
            vec!["Milk", "x Milk"],
        ),
        (twice(), json!([milk]), vec!["Milk", "Milk", "Milk"]),
        (
            vec![step("x", "Milk", false, 1)],
            json!([milk, milk]),
            vec!["Milk", "Milk", "Milk"],
        ),
        // Beside one that is known, the new one could be either.
        (
            twice(),
            json!([{"id":"y","title":"Milk","done":false}, milk]),
            vec!["Milk", "Milk", "Milk"],
        ),
    ] {
        let (_dir, s, _, _) = known_here_as(steps, ours);
        refresh_organizer(&s, "a", "tasks").unwrap();
        assert_eq!(steps_of(&s, "t"), shown);
    }
}

#[test]
fn a_form_takes_away_only_the_step_it_showed() {
    // The form showed one "Milk" that had no ID yet. It is taken away, while
    // the task has others by that name since.
    let shown = json!([{"title":"Milk","done":false}]);
    for (steps, left) in [
        (vec![step("x", "Milk", true, 1)], vec!["x Milk"]),
        (
            vec![step("x", "Milk", false, 1), step("y", "Milk", false, 2)],
            vec!["Milk", "Milk"],
        ),
        (vec![step("x", "Milk", false, 1)], vec![]),
    ] {
        let (_dir, s, _, there) = with_todo(Todo::with(vec![task("t", "Trip", steps)]));
        execute(&s, "a", open_form("t", "Trip", &shown, &[])).unwrap();
        assert_eq!(there.lock().unwrap().steps("t"), left);
        assert_eq!(steps_of(&s, "t"), left);
    }
}

#[test]
fn of_two_steps_with_one_name_the_form_keeps_the_one_in_the_same_state() {
    let (_dir, s, log, there) = with_todo(Todo::with(vec![task(
        "t",
        "Trip",
        vec![step("a", "Milk", true, 1), step("b", "Milk", false, 2)],
    )]));
    execute(&s, "a", task_form("t", "Trip", &["Milk"])).unwrap();
    assert_eq!(sent(&log), ["PATCH t", "DELETE a"]);
    assert_eq!(there.lock().unwrap().steps("t"), ["Milk"]);
}

#[test]
fn two_steps_of_one_name_that_went_halfway_leave_the_one_added_elsewhere() {
    for (status, refreshed) in [(503, false), (503, true), (403, false), (403, true)] {
        let (_dir, s, _, there) = with_todo(Todo::with(vec![task("t", "Trip", vec![])]));
        on_a_phone(&there, |steps| {
            steps.push(step("x", "Milk", false, 1));
        });
        {
            let mut there = there.lock().unwrap();
            (there.refuse_steps, there.take_first) = (status, 1);
        }
        execute(&s, "a", task_form("t", "Trip", &["Milk", "Milk"])).unwrap();
        assert_eq!(there.lock().unwrap().steps("t"), ["Milk", "Milk"]);
        assert_eq!(steps_of(&s, "t"), ["Milk", "Milk"]);
        if refreshed {
            refresh_organizer(&s, "a", "tasks").unwrap();
        }
        there.lock().unwrap().refuse_steps = 0;
        if status == 503 {
            assert_eq!(queue(&s).len(), 1);
            sync_at(&s, Utc::now().timestamp() + 7200);
        } else {
            // Refused ones go with the next change.
            let shown = s.record("a", "tasks", "t").unwrap()["steps"].clone();
            let count = shown.as_array().unwrap().len();
            assert_eq!(count, if refreshed { 3 } else { 2 });
            let form = open_form("t", "Trip", &shown, &vec!["Milk"; count]);
            execute(&s, "a", form).unwrap();
        }
        assert!(queue(&s).is_empty(), "{:?}", queue(&s));
        let all = ["Milk", "Milk", "Milk"];
        assert_eq!(
            there.lock().unwrap().steps("t"),
            all,
            "{status} {refreshed}"
        );
        assert_eq!(steps_of(&s, "t"), all, "{status} {refreshed}");
        refresh_organizer(&s, "a", "tasks").unwrap();
        assert_eq!(steps_of(&s, "t"), all, "{status} {refreshed}");
    }
}

#[test]
fn a_renamed_step_leaves_its_old_name_to_no_other() {
    let of = |id: &str, title: &str| json!({"id":id,"title":title,"done":false});
    let new = json!({"title":"Milk","done":false});
    // "Milk" went as `a` and was renamed here. The one there now by that name
    // is not known to be the new one.
    let after = crate::store::tasks::rebased(
        &json!([of("a", "Oat"), new]),
        &json!([of("a", "Milk")]),
        &json!([of("a", "Milk"), of("x", "Milk")]),
    );
    assert_eq!(after, json!([of("a", "Oat"), new, of("x", "Milk")]));
}

#[test]
fn steps_added_offline_are_not_taken_for_equal_ones_added_elsewhere() {
    // How many of one name were there, are in the form, and came from a phone.
    for (before, ours, phone, all) in [(0, 2, 2, 4), (1, 2, 1, 3), (0, 1, 1, 1)] {
        let old = (0..before)
            .map(|n| step(&format!("old-{n}"), "Milk", false, n))
            .collect();
        let (_dir, s, log, there) = with_todo(Todo::with(vec![task("t", "Trip", old)]));
        unplugged(&s, || {
            execute(&s, "a", task_form("t", "Trip", &vec!["Milk"; ours])).unwrap();
        });
        // A new version of the task, so that the edit meets a conflict.
        on_a_phone(&there, |steps| {
            steps.extend((0..phone).map(|n| step(&format!("phone-{n}"), "Milk", false, 5 + n)));
        });
        log.lock().unwrap().clear();
        sync_at(&s, Utc::now().timestamp());
        assert!(queue(&s).is_empty(), "{:?}", queue(&s));
        assert_eq!(there.lock().unwrap().steps("t"), vec!["Milk"; all]);
        assert_eq!(steps_of(&s, "t"), vec!["Milk"; all]);
        let steps_sent: Vec<_> = sent(&log).into_iter().filter(|r| r != "PATCH t").collect();
        assert_eq!(
            steps_sent,
            vec!["POST checklistItems"; all - before - phone]
        );
        // One alone must be the one that is there.
        let kept = s.record("a", "tasks", "t").unwrap();
        let named = |s: &Value| s["id"].is_string();
        assert!(
            kept["steps"].as_array().unwrap().iter().all(named),
            "{kept}"
        );
    }
}

/// Runs `work` as if the user had chosen to work offline.
fn offline_here(work: impl FnOnce()) {
    let off = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    crate::connectivity::offline_on_this_thread(off.clone());
    work();
    off.store(false, std::sync::atomic::Ordering::SeqCst);
}
fn time(day: &str, hour: u32) -> Value {
    json!({"dateTime":format!("{day}T{hour:02}:00:00"),"timeZone":"UTC"})
}

#[test]
fn a_shared_calendar_taken_back_leaves_nothing_here() {
    use std::sync::atomic::{AtomicU16, Ordering};
    let calendar = crate::calendar::shared::id("lead@example.test", "c1");
    let status = std::sync::Arc::new(AtomicU16::new(200));
    let now = status.clone();
    let day = Utc::now().date_naive().to_string();
    let today = day.clone();
    let (_dir, s, _) = online(move |_, path, _| {
        let status = now.load(Ordering::SeqCst);
        let event = |id: &str| json!({"value":[{"id":id,"subject":"Merger","start":time(&today, 9),"end":time(&today, 10)}]});
        if path.starts_with("/v1.0/me/calendars?") {
            return (
                200,
                json!({"value":[{"id":"own","name":"Calendar","canEdit":true}]}),
            );
        }
        if path.starts_with("/v1.0/me/calendars/own/") {
            return (200, event("mine"));
        }
        if status != 200 {
            return (status, json!({"error":{"code":"Refused"}}));
        }
        if path.contains("/calendarView") {
            return (200, event("theirs"));
        }
        (200, json!({"id":"c1","name":"Lead","canEdit":true}))
    });
    s.mount_calendar("a", &calendar).unwrap();
    // One far outside what a refresh reads.
    s.save_item(
        "a",
        "calendar",
        json!({"id":"old","subject":"Merger","calendarId":calendar,"start":time("2020-01-01", 9),"end":time("2020-01-01", 10)}),
    )
    .unwrap();
    let there = |id: &str| s.record_if_present("a", "calendar", id).unwrap().is_some();
    refresh_organizer(&s, "a", "calendar").unwrap();
    assert!(there("mine") && there("theirs") && there("old"));
    // A server in trouble takes nothing away.
    status.store(500, Ordering::SeqCst);
    assert!(refresh_organizer(&s, "a", "calendar").is_err());
    assert!(there("theirs") && there("old"));
    status.store(403, Ordering::SeqCst);
    assert!(refresh_organizer(&s, "a", "calendar").is_err());
    assert!(there("mine") && !there("theirs") && !there("old"));
    let list = s.calendars("a").unwrap();
    let lost = list.iter().find(|c| c["id"] == calendar.as_str()).unwrap();
    assert_eq!(
        (&lost["accessLost"], &lost["canEdit"]),
        (&json!(true), &json!(false))
    );
}

/// An Outlook series saved here a moment ago, whose dates this computer works
/// out itself, on a server that has them all but one.
fn expanded() -> (tempfile::TempDir, Store, Log) {
    let (dir, s, log) = online(|method, path, body| {
        let (path, _) = path.split_once('?').unwrap_or((path, ""));
        let real = |day: u32| {
            let day = format!("2027-03-{day:02}");
            json!({"id":format!("real-{day}"),"type":"occurrence","seriesMasterId":"s","subject":"Sync",
                "@odata.etag":"W/\"9\"","isOrganizer":true,"start":time(&day, 9),"end":time(&day, 10)})
        };
        match (method, path) {
            ("GET", "/v1.0/me/calendars/own/events/s/instances") => {
                (200, json!({"value":[real(2), real(3), real(4)]}))
            }
            ("GET", "/v1.0/me/calendars/own/events/s") => (200, series()),
            ("PATCH", _) => {
                let mut now = real(3);
                now["subject"] = body["subject"].clone();
                (200, now)
            }
            ("DELETE", _) => (200, json!({})),
            ("GET", "/v1.0/me/calendars") => (
                200,
                json!({"value":[{"id":"own","name":"Calendar","canEdit":true}]}),
            ),
            _ => (200, json!({"value":[]})),
        }
    });
    s.set_calendars("a", &json!([{"id":"own","name":"Calendar","canEdit":true}]))
        .unwrap();
    s.save_item("a", "calendar", series()).unwrap();
    (dir, s, log)
}
fn series() -> Value {
    json!({"id":"s","type":"seriesMaster","subject":"Sync","@odata.etag":"W/\"1\"","isOrganizer":true,
        "calendarId":"own","start":time("2027-03-01", 9),"end":time("2027-03-01", 10),
        "recurrence":{"pattern":{"type":"daily","interval":1},
            "range":{"type":"numbered","startDate":"2027-03-01","numberOfOccurrences":10,"recurrenceTimeZone":"UTC"}}})
}
/// The user's word on one date of it.
fn on_date(day: &str, delete: bool) -> Value {
    let id = format!("s@{day}");
    if delete {
        return json!({"op":"series-remove","body":{"scope":"this","seriesMasterId":"s","calendar":"own",
            "occurrence":{"id":id,"seriesMasterId":"s","bareedExpanded":true,"calendarId":"own",
                "@odata.etag":"W/\"1\"","start":time(day, 9),"end":time(day, 10)}}});
    }
    json!({"op":"item","kind":"calendar","body":{"id":id,"seriesMasterId":"s","originalStart":time(day, 9),
        "etag":"W/\"1\"","title":"Moved sync","start":format!("{day}T11:00:00Z"),"end":format!("{day}T12:00:00Z")}})
}

#[test]
fn a_date_worked_out_here_is_changed_under_the_name_microsoft_has_for_it() {
    for delete in [true, false] {
        let (_dir, s, log) = expanded();
        crate::jobs::execute(&s, "a", on_date("2027-03-03", delete)).unwrap();
        let log = log.lock().unwrap();
        let written: Vec<_> = log.iter().filter(|r| r.method != "GET").collect();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].method, if delete { "DELETE" } else { "PATCH" });
        assert_eq!(
            written[0].path,
            "/v1.0/me/calendars/own/events/real-2027-03-03"
        );
        assert!(written[0].headers.contains("W/\"9\""));
        let asked = log.iter().find(|r| r.path.contains("/instances")).unwrap();
        assert!(asked.path.contains("startDateTime=2027-03-0"));
        assert!(!log
            .iter()
            .any(|r| r.path.contains("s@") || r.path.contains("s%40")));
    }
}

#[test]
fn a_date_microsoft_does_not_know_asks_for_a_refresh() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    for delete in [true, false] {
        let (_dir, s, log) = expanded();
        let refused = |day: &str| {
            crate::jobs::execute(&s, "a", on_date(day, delete))
                .unwrap_err()
                .to_string()
        };
        assert!(refused("2027-03-06").contains("refresh the calendar"));
        unplugged(&s, || {
            assert!(refused("2027-03-03").contains("refresh the calendar"));
        });
        offline_here(|| {
            assert!(refused("2027-03-03").contains("refresh the calendar"));
        });
        assert!(sent(&log).is_empty());
        assert!(queue(&s).is_empty());
        assert!(title_of(&s, "calendar", "s").is_some());
    }
}

#[test]
fn a_series_is_not_split_without_a_connection() {
    let (_dir, s, log) = expanded();
    // Even when what follows no longer repeats, and could wait by itself.
    let split = json!({"op":"series-split","body":{
        "body":{"title":"Rest","start":"2027-03-05T09:00:00Z","end":"2027-03-05T10:00:00Z","calendar":"own"},
        "split":{"seriesMasterId":"s","calendar":"own","occurrence":{"id":"s@2027-03-05","start":time("2027-03-05", 9)}}}});
    offline_here(|| {
        assert!(crate::jobs::execute(&s, "a", split.clone()).is_err());
    });
    unplugged(&s, || {
        assert!(crate::jobs::execute(&s, "a", split.clone()).is_err());
    });
    assert!(queue(&s).is_empty(), "no half of it waits");
    assert_eq!(s.events("a").unwrap().len(), 1);
    assert!(sent(&log).is_empty());
}

/// What the calendar shows on each day from `from`, up to `to`.
fn drawn(s: &Store, from: NaiveDate, to: NaiveDate) -> Vec<Vec<String>> {
    let range = s
        .calendar_range("a", from, to, from, "", &|| false)
        .unwrap();
    let days = range.days.iter();
    days.map(|d| d.events.iter().map(|e| e.subject.clone()).collect())
        .collect()
}

#[test]
fn access_that_ends_between_two_pages_leaves_nothing_of_the_first() {
    use crate::reminders::Backend;
    use std::sync::{
        atomic::{AtomicU16, Ordering},
        Arc, Mutex,
    };
    for refusal in [403, 404] {
        let calendar = crate::calendar::shared::id("lead@example.test", "c1");
        let (status, base) = (
            Arc::new(AtomicU16::new(200)),
            Arc::new(Mutex::new(String::new())),
        );
        let (now, link) = (status.clone(), base.clone());
        let tomorrow = Utc::now().date_naive() + chrono::Duration::days(1);
        let day = tomorrow.to_string();
        let (_dir, s, _) = online(move |_, path, _| {
            let event = |id: &str| {
                json!({"id":id,"subject":"Merger","start":time(&day, 9),"end":time(&day, 10),
                    "isReminderOn":true,"reminderMinutesBeforeStart":15})
            };
            if path.starts_with("/v1.0/me/calendars?") {
                return (200, json!({"value":[]}));
            }
            if path.contains("page=2") {
                let status = now.load(Ordering::SeqCst);
                if status != 200 {
                    return (status, json!({"error":{"code":"Refused"}}));
                }
                return (200, json!({"value":[event("second")]}));
            }
            if path.contains("/calendarView") {
                let next = format!(
                    "{}/users/lead@example.test/calendars/c1/calendarView?page=2",
                    link.lock().unwrap()
                );
                return (
                    200,
                    json!({"value":[event("first")],"@odata.nextLink":next}),
                );
            }
            (200, json!({"id":"c1","name":"Lead","canEdit":true}))
        });
        *base.lock().unwrap() = val(&s.config("a").unwrap(), "/testEnv/graph");
        s.mount_calendar("a", &calendar).unwrap();
        let ids = || -> Vec<String> {
            let events = s.events("a").unwrap();
            events.iter().map(|e| val(e, "/id")).collect()
        };
        let shown = || {
            let days = drawn(&s, tomorrow, tomorrow + chrono::Duration::days(1));
            (days[0].len(), s.reminders("a").unwrap().len())
        };
        let lost = || s.lost_calendars("a").unwrap().contains(&calendar);
        refresh_organizer(&s, "a", "calendar").unwrap();
        assert_eq!(ids(), ["first", "second"]);
        assert_eq!(shown(), (2, 2));

        status.store(refusal, Ordering::SeqCst);
        assert!(refresh_organizer(&s, "a", "calendar").is_err());
        assert!(ids().is_empty(), "{refusal}: {:?}", ids());
        assert!(lost());
        // Even one that is still here is neither shown nor reminded of.
        let mut left = json!({"id":"left","subject":"Merger","calendarId":calendar,
            "isReminderOn":true,"reminderMinutesBeforeStart":15});
        left["start"] = time(&tomorrow.to_string(), 9);
        left["end"] = time(&tomorrow.to_string(), 10);
        s.save_item("a", "calendar", left).unwrap();
        assert_eq!(shown(), (0, 0));

        // Given back, it is seen again.
        status.store(200, Ordering::SeqCst);
        refresh_organizer(&s, "a", "calendar").unwrap();
        assert!(!lost());
        assert_eq!(ids(), ["first", "second"]);
        assert_eq!(shown(), (2, 2));
    }
}

#[test]
fn private_events_stop_telling_even_when_the_events_cannot_be_read() {
    use std::sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    };
    // All is well, the mailbox is out of reach, private events are closed.
    const WELL: u8 = 0;
    const AWAY: u8 = 1;
    const CLOSED: u8 = 2;
    let calendar = crate::calendar::shared::id("lead@example.test", "c1");
    let state = Arc::new(AtomicU8::new(WELL));
    let now = state.clone();
    let day = Utc::now().date_naive().to_string();
    let private = |id: &str, day: &str| {
        json!({"id":id,"subject":"Salary review","sensitivity":"private","body":{"content":"Numbers"},
            "location":{"displayName":"Clinic"},"start":time(day, 9),"end":time(day, 10)})
    };
    let (_dir, s, _) = online(move |_, path, _| {
        let state = now.load(Ordering::SeqCst);
        let refused = (500, json!({"error":{"code":"Busy"}}));
        if path.starts_with("/v1.0/me/calendars?") {
            return (200, json!({"value":[]}));
        }
        if state == AWAY {
            return refused;
        }
        if path.contains("/calendarView") {
            if state == CLOSED {
                return refused;
            }
            let open = json!({"id":"open","subject":"Stand-up","sensitivity":"normal","start":time(&day, 11),"end":time(&day, 12)});
            return (200, json!({"value":[private("near", &day), open]}));
        }
        (
            200,
            json!({"id":"c1","name":"Lead","canEdit":true,"canViewPrivateItems":state == WELL}),
        )
    });
    s.mount_calendar("a", &calendar).unwrap();
    // One far outside what a refresh reads.
    let mut far = private("far", "2020-01-01");
    far["calendarId"] = json!(calendar);
    s.save_item("a", "calendar", far).unwrap();
    let one = |id: &str| s.record("a", "calendar", id).unwrap();
    refresh_organizer(&s, "a", "calendar").unwrap();
    state.store(AWAY, Ordering::SeqCst);
    assert!(refresh_organizer(&s, "a", "calendar").is_err());
    for id in ["near", "far"] {
        assert_eq!(
            one(id)["subject"],
            "Salary review",
            "an outage says nothing"
        );
    }
    let open = one("open");
    state.store(CLOSED, Ordering::SeqCst);
    assert!(refresh_organizer(&s, "a", "calendar").is_err());
    for id in ["near", "far"] {
        let kept = one(id);
        let text = kept.to_string();
        for word in ["Salary", "Numbers", "Clinic"] {
            assert!(!text.contains(word), "{id}: {text}");
        }
        assert_eq!(kept["concealed"], true);
        assert!(kept["start"].is_object(), "when it is may be told");
    }
    assert_eq!(one("open"), open);
}

#[test]
fn a_deleted_date_of_a_series_kept_here_stays_away_after_a_refresh() {
    let day = |d: u32| NaiveDate::from_ymd_opt(2027, 3, d).unwrap();
    let shown = |s: &Store| -> Vec<usize> {
        let days = drawn(s, day(3), day(6));
        days.iter().map(Vec::len).collect()
    };
    let read = |from: &str, to: &str| json!({"op":"calendar-range","start":from,"end":to});
    // Under the name this computer gave it, and under Microsoft's own.
    for named_there in [false, true] {
        let (_dir, s, log) = expanded();
        if named_there {
            s.save_item(
                "a",
                "calendar",
                json!({"id":"real-2027-03-04","type":"occurrence","seriesMasterId":"s","subject":"Sync",
                    "@odata.etag":"W/\"9\"","isOrganizer":true,"calendarId":"own",
                    "start":time("2027-03-04", 9),"end":time("2027-03-04", 10)}),
            )
            .unwrap();
        }
        assert_eq!(shown(&s), [1, 1, 1]);
        let request = if named_there {
            json!({"op":"remove-item","kind":"calendar","id":"real-2027-03-04","body":{}})
        } else {
            let mut request = on_date("2027-03-04", true);
            // The series began before what is refreshed.
            request["body"]["visible"] = json!({"start":"2027-03-04","end":"2027-03-05"});
            request
        };
        crate::jobs::execute(&s, "a", request).unwrap();
        assert_eq!(sent(&log), ["DELETE real-2027-03-04"]);
        assert_eq!(shown(&s), [1, 0, 1], "{named_there}");
        for _ in 0..2 {
            crate::jobs::execute(&s, "a", read("2027-03-04", "2027-03-05")).unwrap();
            assert!(s.record_if_present("a", "calendar", "s").unwrap().is_some());
            assert_eq!(shown(&s), [1, 0, 1], "{named_there}");
        }
        // Once the series is gone from here, so is what stood for the date.
        for _ in 0..2 {
            crate::jobs::execute(&s, "a", read("2027-02-20", "2027-03-20")).unwrap();
        }
        assert!(s.events("a").unwrap().is_empty());
    }
}

#[test]
fn a_series_is_split_only_at_a_date_microsoft_still_has() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let split = |id: &str, day: &str| {
        json!({"op":"series-split","body":{
            "body":{"title":"Rest","start":format!("{day}T09:00:00Z"),"end":format!("{day}T10:00:00Z"),"calendar":"own"},
            "split":{"seriesMasterId":"s","calendar":"own",
                "occurrence":{"id":id,"seriesMasterId":"s","start":time(day, 9),"end":time(day, 10)}}}})
    };
    // Cancelled there since, under either name.
    for id in ["s@2027-03-06", "real-2027-03-06"] {
        let (_dir, s, log) = expanded();
        let told = crate::jobs::execute(&s, "a", split(id, "2027-03-06")).unwrap_err();
        assert!(told.to_string().contains("refresh the calendar"), "{told}");
        assert!(sent(&log).is_empty(), "{:?}", sent(&log));
        assert!(queue(&s).is_empty());
        assert_eq!(s.events("a").unwrap().len(), 1);
    }
    let (_dir, s, log) = expanded();
    let _ = crate::jobs::execute(&s, "a", split("s@2027-03-03", "2027-03-03"));
    let written = sent(&log);
    assert!(
        written.first().is_some_and(|w| w.starts_with("POST")),
        "{written:?}"
    );
}

#[test]
fn a_waiting_edit_stays_out_of_view_after_its_lost_calendar_is_removed() {
    use crate::reminders::Backend;
    use std::sync::{
        atomic::{AtomicU16, Ordering},
        Arc,
    };
    let calendar = crate::calendar::shared::id("lead@example.test", "c1");
    let status = Arc::new(AtomicU16::new(200));
    let now = status.clone();
    let tomorrow = Utc::now().date_naive() + chrono::Duration::days(1);
    let day = tomorrow.to_string();
    let (_dir, s, _) = online(move |_, path, _| {
        if path.starts_with("/v1.0/me/calendars?") {
            return (200, json!({"value":[]}));
        }
        // The edit itself is not taken for now.
        if path.contains("/events") {
            return (500, json!({"error":{"code":"Busy"}}));
        }
        let status = now.load(Ordering::SeqCst);
        if status != 200 {
            return (status, json!({"error":{"code":"Refused"}}));
        }
        if path.contains("/calendarView") {
            let event = json!({"id":"theirs","subject":"Merger","@odata.etag":"W/\"1\"",
                "start":time(&day, 9),"end":time(&day, 10),
                "isReminderOn":true,"reminderMinutesBeforeStart":15});
            return (200, json!({"value":[event]}));
        }
        (200, json!({"id":"c1","name":"Lead","canEdit":true}))
    });
    // In the calendar, in the plain list, and among the reminders.
    let shown = || {
        let days = drawn(&s, tomorrow, tomorrow + chrono::Duration::days(1));
        let list = s.items("a", "calendar", "", 0, &|| false).unwrap();
        (days[0].len(), list.len(), s.reminders("a").unwrap().len())
    };
    s.mount_calendar("a", &calendar).unwrap();
    refresh_organizer(&s, "a", "calendar").unwrap();
    assert_eq!(shown(), (1, 1, 1));

    let before = s.record("a", "calendar", "theirs").unwrap();
    let mut edited = before.clone();
    edited["subject"] = json!("Merger, moved");
    let request = json!({"op":"organizer","kind":"calendar","id":"theirs","calendar":calendar,
        "remove":false,"body":{"subject":"Merger, moved"}});
    s.queue_organizer(
        waiting("a", "calendar", &request, &before, false).unwrap(),
        Some(edited),
    )
    .unwrap();
    let waits = || {
        assert_eq!(queue(&s).len(), 1);
        assert_eq!(
            title_of(&s, "calendar", "theirs").as_deref(),
            Some("Merger, moved")
        );
    };
    assert_eq!(shown(), (1, 1, 1), "the user's own edit is in view");

    status.store(403, Ordering::SeqCst);
    assert!(refresh_organizer(&s, "a", "calendar").is_err());
    waits();
    assert_eq!(shown(), (0, 0, 0));

    crate::jobs::execute(
        &s,
        "a",
        json!({"op":"calendar-source","id":calendar,"action":"remove","confirmed":true}),
    )
    .unwrap();
    for _ in 0..2 {
        assert!(s.mounted_calendars("a").unwrap().is_empty());
        assert!(!s
            .calendars("a")
            .unwrap()
            .iter()
            .any(|c| c["id"] == calendar.as_str()));
        waits();
        assert_eq!(shown(), (0, 0, 0));
        refresh_organizer(&s, "a", "calendar").unwrap();
    }
    // A refresh under way at that moment lists it once more.
    s.set_calendars("a", &json!([{"id":calendar,"name":"Lead","canEdit":true}]))
        .unwrap();
    assert_eq!(shown(), (0, 0, 0));
}

/// A server that has the series of `series()` and changes it as asked. Only
/// March 4 and 5 are read again, with a day on either side, or nothing at all
/// when it is `away`; the series itself began before that.
fn changing(away: bool) -> (tempfile::TempDir, Store, Log) {
    /// What the series is now, and whether another goes on from March 4.
    struct There {
        master: Option<Value>,
        rest: bool,
    }
    let there = std::sync::Mutex::new(There {
        master: Some(series()),
        rest: false,
    });
    let one = |of: &str, subject: &Value, day: u32| {
        let on = format!("2027-03-{day:02}");
        json!({"id":format!("{of}-{on}"),"type":"occurrence","seriesMasterId":of,"subject":subject,
            "@odata.etag":"W/\"9\"","isOrganizer":true,"start":time(&on, 9),"end":time(&on, 10)})
    };
    let (dir, s, log) = online(move |method, path, body| {
        let mut there = there.lock().unwrap();
        let (path, _) = path.split_once('?').unwrap_or((path, ""));
        let gone = (404, json!({"error":{"code":"ErrorItemNotFound"}}));
        match (method, path) {
            ("GET", "/v1.0/me/calendars") => (
                200,
                json!({"value":[{"id":"own","name":"Calendar","canEdit":true}]}),
            ),
            ("GET", "/v1.0/me/calendars/own/events/s/instances") => {
                let days = (1..=10).map(|d| one("s", &json!("Sync"), d));
                (200, json!({"value":days.collect::<Vec<_>>()}))
            }
            ("GET", "/v1.0/me/calendars/own/events/s") => {
                there.master.clone().map_or(gone, |m| (200, m))
            }
            ("PATCH", "/v1.0/me/calendars/own/events/s") => {
                let Some(master) = there.master.as_mut() else {
                    return gone;
                };
                for (field, value) in body.as_object().unwrap() {
                    master[field] = value.clone();
                }
                master["@odata.etag"] = json!("W/\"2\"");
                (200, master.clone())
            }
            ("DELETE", "/v1.0/me/calendars/own/events/s") => {
                there.master = None;
                (200, json!({}))
            }
            ("POST", "/v1.0/me/calendars/own/events") => {
                there.rest = true;
                let mut rest = body.clone();
                rest["id"] = json!("rest");
                rest["@odata.etag"] = json!("W/\"1\"");
                (201, rest)
            }
            ("GET", "/v1.0/me/calendars/own/calendarView") if away => {
                (500, json!({"error":{"code":"Busy"}}))
            }
            ("GET", "/v1.0/me/calendars/own/calendarView") => {
                let mut value = vec![];
                if let Some(master) = &there.master {
                    let until = val(master, "/recurrence/range/endDate");
                    let goes_on = |d: &u32| until.is_empty() || format!("2027-03-{d:02}") <= until;
                    let days = (3..=6).filter(goes_on);
                    value.extend(days.map(|d| one("s", &master["subject"], d)));
                }
                if there.rest {
                    value.extend((4..=6).map(|d| one("rest", &json!("Rest"), d)));
                }
                (200, json!({"value":value}))
            }
            _ => (200, json!({"value":[]})),
        }
    });
    s.set_calendars("a", &json!([{"id":"own","name":"Calendar","canEdit":true}]))
        .unwrap();
    s.save_item("a", "calendar", series()).unwrap();
    // One date read earlier, outside what is read again.
    let mut read = one("s", &json!("Sync"), 8);
    read["calendarId"] = json!("own");
    s.save_item("a", "calendar", read).unwrap();
    (dir, s, log)
}
/// What each of the first ten days of March shows.
fn first_days(s: &Store) -> Vec<String> {
    let day = |d: u32| NaiveDate::from_ymd_opt(2027, 3, d).unwrap();
    let days = drawn(s, day(1), day(11));
    days.into_iter().map(|d| d.join("+")).collect()
}
fn in_view() -> Value {
    json!({"start":"2027-03-04","end":"2027-03-06"})
}
/// The user's word on the series, as seen from March 4.
fn from_the_fourth(scope: &str) -> Value {
    json!({"scope":scope,"seriesMasterId":"s","calendar":"own","visible":in_view(),
        "occurrence":{"id":"s@2027-03-04","seriesMasterId":"s","bareedExpanded":true,"calendarId":"own",
            "start":time("2027-03-04", 9),"end":time("2027-03-04", 10)}})
}

#[test]
fn a_split_series_kept_here_ends_where_the_new_one_begins() {
    for away in [false, true] {
        let (_dir, s, log) = changing(away);
        assert_eq!(first_days(&s), ["Sync"; 10]);
        let split = json!({"op":"series-split","body":{
            "body":{"title":"Rest","start":"2027-03-04T09:00:00Z","end":"2027-03-04T10:00:00Z","calendar":"own",
                "visible":in_view(),
                "recurrence":{"pattern":{"type":"daily","interval":1},
                    "range":{"type":"numbered","startDate":"2027-03-04","numberOfOccurrences":7,"recurrenceTimeZone":"UTC"}}},
            "split":from_the_fourth("following")}});
        let answer = crate::jobs::execute(&s, "a", split).unwrap();
        assert!(answer["note"].is_string(), "{answer}");
        assert_eq!(sent(&log), ["POST events", "PATCH s"]);
        let kept = s.record("a", "calendar", "s").unwrap();
        assert_eq!(kept["recurrence"]["range"]["endDate"], "2027-03-03");
        assert_eq!(kept["@odata.etag"], "W/\"2\"");
        let new = if away { "" } else { "Rest" };
        let expected = ["Sync", "Sync", "Sync", new, new, new, "", "", "", ""];
        assert_eq!(first_days(&s), expected, "away: {away}");
        // Nor do the old dates come back with a later refresh.
        let _ = refresh_organizer_range(&s, "a", "calendar", Some(&in_view()));
        assert_eq!(first_days(&s), expected, "away: {away}");
    }
}

#[test]
fn a_series_kept_here_goes_as_far_as_it_was_deleted() {
    for away in [false, true] {
        for (scope, asked, left) in [("following", "PATCH s", 3), ("series", "DELETE s", 0)] {
            let (_dir, s, log) = changing(away);
            assert_eq!(first_days(&s), ["Sync"; 10]);
            let request = json!({"op":"series-remove","body":from_the_fourth(scope)});
            let answer = crate::jobs::execute(&s, "a", request).unwrap();
            assert_eq!(answer["ok"], true);
            assert_eq!(sent(&log), [asked]);
            for _ in 0..2 {
                let days = first_days(&s);
                assert!(
                    days[..left].iter().all(|d| d == "Sync"),
                    "{scope}: {days:?}"
                );
                assert!(
                    days[left..].iter().all(String::is_empty),
                    "{scope}: {days:?}"
                );
                let _ = refresh_organizer_range(&s, "a", "calendar", Some(&in_view()));
            }
            let kept = s.record_if_present("a", "calendar", "s").unwrap();
            assert_eq!(kept.is_some(), scope == "following");
        }
    }
}

#[test]
fn a_series_kept_here_follows_a_change_to_all_of_it() {
    for away in [false, true] {
        for moved in [false, true] {
            let (_dir, s, log) = changing(away);
            // One date was deleted before.
            let gap = json!({"id":"s@2027-03-09","type":"exception","seriesMasterId":"s","calendarId":"own",
                "subject":"Sync","isCancelled":true,"takenOut":true,"originalStart":time("2027-03-09", 9),
                "start":time("2027-03-09", 9),"end":time("2027-03-09", 10)});
            s.save_item("a", "calendar", gap).unwrap();
            assert_eq!(first_days(&s)[7..], ["Sync", "", "Sync"]);
            let mut rule = series()["recurrence"].clone();
            if moved {
                rule["range"]["numberOfOccurrences"] = json!(9);
            }
            let edit = json!({"op":"item","kind":"calendar","body":{"id":"s","title":"Planning","calendar":"own",
                "etag":"W/\"1\"","start":"2027-03-01T09:00:00Z","end":"2027-03-01T10:00:00Z",
                "previousStart":time("2027-03-01", 9),"previousEnd":time("2027-03-01", 10),
                // With only the rule changed the form leaves the times out.
                "keepTimes":moved,"keepSchedule":!moved,"recurrence":rule,"visible":in_view()}});
            crate::jobs::execute(&s, "a", edit).unwrap();
            assert_eq!(sent(&log), ["PATCH s"]);
            let days = first_days(&s);
            // A new rule brings a deleted date back, as Microsoft does.
            let last = if moved {
                ["Planning", "Planning", ""]
            } else {
                ["Planning", "", "Planning"]
            };
            assert_eq!(days[7..], last, "away: {away}");
            assert!(days[..7].iter().all(|d| d == "Planning"), "{days:?}");
        }
    }
}
