//! People records as the store keeps them: completing one from its CardDAV
//! card, and merging two. The preview of a merge and the check before anything
//! is deleted both use these, so they always agree.
use super::{cards, KEPT};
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

/// The fields of `primary`, with those only `other` has. Only editable
/// properties: local metadata and provider IDs must never become fields in a
/// Microsoft PATCH.
fn united(primary: &Value, other: &Value) -> Value {
    let mut out = json!({});
    for key in SINGLES {
        let mut value = &primary[key];
        if value.is_null() || value == "" {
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

/// The contact that remains when `other` is merged into `primary`.
pub fn merge_records(primary: &Value, other: &Value) -> Value {
    let mut out = united(primary, other);
    // Retain conflicting contact details in notes rather than discarding them.
    let mut notes = vec![val(&out, "/personalNotes")];
    // A contact has one birthday: a whole date wins over a partial one.
    if !out["birthday"].is_null() {
        if let Some(fields) = out.as_object_mut() {
            fields.remove("birthdayText");
        }
        notes.extend(primary["birthdayText"].as_str().map(str::to_owned));
    }
    for key in SINGLES.into_iter().filter(|key| *key != "displayName") {
        if !other[key].is_null() && other[key] != "" && other[key] != out[key] {
            notes.push(
                other[key]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| other[key].to_string()),
            );
        }
    }
    out["personalNotes"] = json!(notes.join("\n").trim());
    out
}

/// A CardDAV contact with everything on its card. Older versions cached only
/// the name, one address and the company, or details the card never got.
pub fn hydrated(record: &Value) -> Value {
    let parsed = record["davCard"]
        .as_str()
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| cards(raw).ok());
    let Some([card]) = parsed.as_deref() else {
        return record.clone();
    };
    let mut out = united(&card.item(), record);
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
