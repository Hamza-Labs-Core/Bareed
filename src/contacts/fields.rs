//! The fields of a contact, in the shape of a stored People record. Fields
//! Microsoft has no place for use the keys in [`KEPT`], on this computer only.
use crate::bidi::strip_bidi_controls;
use chrono::NaiveDate;
use serde_json::{json, Value};
use std::collections::HashMap;

/// Keys the contact form does not show. An edit carries them over.
pub const KEPT: [&str; 5] = [
    "department",
    "birthdayText",
    "birthdayIsText",
    "morePhones",
    "moreAddresses",
];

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
    /// `YYYY-MM-DD`, `--MM-DD` without a year, or any other text as written.
    pub birthday: String,
    /// The birthday is text, even if it reads like a date.
    pub birthday_text: bool,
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
/// The date `YYYY-MM-DD` or `YYYYMMDD`, and nothing else.
fn day(text: &str) -> Option<NaiveDate> {
    let digits = match text.as_bytes() {
        [_, _, _, _, b'-', _, _, b'-', _, _] => text.replace('-', ""),
        _ => text.to_owned(),
    };
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (year, rest) = digits.split_at(4);
    let (month, day) = rest.split_at(2);
    NaiveDate::from_ymd_opt(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)
}
pub(super) fn whole_date(text: &str) -> bool {
    text.len() == 10 && day(text).is_some()
}
/// Whether `text` is one to `most` pairs of digits, an hour first, all with
/// colons between them or all without.
fn clock(text: &str, most: usize) -> bool {
    let bytes = text.as_bytes();
    let pairs: Vec<&[u8]> = if text.contains(':') {
        bytes.split(|b| *b == b':').collect()
    } else {
        bytes.chunks(2).collect()
    };
    (1..=most).contains(&pairs.len())
        && pairs.iter().enumerate().all(|(i, pair)| match pair {
            [a @ b'0'..=b'9', b @ b'0'..=b'9'] => {
                let most = if i == 0 { 23 } else { 59 };
                // A leap second.
                let most = if i == 2 { 60 } else { most };
                (a - b'0') * 10 + (b - b'0') <= most
            }
            _ => false,
        })
}
/// Whether `text` is a whole ISO 8601 time, with or without a time zone.
fn time(text: &str) -> bool {
    let (local, zone) = match text.find(['Z', 'z', '+', '-']) {
        Some(at) => text.split_at(at),
        None => (text, ""),
    };
    let (local, fraction) = local.split_once(['.', ',']).unwrap_or((local, "0"));
    clock(local, 3)
        && !fraction.is_empty()
        && fraction.bytes().all(|b| b.is_ascii_digit())
        && (matches!(zone, "" | "Z" | "z")
            || zone.strip_prefix(['+', '-']).is_some_and(|z| clock(z, 2)))
}
/// The month and day of a birthday without a year, `--05-17` or `--0517`.
pub(super) fn yearless_date(text: &str) -> Option<(u32, u32)> {
    let rest = text.strip_prefix("--")?;
    let digits = match rest.as_bytes() {
        [_, _, b'-', _, _] => rest.replacen('-', "", 1),
        _ => rest.to_owned(),
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (month, day) = (digits[..2].parse().ok()?, digits[2..].parse().ok()?);
    // Cards use the leap year 1604 for "no year".
    NaiveDate::from_ymd_opt(1604, month, day).map(|_| (month, day))
}
/// Reads the date of a birthday with or without dashes, a year and a time.
/// Text that says anything more stays as written.
pub(super) fn birthday(text: &str) -> String {
    let text = text.trim();
    if let Some((month, day)) = yearless_date(text) {
        return format!("--{month:02}-{day:02}");
    }
    let date = match text.split_once(['T', 't']) {
        Some((date, rest)) if time(rest) => date,
        _ => text,
    };
    day(date).map_or_else(|| text.to_owned(), |d| d.format("%Y-%m-%d").to_string())
}

/// Whether a birthday read by [`birthday`] is no date.
pub(super) fn no_date(birthday: &str) -> bool {
    !birthday.is_empty() && !whole_date(birthday) && yearless_date(birthday).is_none()
}
/// Whether the `birthdayText` of a record can only be text. Records keep dates
/// like `--05-17` there too, so text that reads as one is marked with
/// `birthdayIsText`.
pub(super) fn stays_text(birthday: &str) -> bool {
    let yearless = yearless_date(birthday)
        .is_some_and(|(month, day)| birthday == format!("--{month:02}-{day:02}"));
    !birthday.trim().is_empty() && !yearless
}

/// How notes name a number that has no field.
fn phone_line(kind: &str, number: &str) -> String {
    format!("{}: {number}", find(&PHONES, kind).column)
}
fn address_line(parts: &[String; 5]) -> String {
    let filled: Vec<&str> = parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect();
    filled.join(", ")
}
fn address_parts(v: &Value) -> [String; 5] {
    PARTS.map(|(key, _)| string(&v[key]))
}
/// An address of a record on one line.
pub fn address_text(address: &Value) -> String {
    address_line(&address_parts(address))
}
/// Moves what Microsoft has no field for into the notes of a request, as
/// text people can read. Everything else stays as it is, cleared fields too.
pub fn fold_for_microsoft(body: &mut Value) {
    let Some(fields) = body.as_object_mut() else {
        return;
    };
    let mut take = |key: &str| fields.remove(key).unwrap_or_default();
    let (phones, addresses) = (take("morePhones"), take("moreAddresses"));
    let birthday = string(&take("birthdayText"));
    take("birthdayIsText");
    let mut lines = vec![];
    for phone in list(&phones) {
        let number = string(&phone["number"]);
        if !number.trim().is_empty() {
            lines.push(phone_line(&string(&phone["type"]), number.trim()));
        }
    }
    lines.extend(list(&addresses).iter().map(address_text));
    lines.push(birthday);
    lines.retain(|line| !line.trim().is_empty());
    if lines.is_empty() {
        return;
    }
    let notes = fields.get("personalNotes").map(string).unwrap_or_default();
    if !notes.is_empty() {
        lines.insert(0, notes);
    }
    fields.insert("personalNotes".into(), json!(lines.join("\n")));
}

impl Contact {
    pub fn from_item(v: &Value) -> Self {
        let get = |key: &str| string(&v[key]);
        let mut c = Self {
            name: get("displayName"),
            company: get("companyName"),
            department: get("department"),
            job_title: get("jobTitle"),
            website: get("businessHomePage"),
            categories: list(&v["categories"]).iter().map(string).collect(),
            notes: get("personalNotes"),
            ..Self::default()
        };
        c.birthday = birthday(&get("birthday"));
        c.birthday_text = no_date(&c.birthday);
        if c.birthday.is_empty() {
            c.birthday = get("birthdayText");
            c.birthday_text =
                !c.birthday.is_empty() && (v["birthdayIsText"] == true || stays_text(&c.birthday));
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
        for (key, kind) in [
            ("homeAddress", "home"),
            ("businessAddress", "work"),
            ("otherAddress", "other"),
        ] {
            c.add_address(kind, address_parts(&v[key]));
        }
        for address in list(&v["moreAddresses"]) {
            c.add_address(&string(&address["type"]), address_parts(address));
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
        if !self.birthday_text && whole_date(&self.birthday) {
            v["birthday"] = json!(format!("{}T00:00:00Z", self.birthday));
        } else if !self.birthday.is_empty() {
            v["birthdayText"] = json!(self.birthday);
            if self.birthday_text && !stays_text(&self.birthday) {
                v["birthdayIsText"] = json!(true);
            }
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
    /// Whether there is any way to reach this person.
    pub fn reachable(&self) -> bool {
        !(self.email.is_empty() && self.phones.is_empty() && self.addresses.is_empty())
    }

    /// This card with what the user wants on it. `seen` is the record they
    /// edited. A field it never showed, because an older version cached it,
    /// stays as the card has it, and so does each address, number and place
    /// it did not list. Everything it did show becomes what `want` says, also
    /// when the user cleared it or the card never got it.
    pub(super) fn with_changes(&self, seen: &Self, want: &Self) -> Self {
        fn one<T: Clone + Default + PartialEq>(have: &T, seen: &T, want: &T) -> T {
            let hidden = *seen == T::default() && *want == T::default();
            let kept = if hidden { have } else { want };
            kept.clone()
        }
        // What the user wants comes first, so their first address stays first.
        fn many<T: Clone>(
            have: &[T],
            seen: &[T],
            want: &[T],
            same: impl Fn(&T, &T) -> bool,
        ) -> Vec<T> {
            let has = |list: &[T], x: &T| list.iter().any(|y| same(x, y));
            let hidden = have.iter().filter(|x| !has(seen, x) && !has(want, x));
            want.iter().chain(hidden).cloned().collect()
        }
        let emails = |c: &Self| c.emails().cloned().collect::<Vec<_>>();
        let date = |c: &Self| (c.birthday.clone(), c.birthday_text);
        let (birthday, birthday_text) = one(&date(self), &date(seen), &date(want));
        let mut out = Self {
            name: one(&self.name, &seen.name, &want.name),
            company: one(&self.company, &seen.company, &want.company),
            department: one(&self.department, &seen.department, &want.department),
            job_title: one(&self.job_title, &seen.job_title, &want.job_title),
            birthday,
            birthday_text,
            website: one(&self.website, &seen.website, &want.website),
            categories: one(&self.categories, &seen.categories, &want.categories),
            notes: one(&self.notes, &seen.notes, &want.notes),
            phones: many(&self.phones, &seen.phones, &want.phones, |a, b| a == b),
            addresses: many(&self.addresses, &seen.addresses, &want.addresses, |a, b| {
                a == b
            }),
            ..Self::default()
        };
        out.set_emails(many(&emails(self), &emails(seen), &emails(want), |a, b| {
            a.eq_ignore_ascii_case(b)
        }));
        out.sort();
        out
    }

    /// Whether `stored` still has everything in this contact: each text,
    /// email address and category, and each phone number and address as the
    /// same kind, and a birthday as text or a date, whichever it is. A server
    /// may space text, order lists, write the case of categories and word the
    /// types of a line in its own way.
    pub fn kept_in(&self, stored: &Self) -> bool {
        let words = |s: &str| {
            strip_bidi_controls(s)
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let same = |a: &str, b: &str| words(a) == words(b);
        let label = |s: &str| words(s).join(" ").to_lowercase();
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
            && (self.birthday.is_empty() || self.birthday_text == stored.birthday_text)
            && self
                .emails()
                .all(|a| stored.emails().any(|b| a.eq_ignore_ascii_case(b)))
            && self.phones.iter().all(|a| {
                let mut phones = stored.phones.iter();
                phones.any(|b| a.kind == b.kind && dialled(a) == dialled(b))
            })
            && self.addresses.iter().all(|a| {
                stored.addresses.iter().any(|b| {
                    a.kind == b.kind && a.parts.iter().zip(&b.parts).all(|(a, b)| same(a, b))
                })
            })
            && self
                .categories
                .iter()
                .map(|c| label(c))
                .all(|a| a.is_empty() || stored.categories.iter().any(|b| label(b) == a))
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
                rest.push(phone_line(p.kind, &p.number));
            }
            *count <= room
        });
        let mut places: Vec<&str> = vec![];
        out.addresses.retain(|a| {
            let first = !places.contains(&a.kind);
            if first {
                places.push(a.kind);
            } else {
                rest.push(address_line(&a.parts));
            }
            first
        });
        if (out.birthday_text || !whole_date(&out.birthday)) && !out.birthday.is_empty() {
            rest.push(std::mem::take(&mut out.birthday));
            out.birthday_text = false;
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
