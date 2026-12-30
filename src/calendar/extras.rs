//! Optional sources are independent of the provider calendars and of each other.
use super::LOCAL;
use crate::{
    Result,
    i18n::tr,
    invitation,
    store::{Store, local, uid, val},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const BAD: &str = "Choose a valid calendar file with event IDs.";
const WEATHER: &str = "forecast";
pub(crate) const FAILED: &str = "Calendar refresh failed. Check the source and try again.";
pub(crate) const COUNTRIES: &[(&str, &str)] = &[
    ("US", "United States"),
    ("CA", "Canada"),
    ("GB", "United Kingdom"),
    ("EG", "Egypt"),
    ("SA", "Saudi Arabia"),
    ("AE", "United Arab Emirates"),
    ("IN", "India"),
    ("FR", "France"),
    ("DE", "Germany"),
    ("JO", "Jordan"),
];

fn identity(uid: &str, occurrence: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(json!([uid, occurrence]).to_string().as_bytes())
    )
}
fn parse(bytes: &[u8]) -> Result<Vec<Value>> {
    let mut events = BTreeMap::new();
    let items = invitation::calendar_items(bytes).ok_or(tr(BAD))?;
    for m in items {
        if m.uid.is_empty() || m.start.is_none() && !m.cancelled {
            return Err(tr(BAD).into());
        }
        let mut v = m.calendar_record();
        let key = identity(&m.uid, &v["originalStart"]);
        v["id"] = json!(key);
        if m.occurrence.is_some() {
            v["seriesMasterId"] = json!(identity(&m.uid, &Value::Null));
            if m.cancelled {
                v["start"] = v["originalStart"].clone();
            }
        } else {
            for gone in m.left_out() {
                let when = m.about(Some(gone.clone())).to_json()["originalStart"].clone();
                let eid = identity(&m.uid, &when);
                events.entry(eid.clone()).or_insert_with(||json!({"id":eid,"seriesMasterId":key,"originalStart":when,"start":when,"isAllDay":gone.all_day,"isCancelled":true}));
            }
        }
        if let Some(rule) = m.recurrence() {
            v["recurrence"] = rule;
        }
        // A data import never invites or sends replies to people in the file.
        for name in ["method", "attendees", "organizer"] {
            crate::store::remove_field(&mut v, name);
        }
        events.insert(key, v);
    }
    Ok(events
        .into_values()
        .filter(|v| v["isCancelled"] != true || v["seriesMasterId"].is_string())
        .collect())
}

pub(crate) fn import(s: &Store, a: &str, target: &str, bytes: &[u8]) -> Result<usize> {
    let here = target == local::CALENDAR;
    let owner = if here { LOCAL } else { a };
    let source = if here {
        Value::Null
    } else {
        s.calendars(a)?
            .into_iter()
            .find(|v| v["id"] == target && v["canEdit"] == true)
            .ok_or(tr("This calendar cannot be changed."))?
    };
    let events = parse(bytes)?;
    if events.is_empty() {
        return Err(tr(BAD).into());
    }
    let mut count = 0;
    let _batch = s.calendar_batch();
    for mut event in events {
        let id = val(&event, "/id");
        let key = identity(target, &json!(id));
        let _lock = s.lock_event(owner, &key);
        if !s.extra(owner, "imports", &key)?.is_null() {
            continue;
        }
        if !here {
            if event["isCancelled"] == true {
                continue;
            }
            let config = s.config(a)?;
            if config["provider"] == "outlook" {
                if let Some(fields) = event.as_object_mut() {
                    fields.retain(|k, _| {
                        matches!(
                            k.as_str(),
                            "subject"
                                | "body"
                                | "location"
                                | "start"
                                | "end"
                                | "isAllDay"
                                | "recurrence"
                                | "sensitivity"
                                | "showAs"
                        )
                    });
                }
                event["transactionId"] = json!(key);
                event = crate::jobs::call(
                    s,
                    &config,
                    json!({"op":"organizer","kind":"calendar","calendar":target,"body":event}),
                )?;
            } else if target.starts_with("dav:") {
                let settings = s.dav_settings(a)?.ok_or(tr("Connect CalDAV first."))?;
                crate::jobs::caldav::write(&settings, &source, &Value::Null, &mut event, false)?;
            } else {
                return Err(tr("This calendar cannot be changed.").into());
            }
            if !event["id"].is_string() {
                return Err(tr(FAILED).into());
            }
            event["calendarId"] = json!(target);
        }
        let stored = s.save_item(owner, "calendar", event)?;
        s.put_extra(owner, "imports", &key, &json!(stored))?;
        count += 1;
    }
    tracing::info!(event = "calendar.imported", count, local = here);
    Ok(count)
}

pub(crate) fn subscribe(s: &Store, raw: &str) -> Result<String> {
    let raw = raw.trim();
    let https = raw
        .strip_prefix("webcal://")
        .map(|rest| format!("https://{rest}"));
    let url = url::Url::parse(https.as_deref().unwrap_or(raw)).map_err(|_| tr(FAILED))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
    {
        return Err(tr(FAILED).into());
    }
    let id = identity("subscription", &json!(url.as_str()));
    let _guard = s.lock_event(LOCAL, &id);
    let v = json!({"id":id,"label":url.host_str(),"url":url.as_str(),"version":uid()});
    if s.extra(LOCAL, "sources", &id)?.is_null() {
        s.put_extra(LOCAL, "sources", &id, &v)?;
    }
    tracing::info!(event = "calendar.subscribed");
    Ok(id)
}
pub(crate) fn disable(s: &Store, id: &str) -> Result<()> {
    let _guard = s.lock_event(LOCAL, id);
    loop {
        let v = s.extra(LOCAL, "sources", id)?;
        if v.is_null() {
            break;
        }
        s.replace_feed(&v, &Value::Null, &[])?;
    }
    tracing::info!(event = "calendar.disabled", forecast = id == WEATHER);
    Ok(())
}
pub(crate) fn weather(s: &Store, coords: &str) -> Result<()> {
    const LOCATION: &str = "Enter latitude and longitude separated by a comma.";
    if coords.trim().is_empty() {
        return disable(s, WEATHER);
    }
    let _guard = s.lock_event(LOCAL, WEATHER);
    let (lat, lon) = coords.split_once(',').ok_or(tr(LOCATION))?;
    let coordinate = |s: &str, max: f64| {
        s.trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.abs() <= max)
            .ok_or(tr(LOCATION))
    };
    let (lat, lon) = (coordinate(lat, 90.)?, coordinate(lon, 180.)?);
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&daily=temperature_2m_max&timezone=auto&forecast_days=1"
    );
    s.put_extra(
        LOCAL,
        "sources",
        WEATHER,
        &json!({"id":WEATHER,"version":uid(),"url":url,"coords":coords}),
    )?;
    tracing::info!(event = "forecast.enabled");
    Ok(())
}
pub(crate) fn forecast(s: &Store) -> Result<String> {
    Ok(val(&s.extra(LOCAL, "sources", WEATHER)?, "/display"))
}
pub(crate) fn download(url: &str) -> Result<Vec<u8>> {
    if crate::connectivity::POLICY.paused() {
        return Err(tr(FAILED).into());
    }
    let mut response = crate::provider::net::public_http(20)
        .get(url)
        .call()
        .map_err(|_| tr(FAILED))?;
    if !response.status().is_success() {
        return Err(tr(FAILED).into());
    }
    Ok(response
        .body_mut()
        .with_config()
        .limit(invitation::MAX_FILE as u64)
        .read_to_vec()
        .map_err(|_| tr(FAILED))?)
}
pub(crate) fn refresh(s: &Store, mut get: impl FnMut(&str) -> Result<Vec<u8>>) -> Result<()> {
    let mut failures = 0;
    for source in s.extras(LOCAL, "sources")? {
        let id = val(&source, "/id");
        if !source["url"].is_string() || s.extra(LOCAL, "sources", &id)? != source {
            continue;
        }
        let mut run = || -> Result<()> {
            let data = get(&val(&source, "/url"))?;
            let mut next = source.clone();
            let events = if id == WEATHER {
                let v: Value = serde_json::from_slice(&data)?;
                let temp = v["daily"]["temperature_2m_max"][0]
                    .as_f64()
                    .ok_or(tr(FAILED))?;
                next["display"] = json!(crate::i18n::tr1(
                    "High {} °C · Open-Meteo",
                    &format!("{temp:.0}")
                ));
                vec![]
            } else {
                parse(&data)?
            };
            s.replace_feed(&source, &next, &events)
        };
        if run().is_err() {
            failures += 1;
        }
    }
    if failures > 0 {
        tracing::warn!(event = "calendar.refresh_failed", failures);
        return Err(tr(FAILED).into());
    }
    Ok(())
}
pub(crate) fn holidays(s: &Store, country: &str) -> Result<()> {
    let dates: &[(&str, &str, &str)] = match country {
        "US" => &[
            ("07-04", "Independence Day", "عيد الاستقلال"),
            ("11-11", "Veterans Day", "يوم المحاربين القدامى"),
        ],
        "CA" => &[
            ("07-01", "Canada Day", "يوم كندا"),
            ("11-11", "Remembrance Day", "يوم الذكرى"),
        ],
        "GB" => &[
            ("12-25", "Christmas Day", "عيد الميلاد"),
            ("12-26", "Boxing Day", "يوم الصناديق"),
        ],
        "AE" => &[
            ("12-02", "Union Day", "عيد الاتحاد"),
            ("12-03", "Union Day", "عيد الاتحاد"),
        ],
        "EG" => &[
            ("01-07", "Coptic Christmas", "عيد الميلاد المجيد"),
            ("07-23", "Revolution Day", "عيد الثورة"),
            ("10-06", "Armed Forces Day", "عيد القوات المسلحة"),
        ],
        "SA" => &[
            ("02-22", "Founding Day", "يوم التأسيس"),
            ("09-23", "National Day", "اليوم الوطني"),
        ],
        "IN" => &[
            ("01-26", "Republic Day", "يوم الجمهورية"),
            ("08-15", "Independence Day", "عيد الاستقلال"),
        ],
        "FR" => &[
            ("07-14", "National Day", "العيد الوطني"),
            ("05-01", "Labor Day", "عيد العمال"),
        ],
        "DE" => &[
            ("10-03", "German Unity Day", "يوم الوحدة الألمانية"),
            ("05-01", "Labor Day", "عيد العمال"),
        ],
        "JO" => &[
            ("05-25", "Independence Day", "عيد الاستقلال"),
            ("05-01", "Labor Day", "عيد العمال"),
        ],
        _ => return Err(tr(BAD).into()),
    };
    let id = format!("holiday-{country}");
    let _guard = s.lock_event(LOCAL, &id);
    let source = json!({"id":id,"country":country,"version":uid()});
    if !s.extra(LOCAL, "sources", &id)?.is_null() {
        return Ok(());
    }
    let mut events = vec![];
    for &(date, en, ar) in dates {
        let start = chrono::NaiveDate::parse_from_str(&format!("2000-{date}"), "%Y-%m-%d")?;
        let boundary =
            |day: chrono::NaiveDate| json!({"dateTime":format!("{day}T00:00:00"),"timeZone":"UTC"});
        use chrono::Datelike;
        events.push(json!({"id":date,"subject":format!("{en} · {ar}"),"isAllDay":true,"showAs":"free","start":boundary(start),"end":boundary(start.succ_opt().unwrap()),
      "recurrence":{"pattern":{"type":"absoluteYearly","month":start.month(),"dayOfMonth":start.day(),"interval":1},"range":{"type":"noEnd","startDate":start.to_string()}}}));
    }
    s.put_extra(LOCAL, "sources", &id, &source)?;
    s.replace_feed(&source, &source, &events)?;
    tracing::info!(event = "calendar.holidays_added", count = events.len());
    Ok(())
}
