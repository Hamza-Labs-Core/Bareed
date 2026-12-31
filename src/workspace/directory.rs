//! The people and groups a search of the organization's directory found, and
//! who is in a group before its address is used.
use super::*;
use crate::bidi::{safe_address, safe_identity};
use crate::i18n::{tr, tr1};

const FORM: &str = "Directory";

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "microsoft365" => tr("Microsoft 365 group"),
        "security" => tr("Security group"),
        "distribution" => tr("Distribution list"),
        _ => "",
    }
}
fn initials(name: &str) -> String {
    let mut words = name.split_whitespace().filter_map(|w| w.chars().next());
    let first = words.next();
    first
        .into_iter()
        .chain(words.next_back())
        .collect::<String>()
        .to_uppercase()
}
fn row(m: &Value) -> crate::DirectoryRow {
    let kind = val(m, "/kind");
    let name = safe_identity(&val(m, "/displayName"));
    crate::DirectoryRow {
        id: if m["id"].is_string() {
            val(m, "/id")
        } else {
            val(m, "/mail")
        }
        .into(),
        initials: initials(&crate::bidi::strip_bidi_controls(&val(m, "/displayName"))).into(),
        name: name.into(),
        detail: match val(m, "/mail").as_str() {
            "" => String::new(),
            mail => safe_address(mail),
        }
        .into(),
        kind: kind_label(&kind).into(),
        group: !matches!(kind.as_str(), "" | "person"),
    }
}

impl Workspace {
    /// Opens the panel with what the search found.
    pub fn show_directory(&mut self, found: Value, ui: &Desktop) {
        self.draft_base = found;
        self.draft_base["groups"] = json!(false);
        self.dialog(ui, FORM, vec![], None, &["Cancel"]);
        ui.set_form_height(560.0);
        self.draw_directory(ui);
    }
    pub fn show_members(&mut self, reply: &Value, ui: &Desktop) {
        if ui.get_form() != FORM {
            return;
        }
        self.draft_base["members"] = reply["members"].clone();
        self.draft_base["more"] = reply["more"].clone();
        self.draw_directory(ui);
    }
    fn matches_of(&self, groups: bool) -> Vec<Value> {
        let all = self.draft_base["matches"].as_array().into_iter().flatten();
        all.filter(|m| (m["kind"] != "person") == groups)
            .cloned()
            .collect()
    }
    fn draw_directory(&self, ui: &Desktop) {
        let groups = self.draft_base["groups"] == true;
        let found = self.matches_of(groups);
        let group = val(&self.draft_base, "/group/displayName");
        let members = self.draft_base["members"].as_array();
        let open = members.is_some();
        let note = if open && members.is_some_and(Vec::is_empty) {
            tr("This group shows no members.").to_owned()
        } else if open && self.draft_base["more"] == true {
            tr1(
                "The first {} members are shown.",
                &members.map_or(0, Vec::len),
            )
        } else if open {
            String::new()
        } else if groups && self.draft_base["refused"] == true {
            tr("To find groups, open Microsoft resources in Calendar, choose Enable Microsoft permissions, then Read group memberships.").to_owned()
        } else if found.is_empty() && groups {
            tr("No group matches this search.").to_owned()
        } else if found.is_empty() {
            tr("Nobody matches this search.").to_owned()
        } else {
            crate::i18n::tr_n("{} match", "{} matches", found.len() as i64)
        };
        ui.set_directory_groups(groups);
        ui.set_directory_note(note.into());
        ui.set_directory_group(
            if open {
                safe_identity(&group)
            } else {
                String::new()
            }
            .into(),
        );
        ui.set_directory_rows(model(found.iter().map(row).collect()));
        let members = members.into_iter().flatten().map(row).collect();
        ui.set_directory_members(model(members));
    }
    /// A button of the panel: which list is shown, the members of a group, or
    /// adding someone to the contacts.
    pub fn directory_command(
        &mut self,
        command: &str,
        id: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        if ui.get_form() != FORM || ui.get_busy() {
            return Ok(None);
        }
        let gone = || tr("Select an item first.");
        match command {
            "people" | "groups" => {
                self.draft_base["groups"] = json!(command == "groups");
                self.draft_base["members"] = Value::Null;
            }
            "back" => self.draft_base["members"] = Value::Null,
            "members" => {
                let group = self.matches_of(true).into_iter().find(|g| g["id"] == id);
                self.draft_base["group"] = group.ok_or_else(gone)?;
                return Ok(Some(json!({"op":"directory-members","body":{"group":id}})));
            }
            "add" => {
                let members = self.draft_base["members"].as_array().cloned();
                let one = self
                    .matches_of(false)
                    .into_iter()
                    .chain(self.matches_of(true))
                    .chain(members.unwrap_or_default())
                    .find(|m| m["id"] == id || m["mail"] == id)
                    .ok_or_else(gone)?;
                let mail = val(&one, "/mail");
                let name = crate::bidi::strip_bidi_controls(&val(&one, "/displayName"));
                let name = if name.trim().is_empty() {
                    mail.clone()
                } else {
                    name
                };
                return Ok(Some(json!({"op":"item","kind":"people",
                    "body":{"name":name,"email":mail,"company":""}})));
            }
            _ => {}
        }
        self.draw_directory(ui);
        Ok(None)
    }
}
