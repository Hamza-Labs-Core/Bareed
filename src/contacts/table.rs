//! Contacts as an Outlook CSV file, in UTF-8. Numbers past the columns Outlook
//! has get numbered columns of their own, so every value is written.
use super::{
    fields::{birthday, no_date, whole_date, Contact, PARTS, PHONES, PLACES},
    invalid,
};
use crate::{bidi::strip_bidi_controls, Result};
use std::collections::HashMap;

/// What one column of an imported file holds.
#[derive(Clone, Copy, PartialEq)]
enum Column {
    Name,
    /// First, middle and last name and suffix, in that order.
    NamePart(usize),
    Email,
    Company,
    Department,
    JobTitle,
    Phone(&'static str),
    /// The kind and number of an address, and the index in [`PARTS`].
    Place(&'static str, usize, usize),
    Birthday,
    Website,
    Categories,
    Notes,
}
/// "E-mail 2 Address" and "Business Phone 2" as their label and their number.
fn numbered(name: &str) -> (String, usize) {
    let mut number = 1;
    let words: Vec<&str> = name
        .split_whitespace()
        .filter(|word| match word.parse::<usize>() {
            Ok(n) => {
                number = n;
                false
            }
            Err(_) => true,
        })
        .collect();
    (words.join(" ").to_lowercase(), number)
}
fn column(name: &str) -> Option<Column> {
    let (label, number) = numbered(name);
    let simple = match label.as_str() {
        "name" | "display name" | "الاسم" => Column::Name,
        "first name" => Column::NamePart(0),
        "middle name" => Column::NamePart(1),
        "last name" => Column::NamePart(2),
        "suffix" | "name suffix" => Column::NamePart(3),
        "email"
        | "email address"
        | "e-mail address"
        | "e-mail - value"
        | "email - value"
        | "primary email"
        | "secondary email"
        | "البريد الإلكتروني" => Column::Email,
        "company" | "organization" | "organization name" | "organization - name" | "الشركة" => {
            Column::Company
        }
        "department" | "organization department" | "organization - department" => {
            Column::Department
        }
        "job title" | "organization title" | "organization - title" => Column::JobTitle,
        "birthday" => Column::Birthday,
        "web page" | "website" | "website - value" => Column::Website,
        "categories" => Column::Categories,
        "notes" => Column::Notes,
        "work phone" => Column::Phone("work"),
        "mobile number" => Column::Phone("mobile"),
        "fax number" => Column::Phone("otherFax"),
        "pager number" => Column::Phone("pager"),
        "phone" | "phone - value" | "primary phone" | "assistant's phone" | "callback"
        | "radio phone" => Column::Phone("other"),
        _ => {
            if let Some(kind) = PHONES.iter().find(|k| k.column.to_lowercase() == label) {
                return Some(Column::Phone(kind.id));
            }
            let label = match label.strip_prefix("work ") {
                Some(rest) => format!("business {rest}"),
                None => label,
            };
            return PLACES.iter().find_map(|kind| {
                let rest = label.strip_prefix(&format!("{} ", kind.column.to_lowercase()))?;
                // "Business Street 2" and "Home Address 2" are the second line
                // of a street, and "Business Address 2 Street" the street of a
                // second address.
                let (rest, nth) = match rest.strip_prefix("address ") {
                    Some("po box") => ("street", 1),
                    Some(rest) => (rest, number),
                    None if rest == "address" => ("street", 1),
                    None => (rest, 1),
                };
                let rest = match rest {
                    "zipcode" | "zip" => "postal code",
                    "country" => "country/region",
                    _ => rest,
                };
                let part = PARTS.iter().position(|p| p.1.to_lowercase() == rest)?;
                Some(Column::Place(kind.id, nth, part))
            });
        }
    };
    Some(simple)
}

fn rows(input: &str) -> Result<Vec<Vec<String>>> {
    let mut rows = vec![];
    let mut row = vec![];
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = input.chars().chain(['\n']).peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"')
            }
            '"' => quoted = !quoted,
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\r' if !quoted => (),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                if row.iter().any(|v| !v.is_empty()) {
                    rows.push(std::mem::take(&mut row))
                } else {
                    row.clear()
                }
            }
            _ => field.push(ch),
        }
    }
    if quoted || rows.len() < 2 {
        return Err(invalid().into());
    }
    Ok(rows)
}

/// The three numbers of a date with slashes.
fn slashed(text: &str) -> Option<[u32; 3]> {
    let numbers: Vec<u32> = text
        .split('/')
        .map(|n| n.trim().parse().ok())
        .collect::<Option<_>>()?;
    numbers.try_into().ok()
}
/// Outlook writes dates in the order of the computer that exported them.
/// `day_first` is what the whole column shows.
fn date(text: &str, day_first: bool) -> String {
    let text = text.trim();
    let Some([a, b, c]) = slashed(text) else {
        return birthday(text);
    };
    let (year, month, day) = match (a > 31, day_first) {
        (true, _) => (a, b, c),
        (_, true) => (c, b, a),
        _ => (c, a, b),
    };
    if (year, month, day) == (0, 0, 0) {
        // How Outlook writes no date.
        return String::new();
    }
    let iso = format!("{year:04}-{month:02}-{day:02}");
    if year > 99 && whole_date(&iso) {
        iso
    } else {
        text.to_owned()
    }
}

pub fn csv(input: &str) -> Result<Vec<Contact>> {
    let rows = rows(input.trim_start_matches('\u{feff}'))?;
    let columns: Vec<Option<Column>> = rows[0].iter().map(|name| column(name)).collect();
    let has = |test: fn(&Column) -> bool| columns.iter().flatten().any(test);
    let named = has(|c| *c == Column::Name);
    let reachable = has(|c| matches!(c, Column::Email | Column::Phone(_) | Column::Place(_, _, _)));
    if !(named || has(|c| matches!(c, Column::NamePart(_)))) || !reachable {
        return Err(invalid().into());
    }
    let day_first = rows.iter().skip(1).any(|row| {
        row.iter().zip(&columns).any(|(text, column)| {
            *column == Some(Column::Birthday)
                && slashed(text).is_some_and(|[a, _, _]| (13..=31).contains(&a))
        })
    });
    let mut out = vec![];
    for row in rows.iter().skip(1) {
        let mut c = Contact::default();
        let mut name: [String; 4] = Default::default();
        let mut places: Vec<((&'static str, usize), [String; 5])> = vec![];
        for (text, column) in row.iter().zip(&columns) {
            let Some(column) = column else {
                continue;
            };
            let text = strip_bidi_controls(text);
            if text.trim().is_empty() {
                continue;
            }
            match *column {
                Column::Name => c.name = text,
                Column::NamePart(i) => name[i] = text.trim().to_owned(),
                // Google puts several values of one kind in one column.
                Column::Email => text.split(":::").for_each(|a| c.add_email(a)),
                Column::Company => c.company = text,
                Column::Department => c.department = text,
                Column::JobTitle => c.job_title = text,
                Column::Phone(kind) => text.split(":::").for_each(|n| c.add_phone(kind, n)),
                Column::Place(kind, number, part) => {
                    let at = (kind, number);
                    let i = places.iter().position(|p| p.0 == at).unwrap_or_else(|| {
                        places.push((at, Default::default()));
                        places.len() - 1
                    });
                    let slot = &mut places[i].1[part];
                    if !slot.is_empty() {
                        slot.push('\n');
                    }
                    slot.push_str(&text);
                }
                Column::Birthday => {
                    c.birthday = date(&text, day_first);
                    c.birthday_text = no_date(&c.birthday);
                }
                Column::Website if c.website.is_empty() => c.website = text.trim().to_owned(),
                Column::Categories => {
                    for name in text.split(';').map(str::trim) {
                        if !name.is_empty() && !c.categories.iter().any(|n| n == name) {
                            c.categories.push(name.to_owned());
                        }
                    }
                }
                // A second website has no other place.
                Column::Website | Column::Notes => c.add_notes(vec![text]),
            }
        }
        if c.name.is_empty() {
            // Outlook has no single name column. A company needs no person.
            let filled: Vec<String> = name.into_iter().filter(|n| !n.is_empty()).collect();
            c.name = match filled.join(" ") {
                name if !name.is_empty() || named => name,
                _ if !c.company.is_empty() => c.company.clone(),
                _ => c.email.clone(),
            };
        }
        for ((kind, _), parts) in places {
            c.add_address(kind, parts);
        }
        c.sort();
        out.push(c);
    }
    Ok(out)
}

fn place_column(place: &str, number: usize, part: &str) -> String {
    if number == 1 {
        format!("{place} {part}")
    } else {
        format!("{place} Address {number} {part}")
    }
}
/// Outlook's columns, always written so every export has the same shape.
fn header() -> Vec<String> {
    let mut out: Vec<String> = [
        "Name",
        "E-mail Address",
        "Company",
        "Department",
        "Job Title",
        "E-mail 2 Address",
        "E-mail 3 Address",
    ]
    .map(str::to_owned)
    .into();
    for phone in &PHONES {
        out.push(phone.column.to_owned());
        if matches!(phone.id, "work" | "home") {
            out.push(format!("{} 2", phone.column));
        }
    }
    for place in &PLACES {
        out.extend(PARTS.map(|(_, part)| place_column(place.column, 1, part)));
    }
    out.extend(["Birthday", "Web Page", "Categories", "Notes"].map(str::to_owned));
    out
}
fn cells(c: &Contact) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = [
        ("Name", &c.name),
        ("Company", &c.company),
        ("Department", &c.department),
        ("Job Title", &c.job_title),
        ("Birthday", &c.birthday),
        ("Web Page", &c.website),
        ("Notes", &c.notes),
    ]
    .map(|(column, text)| (column.to_owned(), text.clone()))
    .into();
    out.push(("Categories".into(), c.categories.join(";")));
    for (i, address) in c.emails().enumerate() {
        let column = match i {
            0 => "E-mail Address".to_owned(),
            _ => format!("E-mail {} Address", i + 1),
        };
        out.push((column, address.clone()));
    }
    let mut used: HashMap<&str, usize> = HashMap::new();
    for phone in &c.phones {
        let column = super::fields::find(&PHONES, phone.kind).column;
        let count = used.entry(column).or_default();
        *count += 1;
        let column = match *count {
            1 => column.to_owned(),
            n => format!("{column} {n}"),
        };
        out.push((column, phone.number.clone()));
    }
    for address in &c.addresses {
        let place = super::fields::find(&PLACES, address.kind).column;
        let count = used.entry(place).or_default();
        *count += 1;
        for ((_, part), text) in PARTS.iter().zip(&address.parts) {
            if !text.is_empty() {
                out.push((place_column(place, *count, part), text.clone()));
            }
        }
    }
    out.retain(|(_, text)| !text.is_empty());
    out
}
pub(super) fn write(contacts: &[Contact]) -> String {
    let mut header = header();
    let rows: Vec<Vec<(String, String)>> = contacts.iter().map(cells).collect();
    for (column, _) in rows.iter().flatten() {
        if !header.contains(column) {
            header.push(column.clone());
        }
    }
    let line = |fields: Vec<&str>| {
        let quoted: Vec<String> = fields
            .iter()
            .map(|text| {
                if text.is_empty() {
                    String::new()
                } else {
                    format!("\"{}\"", text.replace('"', "\"\""))
                }
            })
            .collect();
        quoted.join(",") + "\r\n"
    };
    let mut out = String::from("\u{feff}");
    out.push_str(&line(header.iter().map(String::as_str).collect()));
    for row in &rows {
        let text = |column: &String| {
            row.iter()
                .find(|cell| cell.0 == *column)
                .map_or("", |cell| cell.1.as_str())
        };
        out.push_str(&line(header.iter().map(text).collect()));
    }
    out
}
