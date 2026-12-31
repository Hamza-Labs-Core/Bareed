//! Contacts from files, the organization directory and CardDAV. Keep DAV
//! resource metadata private.
use crate::{i18n, store::Store, Result};
use serde_json::{json, Value};
use std::collections::HashSet;

mod fields;
mod records;
mod table;
mod vcard;
pub use fields::{address_text, fold_for_microsoft, Contact, KEPT};
pub use records::{hydrated, merge_records, shown_address};
use table::csv;
pub use vcard::{card, cards, same_card};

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
    let response = crate::jobs::call(
        s,
        &c,
        json!({"op":"search-directory","query":q,"all":explicit}),
    )
    .map_err(|_| unavailable())?;
    let rows = response["matches"]
        .as_array()
        .ok_or_else(unavailable)?
        .iter()
        .map(|v| Contact {
            name: crate::bidi::strip_bidi_controls(v["displayName"].as_str().unwrap_or_default()),
            email: v["mail"].as_str().unwrap_or_default().to_owned(),
            ..Contact::default()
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
    let q = q.trim();
    if q.chars().count() < 2 {
        return Err(i18n::tr("Enter at least two characters in Search.").into());
    }
    let config = s
        .try_config(account)?
        .filter(crate::avatar::is_microsoft_work_account)
        .ok_or_else(unavailable)?;
    let found = crate::jobs::call(
        s,
        &config,
        json!({"op":"search-directory","query":q,"all":true}),
    )
    .map_err(|_| unavailable())?;
    let refused = found["groupsRefused"] == true
        || !crate::provider::oauth::has_exchange_scope(&config, "GroupMember.Read.All");
    let matches = found["matches"].as_array().ok_or_else(unavailable)?;
    Ok(json!({"matches":matches,"refused":refused}))
}

fn invalid() -> &'static str {
    i18n::tr("Check the contact file. Each contact needs a name and an email address, phone number, or address.")
}
fn usable(address: &str) -> bool {
    crate::compose_recipients::is_valid_recipient_entry(address)
        && !address.contains(['\n', '\r', ',', ';'])
}
impl Contact {
    fn valid(&self) -> bool {
        !self.name.trim().is_empty() && usable(&self.email)
    }
    /// A file can hold people known only by a phone number or an address.
    fn importable(&self) -> bool {
        self.valid() || self.email.is_empty() && !self.name.trim().is_empty() && self.reachable()
    }
    /// What makes two contacts of a file, or of the account, the same one.
    fn identity(&self) -> String {
        if !self.email.is_empty() {
            return crate::avatar::normalize_email(&self.email);
        }
        let phone = self.phones.first().map_or("", |p| p.number.as_str());
        format!("{}\n{phone}", self.name.trim().to_lowercase())
    }
    /// Moves further addresses that no message can go to into the notes.
    fn set_aside_bad_emails(&mut self) {
        let (good, bad) = std::mem::take(&mut self.other_emails)
            .into_iter()
            .partition(|a| usable(a));
        self.other_emails = good;
        self.add_notes(bad);
    }
}

fn export(rows: &[Contact], vcf: bool) -> String {
    if vcf {
        return rows.iter().map(|c| card(c, "")).collect();
    }
    table::write(rows)
}
fn preview(mut rows: Vec<Contact>, saved: &[Contact]) -> Result<(Vec<Contact>, Vec<Contact>)> {
    let mut seen: HashSet<_> = saved.iter().map(Contact::identity).collect();
    if rows.iter().any(|c| !c.importable()) {
        return Err(invalid().into());
    }
    rows.iter_mut().for_each(Contact::set_aside_bad_emails);
    Ok(rows.into_iter().partition(|c| seen.insert(c.identity())))
}
/// An edit that names only the name, first address and company of the stored
/// CardDAV contact `saved`, with the other addresses it has.
pub fn short_edit(mut item: Value, saved: &Value) -> Value {
    let whole = hydrated(saved);
    if let Some(list) = item["emailAddresses"].as_array_mut() {
        let others = whole["emailAddresses"].as_array().into_iter().flatten();
        list.extend(others.skip(1).cloned());
    }
    let raw = saved["davCard"].as_str().unwrap_or_default();
    if item["companyName"].is_null() {
        item["companyName"] = whole["companyName"].clone();
    } else if vcard::whole_org(raw, item["companyName"].as_str().unwrap_or_default()) {
        // Older versions showed the department as part of the company.
        if let Some(card) = cards(raw).ok().and_then(|mut all| all.pop()) {
            item["companyName"] = json!(card.company);
        }
    }
    item
}
/// The card a CardDAV server gets for `want`: `card` with what changed since
/// the user saw `seen`.
pub fn updated_card(card: &str, seen: &Value, want: &Value) -> Result<String> {
    let mut now = seen.clone();
    if let (Some(now), Some(want)) = (now.as_object_mut(), want.as_object()) {
        now.extend(want.clone());
        let names = |key: &str| want.get(key).is_some_and(|d| !d.is_null());
        if names("birthday") {
            now.remove("birthdayText");
            now.remove("birthdayIsText");
        } else if names("birthdayText") {
            now.remove("birthday");
            if want.get("birthdayIsText") != Some(&json!(true)) {
                now.remove("birthdayIsText");
            }
        }
    }
    let have = cards(card)?.pop().ok_or_else(invalid)?;
    let changed = have.with_changes(&Contact::from_item(seen), &Contact::from_item(&now));
    Ok(vcard::card(&changed, card))
}
fn saved(s: &Store, account: &str) -> Result<Vec<Contact>> {
    let mut rows = vec![];
    for page in 0.. {
        let items = s.items(account, "people", "", page, &|| false)?;
        let more = items.len() > crate::store::PAGE;
        for e in items.into_iter().take(crate::store::PAGE) {
            let record = s.record(account, "people", &e.id)?;
            rows.push(Contact::from_item(&hydrated(&record)));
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
    let microsoft = s
        .try_config(account)?
        .is_some_and(|c| c["provider"] == "outlook");
    for (i, c) in new.iter().enumerate() {
        let item = if microsoft {
            c.for_microsoft().item()
        } else {
            c.item()
        };
        let request = json!({"op":"item","kind":"people","body":{"contact":item}});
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
                ..Contact::default()
            },
            Contact {
                name: "Anne".repeat(25),
                email: "anne@example.test".into(),
                company: "Paris".into(),
                ..Contact::default()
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
        // The answer names no version, so the card is read again. It can't be,
        // and the edit is saved all the same.
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].method, "PUT");
        assert_eq!(requests[2].method, "GET");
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
