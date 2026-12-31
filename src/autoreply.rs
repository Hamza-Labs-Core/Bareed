//! Automatic replies for Microsoft, Gmail and ManageSieve accounts: Microsoft
//! Graph's mailboxSettings.automaticRepliesSetting, Gmail's vacation
//! responder, the settings form's values, and the banner the mail view shows
//! while replies are on.
//!
//! Bareed keeps the setting in a plain-text shape of its own:
//! `status` (disabled, alwaysEnabled, scheduled), `externalAudience` (none,
//! contactsOnly, all), `scheduledStartDateTime` / `scheduledEndDateTime`
//! (`{dateTime, timeZone}` exactly as Microsoft keeps them), the two reply
//! messages as plain text, and `mailboxTimeZone`.
use crate::{store::val, Result};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use serde_json::{json, Value};

pub const STATUSES: [&str; 3] = ["disabled", "alwaysEnabled", "scheduled"];
pub const AUDIENCES: [&str; 3] = ["none", "contactsOnly", "all"];
/// The form's names for the statuses and audiences, in the same order.
pub const STATUS_CHOICES: [&str; 3] = ["Off", "On", "On during a time range"];
pub const AUDIENCE_CHOICES: [&str; 3] = ["No", "My contacts only", "Everyone outside"];
pub const BLOCK: &str = "Block time on my calendar";
pub const DECLINE: &str = "Decline invitations on my calendar";
pub const CANCEL: &str = "Cancel meetings I organize";
pub const RANGE: &str = "Choose a time range with a recognized time zone for calendar changes.";
pub fn interval(setting: &Value) -> Result<(DateTime<Utc>, DateTime<Utc>)> {
    if let (Some(start), Some(end)) = (
        pair_instant(&setting["scheduledStartDateTime"]),
        pair_instant(&setting["scheduledEndDateTime"]),
    ) {
        if setting["status"] == "scheduled" && start < end {
            return Ok((start, end));
        }
    }
    Err(crate::i18n::tr(RANGE).into())
}

/// Check Microsoft mailboxes every 30 minutes (the timer ticks every 2 s).
pub const CHECK_TICKS: u32 = 900;
pub const NOT_AVAILABLE: &str = "Automatic replies aren't available for this account type in Bareed. Set them up on your email provider's website.";
pub const NEEDS_CONSENT: &str = "Bareed needs your permission to manage automatic replies. Reconnect this account (Settings → Add account) and allow it, then try again.";

/// Shown when a Google sign-in may not change Gmail's settings yet.
pub const GMAIL_NEEDS_CONSENT: &str = "Bareed needs your permission to manage automatic replies in Gmail. Choose Reconnect and allow it in your browser.";

/// The form's name for a stored value, from two parallel lists.
pub fn label(values: &[&str; 3], labels: &[&'static str; 3], value: &str) -> &'static str {
    values
        .iter()
        .position(|v| *v == value)
        .map_or(labels[0], |i| labels[i])
}
/// The stored value for a form choice.
pub fn value(values: &[&'static str; 3], labels: &[&str; 3], choice: &str) -> &'static str {
    labels
        .iter()
        .position(|l| *l == choice)
        .map_or(values[0], |i| values[i])
}

/// A reply message as Microsoft keeps it (usually HTML) made plain text.
fn plain(message: &str) -> String {
    if message.contains('<') {
        crate::rich::plain(&crate::provider::mime::safe_html(
            &message.replace("<strong>", "**").replace("</strong>", "**"),
        ))
        .trim()
        .to_owned()
    } else {
        message.replace("\r\n", "\n").trim().to_owned()
    }
}
/// Plain text as an HTML reply message, line breaks kept.
pub fn html(text: &str) -> String {
    let escaped = text
        .replace("\r\n", "\n")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    // Only paired emphasis markers generate markup, after escaping all input.
    let mut rest = escaped.as_str();
    let mut body = String::new();
    while let Some((before, tail)) = rest.split_once("**") {
        let Some((bold, after)) = tail.split_once("**") else {
            break;
        };
        body.push_str(before);
        body.push_str("<strong>");
        body.push_str(bold);
        body.push_str("</strong>");
        rest = after;
    }
    body.push_str(rest);
    format!("<html><body>{}</body></html>", body.replace('\n', "<br>"))
}

/// Microsoft's mailboxSettings (as GET or PATCH returns them) in Bareed's shape.
pub fn from_graph(settings: &Value) -> Result<Value> {
    let s = settings
        .get("automaticRepliesSetting")
        .filter(|s| s.is_object())
        .ok_or(crate::i18n::tr(
            "Microsoft didn't return the automatic replies setting.",
        ))?;
    let status = val(s, "/status");
    if !STATUSES.contains(&status.as_str()) {
        return Err(crate::i18n::tr1(
            "Microsoft returned an automatic replies status Bareed doesn't know ({}).",
            &status,
        )
        .into());
    }
    let time = |key: &str| json!({"dateTime":val(s, &format!("/{key}/dateTime")),"timeZone":val(s, &format!("/{key}/timeZone"))});
    Ok(json!({
        "status": status,
        "externalAudience": if AUDIENCES.contains(&val(s, "/externalAudience").as_str()) { val(s, "/externalAudience") } else { "none".into() },
        "scheduledStartDateTime": time("scheduledStartDateTime"),
        "scheduledEndDateTime": time("scheduledEndDateTime"),
        "internalReplyMessage": plain(&val(s, "/internalReplyMessage")),
        "externalReplyMessage": plain(&val(s, "/externalReplyMessage")),
        "mailboxTimeZone": val(settings, "/timeZone"),
    }))
}

/// The PATCH body for a change made in Bareed. Only what the change names
/// is sent: a status with no messages keeps the messages on the server.
pub fn to_graph(change: &Value) -> Result<Value> {
    let status = val(change, "/status");
    if !STATUSES.contains(&status.as_str()) {
        return Err(crate::i18n::tr("Choose whether automatic replies are on.").into());
    }
    let mut setting = json!({"status":status});
    if let Some(audience) = change["externalAudience"].as_str() {
        if !AUDIENCES.contains(&audience) {
            return Err(
                crate::i18n::tr("Choose who outside your organization gets replies.").into(),
            );
        }
        setting["externalAudience"] = json!(audience);
    }
    let scheduled = status == "scheduled";
    for key in ["scheduledStartDateTime", "scheduledEndDateTime"] {
        let t = &change[key];
        if t.is_null() {
            if scheduled {
                return Err(crate::i18n::tr("Enter when automatic replies start and end.").into());
            }
            continue;
        }
        // Sent exactly as given: a time Microsoft returned (fraction of a
        // second included) goes back unchanged.
        let at = val(t, "/dateTime");
        let zone = val(t, "/timeZone");
        if graph_time(&at).is_none() || zone.trim().is_empty() {
            return Err(crate::i18n::tr(
                "Enter when automatic replies start and end, with a time zone.",
            )
            .into());
        }
        setting[key] = json!({"dateTime":at,"timeZone":zone});
    }
    for key in ["internalReplyMessage", "externalReplyMessage"] {
        if let Some(text) = change[key].as_str() {
            setting[key] = json!(html(text));
        }
    }
    Ok(json!({"automaticRepliesSetting":setting}))
}

/// A time in Gmail's setting: milliseconds, as text.
fn gmail_time(setting: &Value, key: &str) -> Option<DateTime<Utc>> {
    let ms = setting[key]
        .as_i64()
        .or_else(|| setting[key].as_str()?.trim().parse().ok())?;
    DateTime::from_timestamp_millis(ms).filter(|_| ms > 0)
}
/// The reply Gmail sends, as plain text. The HTML one goes before the other.
fn gmail_message(setting: &Value) -> String {
    match val(setting, "/responseBodyHtml") {
        html if html.trim().is_empty() => plain(&val(setting, "/responseBodyPlainText")),
        html => plain(&html),
    }
}
/// Gmail's vacation responder in Bareed's shape, its times in this
/// computer's time zone. Gmail also takes a start or an end alone: the other
/// is null then.
pub fn from_gmail(setting: &Value, now: DateTime<Utc>) -> Value {
    let zone = crate::zones::local_name();
    let pair = |at: Option<DateTime<Utc>>| match at {
        Some(at) => {
            let (wall, zone) = match crate::zones::wall_clock(at, &zone) {
                Some(wall) => (wall, zone.as_str()),
                None => (at.naive_utc(), "UTC"),
            };
            json!({"dateTime":wall.format("%Y-%m-%dT%H:%M:%S%.f").to_string(),"timeZone":zone})
        }
        None => Value::Null,
    };
    let (start, end) = (
        gmail_time(setting, "startTime"),
        gmail_time(setting, "endTime"),
    );
    let status = if setting["enableAutoReply"] != true {
        "disabled"
    } else if end.is_some() || start.is_some_and(|start| start > now) {
        "scheduled"
    } else {
        "alwaysEnabled"
    };
    let audience = if setting["restrictToDomain"] == true {
        "none"
    } else if setting["restrictToContacts"] == true {
        "contactsOnly"
    } else {
        "all"
    };
    json!({
        "status": status,
        "externalAudience": audience,
        "scheduledStartDateTime": pair(start),
        "scheduledEndDateTime": pair(end),
        "internalReplyMessage": gmail_message(setting),
        "mailboxTimeZone": zone,
        "canSchedule": true,
    })
}
/// Whether Gmail can take a change: the same rules as Microsoft's, but a
/// schedule needs only one of its times.
pub fn check_gmail(change: &Value) -> Result<()> {
    const TIMES: [&str; 2] = ["scheduledStartDateTime", "scheduledEndDateTime"];
    let mut whole = change.clone();
    if change["status"] == "scheduled" {
        let one = TIMES
            .iter()
            .map(|key| &change[*key])
            .find(|time| !time.is_null())
            .ok_or(crate::i18n::tr(
                "Enter when automatic replies start or end.",
            ))?;
        for key in TIMES {
            if change[key].is_null() {
                whole[key] = one.clone();
            }
        }
    }
    to_graph(&whole).map(drop)
}
/// Gmail's whole setting after a change made in Bareed: Gmail replaces all of
/// it. The subject, who gets replies, and the formatting of a message left as
/// it was stay as they are in `current`.
pub fn to_gmail(change: &Value, current: &Value, now: DateTime<Utc>) -> Result<Value> {
    use crate::i18n::tr;
    check_gmail(change)?;
    let status = val(change, "/status");
    let shown = from_gmail(current, now);
    let mut next = if current.is_object() {
        current.clone()
    } else {
        json!({})
    };
    let mut drop = vec![];
    next["enableAutoReply"] = json!(status != "disabled");
    if let Some(text) = change["internalReplyMessage"].as_str().map(str::trim) {
        if shown["internalReplyMessage"] != text {
            drop.push("responseBodyPlainText");
            if text.is_empty() {
                drop.push("responseBodyHtml");
            } else {
                next["responseBodyHtml"] = json!(html(text));
            }
        }
    }
    if let Some(audience) = change["externalAudience"].as_str() {
        next["restrictToDomain"] = json!(audience == "none");
        next["restrictToContacts"] = json!(audience == "contactsOnly");
    }
    if status == "alwaysEnabled" {
        drop.extend(["startTime", "endTime"]);
    }
    if status == "scheduled" {
        let mut bounds = vec![];
        for (ours, theirs) in [
            ("scheduledStartDateTime", "startTime"),
            ("scheduledEndDateTime", "endTime"),
        ] {
            if change[ours].is_null() {
                drop.push(theirs);
                continue;
            }
            // A time left as shown goes back to the millisecond.
            let kept = gmail_time(current, theirs).filter(|_| change[ours] == shown[ours]);
            let at = kept.or_else(|| pair_instant(&change[ours])).ok_or(tr(
                "Enter when automatic replies start and end, with a time zone.",
            ))?;
            next[theirs] = json!(at.timestamp_millis().to_string());
            bounds.push(at);
        }
        if matches!(bounds[..], [start, end] if end <= start) {
            return Err(tr("Automatic replies must end after they start.").into());
        }
    }
    if let Some(fields) = next.as_object_mut() {
        for field in drop {
            fields.remove(field);
        }
    }
    if status != "disabled" && gmail_message(&next).is_empty() {
        return Err(tr("Write the automatic reply.").into());
    }
    Ok(next)
}

/// A Graph dateTime: "2026-12-20T08:00:00", with or without a fraction of
/// a second of any length ("2026-12-20T08:00:00.0000000", Microsoft's form).
/// Digits past nanoseconds are dropped.
pub fn graph_time(at: &str) -> Option<NaiveDateTime> {
    let (whole, fraction) = match at.trim().split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (at.trim(), None),
    };
    let t = NaiveDateTime::parse_from_str(whole, "%Y-%m-%dT%H:%M:%S").ok()?;
    let Some(fraction) = fraction else {
        return Some(t);
    };
    if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let nanos: u32 = format!("{:0<9}", &fraction[..fraction.len().min(9)])
        .parse()
        .ok()?;
    Some(t + Duration::nanoseconds(nanos.into()))
}
/// A stored dateTime as a date and time: Graph's form, or minutes only.
pub fn parse_time(at: &str) -> Option<NaiveDateTime> {
    graph_time(at).or_else(|| NaiveDateTime::parse_from_str(at.trim(), "%Y-%m-%dT%H:%M").ok())
}
/// A form time ("2026-12-20 08:00") as Microsoft's dateTime.
pub fn form_time(text: &str) -> Result<String> {
    let t = text.trim().replace('T', " ");
    NaiveDateTime::parse_from_str(&t, "%Y-%m-%d %H:%M")
        .map(|t| t.format("%Y-%m-%dT%H:%M:%S").to_string())
        .map_err(|_| {
            crate::i18n::tr1(
                "Enter times as YYYY-MM-DD HH:MM, for example 2026-12-24 09:00 (got \"{}\").",
                &text.trim(),
            )
            .into()
        })
}
/// A form time that may name its own time zone after it, in brackets
/// ("2026-12-20 08:00 (Custom Zone)"), as Microsoft's dateTime and that zone.
pub fn form_entry(text: &str) -> Result<(String, Option<String>)> {
    let t = text.trim();
    if let Some((time, rest)) = t.strip_suffix(')').and_then(|t| t.split_once('(')) {
        if !rest.trim().is_empty() {
            return Ok((form_time(time)?, Some(rest.trim().to_owned())));
        }
    }
    Ok((form_time(t)?, None))
}

/// No time zone is more than 14 hours from UTC.
const WIDEST_OFFSET: i64 = 14;

/// One end of a schedule: the time as written, its zone's name, and the
/// exact instant when Bareed knows the zone.
struct Bound {
    written: NaiveDateTime,
    zone: String,
    at: Option<DateTime<Utc>>,
}
fn bound(setting: &Value, key: &str) -> Option<Bound> {
    let written = parse_time(&val(setting, &format!("/{key}/dateTime")))?;
    let zone = val(setting, &format!("/{key}/timeZone"));
    let at = crate::zones::instant(written, &zone);
    Some(Bound { written, zone, at })
}
/// A `{dateTime, timeZone}` pair as the form shows it in `zone`: the same
/// instant, converted when both zones are known. A time that can't be
/// converted shows as written with its own zone after it in brackets
/// (`form_entry` reads it back in that zone), so it is never taken for a
/// time in `zone`.
pub fn shown_in(pair: &Value, zone: &str) -> String {
    let Some(written) = parse_time(&val(pair, "/dateTime")) else {
        return String::new();
    };
    let own = val(pair, "/timeZone");
    let text = |t: NaiveDateTime| t.format("%Y-%m-%d %H:%M").to_string();
    if own.trim() == zone.trim() || own.trim().is_empty() {
        return text(written);
    }
    match crate::zones::instant(written, &own).and_then(|at| crate::zones::wall_clock(at, zone)) {
        Some(local) => text(local),
        None => format!("{} ({})", text(written), own.trim()),
    }
}
/// A `{dateTime, timeZone}` pair as an exact instant, when its zone is known.
pub fn pair_instant(pair: &Value) -> Option<DateTime<Utc>> {
    crate::zones::instant(
        parse_time(&val(pair, "/dateTime"))?,
        &val(pair, "/timeZone"),
    )
}
/// The instant by which a bound has surely passed: exact when its zone is
/// known, else once it has passed in every zone.
fn sure(b: &Bound) -> DateTime<Utc> {
    b.at.unwrap_or_else(|| (b.written + Duration::hours(WIDEST_OFFSET)).and_utc())
}

/// The banner the mail view shows for `email`'s automatic replies, or
/// nothing while they are off. Times show as written, in their own zone.
/// A schedule in a time zone Bareed doesn't know shows until its end has
/// passed everywhere.
pub fn banner(email: &str, setting: &Value, now: DateTime<Utc>) -> String {
    use crate::i18n::{format_short_month_day_year, tr1, tr2};
    let email_shown = crate::bidi::safe_address(email);
    match val(setting, "/status").as_str() {
        "alwaysEnabled" => tr1("Automatic replies are on for {}.", &email_shown),
        "scheduled" => {
            let start = bound(setting, "scheduledStartDateTime");
            let Some(end) = bound(setting, "scheduledEndDateTime") else {
                // Without an end they are on from the start.
                return match start {
                    Some(s) if now >= sure(&s) => {
                        tr1("Automatic replies are on for {}.", &email_shown)
                    }
                    _ => tr1("Automatic replies are scheduled for {}.", &email_shown),
                };
            };
            let at = |b: &Bound| {
                format!(
                    "{} {}",
                    format_short_month_day_year(b.written.date()),
                    b.written.format("%H:%M")
                )
            };
            let until = format!("{} ({})", at(&end), end.zone);
            let from = |s: &Bound| {
                if s.zone == end.zone {
                    at(s)
                } else {
                    format!("{} ({})", at(s), s.zone)
                }
            };
            if now >= sure(&end) {
                return String::new();
            }
            if end.at.is_none() {
                return match &start {
                    Some(s) => crate::i18n::tr_fmt(
                        "Automatic replies for {} are scheduled from {} to {}.",
                        &[&email_shown, &from(s), &until],
                    ),
                    None => tr2(
                        "Automatic replies for {} are scheduled until {}.",
                        &email_shown,
                        &until,
                    ),
                };
            }
            match &start {
                // A start in an unknown zone stays "scheduled" until it has passed everywhere.
                Some(s) if now < sure(s) => crate::i18n::tr_fmt(
                    "Automatic replies for {} are scheduled from {} to {}.",
                    &[&email_shown, &from(s), &until],
                ),
                _ => tr2(
                    "Automatic replies are on for {} until {}.",
                    &email_shown,
                    &until,
                ),
            }
        }
        _ => String::new(),
    }
}

/// When the banner for `setting` next changes on its own (a schedule
/// starting or ending), so the mail view can show it again then.
pub fn next_change(setting: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if val(setting, "/status") != "scheduled" {
        return None;
    }
    [
        bound(setting, "scheduledStartDateTime"),
        bound(setting, "scheduledEndDateTime"),
    ]
    .into_iter()
    .flatten()
    .map(|b| sure(&b))
    .filter(|t| *t > now)
    .min()
}

/// Background reads of the setting due at timer tick `clock`, so the banner
/// follows changes made in Outlook: each Microsoft mailbox when Bareed first
/// sees it, then every `CHECK_TICKS`. `last` holds each mailbox's last check.
pub fn checks(
    accounts: &[(String, String)],
    clock: u32,
    last: &mut std::collections::HashMap<String, u32>,
) -> Vec<(String, Value)> {
    last.retain(|id, _| accounts.iter().any(|(a, _)| a == id));
    let mut work = vec![];
    for (id, _) in accounts
        .iter()
        .filter(|(_, provider)| provider == "outlook")
    {
        let due = last
            .get(id)
            .is_none_or(|&t| clock.wrapping_sub(t) >= CHECK_TICKS);
        if due {
            last.insert(id.clone(), clock);
            work.push((id.clone(), json!({"op":"auto-replies-read"})));
        }
    }
    work
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().to_utc()
    }

    #[test]
    fn graph_settings_read_as_plain_text_and_changes_patch_only_what_they_name() {
        let graph = json!({"timeZone":"Pacific Standard Time","automaticRepliesSetting":{
            "status":"scheduled","externalAudience":"contactsOnly",
            "scheduledStartDateTime":{"dateTime":"2026-12-20T08:00:00.0000000","timeZone":"Pacific Standard Time"},
            "scheduledEndDateTime":{"dateTime":"2026-12-27T17:00:00.0000000","timeZone":"Pacific Standard Time"},
            "internalReplyMessage":"<html><body><div>Away until <b>Monday</b>.</div></body></html>",
            "externalReplyMessage":"Away."}});
        let s = from_graph(&graph).unwrap();
        assert_eq!(s["status"], "scheduled");
        assert_eq!(s["externalAudience"], "contactsOnly");
        assert_eq!(s["internalReplyMessage"], "Away until Monday.");
        assert_eq!(s["externalReplyMessage"], "Away.");
        assert_eq!(s["mailboxTimeZone"], "Pacific Standard Time");
        assert_eq!(
            s["scheduledEndDateTime"],
            json!({"dateTime":"2026-12-27T17:00:00.0000000","timeZone":"Pacific Standard Time"})
        );
        assert!(from_graph(&json!({"timeZone":"UTC"})).is_err());
        assert!(from_graph(&json!({"automaticRepliesSetting":{"status":"sometimes"}})).is_err());

        assert_eq!(
            to_graph(&json!({"status":"disabled"})).unwrap(),
            json!({"automaticRepliesSetting":{"status":"disabled"}})
        );
        let body = to_graph(&json!({"status":"alwaysEnabled","externalAudience":"all","internalReplyMessage":"Out <today>\nBack & well"})).unwrap();
        assert_eq!(
            body,
            json!({"automaticRepliesSetting":{"status":"alwaysEnabled","externalAudience":"all",
            "internalReplyMessage":"<html><body>Out &lt;today&gt;<br>Back &amp; well</body></html>"}})
        );
        assert!(
            to_graph(&json!({"status":"scheduled"})).is_err(),
            "a schedule needs its times"
        );
        assert!(to_graph(&json!({"status":"on"})).is_err());
        assert!(to_graph(&json!({"status":"disabled","externalAudience":"friends"})).is_err());
        let bad = json!({"status":"scheduled","scheduledStartDateTime":{"dateTime":"tomorrow","timeZone":"UTC"},
                         "scheduledEndDateTime":{"dateTime":"2026-12-27T17:00:00","timeZone":"UTC"}});
        assert!(to_graph(&bad).is_err());
    }

    #[test]
    fn times_as_microsoft_returns_them_go_back_unchanged() {
        // Microsoft returns seven digits of fraction; any number is accepted
        // and the text is sent back exactly as it came.
        for at in [
            "2026-12-20T08:00:00",
            "2026-12-20T08:00:00.0000000",
            "2026-12-20T08:00:00.5",
            "2026-12-20T08:00:00.1234567891234",
        ] {
            let pair = json!({"dateTime":at,"timeZone":"Pacific Standard Time"});
            let body = to_graph(&json!({"status":"scheduled","scheduledStartDateTime":pair,"scheduledEndDateTime":pair})).unwrap();
            assert_eq!(
                body["automaticRepliesSetting"]["scheduledStartDateTime"], pair,
                "{at}"
            );
            assert_eq!(
                body["automaticRepliesSetting"]["scheduledEndDateTime"], pair,
                "{at}"
            );
        }
        let start = |at: &str| {
            to_graph(
                &json!({"status":"disabled","scheduledStartDateTime":{"dateTime":at,"timeZone":"UTC"}}),
            )
        };
        for bad in [
            "2026-12-20T08:00:00.",
            "2026-12-20T08:00:00.5Z",
            "2026-12-20T08:00:00.x",
            "2026-12-20T08:00",
            "2026-12-20",
        ] {
            assert!(start(bad).is_err(), "{bad}");
        }
        let t = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").unwrap();
        assert_eq!(
            graph_time("2026-12-20T08:00:00.0000000"),
            Some(t("2026-12-20T08:00:00"))
        );
        assert_eq!(
            graph_time(" 2026-12-20T08:00:00.25 "),
            Some(t("2026-12-20T08:00:00.25"))
        );
        assert_eq!(
            graph_time("2026-12-20T08:00:00.1234567891"),
            Some(t("2026-12-20T08:00:00.123456789"))
        );
        assert_eq!(
            parse_time("2026-12-20T08:00"),
            Some(t("2026-12-20T08:00:00"))
        );
        assert_eq!(parse_time("2026-12-20T08:00:00.x"), None);
    }

    #[test]
    fn form_times_keep_their_time_zone() {
        assert_eq!(
            form_time("2026-12-20 08:00").unwrap(),
            "2026-12-20T08:00:00"
        );
        assert_eq!(
            form_time(" 2026-12-20T08:30 ").unwrap(),
            "2026-12-20T08:30:00"
        );
        assert!(form_time("20/12/2026 08:00").is_err());
        let utc = |at: &str| json!({"dateTime":at,"timeZone":"UTC"});
        assert_eq!(
            shown_in(&utc("2026-12-20T08:00:00.0000000"), "UTC"),
            "2026-12-20 08:00"
        );
        assert_eq!(
            shown_in(&utc("2026-12-20T08:00:00"), "UTC"),
            "2026-12-20 08:00"
        );
        assert_eq!(shown_in(&utc(""), "UTC"), "");
        // Shown in another zone: the same instant, converted.
        let tokyo =
            json!({"dateTime":"2026-12-20T08:00:00.0000000","timeZone":"Tokyo Standard Time"});
        assert_eq!(shown_in(&tokyo, "Tokyo Standard Time"), "2026-12-20 08:00");
        assert_eq!(
            shown_in(&tokyo, "W. Europe Standard Time"),
            "2026-12-20 00:00"
        );
        // A time that can't be converted keeps its own zone beside it.
        assert_eq!(
            shown_in(&tokyo, "Mars Standard Time"),
            "2026-12-20 08:00 (Tokyo Standard Time)"
        );
        let custom =
            json!({"dateTime":"2026-12-20T08:00:00.0000000","timeZone":"tzone://Microsoft/Custom"});
        assert_eq!(
            shown_in(&custom, "Tokyo Standard Time"),
            "2026-12-20 08:00 (tzone://Microsoft/Custom)"
        );
        assert_eq!(
            shown_in(&custom, "tzone://Microsoft/Custom"),
            "2026-12-20 08:00",
            "already in the shown zone"
        );
        // And reads back in that zone.
        assert_eq!(
            form_entry("2026-12-20 08:00 (tzone://Microsoft/Custom)").unwrap(),
            (
                "2026-12-20T08:00:00".to_owned(),
                Some("tzone://Microsoft/Custom".to_owned())
            )
        );
        assert_eq!(
            form_entry(" 2026-12-21 09:30 ").unwrap(),
            ("2026-12-21T09:30:00".to_owned(), None)
        );
        assert!(form_entry("2026-12-21 09:30 ()").is_err());
        assert!(form_entry("soon (UTC)").is_err());
        assert_eq!(pair_instant(&tokyo), Some(at("2026-12-19T23:00:00Z")));
        assert_eq!(
            label(&STATUSES, &STATUS_CHOICES, "scheduled"),
            "On during a time range"
        );
        assert_eq!(
            value(&AUDIENCES, &AUDIENCE_CHOICES, "My contacts only"),
            "contactsOnly"
        );
    }

    #[test]
    fn the_banner_shows_while_replies_are_on_or_still_to_come() {
        let now = at("2026-12-21T12:00:00Z");
        let off = json!({"status":"disabled"});
        assert_eq!(banner("me@x.test", &off, now), "");
        assert_eq!(
            banner("me@x.test", &json!({"status":"alwaysEnabled"}), now),
            "Automatic replies are on for \u{2066}me@x.test\u{2069}."
        );
        let window = |start: &str, end: &str, zone: &str| {
            json!({"status":"scheduled",
            "scheduledStartDateTime":{"dateTime":start,"timeZone":zone},"scheduledEndDateTime":{"dateTime":end,"timeZone":zone}})
        };
        // UTC: exact.
        let utc = window(
            "2026-12-20T08:00:00.0000000",
            "2026-12-27T17:00:00.0000000",
            "UTC",
        );
        assert_eq!(banner("me@x.test", &utc, now), "Automatic replies are on for \u{2066}me@x.test\u{2069} until Dec 27, 2026 17:00 (UTC).");
        assert!(banner("me@x.test", &utc, at("2026-12-19T12:00:00Z"))
            .contains("scheduled from Dec 20, 2026 08:00"));
        assert_eq!(
            banner("me@x.test", &utc, at("2026-12-27T17:00:00Z")),
            "",
            "over"
        );
        // A Windows zone: exact instants, daylight saving time included.
        // 08:00 Pacific on Dec 20 is 16:00 UTC; 17:00 on Dec 27 is 01:00 UTC on Dec 28.
        let pacific = window(
            "2026-12-20T08:00:00.0000000",
            "2026-12-27T17:00:00.0000000",
            "Pacific Standard Time",
        );
        let scheduled = "Automatic replies for \u{2066}me@x.test\u{2069} are scheduled from Dec 20, 2026 08:00 to Dec 27, 2026 17:00 (Pacific Standard Time).";
        let on = "Automatic replies are on for \u{2066}me@x.test\u{2069} until Dec 27, 2026 17:00 (Pacific Standard Time).";
        assert_eq!(
            banner("me@x.test", &pacific, at("2026-12-20T15:59:00Z")),
            scheduled
        );
        assert_eq!(
            banner("me@x.test", &pacific, at("2026-12-20T16:00:00Z")),
            on,
            "on from the exact start"
        );
        assert_eq!(banner("me@x.test", &pacific, now), on);
        assert_eq!(
            banner("me@x.test", &pacific, at("2026-12-28T00:59:00Z")),
            on
        );
        assert_eq!(
            banner("me@x.test", &pacific, at("2026-12-28T01:00:00Z")),
            "",
            "gone at the exact end"
        );
        assert_eq!(
            next_change(&pacific, at("2026-12-19T00:00:00Z")),
            Some(at("2026-12-20T16:00:00Z"))
        );
        assert_eq!(next_change(&pacific, now), Some(at("2026-12-28T01:00:00Z")));
        assert_eq!(next_change(&pacific, at("2026-12-28T01:00:00Z")), None);
        assert_eq!(next_change(&utc, now), Some(at("2026-12-27T17:00:00Z")));
        assert_eq!(next_change(&off, now), None);
        // In summer the same zone is an hour closer to UTC.
        let summer = window(
            "2026-07-01T09:00:00",
            "2026-07-03T09:00:00",
            "Pacific Standard Time",
        );
        assert!(banner("me@x.test", &summer, at("2026-07-01T15:59:00Z")).contains("scheduled from"));
        assert!(banner("me@x.test", &summer, at("2026-07-01T16:00:00Z")).contains("are on"));
        assert_eq!(banner("me@x.test", &summer, at("2026-07-03T16:00:00Z")), "");
        // Start and end in different zones: each read in its own.
        let mixed = json!({"status":"scheduled",
            "scheduledStartDateTime":{"dateTime":"2026-12-20T08:00:00","timeZone":"Tokyo Standard Time"},
            "scheduledEndDateTime":{"dateTime":"2026-12-27T17:00:00","timeZone":"W. Europe Standard Time"}});
        assert_eq!(banner("me@x.test", &mixed, at("2026-12-19T22:59:00Z")),
            "Automatic replies for \u{2066}me@x.test\u{2069} are scheduled from Dec 20, 2026 08:00 (Tokyo Standard Time) to Dec 27, 2026 17:00 (W. Europe Standard Time).");
        assert!(banner("me@x.test", &mixed, at("2026-12-19T23:00:00Z")).contains("are on"));
        assert_eq!(banner("me@x.test", &mixed, at("2026-12-27T16:00:00Z")), "");
        // Gmail takes a start alone: on from then, with no end to name.
        let open = json!({"status":"scheduled","scheduledStartDateTime":{"dateTime":"2026-12-20T08:00:00","timeZone":"UTC"},"scheduledEndDateTime":null});
        assert!(banner("me@x.test", &open, at("2026-12-20T07:59:00Z")).contains("scheduled for"));
        assert!(banner("me@x.test", &open, at("2026-12-20T08:00:00Z")).contains("are on for"));
        assert_eq!(
            next_change(&open, at("2026-12-20T07:59:00Z")),
            Some(at("2026-12-20T08:00:00Z"))
        );
        // An unknown zone: the times as written, shown until the end has passed in every zone.
        let unknown = window(
            "2026-12-20T08:00:00.0000000",
            "2026-12-27T17:00:00.0000000",
            "tzone://Microsoft/Custom",
        );
        let text = banner("me@x.test", &unknown, now);
        assert_eq!(text, "Automatic replies for \u{2066}me@x.test\u{2069} are scheduled from Dec 20, 2026 08:00 to Dec 27, 2026 17:00 (tzone://Microsoft/Custom).");
        assert_ne!(
            banner("me@x.test", &unknown, at("2026-12-28T06:59:00Z")),
            ""
        );
        assert_eq!(
            banner("me@x.test", &unknown, at("2026-12-28T07:00:00Z")),
            ""
        );
        assert_eq!(next_change(&unknown, now), Some(at("2026-12-28T07:00:00Z")));
    }

    #[test]
    fn microsoft_mailboxes_are_checked_at_first_sight_then_every_half_hour() {
        let accounts = [
            ("o".to_owned(), "outlook".to_owned()),
            ("i".to_owned(), "imap".to_owned()),
        ];
        let mut last = Default::default();
        let ids = |w: Vec<(String, Value)>| {
            w.into_iter()
                .map(|(a, r)| format!("{a}:{}", r["op"].as_str().unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(checks(&accounts, 5, &mut last)),
            ["o:auto-replies-read"]
        );
        assert!(checks(&accounts, 6, &mut last).is_empty());
        assert!(checks(&accounts, 5 + CHECK_TICKS - 1, &mut last).is_empty());
        assert_eq!(
            ids(checks(&accounts, 5 + CHECK_TICKS, &mut last)),
            ["o:auto-replies-read"]
        );
        // A mailbox removed and connected again is checked at once.
        assert!(checks(&[], 1000, &mut last).is_empty());
        assert_eq!(
            ids(checks(&accounts, 1001, &mut last)),
            ["o:auto-replies-read"]
        );
    }
}
