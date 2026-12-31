use super::*;
use crate::i18n;

impl Workspace {
    pub(super) fn manage_calendars(&mut self, ui: &Desktop) {
        let sources = self
            .cal_range
            .as_ref()
            .map(|r| r.calendars.as_slice())
            .or_else(|| self.month.as_ref().map(|m| m.calendars.as_slice()))
            .unwrap_or_default();
        let mut choices = vec![];
        if self.connected() && self.current().provider != "outlook" {
            choices.push(("connect".to_owned(), i18n::tr("Connect CalDAV").to_owned()));
        }
        if self.connected() {
            choices.push(("create".into(), i18n::tr("Create calendar").to_owned()));
        }
        choices.push(("sources".into(),i18n::tr("Import, feeds, holidays, and weather").to_owned()));
        let mut targets = vec![];
        for (c, label) in sources.iter().zip(calendar::labels(sources)) {
            let shared = calendar::shared::is_shared(&c.id);
            if !shared && !c.can_edit || c.id == crate::store::local::CALENDAR {
                continue;
            }
            let name = crate::bidi::safe_identity(&label);
            for (action, title) in [
                ("rename", i18n::tr1("Rename {}", &name)),
                ("color", i18n::tr1("Recolor {}", &name)),
                (
                    "remove",
                    if shared {
                        i18n::tr1("Remove {} from the list", &name)
                    } else {
                        i18n::tr1("Remove {}", &name)
                    },
                ),
            ] {
                if action == "remove" && c.default {
                    continue;
                }
                choices.push((targets.len().to_string(), title));
                targets.push(json!({"id":c.id,"action":action,"name":c.name,"label":name}));
            }
        }
        self.draft_base = json!({"targets":targets});
        self.dialog(
            ui,
            "Manage calendars",
            vec![choose_mapped("Calendar action", &choices)],
            None,
            &["Cancel", "Continue"],
        );
    }
    pub(super) fn submit_calendar_source(
        &mut self,
        form: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        let choice = self.form_value(0);
        match form {
            "Manage calendars" if choice == "sources" => {
                return Ok(Some(super::organizer::request(&self.current().id,json!({"action":"sources"}))));
            }
            "Manage calendars" if choice == "connect" => {
                self.dialog(
                    ui,
                    "Connect CalDAV",
                    vec![
                        field("Calendar home URL (HTTPS)", String::new()),
                        field("Username", self.current().email.clone()),
                        Field {
                            secret: true,
                            ..field("App password", String::new())
                        },
                    ],
                    None,
                    &["Cancel", "Save"],
                );
                ui.set_form_message(i18n::tr("Use the calendar home URL from your provider. Connecting replaces this mailbox’s previous CalDAV connection.").into());
            }
            "Connect CalDAV" => {
                return Ok(Some(
                    json!({"op":"calendar-source","action":"connect","body":{"url":choice,"user":self.form_value(1),"password":self.fields[2].value.to_string()}}),
                ))
            }
            "Manage calendars" => {
                let target = if choice == "create" {
                    json!({"action":"create"})
                } else {
                    choice
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| self.draft_base["targets"].get(i))
                        .cloned()
                        .ok_or(i18n::tr("That calendar is no longer available."))?
                };
                let action = val(&target, "/action");
                self.draft_base = json!({"op":"calendar-source","id":target["id"],"action":if action=="remove"||action=="create"{action.as_str()}else{"update"},"properties":{},"label":target["label"],"mode":action});
                if action == "remove" {
                    self.confirm_calendar_source(
                        ui,
                        if calendar::shared::is_shared(&val(&target, "/id")) {
                            i18n::tr1(
                                "Remove {} from this computer? Nothing changes for its owner.",
                                &val(&target, "/label"),
                            )
                        } else {
                            i18n::tr1(
                                "Remove {} and all its events from the server?",
                                &val(&target, "/label"),
                            )
                        },
                    );
                } else {
                    let mut fields = vec![];
                    if action != "color" {
                        fields.push(field("Calendar name", val(&target, "/name")));
                    }
                    if action != "rename" {
                        fields.push(choose_mapped(
                            "Color",
                            &[
                                ("lightBlue".into(), i18n::tr("Blue").into()),
                                ("lightGreen".into(), i18n::tr("Green").into()),
                                ("lightRed".into(), i18n::tr("Red").into()),
                                ("lightOrange".into(), i18n::tr("Orange").into()),
                            ],
                        ));
                    }
                    self.dialog(
                        ui,
                        "Calendar details",
                        fields,
                        None,
                        &["Cancel", "Continue"],
                    );
                }
            }
            "Calendar details" => {
                let mode = val(&self.draft_base, "/mode");
                if mode != "color" {
                    if choice.is_empty() {
                        return Err(i18n::tr("Enter a calendar name.").into());
                    }
                    self.draft_base["properties"]["name"] = json!(choice);
                }
                let color = if mode != "rename" {
                    let index = usize::from(mode == "create");
                    self.draft_base["properties"]["color"] = json!(self.form_value(index));
                    self.fields[index].value.to_string()
                } else {
                    String::new()
                };
                let name = crate::bidi::safe_identity(&choice);
                let old = val(&self.draft_base, "/label");
                let message = match mode.as_str() {
                    "rename" => i18n::tr2("Rename {} to {}?", &old, &name),
                    "color" => i18n::tr2("Change the color of {} to {}?", &old, &color),
                    _ => i18n::tr2("Create calendar {} in {}?", &name, &color),
                };
                self.confirm_calendar_source(ui, message);
            }
            _ => {
                self.draft_base["confirmed"] = json!(true);
                return Ok(Some(self.draft_base.clone()));
            }
        }
        Ok(None)
    }
    fn confirm_calendar_source(&mut self, ui: &Desktop, message: String) {
        let action = if self.draft_base["action"] == "remove" {
            "Delete"
        } else {
            "Save"
        };
        self.dialog(
            ui,
            "Confirm calendar change",
            vec![],
            None,
            &["Cancel", action],
        );
        ui.set_form_message(message.into());
    }
}
