//! vCard 3.0 and 4.0. Writing over an existing card changes only the lines
//! whose fields changed: everything else a server or another program put in
//! it, such as types, labels, photos and extensions, stays as written.
use super::{
    fields::{birthday, find, whole_date, Contact, PHONES, PLACES},
    invalid,
};
use crate::{bidi::strip_bidi_controls, Result};

/// The properties Bareed writes, in the order of a new card.
const FIELDS: [&str; 10] = [
    "FN",
    "EMAIL",
    "ORG",
    "TITLE",
    "TEL",
    "ADR",
    "BDAY",
    "URL",
    "CATEGORIES",
    "NOTE",
];

fn unfold(input: &str) -> String {
    input
        .replace("\r\n", "\n")
        .replace("\n ", "")
        .replace("\n\t", "")
}
/// Splits at each `at` that is outside double quotes.
fn pieces(text: &str, at: char) -> Vec<&str> {
    let mut quoted = false;
    text.split(|c: char| {
        quoted ^= c == '"';
        c == at && !quoted
    })
    .collect()
}
/// The name with its group and parameters, and the value.
fn split(line: &str) -> Option<(&str, &str)> {
    let key = *pieces(line, ':').first()?;
    match line.get(key.len() + 1..) {
        Some(value) => Some((key, value)),
        None => line.split_once(':'),
    }
}
fn property(key: &str) -> String {
    key.split(';')
        .next()
        .unwrap_or_default()
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
}
/// The `TYPE` values, in capitals. Older cards leave out the `TYPE=`.
fn types(key: &str) -> Vec<String> {
    let mut out = vec![];
    for parameter in pieces(key, ';').into_iter().skip(1) {
        let values = match parameter.split_once('=') {
            Some((name, values)) if name.eq_ignore_ascii_case("TYPE") => values,
            Some(_) => continue,
            None => parameter,
        };
        out.extend(
            values
                .split(',')
                .map(|t| t.trim_matches(['"', ' ']).to_ascii_uppercase()),
        );
    }
    out
}
fn phone_kind(types: &[String]) -> &'static str {
    let has = |name: &str| types.iter().any(|t| t == name);
    let (work, home) = (has("WORK"), has("HOME"));
    if has("FAX") {
        return match (work, home) {
            (true, _) => "workFax",
            (_, true) => "homeFax",
            _ => "otherFax",
        };
    }
    for (name, kind) in [
        ("CELL", "mobile"),
        ("MOBILE", "mobile"),
        ("IPHONE", "mobile"),
        ("PAGER", "pager"),
        ("CAR", "car"),
        ("MAIN", "main"),
    ] {
        if has(name) {
            return kind;
        }
    }
    match (work, home) {
        (true, _) => "work",
        (_, true) => "home",
        _ => "other",
    }
}
fn unescape(s: &str) -> String {
    let mut it = s.chars();
    let mut out = String::new();
    while let Some(c) = it.next() {
        out.push(if c == '\\' {
            match it.next() {
                Some('n' | 'N') => '\n',
                Some(v) => v,
                None => '\\',
            }
        } else {
            c
        })
    }
    out
}
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\r', "")
        .replace('\n', "\\n")
}
fn clean(value: &str) -> String {
    strip_bidi_controls(&unescape(value))
}
/// The clean parts of a structured value, split at each unescaped `at`.
fn parts(value: &str, at: char) -> Vec<String> {
    let mut escaped = false;
    value
        .split(|c: char| {
            let literal = std::mem::take(&mut escaped);
            escaped = c == '\\' && !literal;
            c == at && !literal
        })
        .map(clean)
        .collect()
}
fn joined(parts: &[String], with: &str) -> String {
    let filled: Vec<&str> = parts
        .iter()
        .map(String::as_str)
        .filter(|p| !p.trim().is_empty())
        .collect();
    filled.join(with)
}

/// Adds what one line says to `c`. Of a repeated single field the first counts.
fn absorb(c: &mut Contact, key: &str, value: &str) {
    let first = |slot: &mut String, text: String| {
        if slot.is_empty() {
            *slot = text;
        }
    };
    match property(key).as_str() {
        "FN" => first(&mut c.name, clean(value)),
        "EMAIL" => c.add_email(&clean(value.trim())),
        "ORG" => {
            let units = parts(value, ';');
            if c.company.is_empty() && c.department.is_empty() {
                c.company = units[0].clone();
                c.department = joined(&units[1..], "; ");
            }
        }
        "TITLE" => first(&mut c.job_title, clean(value)),
        "TEL" => {
            let number = clean(value.trim());
            let number = match number.get(..4) {
                Some(scheme) if scheme.eq_ignore_ascii_case("tel:") => &number[4..],
                _ => number.as_str(),
            };
            c.add_phone(phone_kind(&types(key)), number);
        }
        "ADR" => {
            let mut place = parts(value, ';');
            place.resize(7, String::new());
            let street = joined(&place[..3], "\n");
            let types = types(key);
            let kind = PLACES
                .iter()
                .find(|k| types.iter().any(|t| t == k.types))
                .map_or("other", |k| k.id);
            let [city, state, code, country] =
                [3, 4, 5, 6].map(|i: usize| std::mem::take(&mut place[i]));
            c.add_address(kind, [street, city, state, code, country]);
        }
        "BDAY" => first(&mut c.birthday, birthday(&clean(value))),
        "URL" => first(&mut c.website, clean(value.trim())),
        "CATEGORIES" => {
            for name in parts(value, ',') {
                let name = name.trim().to_owned();
                if !name.is_empty() && !c.categories.contains(&name) {
                    c.categories.push(name);
                }
            }
        }
        "NOTE" => {
            let note = clean(value);
            if !note.is_empty() {
                c.add_notes(vec![note]);
            }
        }
        _ => {}
    }
}
pub fn cards(input: &str) -> Result<Vec<Contact>> {
    let mut all = vec![];
    let mut current: Option<Contact> = None;
    for line in unfold(input).lines().filter(|l| !l.is_empty()) {
        let (key, v) = split(line).ok_or_else(invalid)?;
        match property(key).as_str() {
            "BEGIN" if v.eq_ignore_ascii_case("VCARD") && current.is_none() => {
                current = Some(Contact::default())
            }
            "END" if v.eq_ignore_ascii_case("VCARD") => {
                let mut card = current.take().ok_or_else(invalid)?;
                card.sort();
                all.push(card)
            }
            _ => absorb(current.as_mut().ok_or_else(invalid)?, key, v),
        }
    }
    if current.is_some() || all.is_empty() {
        return Err(invalid().into());
    }
    Ok(all)
}

/// The values of one property as (kind, text on the line), without empty ones.
fn values(c: &Contact, field: &str) -> Vec<(&'static str, String)> {
    let one = |text: String| {
        if text.is_empty() {
            vec![]
        } else {
            vec![("", text)]
        }
    };
    match field {
        "FN" => one(escape(&c.name)),
        "EMAIL" => c.emails().map(|a| ("", escape(a))).collect(),
        "ORG" if c.department.is_empty() => one(escape(&c.company)),
        "ORG" => one(format!("{};{}", escape(&c.company), escape(&c.department))),
        "TITLE" => one(escape(&c.job_title)),
        "TEL" => c
            .phones
            .iter()
            .map(|p| (p.kind, escape(&p.number)))
            .collect(),
        "ADR" => c
            .addresses
            .iter()
            .map(|a| {
                let parts = a.parts.each_ref().map(|p| escape(p));
                (a.kind, format!(";;{}", parts.join(";")))
            })
            .collect(),
        "BDAY" => one(escape(&c.birthday)),
        "URL" => one(c.website.replace(['\r', '\n'], "")),
        "CATEGORIES" => {
            let names: Vec<String> = c.categories.iter().map(|n| escape(n)).collect();
            one(names.join(","))
        }
        _ => one(escape(&c.notes)),
    }
}
fn new_key(field: &str, kind: &str) -> String {
    let types = match field {
        "TEL" => find(&PHONES, kind).types,
        "ADR" => find(&PLACES, kind).types,
        _ => "",
    };
    if types.is_empty() {
        field.to_owned()
    } else {
        format!("{field};TYPE={types}")
    }
}
/// The lines of one changed property. A value the card already had keeps its
/// line, and a changed one takes over the types of a line it replaces.
fn rewrite(field: &str, c: &Contact, old: &[(&str, &str)], v4: bool) -> Vec<String> {
    let mut spare: Vec<(&str, &str, Option<(&'static str, String)>)> = old
        .iter()
        .filter(|(key, _)| property(key) == field)
        .map(|&(key, value)| {
            let mut alone = Contact::default();
            absorb(&mut alone, key, value);
            (key, value, values(&alone, field).pop())
        })
        .collect();
    let wanted = values(c, field);
    let mut lines: Vec<Option<String>> = wanted
        .iter()
        .map(|want| {
            let i = spare.iter().position(|s| s.2.as_ref() == Some(want))?;
            let (key, value, _) = spare.remove(i);
            Some(format!("{key}:{value}"))
        })
        .collect();
    for (line, (kind, text)) in lines.iter_mut().zip(&wanted) {
        if line.is_some() {
            continue;
        }
        // These parameters describe the old value itself.
        let plain = |key: &str| {
            let key = key.to_ascii_uppercase();
            !["VALUE=", "LABEL=", "ENCODING="]
                .iter()
                .any(|p| key.contains(*p))
        };
        let same = spare
            .iter()
            .position(|(key, _, had)| had.as_ref().is_some_and(|h| h.0 == *kind) && plain(*key));
        let key = same.map_or_else(|| new_key(field, kind), |i| spare.remove(i).0.to_owned());
        // Version 4 writes dates without dashes.
        *line = Some(if field == "BDAY" && v4 && whole_date(text) {
            format!("{key}:{}", text.replace('-', ""))
        } else {
            format!("{key}:{text}")
        });
    }
    lines.into_iter().flatten().collect()
}
/// Writes `c` over the card `old`, or as a new card when `old` is empty.
pub fn card(c: &Contact, old: &str) -> String {
    let text = unfold(old);
    let rows: Vec<(&str, &str)> = text
        .lines()
        .filter_map(split)
        .filter(|(key, _)| !matches!(property(key).as_str(), "BEGIN" | "END"))
        .collect();
    let v4 = rows
        .iter()
        .any(|(key, value)| property(key) == "VERSION" && value.trim() == "4.0");
    let mut had = Contact::default();
    for (key, value) in &rows {
        absorb(&mut had, key, value);
    }
    had.sort();
    let mut lines = vec!["BEGIN:VCARD".to_owned()];
    if rows.is_empty() {
        lines.extend([
            "VERSION:3.0".into(),
            format!("UID:{}", uuid::Uuid::new_v4()),
            "N:;;;;".into(),
        ]);
    }
    let mut done: Vec<&str> = vec![];
    for (key, value) in &rows {
        let name = property(key);
        let field = FIELDS.into_iter().find(|f| *f == name);
        match field {
            Some(field) if values(&had, field) != values(c, field) => {
                if !done.contains(&field) {
                    done.push(field);
                    lines.extend(rewrite(field, c, &rows, v4));
                }
            }
            _ => {
                done.extend(field);
                lines.push(format!("{key}:{value}"));
            }
        }
    }
    for field in FIELDS {
        if !done.contains(&field) {
            lines.extend(rewrite(field, c, &[], v4));
        }
    }
    lines.push("END:VCARD".into());
    let mut out = String::new();
    for line in lines {
        let mut n = 0;
        for ch in line.chars() {
            if n + ch.len_utf8() > 75 {
                out.push_str("\r\n ");
                n = 1;
            }
            n += ch.len_utf8();
            out.push(ch)
        }
        out.push_str("\r\n")
    }
    out
}
