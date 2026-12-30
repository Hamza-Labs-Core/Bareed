//! Transfer the three editable People fields. Keep DAV resource metadata private.
use crate::{i18n, store::Store, Result};
use serde_json::{json, Value};
use std::collections::HashSet;

pub fn dav(config: &Value) -> bool {
    config["provider"] == "imap"
        && config["google"] != true
        && config["carddavUrl"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
}

fn unavailable() -> &'static str {
    i18n::tr("Directory search needs a Microsoft work or school account and directory permission.")
}
pub fn directory(s: &Store, account: &str, query: &str, explicit: bool) -> Result<Vec<Contact>> {
    let q = query.trim();
    if q.chars().count() < 2 {
        return Err(i18n::tr("Enter at least two characters in Search.").into());
    }
    let Some(c) = s.try_config(account)? else {
        return Err(unavailable().into());
    };
    if !crate::avatar::is_microsoft_work_account(&c)
        || (!explicit && !crate::provider::oauth::has_directory_scope(&c))
    {
        return Err(unavailable().into());
    }
    let response = crate::jobs::call(s, &c, json!({"op":"search-directory","query":q}))
        .map_err(|_| unavailable())?;
    let rows = response["matches"]
        .as_array()
        .ok_or_else(unavailable)?
        .iter()
        .map(|v| Contact {
            name: crate::bidi::strip_bidi_controls(v["displayName"].as_str().unwrap_or_default()),
            email: v["mail"].as_str().unwrap_or_default().to_owned(),
            company: String::new(),
        })
        .filter(Contact::valid)
        .collect::<Vec<_>>();
    tracing::debug!(count = rows.len(), "Directory search complete");
    Ok(rows)
}
pub fn append_directory(items: &mut Vec<(String, String, bool)>, rows: Vec<Contact>) {
    // The shared dropdown has room for six rows. Keep local matches first.
    let mut matches = Vec::new();
    for c in rows {
        if items
            .iter()
            .chain(matches.iter())
            .any(|(_, addr, _)| addr.eq_ignore_ascii_case(&c.email))
        {
            continue;
        }
        matches.push((
            i18n::tr_fmt("Directory (read-only) · {}", &[&c.name]),
            c.email,
            false,
        ));
    }
    items.truncate(6 - matches.len().min(2));
    items.extend(matches.into_iter().take(6 - items.len()));
}
pub fn show_directory(s: &Store, account: &str, q: &str) -> Result<Value> {
    let rows = directory(s, account, q, true)?;
    let note = i18n::tr_fmt("Read-only directory matches: {}", &[&rows.len()]);
    let mut body = note.clone();
    for c in rows {
        body.push_str(&format!(
            "\n\u{2068}{}\u{2069}  \u{2066}{}\u{2069}",
            c.name, c.email
        ))
    }
    rfd::MessageDialog::new()
        .set_title(i18n::tr("Organization directory (read-only)"))
        .set_description(body)
        .show();
    Ok(json!({"ok":true,"note":note}))
}

#[derive(Default, Debug, PartialEq, Clone)]
pub struct Contact {
    pub name: String,
    pub email: String,
    pub company: String,
}

fn invalid() -> &'static str {
    i18n::tr("Check the contact file. Each contact needs a name and an email address.")
}
impl Contact {
    pub fn from_item(v: &Value) -> Self {
        let get = |p: &str| {
            v.pointer(p)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            name: get("/displayName"),
            email: get("/emailAddresses/0/address"),
            company: get("/companyName"),
        }
    }
    pub fn item(&self) -> Value {
        json!({"displayName":self.name,"emailAddresses":[{"address":self.email}],"companyName":self.company})
    }
    fn valid(&self) -> bool {
        !self.name.trim().is_empty()
            && crate::compose_recipients::is_valid_recipient_entry(&self.email)
            && !self.email.contains(['\n', '\r', ',', ';'])
    }
}

fn unfold(input: &str) -> String {
    input
        .replace("\r\n", "\n")
        .replace("\n ", "")
        .replace("\n\t", "")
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
pub fn cards(input: &str) -> Result<Vec<Contact>> {
    let mut all = vec![];
    let mut current = None;
    for line in unfold(input).lines().filter(|l| !l.is_empty()) {
        let (key, v) = line.split_once(':').ok_or_else(invalid)?;
        match property(key).as_str() {
            "BEGIN" if v.eq_ignore_ascii_case("VCARD") && current.is_none() => {
                current = Some(Contact::default())
            }
            "END" if v.eq_ignore_ascii_case("VCARD") => {
                all.push(current.take().ok_or_else(invalid)?)
            }
            _ => {
                let c = current.as_mut().ok_or_else(invalid)?;
                match property(key).as_str() {
                    "FN" => c.name = crate::bidi::strip_bidi_controls(&unescape(v)),
                    "EMAIL" if c.email.is_empty() => {
                        c.email = crate::bidi::strip_bidi_controls(&unescape(v.trim()))
                    }
                    "ORG" => c.company = crate::bidi::strip_bidi_controls(&unescape(v)),
                    _ => {}
                }
            }
        }
    }
    if current.is_some() || all.is_empty() {
        return Err(invalid().into());
    }
    Ok(all)
}
pub fn card(c: &Contact, old: &str) -> String {
    let esc = |s: &str| {
        s.replace('\\', "\\\\")
            .replace(';', "\\;")
            .replace(',', "\\,")
            .replace('\r', "")
            .replace('\n', "\\n")
    };
    let mut lines = vec!["BEGIN:VCARD".to_owned()];
    let fields = [
        ("FN", esc(&c.name)),
        ("EMAIL", esc(&c.email)),
        ("ORG", esc(&c.company)),
    ];
    let mut written = [false; 3];
    if old.is_empty() {
        lines.extend([
            "VERSION:3.0".into(),
            format!("UID:{}", uuid::Uuid::new_v4()),
            "N:;;;;".into(),
        ]);
    }
    for line in unfold(old).lines() {
        let Some((k, _)) = line.split_once(':') else {
            continue;
        };
        let key = property(k);
        if matches!(key.as_str(), "BEGIN" | "END") {
            continue;
        }
        if let Some(i) = fields.iter().position(|(p, _)| *p == key) {
            if !written[i] {
                lines.push(format!("{k}:{}", fields[i].1));
                written[i] = true;
                continue;
            }
        }
        lines.push(line.to_owned())
    }
    for (i, (k, v)) in fields.iter().enumerate() {
        if !written[i] {
            lines.push(format!("{k}:{v}"))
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

fn csv(input: &str) -> Result<Vec<Contact>> {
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
    let column = |names: &[&str]| {
        rows[0]
            .iter()
            .position(|k| names.iter().any(|n| k.trim().eq_ignore_ascii_case(n)))
    };
    let name = column(&["Name", "Display Name", "الاسم"]).ok_or_else(invalid)?;
    let email = column(&[
        "Email",
        "E-mail Address",
        "E-mail 1 - Value",
        "البريد الإلكتروني",
    ])
    .ok_or_else(invalid)?;
    let org = column(&["Company", "Organization", "الشركة"]);
    Ok(rows
        .iter()
        .skip(1)
        .map(|r| Contact {
            name: crate::bidi::strip_bidi_controls(r.get(name).map(String::as_str).unwrap_or("")),
            email: crate::bidi::strip_bidi_controls(r.get(email).map(String::as_str).unwrap_or("")),
            company: crate::bidi::strip_bidi_controls(
                org.and_then(|i| r.get(i)).map(String::as_str).unwrap_or(""),
            ),
        })
        .collect())
}
fn export(rows: &[Contact], vcf: bool) -> String {
    if vcf {
        return rows.iter().map(|c| card(c, "")).collect();
    }
    let mut out = String::from("\u{feff}Name,Email,Company\r\n");
    for c in rows {
        out.push_str(
            &[&c.name, &c.email, &c.company]
                .map(|s| format!("\"{}\"", s.replace('"', "\"\"")))
                .join(","),
        );
        out.push_str("\r\n")
    }
    out
}
fn preview(rows: Vec<Contact>, saved: &[Contact]) -> Result<(Vec<Contact>, Vec<Contact>)> {
    let mut seen: HashSet<_> = saved
        .iter()
        .map(|c| crate::avatar::normalize_email(&c.email))
        .collect();
    if rows.iter().any(|c| !c.valid()) {
        return Err(invalid().into());
    }
    Ok(rows
        .into_iter()
        .partition(|c| seen.insert(crate::avatar::normalize_email(&c.email))))
}
fn saved(s: &Store, account: &str) -> Result<Vec<Contact>> {
    let mut rows = vec![];
    for page in 0.. {
        let items = s.items(account, "people", "", page, &|| false)?;
        let more = items.len() > crate::store::PAGE;
        for e in items.into_iter().take(crate::store::PAGE) {
            rows.push(Contact::from_item(&s.record(account, "people", &e.id)?))
        }
        if !more {
            break;
        }
    }
    Ok(rows)
}
/// Maximum size of an imported `.vcf` or `.csv` contact file.
pub const MAX_CONTACT_FILE_BYTES: u64 = 16 << 20;

/// Reads a contact file up to [`MAX_CONTACT_FILE_BYTES`] as UTF-8.
pub(crate) fn read_contact_file(path: &std::path::Path) -> Result<String> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|_| i18n::tr("Could not read the contact file as UTF-8."))?
        .take(MAX_CONTACT_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| i18n::tr("Could not read the contact file as UTF-8."))?;
    if bytes.len() as u64 > MAX_CONTACT_FILE_BYTES {
        return Err(i18n::tr("The contact file is too large.").into());
    }
    String::from_utf8(bytes)
        .map_err(|_| i18n::tr("Could not read the contact file as UTF-8.").into())
}

pub fn transfer(s: &Store, account: &str, action: &str) -> Result<Value> {
    use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult};
    let cancel = json!({"ok":true,"note":i18n::tr("Contact transfer cancelled.")});
    let vcf = action == "export-vcf";
    if action.starts_with("export-") {
        let Some(path) = FileDialog::new()
            .set_file_name(if vcf { "contacts.vcf" } else { "contacts.csv" })
            .save_file()
        else {
            return Ok(cancel);
        };
        let rows = saved(s, account)?;
        std::fs::write(path, export(&rows, vcf))
            .map_err(|_| i18n::tr("Could not write the contact file."))?;
        tracing::info!(
            event = "contacts.exported",
            format = if vcf { "vcf" } else { "csv" },
            count = rows.len()
        );
        return Ok(json!({"ok":true,"note":i18n::tr_fmt("Contacts exported: {}", &[&rows.len()])}));
    }
    let Some(path) = FileDialog::new()
        .add_filter(i18n::tr("Contact files"), &["csv", "vcf"])
        .pick_file()
    else {
        return Ok(cancel);
    };
    let text = read_contact_file(&path)?;
    let input = text.trim_start_matches('\u{feff}');
    let rows = if input
        .get(..11)
        .is_some_and(|v| v.eq_ignore_ascii_case("BEGIN:VCARD"))
    {
        cards(input)?
    } else {
        csv(input)?
    };
    let (new, dupes) = preview(rows, &saved(s, account)?)?;
    let mut body = i18n::tr_fmt(
        "Import {} contacts into this account? Duplicates skipped: {}",
        &[&new.len(), &dupes.len()],
    );
    for (list, label) in [
        (&new, i18n::tr("New contacts")),
        (&dupes, i18n::tr("Duplicates")),
    ] {
        if !list.is_empty() {
            body.push_str(&format!("\n{label}"));
            for c in list.iter().take(5) {
                body.push_str(&format!(
                    "\n\u{2068}{}\u{2069}  \u{2066}{}\u{2069}  \u{2068}{}\u{2069}",
                    c.name, c.email, c.company
                ))
            }
        }
    }
    if MessageDialog::new()
        .set_title(i18n::tr("Preview contacts"))
        .set_description(body)
        .set_buttons(MessageButtons::OkCancel)
        .show()
        != MessageDialogResult::Ok
    {
        return Ok(cancel);
    }
    for (i, c) in new.iter().enumerate() {
        let request = json!({"op":"item","kind":"people","body":{
            "name":c.name,"email":c.email,"company":c.company
        }});
        if crate::jobs::run_at(s, account, request, chrono::Utc::now()).is_err() {
            tracing::warn!(imported = i, "Contact import interrupted");
            return Err(i18n::tr_fmt(
                "Import stopped after {} contacts. Check the account and try again.",
                &[&i],
            )
            .into());
        }
    }
    tracing::info!(
        imported = new.len(),
        duplicates = dupes.len(),
        "Contact transfer complete"
    );
    Ok(json!({"ok":true,"note":i18n::tr_fmt("Contacts imported: {}", &[&new.len()])}))
}
#[cfg(test)]
mod rich_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{jobs, provider::fixtures::http};

    #[test]
    fn multilingual_transfer_and_duplicate_preview() {
        let sample = vec![
            Contact {
                name: "عمر 42, \"Omar\"".into(),
                email: "omar@example.test".into(),
                company: "شركة; London\nفرع 1".into(),
            },
            Contact {
                name: "Anne".repeat(25),
                email: "anne@example.test".into(),
                company: "Paris".into(),
            },
        ];
        for vcf in [true, false] {
            let text = export(&sample, vcf);
            let rows = if vcf {
                cards(&text).unwrap()
            } else {
                csv(text.trim_start_matches('\u{feff}')).unwrap()
            };
            assert_eq!(rows, sample);
            let mut duplicate = rows[0].clone();
            duplicate.email.make_ascii_uppercase();
            let (new, skipped) = preview([rows.clone(), rows].concat(), &[duplicate]).unwrap();
            assert_eq!(new, &sample[1..]);
            assert_eq!(skipped.len(), 3);
        }
        assert_eq!(
            csv("الاسم,البريد الإلكتروني,الشركة\r\nندى,n@example.test,دبي").unwrap()[0].name,
            "ندى"
        );
        assert!(cards("BEGIN:VCARD\nFN:No end").is_err());
        assert!(csv("Name,Email\n\"unfinished").is_err());
    }

    #[test]
    fn dav_report_then_conditional_edit_preserves_other_properties() {
        let (url, log) = http(|r| {
            match r.method.as_str() {
                "REPORT" => (207, r#"<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav"><response><href>/book/a.vcf</href><propstat><prop><getetag>"v1"</getetag><c:address-data>BEGIN:VCARD
VERSION:3.0
UID:123
FN:Anne
EMAIL:a@example.test
TEL:123456
END:VCARD</c:address-data></prop></propstat></response></multistatus>"#.to_owned()),
                "PUT" => (204, String::new()),
                _ => (404, String::new()),
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        s.save_config("dav",&json!({"provider":"imap","id":"dav","username":"u","password":"p","carddavUrl":format!("{url}/book/")})).unwrap();
        jobs::execute(&s, "dav", json!({"op":"refresh-organizer","kind":"people"})).unwrap();
        let id = format!("dav:{url}/book/a.vcf");
        assert_eq!(
            s.record("dav", "people", &id).unwrap()["displayName"],
            "Anne"
        );
        jobs::execute(&s,"dav",json!({"op":"item","kind":"people","body":{"id":id,"name":"ندى","email":"a@example.test","company":"A"}})).unwrap();
        let requests = log.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].method, "PUT");
        assert!(requests[1]
            .headers
            .to_lowercase()
            .contains("if-match: \"v1\""));
        assert!(requests[1].body.contains("FN:ندى") && requests[1].body.contains("TEL:123456"));
        assert_eq!(
            s.record("dav", "people", &id).unwrap()["displayName"],
            "ندى"
        );
    }

    #[test]
    fn read_only_directory_keyboard_and_arabic() {
        let _lang = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
        assert!(i18n::is_rtl());
        let (url, _log) = http(|r| {
            if r.path.starts_with("/v1.0/users") {
                (
                    200,
                    json!({"value":[{"displayName":"ندى 12","mail":"n@example.test"}]}).to_string(),
                )
            } else {
                (404, String::new())
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        s.save_config("work",&json!({"id":"work","provider":"outlook","homeId":"alice.tenant","email":"a@example.test","oauth":{"accessToken":"fixture","scope":"User.ReadBasic.All","expiresAt":chrono::Utc::now().timestamp()+3600},"testEnv":{"graph":format!("{url}/v1.0"),"authority":url}})).unwrap();
        let rows = directory(&s, "work", "ند", true).unwrap();
        assert_eq!(rows, directory(&s, "work", "ند", false).unwrap());
        let mut items = vec![("Saved".into(), "a@example.test".into(), true)];
        append_directory(&mut items, rows.clone());
        append_directory(&mut items, rows);
        assert_eq!(items.len(), 2);
        assert!(items[1].0.contains("للقراءة فقط"));
        assert!(!items[1].2);
        for field in [0, 1] {
            let mut state = crate::compose_recipients::ComposeRecipientState::default();
            state.set_autocomplete(field, "ند".into(), items.clone());
            assert!(state.move_highlight(1));
            let addr = state.highlighted_address().unwrap();
            assert_eq!(
                state
                    .pick_autocomplete(field as usize, "ند", &addr, &[])
                    .unwrap(),
                "n@example.test"
            );
        }
        assert!(s
            .items("work", "people", "", 0, &|| false)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn vcard_import_strips_bidi_controls_and_respects_size_limit() {
        let spoofed = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Nadia\u{202E} Admin\r\nEMAIL:nadia@example.test\r\nORG:Labs\u{2066}X\u{2069}\r\nEND:VCARD\r\n";
        let list = cards(spoofed).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Nadia Admin");
        assert_eq!(list[0].company, "LabsX");
        assert!(!list[0].name.chars().any(crate::bidi::is_bidi_control));

        let csv_spoofed =
            "Name,Email,Company\r\nTariq\u{202E} One,tariq@example.test,Org\u{061C}Two\r\n";
        let rows = csv(csv_spoofed).unwrap();
        assert_eq!(rows[0].name, "Tariq One");
        assert_eq!(rows[0].company, "OrgTwo");

        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("ok.vcf");
        std::fs::write(&small, spoofed).unwrap();
        assert!(read_contact_file(&small).is_ok());
    }
}
