//! The fields of a contact, in the shape of a stored People record. Fields
//! Microsoft has no place for use the keys in [`KEPT`], on this computer only.
use crate::bidi::strip_bidi_controls;
use chrono::NaiveDate;
use serde_json::{json, Value};
use std::collections::HashMap;

/// Keys the contact form does not show. An edit carries them over.
pub const KEPT: [&str; 4] = ["department", "birthdayText", "morePhones", "moreAddresses"];

/// One kind of phone number or address: its name in a record, its vCard types
/// and its column in an Outlook CSV file. In this order in every list.
pub(super) struct Kind {
    pub id: &'static str,
    pub types: &'static str,
    pub column: &'static str,
}
const fn kind(id: &'static str, types: &'static str, column: &'static str) -> Kind {
    Kind { id, types, column }
}
pub(super) const PHONES: [Kind; 10] = [
    kind("mobile", "CELL", "Mobile Phone"),
    kind("work", "WORK,VOICE", "Business Phone"),
    kind("home", "HOME,VOICE", "Home Phone"),
    kind("main", "MAIN", "Company Main Phone"),
    kind("workFax", "WORK,FAX", "Business Fax"),
    kind("homeFax", "HOME,FAX", "Home Fax"),
    kind("otherFax", "FAX", "Other Fax"),
    kind("pager", "PAGER", "Pager"),
    kind("car", "CAR", "Car Phone"),
    kind("other", "", "Other Phone"),
];
pub(super) const PLACES: [Kind; 3] = [
    kind("home", "HOME", "Home"),
    kind("work", "WORK", "Business"),
    kind("other", "", "Other"),
];
/// The parts of an address: the key in a record and the CSV column.
pub(super) const PARTS: [(&str, &str); 5] = [
    ("street", "Street"),
    ("city", "City"),
    ("state", "State"),
    ("postalCode", "Postal Code"),
    ("countryOrRegion", "Country/Region"),
];
/// The last kind of each list is the one for anything unknown.
fn rank(kinds: &[Kind], id: &str) -> usize {
    kinds
        .iter()
        .position(|k| k.id == id)
        .unwrap_or(kinds.len() - 1)
}
pub(super) fn find(kinds: &'static [Kind], id: &str) -> &'static Kind {
    &kinds[rank(kinds, id)]
}

#[derive(Debug, PartialEq, Clone)]
pub struct Phone {
    pub kind: &'static str,
    pub number: String,
}
#[derive(Debug, PartialEq, Clone)]
pub struct Address {
    pub kind: &'static str,
    /// In the order of [`PARTS`].
    pub parts: [String; 5],
}
#[derive(Default, Debug, PartialEq, Clone)]
pub struct Contact {
    pub name: String,
    pub email: String,
    pub company: String,
    /// The addresses after the first, in the order of the card.
    pub other_emails: Vec<String>,
    pub phones: Vec<Phone>,
    pub addresses: Vec<Address>,
    pub department: String,
    pub job_title: String,
    /// `YYYY-MM-DD`, or the text as written when it is not a whole date.
    pub birthday: String,
    pub website: String,
    pub categories: Vec<String>,
    pub notes: String,
}

fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn day(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
}
pub(super) fn whole_date(text: &str) -> bool {
    day(text).is_some()
}
/// Reads the date of a birthday with or without dashes and a time.
pub(super) fn birthday(text: &str) -> String {
    let text = text.trim();
    let head = |n: usize| text.get(..n).unwrap_or_default();
    day(head(10))
        .or_else(|| {
            let digits = head(8);
            digits
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| NaiveDate::parse_from_str(digits, "%Y%m%d").ok())
                .flatten()
        })
        .map_or_else(|| text.to_owned(), |d| d.format("%Y-%m-%d").to_string())
}

impl Contact {
    pub fn from_item(v: &Value) -> Self {
        let get = |key: &str| string(&v[key]);
        let mut c = Self {
            name: get("displayName"),
            company: get("companyName"),
            department: get("department"),
            job_title: get("jobTitle"),
            birthday: birthday(&get("birthday")),
            website: get("businessHomePage"),
            categories: list(&v["categories"]).iter().map(string).collect(),
            notes: get("personalNotes"),
            ..Self::default()
        };
        if c.birthday.is_empty() {
            c.birthday = get("birthdayText");
        }
        for entry in list(&v["emailAddresses"]) {
            c.add_email(&string(&entry["address"]));
        }
        c.add_phone("mobile", &get("mobilePhone"));
        for (key, kind) in [("businessPhones", "work"), ("homePhones", "home")] {
            for number in list(&v[key]) {
                c.add_phone(kind, &string(number));
            }
        }
        for phone in list(&v["morePhones"]) {
            c.add_phone(&string(&phone["type"]), &string(&phone["number"]));
        }
        let parts = |v: &Value| PARTS.map(|(key, _)| string(&v[key]));
        for (key, kind) in [
            ("homeAddress", "home"),
            ("businessAddress", "work"),
            ("otherAddress", "other"),
        ] {
            c.add_address(kind, parts(&v[key]));
        }
        for address in list(&v["moreAddresses"]) {
            c.add_address(&string(&address["type"]), parts(address));
        }
        c.sort();
        c
    }
    pub fn item(&self) -> Value {
        let emails: Vec<Value> = self.emails().map(|a| json!({"address":a})).collect();
        let mut v =
            json!({"displayName":self.name,"emailAddresses":emails,"companyName":self.company});
        for (key, text) in [
            ("department", &self.department),
            ("jobTitle", &self.job_title),
            ("businessHomePage", &self.website),
            ("personalNotes", &self.notes),
        ] {
            if !text.is_empty() {
                v[key] = json!(text);
            }
        }
        if whole_date(&self.birthday) {
            v["birthday"] = json!(format!("{}T00:00:00Z", self.birthday));
        } else if !self.birthday.is_empty() {
            v["birthdayText"] = json!(self.birthday);
        }
        if !self.categories.is_empty() {
            v["categories"] = json!(self.categories);
        }
        let (mut work, mut home, mut more) = (vec![], vec![], vec![]);
        for phone in &self.phones {
            match phone.kind {
                "mobile" if v["mobilePhone"].is_null() => v["mobilePhone"] = json!(phone.number),
                "work" => work.push(json!(phone.number)),
                "home" => home.push(json!(phone.number)),
                kind => more.push(json!({"type":kind,"number":phone.number})),
            }
        }
        let mut places = vec![];
        for address in &self.addresses {
            let mut place = json!({});
            for ((key, _), part) in PARTS.iter().zip(&address.parts) {
                if !part.is_empty() {
                    place[*key] = json!(part);
                }
            }
            let key = match address.kind {
                "home" => "homeAddress",
                "work" => "businessAddress",
                _ => "otherAddress",
            };
            if v[key].is_null() {
                v[key] = place;
            } else {
                place["type"] = json!(address.kind);
                places.push(place);
            }
        }
        for (key, rows) in [
            ("businessPhones", work),
            ("homePhones", home),
            ("morePhones", more),
            ("moreAddresses", places),
        ] {
            if !rows.is_empty() {
                v[key] = json!(rows);
            }
        }
        v
    }
    pub(super) fn emails(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.email)
            .chain(&self.other_emails)
            .filter(|a| !a.is_empty())
    }
    fn set_emails(&mut self, emails: Vec<String>) {
        self.email.clear();
        self.other_emails.clear();
        for address in &emails {
            self.add_email(address);
        }
    }
    pub(super) fn add_email(&mut self, address: &str) {
        let address = address.trim();
        if address.is_empty() || self.emails().any(|a| a.eq_ignore_ascii_case(address)) {
            return;
        }
        if self.email.is_empty() {
            self.email = address.to_owned();
        } else {
            self.other_emails.push(address.to_owned());
        }
    }
    pub(super) fn add_phone(&mut self, kind: &str, number: &str) {
        let phone = Phone {
            kind: find(&PHONES, kind).id,
            number: number.trim().to_owned(),
        };
        if !phone.number.is_empty() && !self.phones.contains(&phone) {
            self.phones.push(phone);
        }
    }
    pub(super) fn add_address(&mut self, kind: &str, parts: [String; 5]) {
        let address = Address {
            kind: find(&PLACES, kind).id,
            parts,
        };
        if address.parts.iter().any(|p| !p.trim().is_empty()) && !self.addresses.contains(&address)
        {
            self.addresses.push(address);
        }
    }
    /// Puts phones and addresses in the order a record returns them, keeping
    /// the order within each kind.
    pub(super) fn sort(&mut self) {
        self.phones.sort_by_key(|p| rank(&PHONES, p.kind));
        self.addresses.sort_by_key(|a| rank(&PLACES, a.kind));
    }
    pub(super) fn reachable(&self) -> bool {
        !(self.email.is_empty() && self.phones.is_empty() && self.addresses.is_empty())
    }

    /// This card with the user's changes: whatever `want` has that differs
    /// from `seen`, the record they edited. A field the record never showed,
    /// because an older version cached it, stays as the card has it.
    pub(super) fn with_changes(&self, seen: &Self, want: &Self) -> Self {
        fn one<T: Clone + PartialEq>(have: &T, seen: &T, want: &T) -> T {
            let kept = if want == seen { have } else { want };
            kept.clone()
        }
        fn many<T: Clone + PartialEq>(have: Vec<T>, seen: &[T], want: Vec<T>) -> Vec<T> {
            if have == seen {
                return want;
            }
            let mut out: Vec<T> = have
                .into_iter()
                .filter(|x| want.contains(x) || !seen.contains(x))
                .collect();
            for x in want {
                if !seen.contains(&x) && !out.contains(&x) {
                    out.push(x);
                }
            }
            out
        }
        let emails = |c: &Self| c.emails().cloned().collect::<Vec<_>>();
        let mut out = Self {
            name: one(&self.name, &seen.name, &want.name),
            company: one(&self.company, &seen.company, &want.company),
            department: one(&self.department, &seen.department, &want.department),
            job_title: one(&self.job_title, &seen.job_title, &want.job_title),
            birthday: one(&self.birthday, &seen.birthday, &want.birthday),
            website: one(&self.website, &seen.website, &want.website),
            categories: one(&self.categories, &seen.categories, &want.categories),
            notes: one(&self.notes, &seen.notes, &want.notes),
            phones: many(self.phones.clone(), &seen.phones, want.phones.clone()),
            addresses: many(
                self.addresses.clone(),
                &seen.addresses,
                want.addresses.clone(),
            ),
            ..Self::default()
        };
        out.set_emails(many(emails(self), &emails(seen), emails(want)));
        out.sort();
        out
    }

    /// Whether `stored` still has everything a person would miss from this
    /// contact. Categories are Bareed's own labels and don't count.
    pub fn kept_in(&self, stored: &Self) -> bool {
        let same = |a: &str, b: &str| {
            let words = |s: &str| {
                strip_bidi_controls(s)
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            words(a) == words(b)
        };
        // A server may space a number its own way.
        let dialled = |p: &Phone| {
            p.number
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '+')
                .collect::<String>()
        };
        let singles = [
            (&self.name, &stored.name),
            (&self.company, &stored.company),
            (&self.department, &stored.department),
            (&self.job_title, &stored.job_title),
            (&self.birthday, &stored.birthday),
            (&self.website, &stored.website),
            (&self.notes, &stored.notes),
        ];
        singles.iter().all(|(a, b)| a.is_empty() || same(a, b))
            && self
                .emails()
                .all(|a| stored.emails().any(|b| a.eq_ignore_ascii_case(b)))
            && self
                .phones
                .iter()
                .all(|a| stored.phones.iter().any(|b| dialled(a) == dialled(b)))
            && self.addresses.iter().all(|a| {
                stored
                    .addresses
                    .iter()
                    .any(|b| a.parts.iter().zip(&b.parts).all(|(a, b)| same(a, b)))
            })
    }

    /// The contact as Microsoft can hold it: three email addresses, one mobile,
    /// two work and two home numbers, one address of each kind and a whole
    /// birthday. Everything past that moves to the notes instead of being lost
    /// or stopping an import.
    pub(super) fn for_microsoft(&self) -> Self {
        let mut out = self.clone();
        let mut rest = out.other_emails.split_off(out.other_emails.len().min(2));
        let mut used: HashMap<&str, usize> = HashMap::new();
        out.phones.retain(|p| {
            let room = match p.kind {
                "mobile" => 1,
                "work" | "home" => 2,
                _ => 0,
            };
            let count = used.entry(p.kind).or_default();
            *count += 1;
            if *count > room {
                rest.push(format!("{}: {}", find(&PHONES, p.kind).column, p.number));
            }
            *count <= room
        });
        let mut places: Vec<&str> = vec![];
        out.addresses.retain(|a| {
            let first = !places.contains(&a.kind);
            if first {
                places.push(a.kind);
            } else {
                let parts: Vec<&str> = a
                    .parts
                    .iter()
                    .filter(|p| !p.is_empty())
                    .map(String::as_str)
                    .collect();
                rest.push(parts.join(", "));
            }
            first
        });
        if !whole_date(&out.birthday) && !out.birthday.is_empty() {
            rest.push(std::mem::take(&mut out.birthday));
        }
        out.add_notes(rest);
        out
    }
    pub(super) fn add_notes(&mut self, lines: Vec<String>) {
        for line in lines {
            if !self.notes.is_empty() {
                self.notes.push('\n');
            }
            self.notes.push_str(&line);
        }
    }
}
