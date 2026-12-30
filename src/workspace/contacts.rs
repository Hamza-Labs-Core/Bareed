use super::*;
use crate::bidi::{safe_address, safe_identity, strip_bidi_controls};
use crate::i18n::tr;

const STAR: &str = "Bareed Favorite";
const LISTS: &str = "contact-lists";

fn emails(v: &Value) -> Vec<String> {
    v["emailAddresses"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| val(x, "/address"))
        .filter(|s| !s.is_empty())
        .collect()
}

fn addresses(line: &str) -> Result<Vec<String>> {
    let mut out = Vec::<String>::new();
    let error = tr("Enter valid email addresses separated by commas.");
    let entries = crate::compose_recipients::split_typed_recipients(line);
    if entries
        .iter()
        .any(|entry| !crate::compose_recipients::is_valid_recipient_entry(entry))
    {
        return Err(error.into());
    }
    for (_, addr) in crate::provider::mime::recipients(&entries.join(", ")).map_err(|_| error)? {
        if addr.contains([',', ';']) {
            return Err(error.into());
        }
        if !out.iter().any(|a| a.eq_ignore_ascii_case(&addr)) {
            out.push(addr);
        }
    }
    if out.is_empty() {
        return Err(error.into());
    }
    Ok(out)
}

fn phones(v: &Value, key: &str) -> String {
    v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn favorite(v: &Value) -> bool {
    v["categories"]
        .as_array()
        .is_some_and(|a| a.iter().any(|x| x == STAR))
}
fn categories(v: &Value, star: bool) -> Value {
    let mut cats = crate::categories::names_of(v);
    cats.retain(|c| c != STAR);
    if star {
        cats.push(STAR.into());
    }
    json!(cats)
}

pub(super) fn fields(v: &Value) -> Vec<Field> {
    let mut fields = vec![
        field("Name", val(v, "/displayName")),
        field("Email addresses (comma separated)", emails(v).join(", ")),
        field("Company", val(v, "/companyName")),
        field("Job title", val(v, "/jobTitle")),
        field("Mobile phone", val(v, "/mobilePhone")),
        field("Work phones", phones(v, "businessPhones")),
        field("Home phones", phones(v, "homePhones")),
        field(
            "Birthday (YYYY-MM-DD)",
            val(v, "/birthday").chars().take(10).collect(),
        ),
        field("Website", val(v, "/businessHomePage")),
        multiline_field("Notes", val(v, "/personalNotes")),
        choose_value(
            "Favorite",
            &["No", "Yes"],
            (if favorite(v) { "Yes" } else { "No" }).into(),
        ),
    ];
    for (key, label) in [
        ("homeAddress", "Home address"),
        ("businessAddress", "Work address"),
        ("otherAddress", "Other address"),
    ] {
        fields.push(multiline_field(label, val(&v[key], "/street")));
    }
    fields
}

pub(super) fn contact_value(f: &impl Fn(usize) -> String, old: &Value) -> Result<Value> {
    let emails: Vec<_> = addresses(&f(1))?
        .into_iter()
        .map(|a| {
            old["emailAddresses"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|e| val(e, "/address").eq_ignore_ascii_case(&a))
                .cloned()
                .unwrap_or_else(|| json!({"address":a}))
        })
        .collect();
    let numbers = |i| {
        f(i).split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let birthday = if f(7).is_empty() {
        Value::Null
    } else {
        let d = chrono::NaiveDate::parse_from_str(&f(7), "%Y-%m-%d")
            .map_err(|_| tr("Check the birthday (YYYY-MM-DD)."))?;
        json!(format!("{d}T00:00:00Z"))
    };
    let mut v = json!({"displayName":f(0),"emailAddresses":emails,"companyName":f(2),"jobTitle":f(3),
        "mobilePhone":f(4),"businessPhones":numbers(5),"homePhones":numbers(6),"birthday":birthday,
        "businessHomePage":f(8),"personalNotes":f(9),"categories":categories(old,f(10)=="Yes")});
    for (i, key) in ["homeAddress", "businessAddress", "otherAddress"]
        .iter()
        .enumerate()
    {
        let mut address = old[*key].clone();
        if !address.is_object() {
            address = json!({});
        }
        address["street"] = json!(f(11 + i));
        v[*key] = address;
    }
    for key in crate::contacts::KEPT {
        if !old[key].is_null() && (key != "birthdayText" || v["birthday"].is_null()) {
            v[key] = old[key].clone();
        }
    }
    Ok(v)
}

pub(super) fn summary(v: &Value) -> String {
    let mut lines = vec![safe_identity(&val(v, "/displayName"))];
    lines.extend(emails(v).iter().map(|a| safe_address(a)));
    for f in fields(v).into_iter().skip(2) {
        if !f.value.is_empty() {
            lines.push(format!(
                "{} · {}",
                f.label,
                crate::bidi::isolate_auto(&strip_bidi_controls(f.value.as_str()))
            ));
        }
    }
    // Known from files and CardDAV, without fields in the form.
    let more: Vec<String> = v["morePhones"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| val(p, "/number"))
        .collect();
    for (label, value) in [
        (tr("Department"), val(v, "/department")),
        (tr("Other phones"), more.join(", ")),
    ] {
        if !value.is_empty() {
            let value = crate::bidi::isolate_auto(&strip_bidi_controls(&value));
            lines.push(format!("{label} · {value}"));
        }
    }
    lines.join("\n")
}

// Project only editable Graph properties. Local metadata and provider IDs
// must never become fields in a Microsoft PATCH.
fn merged(primary: &Value, other: &Value) -> Value {
    let mut out = json!({});
    for key in [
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
    ] {
        let mut value = primary[key].clone();
        if value.is_null() || value == "" {
            value = other[key].clone();
        }
        if !value.is_null() {
            out[key] = value;
        }
    }
    for key in [
        "emailAddresses",
        "businessPhones",
        "homePhones",
        "categories",
        "morePhones",
        "moreAddresses",
    ] {
        let mut values: Vec<Value> = vec![];
        for v in [primary, other] {
            for e in v[key].as_array().into_iter().flatten() {
                if !values.iter().any(|a| {
                    if key == "emailAddresses" {
                        val(a, "/address").eq_ignore_ascii_case(&val(e, "/address"))
                    } else {
                        a == e
                    }
                }) {
                    values.push(e.clone());
                }
            }
        }
        // Microsoft has no such fields. Only cards that use them name them.
        if !values.is_empty() || !crate::contacts::KEPT.contains(&key) {
            out[key] = json!(values);
        }
    }
    // Retain conflicting contact details in notes rather than discarding them.
    let mut notes = vec![val(&out, "/personalNotes")];
    // A contact has one birthday: a whole date wins over a partial one.
    if !out["birthday"].is_null() {
        if let Some(fields) = out.as_object_mut() {
            fields.remove("birthdayText");
        }
        notes.extend(primary["birthdayText"].as_str().map(str::to_owned));
    }
    for key in [
        "personalNotes",
        "companyName",
        "department",
        "jobTitle",
        "mobilePhone",
        "birthday",
        "birthdayText",
        "businessHomePage",
        "homeAddress",
        "businessAddress",
        "otherAddress",
    ] {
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

impl Workspace {
    pub(super) fn people_store(&self) -> Result<Arc<crate::store::Store>> {
        self.contact_store
            .clone()
            .ok_or_else(|| tr("Contacts are unavailable.").into())
    }

    pub fn sender_card(&mut self, index: usize, ui: &Desktop) -> Result<()> {
        if self.section != "Mail"
            || self.detail_account != self.current().id
            || !ui.get_form().is_empty()
        {
            return Ok(());
        }
        let Some(msg) = (if index == 0 {
            Some(&self.selected)
        } else {
            self.thread.get(index - 1)
        }) else {
            return Ok(());
        };
        // Store::thread returns compact rows in the current display order.
        let (address, name) = if index == 0 {
            (
                val(msg, "/from/emailAddress/address"),
                val(msg, "/from/emailAddress/name"),
            )
        } else {
            (val(msg, "/address"), val(msg, "/sender"))
        };
        if !crate::compose_recipients::is_valid_recipient_entry(&address)
            || addresses(&address)?.as_slice() != [address.clone()]
        {
            return Err(tr("Check the sender address.").into());
        }
        let contact = self
            .people_store()?
            .listed_contact(&self.current().id, &address)?;
        let mut v = match contact {
            Some(v) => v,
            None => {
                json!({"displayName":if name.is_empty(){address.clone()}else{name},"emailAddresses":[{"address":address}]})
            }
        };
        v["chosenAddress"] = json!(address);
        self.show_card(v, ui)
    }

    fn show_card(&mut self, v: Value, ui: &Desktop) -> Result<()> {
        let mut choices = emails(&v);
        let address = val(&v, "/chosenAddress");
        if let Some(i) = choices
            .iter()
            .position(|a| a.eq_ignore_ascii_case(&address))
        {
            choices.swap(0, i);
        }
        let mut text = summary(&v);
        if let Some(addr) = choices.first() {
            text.push_str(&format!("\n\n{}", tr("Recent mail")));
            let recent = self.people_store()?.recent_from(&self.current().id, addr)?;
            if recent.is_empty() {
                text.push_str(&format!("\n{}", tr("No recent mail")));
            }
            for (date, subject) in recent {
                text.push_str(&format!(
                    "\n{}  {}",
                    safe_address(&date.chars().take(10).collect::<String>()),
                    safe_identity(&subject)
                ));
            }
        }
        let options: Vec<_> = choices
            .iter()
            .map(|a| (a.clone(), safe_address(a)))
            .collect();
        let actions = if v["id"].is_string() {
            "Edit"
        } else {
            "Save contact"
        };
        let buttons: &[&str] = if options.is_empty() {
            &["Cancel", "Edit"]
        } else {
            &["Cancel", actions, "Find mail", "Meeting", "Mail"]
        };
        self.dialog(
            ui,
            "Contact card",
            vec![choose_mapped("Email", &options)],
            None,
            buttons,
        );
        ui.set_form_height(620.);
        ui.set_form_message(text.into());
        self.draft_base = v;
        tracing::debug!("Opened contact card");
        Ok(())
    }

    pub(super) fn people_command(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let store = self.people_store()?;
        let account = &self.current().id;
        let v = self.selected.clone();
        match action {
            "Contact lists" => {
                let lists = store.contact_lists(account)?;
                let pairs: Vec<_> = lists
                    .iter()
                    .map(|l| (val(l, "/id"), safe_identity(&val(l, "/displayName"))))
                    .collect();
                if pairs.is_empty() {
                    self.list_editor(Value::Null, ui);
                } else {
                    self.dialog(
                        ui,
                        "Contact lists",
                        vec![choose_mapped("Contact list", &pairs)],
                        None,
                        &["Cancel", "New", "Edit"],
                    );
                }
            }
            "Contact card" => self.show_card(v, ui)?,
            "Copy address" => {
                ui.invoke_write_clipboard(val(&v, "/emailAddresses/0/address").into());
                ui.set_status(tr("Address copied").into());
            }
            "Toggle favorite" => {
                let mut contact = merged(&v, &Value::Null);
                contact["categories"] = categories(&v, !favorite(&v));
                return Ok(Some(
                    json!({"op":"item","kind":"people","body":{"id":v["id"],"contact":contact}}),
                ));
            }
            "Review duplicates" => {
                let others = store.possible_duplicates(account, &v)?;
                if others.is_empty() {
                    ui.set_status(tr("No possible duplicates").into());
                    return Ok(None);
                }
                let pairs: Vec<_> = others
                    .iter()
                    .map(|o| {
                        (
                            val(o, "/id"),
                            format!(
                                "{} · {}",
                                safe_identity(&val(o, "/displayName")),
                                safe_address(&val(o, "/emailAddresses/0/address"))
                            ),
                        )
                    })
                    .collect();
                self.dialog(
                    ui,
                    "Review duplicates",
                    vec![choose_mapped("Contact", &pairs)],
                    None,
                    &["Cancel", "Preview merge"],
                );
                self.draft_base = v;
            }
            _ => {}
        }
        Ok(None)
    }

    fn list_editor(&mut self, v: Value, ui: &Desktop) {
        let actions: &[&str] = if v["id"].is_string() {
            &["Cancel", "Delete", "Save"]
        } else {
            &["Cancel", "Save"]
        };
        self.dialog(
            ui,
            "Contact list",
            vec![
                field("Name", val(&v, "/displayName")),
                multiline_field("Members (comma separated)", val(&v, "/members")),
            ],
            None,
            actions,
        );
        self.draft_base = v;
    }

    pub(super) fn submit_people(
        &mut self,
        form: &str,
        action: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        let store = self.people_store()?;
        let account = self.current().id.clone();
        let mut v = self.draft_base.clone();
        let first = self.form_value(0);
        match form {
            "Contact lists" => self.list_editor(
                if action == "New" {
                    Value::Null
                } else {
                    store.record(&account, LISTS, &first)?
                },
                ui,
            ),
            "Contact list" if action == "Delete" => {
                self.dialog(ui, "Delete list?", vec![], None, &["Cancel", "Delete"]);
                ui.set_form_message(safe_identity(&val(&v, "/displayName")).into());
                self.draft_base = v;
            }
            "Delete list?" if action == "Delete" => {
                store.remove(&account, LISTS, &val(&v, "/id"))?;
                self.close_form(ui);
                ui.set_status(tr("List deleted").into());
            }
            "Contact list" if action == "Save" => {
                let name = first.trim();
                if name.is_empty()
                    || store.contact_lists(&account)?.iter().any(|l| {
                        l["id"] != v["id"]
                            && val(l, "/displayName").to_lowercase() == name.to_lowercase()
                    })
                {
                    return Err(tr("Enter a unique list name.").into());
                }
                let members = addresses(&self.form_value(1))?;
                v["displayName"] = json!(name);
                v["members"] = json!(members.join(", "));
                store.save_item(&account, LISTS, v)?;
                tracing::debug!(count = members.len(), "Saved contact list");
                self.close_form(ui);
                ui.set_status(tr("List saved").into());
            }
            "Review duplicates" => {
                let owner = if crate::store::local::own_id(&val(&v, "/id")).is_some() {
                    crate::calendar::LOCAL
                } else {
                    &account
                };
                let source = store.record(owner, "people", &first)?;
                let result = merged(&v, &source);
                self.dialog(ui, "Merge preview", vec![], None, &["Cancel", "Merge"]);
                ui.set_form_height(630.);
                ui.set_form_message(
                    format!(
                        "{}\n{}\n\n{}\n{}",
                        tr("Contact to remove"),
                        summary(&source),
                        tr("Merged contact"),
                        summary(&result)
                    )
                    .into(),
                );
                self.draft_base = json!({"primary":v,"source":source,"result":result});
            }
            "Merge preview" if action == "Merge" => {
                let id = val(&v, "/primary/id");
                let owner = if crate::store::local::own_id(&id).is_some() {
                    crate::calendar::LOCAL
                } else {
                    &account
                };
                if store.listed_record(&account, "people", &id)? != v["primary"]
                    || store.record(owner, "people", &val(&v, "/source/id"))? != v["source"]
                {
                    return Err(tr("Contact changed. Review duplicates again.").into());
                }
                return Ok(Some(
                    json!({"op":"item","kind":"people","body":{"id":id,"contact":v["result"],"mergeSource":v["source"]}}),
                ));
            }
            "Contact card" => {
                if matches!(action, "Mail" | "Meeting" | "Find mail")
                    && !crate::compose_recipients::is_valid_recipient_entry(&first)
                {
                    return Err(tr("Check the sender address.").into());
                }
                if action == "Mail" && !self.connected() {
                    return Err(tr("Add an email account before writing messages.").into());
                }
                self.close_form(ui);
                match action {
                    "Find mail" => {
                        if self.section != "Mail" {
                            self.navigate("Mail", ui)?;
                        }
                        ui.set_search_scope("All folders".into());
                        ui.set_search(crate::search::set_field("", "from", &first).into());
                        self.search(ui)?;
                    }
                    "Mail" => {
                        return self.open_compose_action(
                            "Compose",
                            String::new(),
                            json!({"contactRecipient":first}),
                            ui,
                        )
                    }
                    "Meeting" => {
                        self.navigate("Calendar", ui)?;
                        self.command("New", ui)?;
                        if let Some(invite) = self.fields.iter_mut().find(|f| f.key == INVITE) {
                            invite.value = first.into();
                        }
                        ui.set_fields(model(self.fields.clone()));
                    }
                    "Save contact" | "Edit" => {
                        if self.section != "People" {
                            self.navigate("People", ui)?;
                        }
                        self.command("New", ui)?;
                        self.editing = val(&v, "/id");
                        self.fields = fields(&v);
                        ui.set_fields(model(self.fields.clone()));
                        ui.set_contact_photo_initials(
                            avatar::initials(&val(&v, "/displayName"), &first).into(),
                        );
                        self.draft_base = v;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_accept_arabic_separators_without_rewriting_invalid_addresses() {
        assert_eq!(
            addresses("one@x.test، two@x.test؛ ONE@x.test").unwrap(),
            ["one@x.test", "two@x.test"]
        );
        for bad in [
            "",
            "bad",
            "one@x.test, broken",
            "one@x.test, a\u{200b}b@x.test",
        ] {
            assert!(addresses(bad).is_err());
        }
    }

    #[test]
    fn merge_preserves_addresses_conflicts_and_categories_without_copying_provider_metadata() {
        let a = json!({"id":"a","displayName":"Name","emailAddresses":[{"address":"one@x.test"}],"homeAddress":{"street":"East"},"mobilePhone":"123","categories":[STAR]});
        let b = json!({"id":"b","displayName":"Other","emailAddresses":[{"address":"ONE@x.test"},{"address":"two@x.test"}],"homeAddress":{"street":"West"},"mobilePhone":"456","businessPhones":["234"],"categories":["Blue"],"photoPng":"local"});
        let result = merge_records(&a, &b);
        assert_eq!(emails(&result), ["one@x.test", "two@x.test"]);
        assert_eq!(result["categories"], json!([STAR, "Blue"]));
        assert_eq!(result["homeAddress"]["street"], "East");
        assert!(val(&result, "/personalNotes").contains("West"));
        assert!(val(&result, "/personalNotes").contains("456"));
        assert_eq!(phones(&result, "businessPhones"), "234");
        assert!(result.get("photoPng").is_none() && result.get("id").is_none());
    }

    #[test]
    fn a_contact_needs_an_email_address_a_phone_number_or_a_place() {
        let save = |filled: &[(usize, &str)], old: &Value| {
            let form = |i: usize| {
                let value = filled.iter().find(|f| f.0 == i).map_or("", |f| f.1);
                value.to_owned()
            };
            contact_value(&form, old).map_err(|e| e.to_string())
        };
        let new = Value::Null;
        let phone = save(&[(0, "Reception"), (5, "+44 20")], &new).unwrap();
        assert_eq!(phone["emailAddresses"], json!([]));
        assert_eq!(phone["businessPhones"], json!(["+44 20"]));
        let place = save(&[(0, "سامي"), (1, "  "), (11, "شارع النيل")], &new).unwrap();
        assert_eq!(place["homeAddress"]["street"], "شارع النيل");
        // Known from a card, without a field of its own in the form.
        for old in [
            json!({"morePhones":[{"type":"pager","number":"555"}]}),
            json!({"otherAddress":{"city":"Cairo"}}),
        ] {
            assert!(save(&[(0, "Sam")], &old).is_ok(), "{old}");
        }
        assert_eq!(
            save(&[(0, "Sam"), (2, "Acme")], &new).unwrap_err(),
            tr("Enter an email address, phone number, or address.")
        );
        assert_eq!(
            save(&[(0, "Sam"), (1, "broken"), (4, "123")], &new).unwrap_err(),
            tr("Enter valid email addresses separated by commas.")
        );
    }
}
