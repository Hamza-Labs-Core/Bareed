//! People records as the store keeps them: completing one from its CardDAV
//! card, and merging two. The preview of a merge and the check before anything
//! is deleted both use these, so they always agree.
use super::{cards, fields::PARTS, vcard::whole_org, KEPT};
use crate::store::val;
use serde_json::{json, Value};

const SINGLES: [&str; 12] = [
    "displayName",
    "companyName",
    "department",
    "jobTitle",
    "mobilePhone",
    "birthday",
    "birthdayText",
    "businessHomePage",
    "personalNotes",
    "homeAddress",
    "businessAddress",
    "otherAddress",
];
const LISTS: [&str; 6] = [
    "emailAddresses",
    "businessPhones",
    "homePhones",
    "categories",
    "morePhones",
    "moreAddresses",
];

/// Whether a field holds nothing. The contact form stores an empty street for
/// an address nobody entered.
fn blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Object(parts) => parts.values().all(blank),
        _ => false,
    }
}
/// Whether two fields say the same, whichever empty parts they name.
fn same(a: &Value, b: &Value) -> bool {
    let (Some(x), Some(y)) = (a.as_object(), b.as_object()) else {
        return a == b;
    };
    x.keys()
        .chain(y.keys())
        .all(|key| a[key] == b[key] || blank(&a[key]) && blank(&b[key]))
}

/// The fields of `primary`, with those only `other` has. Only editable
/// properties: local metadata and provider IDs must never become fields in a
/// Microsoft PATCH.
fn united(primary: &Value, other: &Value) -> Value {
    let mut out = json!({});
    for key in SINGLES {
        let mut value = &primary[key];
        if blank(value) {
            value = &other[key];
        }
        if !value.is_null() {
            out[key] = value.clone();
        }
    }
    for key in LISTS {
        let mut values: Vec<Value> = vec![];
        for e in [primary, other]
            .into_iter()
            .filter_map(|v| v[key].as_array())
            .flatten()
        {
            let known = values.iter().any(|a| {
                if key == "emailAddresses" {
                    val(a, "/address").eq_ignore_ascii_case(&val(e, "/address"))
                } else {
                    a == e
                }
            });
            if !known {
                values.push(e.clone());
            }
        }
        // Microsoft has no such fields. Only cards that use them name them.
        if !values.is_empty() || !KEPT.contains(&key) {
            out[key] = json!(values);
        }
    }
    out
}

/// The fields that hold one address each, and the kind of it.
const PLACES: [(&str, &str); 3] = [
    ("homeAddress", "home"),
    ("businessAddress", "work"),
    ("otherAddress", "other"),
];
/// An address as `moreAddresses` lists it, without its empty parts.
fn listed_address(address: &Value, kind: &str) -> Value {
    let mut out = json!({"type":kind});
    for (part, _) in PARTS {
        if !blank(&address[part]) {
            out[part] = address[part].clone();
        }
    }
    out
}
/// Lists `extra` under `key` unless it is there, and leaves out what the
/// contact already has as `main`.
fn list_once(out: &mut Value, key: &str, main: &Value, extra: Option<Value>) {
    let mut rows = out[key].as_array().cloned().unwrap_or_default();
    rows.retain(|row| !same(row, main));
    if let Some(extra) = extra.filter(|e| !rows.iter().any(|row| same(row, e))) {
        rows.push(extra);
    }
    if let Some(fields) = out.as_object_mut() {
        if rows.is_empty() {
            fields.remove(key);
        } else {
            fields.insert(key.into(), json!(rows));
        }
    }
}

/// The contact that remains when `other` is merged into `primary`.
pub fn merge_records(primary: &Value, other: &Value) -> Value {
    let mut out = united(primary, other);
    // A second mobile number or address of a kind has a list of its own.
    let differs = |out: &Value, key: &str| !blank(&other[key]) && !same(&other[key], &out[key]);
    let mobile = |number: &Value| json!({"type":"mobile","number":number});
    let extra = differs(&out, "mobilePhone").then(|| mobile(&other["mobilePhone"]));
    let main = mobile(&out["mobilePhone"]);
    list_once(&mut out, "morePhones", &main, extra);
    for (key, kind) in PLACES {
        let extra = differs(&out, key).then(|| listed_address(&other[key], kind));
        let main = listed_address(&out[key], kind);
        list_once(&mut out, "moreAddresses", &main, extra);
    }
    // Retain other conflicting details in notes rather than discarding them.
    let mut notes = vec![val(&out, "/personalNotes")];
    // A contact has one birthday: a whole date wins over a partial one.
    if !out["birthday"].is_null() {
        if let Some(fields) = out.as_object_mut() {
            fields.remove("birthdayText");
        }
        notes.extend(primary["birthdayText"].as_str().map(str::to_owned));
    } else {
        // The mark belongs to the text it came with.
        let from = if blank(&primary["birthdayText"]) {
            other
        } else {
            primary
        };
        if from["birthdayIsText"] == true {
            out["birthdayIsText"] = json!(true);
        }
    }
    let listed = |key: &str| key == "mobilePhone" || PLACES.iter().any(|p| p.0 == key);
    for key in SINGLES {
        if key != "displayName" && !listed(key) && differs(&out, key) {
            notes.push(val(other, &format!("/{key}")));
        }
    }
    let notes = match &notes[..] {
        [only] => only.clone(),
        all => all.join("\n").trim().to_owned(),
    };
    // A contact that never had notes does not get empty ones.
    if !notes.is_empty() || !primary["personalNotes"].is_null() {
        out["personalNotes"] = json!(notes);
    }
    out
}

/// A CardDAV contact with everything on its card. Older versions cached only
/// the name, one address and the company, or details the card never got. Those
/// details win, as the user last saw them. What the card says instead stays as
/// a further number or address, or in the notes.
pub fn hydrated(record: &Value) -> Value {
    let raw = record["davCard"].as_str().unwrap_or_default();
    let parsed = cards(raw).ok();
    let Some([card]) = parsed.as_deref() else {
        return record.clone();
    };
    let mut known = record.clone();
    if whole_org(raw, &val(record, "/companyName")) {
        known["companyName"] = Value::Null;
    }
    let mut out = merge_records(&known, &card.item());
    for key in [
        "id",
        "davCard",
        "davEtag",
        "photoPng",
        "vcard",
        "chosenAddress",
    ] {
        if !record[key].is_null() {
            out[key] = record[key].clone();
        }
    }
    out
}

/// How a list shows where to reach a contact: the first email address, or
/// else a number. Never use it as an email address.
pub fn shown_address(record: &Value) -> String {
    let address = val(record, "/emailAddresses/0/address");
    if address.is_empty() {
        primary_phone(record)
    } else {
        address
    }
}
/// The number to show for a contact without an email address.
fn primary_phone(record: &Value) -> String {
    [
        "/mobilePhone",
        "/businessPhones/0",
        "/homePhones/0",
        "/morePhones/0/number",
    ]
    .into_iter()
    .map(|path| val(record, path))
    .find(|number| !number.trim().is_empty())
    .unwrap_or_default()
}
