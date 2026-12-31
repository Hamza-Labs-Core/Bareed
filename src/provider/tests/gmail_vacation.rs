//! Gmail's automatic replies: the vacation responder, read and saved through
//! the Gmail API, without losing what only Gmail's own settings can change.
use super::*;
use crate::autoreply::{pair_instant, NOT_AVAILABLE};

const SCOPES: &str =
    "https://mail.google.com/ openid email https://www.googleapis.com/auth/gmail.settings.basic";
const API: &str = "/gmail/v1/users/me";
const PATH: &str = "/gmail/v1/users/me/settings/vacation";
/// 2100-01-01 08:00 and 2100-01-08 17:00 UTC.
const START: i64 = 4_102_473_600_000;
const END: i64 = 4_103_110_800_000;

fn account(url: &str, scope: &str) -> Value {
    json!({"provider":"imap","google":true,"email":"me@gmail.com","username":"me@gmail.com",
           "imapHost":"imap.gmail.com","imapPort":993,
           "oauth":{"accessToken":"live","refreshToken":"r1",
                    "expiresAt":chrono::Utc::now().timestamp() + 3600,"scope":scope},
           "testEnv":{"gmail":format!("{url}{API}"),"authority":url}})
}
/// Gmail with this vacation setting. It takes the whole of a PUT, as Gmail does.
fn responder(setting: Value) -> (String, Arc<Mutex<Vec<Request>>>, Arc<Mutex<Value>>) {
    let there = Arc::new(Mutex::new(setting));
    let held = there.clone();
    let (url, log) = http(move |r| {
        let mut held = held.lock().unwrap();
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", PATH) => (200, held.to_string()),
            ("PUT", PATH) => {
                *held = serde_json::from_str(&r.body).unwrap();
                (200, held.to_string())
            }
            _ => (404, "{}".into()),
        }
    });
    (url, log, there)
}
fn ask(config: Value, change: Option<Value>) -> Result<Value> {
    let request = match change {
        Some(setting) => json!({"op":"set-auto-replies","config":config,"setting":setting}),
        None => json!({"op":"auto-replies","config":config}),
    };
    let (events, result) = run_with(request, &[]);
    result?;
    Ok(events.last().unwrap()["autoReplies"].clone())
}
fn read(setting: Value) -> Value {
    let (url, _, _) = responder(setting);
    ask(account(&url, SCOPES), None).unwrap()
}
fn puts(log: &Arc<Mutex<Vec<Request>>>) -> usize {
    log.lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "PUT")
        .count()
}
fn at(ms: i64) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::from_timestamp_millis(ms)
}
fn utc(ms: i64) -> Value {
    json!({"dateTime":at(ms).unwrap().format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":"UTC"})
}

#[test]
fn gmail_replies_read_in_bareeds_shape() {
    let off = read(
        json!({"enableAutoReply":false,"responseSubject":"Away","responseBodyPlainText":"Back soon.\r\n"}),
    );
    assert_eq!(off["status"], "disabled");
    assert_eq!(off["internalReplyMessage"], "Back soon.");
    assert_eq!(off["externalAudience"], "all");
    assert_eq!(off["canSchedule"], true);

    let on = read(
        json!({"enableAutoReply":true,"responseBodyHtml":"<div>Out <strong>today</strong></div>",
        "responseBodyPlainText":"not this","restrictToContacts":true}),
    );
    assert_eq!(on["status"], "alwaysEnabled");
    assert_eq!(on["internalReplyMessage"], "Out **today**");
    assert_eq!(on["externalAudience"], "contactsOnly");

    let timed = read(
        json!({"enableAutoReply":true,"responseBodyPlainText":"Out","restrictToDomain":true,
        "startTime":START.to_string(),"endTime":END.to_string()}),
    );
    assert_eq!(timed["status"], "scheduled");
    assert_eq!(timed["externalAudience"], "none");
    assert_eq!(pair_instant(&timed["scheduledStartDateTime"]), at(START));
    assert_eq!(pair_instant(&timed["scheduledEndDateTime"]), at(END));
    assert_eq!(
        timed["scheduledStartDateTime"]["timeZone"],
        timed["mailboxTimeZone"]
    );

    // Gmail takes a first day without a last one, and the other way round.
    let begun =
        read(json!({"enableAutoReply":true,"responseBodyPlainText":"Out","startTime":"1000"}));
    assert_eq!(begun["status"], "scheduled", "on since its start");
    assert_eq!(pair_instant(&begun["scheduledStartDateTime"]), at(1000));
    assert_eq!(begun["scheduledEndDateTime"], Value::Null);
    let to_come = read(
        json!({"enableAutoReply":true,"responseBodyPlainText":"Out","startTime":START.to_string()}),
    );
    assert_eq!(to_come["status"], "scheduled");
    assert_eq!(pair_instant(&to_come["scheduledStartDateTime"]), at(START));
    assert_eq!(to_come["scheduledEndDateTime"], Value::Null);
    let until = read(
        json!({"enableAutoReply":true,"responseBodyPlainText":"Out","endTime":END.to_string()}),
    );
    assert_eq!(until["status"], "scheduled");
    assert_eq!(pair_instant(&until["scheduledEndDateTime"]), at(END));
    assert_eq!(
        until["scheduledStartDateTime"],
        Value::Null,
        "no start is made up"
    );
}

#[test]
fn a_schedule_may_leave_out_its_start_or_its_end() {
    let (url, log, there) = responder(json!({"enableAutoReply":true,"responseBodyPlainText":"Out",
        "startTime":START.to_string(),"endTime":END.to_string()}));
    let config = account(&url, SCOPES);
    let schedule = |start: Value, end: Value| json!({"status":"scheduled","scheduledStartDateTime":start,"scheduledEndDateTime":end});
    let saved = ask(config.clone(), Some(schedule(Value::Null, utc(END)))).unwrap();
    assert_eq!(
        *there.lock().unwrap(),
        json!({"enableAutoReply":true,"responseBodyPlainText":"Out","endTime":END.to_string()})
    );
    assert_eq!(saved["status"], "scheduled");
    assert_eq!(saved["scheduledStartDateTime"], Value::Null);
    let saved = ask(config.clone(), Some(schedule(utc(START), Value::Null))).unwrap();
    assert_eq!(
        *there.lock().unwrap(),
        json!({"enableAutoReply":true,"responseBodyPlainText":"Out","startTime":START.to_string()})
    );
    assert_eq!(saved["scheduledEndDateTime"], Value::Null);
    // Without either there is no schedule, and a time that is there must be one.
    let bad = json!({"dateTime":"soon","timeZone":"UTC"});
    for change in [
        schedule(Value::Null, Value::Null),
        schedule(bad, Value::Null),
    ] {
        assert!(
            ask(config.clone(), Some(change.clone())).is_err(),
            "{change}"
        );
    }
    assert_eq!(puts(&log), 2);
}

#[test]
fn saving_changes_only_what_the_form_changed() {
    let (url, log, there) = responder(json!({"enableAutoReply":false,"responseSubject":"Away",
        "responseBodyHtml":"<div>Out <i>today</i></div>","restrictToContacts":true,"restrictToDomain":false}));
    let config = account(&url, SCOPES);
    // Times in a zone of their own, and the message as it was.
    let zoned = |time: &str| json!({"dateTime":time,"timeZone":"Pacific Standard Time"});
    let saved = ask(
        config.clone(),
        Some(
            json!({"status":"scheduled","scheduledStartDateTime":zoned("2100-01-01T00:00:00"),
            "scheduledEndDateTime":zoned("2100-01-08T09:00:00")}),
        ),
    )
    .unwrap();
    assert_eq!(
        *there.lock().unwrap(),
        json!({"enableAutoReply":true,"responseSubject":"Away","responseBodyHtml":"<div>Out <i>today</i></div>",
            "restrictToContacts":true,"restrictToDomain":false,
            "startTime":START.to_string(),"endTime":END.to_string()})
    );
    assert_eq!(saved["status"], "scheduled");
    assert_eq!(saved["internalReplyMessage"], "Out today");
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.headers.contains("Bearer live")));

    // A new message, for as long as it takes.
    let change =
        json!({"status":"alwaysEnabled","internalReplyMessage":"Ask **Ann** & Bo.\nBack soon."});
    let saved = ask(config.clone(), Some(change)).unwrap();
    assert_eq!(saved["status"], "alwaysEnabled");
    assert_eq!(
        saved["internalReplyMessage"],
        "Ask **Ann** & Bo.\nBack soon."
    );
    let now = there.lock().unwrap().clone();
    assert!(
        now.get("startTime").is_none() && now.get("endTime").is_none(),
        "{now}"
    );
    assert!(
        val(&now, "/responseBodyHtml").contains("Ask <strong>Ann</strong> &amp; Bo.<br>Back soon."),
        "{now}"
    );
    assert_eq!(now["responseSubject"], "Away");
    assert_eq!(now["restrictToContacts"], true);

    // Off keeps everything else for the next time.
    let mut kept = now;
    kept["enableAutoReply"] = json!(false);
    let saved = ask(config, Some(json!({"status":"disabled"}))).unwrap();
    assert_eq!(saved["status"], "disabled");
    assert_eq!(*there.lock().unwrap(), kept);
}

#[test]
fn a_change_gmail_cannot_keep_is_refused_before_it_is_sent() {
    let (url, log, _) = responder(json!({"enableAutoReply":false,"responseBodyPlainText":"Out"}));
    let calendar = json!({"status":"scheduled","scheduledStartDateTime":utc(START),"scheduledEndDateTime":utc(END),
        "calendar":{"block":true}});
    let refused = ask(account(&url, SCOPES), Some(calendar)).unwrap_err();
    assert_eq!(refused.to_string(), NOT_AVAILABLE);
    for change in [
        json!({"status":"scheduled"}),
        json!({"status":"scheduled","scheduledStartDateTime":utc(END),"scheduledEndDateTime":utc(START)}),
        json!({"status":"alwaysEnabled","internalReplyMessage":"  "}),
        json!({"status":"sometimes"}),
    ] {
        assert!(
            ask(account(&url, SCOPES), Some(change.clone())).is_err(),
            "{change}"
        );
    }
    assert_eq!(puts(&log), 0);
}

#[test]
fn without_the_permission_nothing_is_sent_and_bareed_asks_for_it() {
    let (url, log, _) = responder(json!({"enableAutoReply":false}));
    for change in [None, Some(json!({"status":"disabled"}))] {
        let error = ask(
            account(&url, "https://mail.google.com/ openid email"),
            change,
        )
        .unwrap_err();
        assert!(oauth::is_consent_required(error.as_ref()), "{error}");
        assert!(error.to_string().contains("Reconnect"), "{error}");
        assert!(error.to_string().contains("automatic replies"), "{error}");
    }
    assert!(log.lock().unwrap().is_empty());
    // Google's own word that the permission is gone reads the same.
    let (url, _) = http(|_| {
        let error = json!({"error":{"code":403,"status":"PERMISSION_DENIED",
            "details":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}});
        (403, error.to_string())
    });
    let error = ask(account(&url, SCOPES), None).unwrap_err();
    assert!(oauth::is_consent_required(error.as_ref()), "{error}");
    assert!(error.to_string().contains("automatic replies"), "{error}");
}

#[test]
fn a_rejected_token_is_renewed_once() {
    let renewed = Arc::new(Mutex::new(0));
    let count = renewed.clone();
    let (url, log) = http(move |r| {
        if r.path.ends_with("/token") {
            *count.lock().unwrap() += 1;
            return (
                200,
                json!({"access_token":"fresh","expires_in":3600}).to_string(),
            );
        }
        if !r.headers.contains("Bearer fresh") {
            return (401, "{}".into());
        }
        let setting = if r.method == "PUT" {
            r.body.clone()
        } else {
            json!({"responseBodyPlainText":"Out"}).to_string()
        };
        (200, setting)
    });
    let saved = ask(
        account(&url, SCOPES),
        Some(json!({"status":"alwaysEnabled"})),
    )
    .unwrap();
    assert_eq!(saved["status"], "alwaysEnabled");
    assert_eq!(*renewed.lock().unwrap(), 1);
    assert_eq!(puts(&log), 1);
}

#[test]
fn a_schedule_that_has_begun_keeps_its_start() {
    let (url, _, there) =
        responder(json!({"enableAutoReply":true,"responseBodyPlainText":"Out","startTime":"1000"}));
    let config = account(&url, SCOPES);
    let shown = ask(config.clone(), None).unwrap();
    // Only the message is edited: the times go back as they were shown.
    let change = json!({"status":shown["status"],"internalReplyMessage":"Back soon.",
        "scheduledStartDateTime":shown["scheduledStartDateTime"],"scheduledEndDateTime":null});
    let saved = ask(config, Some(change)).unwrap();
    assert_eq!(saved["internalReplyMessage"], "Back soon.");
    let now = there.lock().unwrap();
    assert_eq!(now["startTime"], "1000", "{now}");
    assert!(now.get("endTime").is_none(), "{now}");
}
