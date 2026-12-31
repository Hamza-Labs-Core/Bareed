//! One short-lived dialog at a time. Every request carries the signed-in
//! account separately from the resource owner. No mailbox selection is changed.
use super::*;
use crate::bidi::{safe_address, safe_identity, strip_bidi_controls};
use crate::i18n::{tr, tr1, tr2};
use crate::provider::{delivery, graph, net};

pub(super) const FORM: &str = "Microsoft resources";
const CONSENT: &[(&str, &str)] = &[
    ("mount", "Sync shared mailboxes"),
    ("mailbox", "Read shared mail"),
    ("send", "Send delegated mail"),
    ("calendar", "Read shared calendars"),
    ("addEvent", "Edit shared calendars"),
    ("rooms", "Find rooms"),
    ("groups", "Read group memberships"),
];

fn options(entries: &[(&str, &'static str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|(key, text)| (key.to_string(), tr(text).to_string()))
        .collect()
}

fn open_outlook(link: &str) -> Result<()> {
    net::open_link(link, net::open_browser)
        .map_err(|_| tr("Could not open Outlook in your browser.").into())
}

impl Workspace {
    pub(super) fn microsoft_work(&self) -> bool {
        let a = self.current();
        crate::avatar::is_microsoft_work_account(&json!({"provider":a.provider,"homeId":a.home_id}))
    }

    pub(super) fn exchange_job(&self, mut body: Value) -> Value {
        body["account"] = json!(self.current().id);
        json!({"op":"exchange","body":body})
    }

    fn resource_page(
        &mut self,
        ui: &Desktop,
        page: &str,
        title: &'static str,
        fields: Vec<Field>,
        button: &str,
    ) {
        self.draft_base["page"] = json!(page);
        let actions = if button.is_empty() {
            vec!["Cancel"]
        } else {
            vec!["Cancel", button]
        };
        let focus = if fields.is_empty() {
            "Cancel"
        } else {
            "first-field"
        };
        self.dialog(ui, FORM, fields, None, &actions);
        ui.set_form_title(tr(title).into());
        let owner = val(&self.draft_base, "/owner");
        let label = if owner.is_empty() {
            tr1("Account: {}", &safe_address(&self.current().email))
        } else {
            tr2(
                "Delegated mailbox {} · Signed in as {}",
                &safe_address(&owner),
                &safe_address(&self.current().email),
            )
        };
        ui.set_form_message(label.into());
        ui.set_form_focus_target(focus.into());
        ui.set_form_focus_tick(self.form_version as i32);
    }

    pub(super) fn microsoft_resources(&mut self, ui: &Desktop) {
        let work = self.microsoft_work();
        let mut entries = options(&[
            ("calendars", "Share my calendar"),
            ("publish", "Publish a calendar in Outlook"),
        ]);
        if work {
            entries.extend(options(&[
                ("calendar", "Open a shared calendar"),
                ("mount", "Add a shared mailbox to the folder pane"),
                ("mailbox", "Open a shared mailbox"),
                ("send", "Send as or on behalf of a mailbox"),
                ("groups", "My Microsoft 365 groups"),
                ("policy", "Assign a folder policy in Outlook"),
                ("consent", "Enable Microsoft permissions"),
            ]));
            if !self.current().shared.is_empty() {
                entries.extend(options(&[(
                    "unmount",
                    "Remove a shared mailbox from the folder pane",
                )]));
            }
        }
        if self.section == "Mail"
            && !ui.get_combined_inbox()
            && !self.selected_id.is_empty()
            && self.selected["remote"].is_string()
        {
            entries.insert(
                0,
                ("message".into(), tr("Microsoft message options").into()),
            );
        }
        self.draft_base = json!({"account":self.current().id,"messageId":self.selected_id});
        self.resource_page(
            ui,
            "choose",
            FORM,
            vec![choose_mapped("Action", &entries)],
            "Continue",
        );
    }

    /// Waits for Microsoft to name the message that Outlook is to open.
    pub(super) fn recall_page(&mut self, ui: &Desktop) {
        self.draft_base = json!({"account":self.current().id});
        self.resource_page(ui, "recalling", "Recall message", vec![], "");
        ui.set_form_message(tr("Asking Microsoft for this message…").into());
    }

    pub(super) fn submit_exchange(&mut self, ui: &Desktop) -> Result<Option<Value>> {
        if self.current().provider != "outlook" || self.draft_base["account"] != self.current().id {
            return Err(tr("Select a Microsoft resource.").into());
        }
        let choice = self.form_value(usize::from(self.draft_base["page"] == "read"));
        let owner = val(&self.draft_base, "/owner");
        let selected = val(&self.draft_base, "/messageId");
        let page = val(&self.draft_base, "/page");
        let invalid = tr("Select a Microsoft resource.");
        let mut request = Value::Null;
        match page.as_str() {
            "choose" => match choice.as_str() {
                "consent" => self.resource_page(
                    ui,
                    "consent",
                    "Enable Microsoft permissions",
                    vec![choose_mapped("Permission", &options(CONSENT))],
                    "Continue",
                ),
                "publish" | "policy" => {
                    let email = graph::quote(&self.current().email);
                    let domain = if self.microsoft_work() {
                        "outlook.office.com"
                    } else {
                        "outlook.live.com"
                    };
                    let link = if choice == "publish" {
                        format!(
                            "https://{domain}/calendar/options/calendar/sharedCalendars?login_hint={email}"
                        )
                    } else {
                        format!("https://{domain}/mail/{email}/inbox")
                    };
                    open_outlook(&link)?;
                    self.close_form(ui);
                    ui.set_status(
                        tr("Complete the change in Outlook with the selected account.").into(),
                    );
                }
                "calendar" | "mailbox" | "send" | "mount" => {
                    self.draft_base["operation"] = json!(choice);
                    let mut fields = vec![field("Mailbox address", String::new())];
                    if choice == "mount" {
                        fields.push(field("Name", String::new()));
                    }
                    self.resource_page(ui, "owner", "Delegated access", fields, "Continue");
                }
                "unmount" => {
                    let mailboxes: Vec<_> = self
                        .current()
                        .shared
                        .iter()
                        .map(|m| {
                            (
                                m.id.clone(),
                                format!(
                                    "{} · {}",
                                    safe_identity(&m.title()),
                                    safe_address(&m.address)
                                ),
                            )
                        })
                        .collect();
                    self.resource_page(
                        ui,
                        "unmount",
                        "Remove a shared mailbox from the folder pane",
                        vec![choose_mapped("Mailbox", &mailboxes)],
                        "Remove",
                    );
                    ui.set_form_message(
                        tr("Its mail is removed from this computer. Nothing changes on the server.").into(),
                    );
                }
                "groups" | "calendars" => request = json!({"action":choice}),
                "message" if !selected.is_empty() && selected == self.selected_id => {
                    request = json!({"action":"message","id":selected})
                }
                _ => return Err(invalid.into()),
            },
            "consent" => {
                let a = self.current();
                if !self.microsoft_work() || !CONSENT.iter().any(|(k, _)| *k == choice) {
                    return Err(invalid.into());
                }
                return Ok(Some(
                    json!({"op":"account","body":{"provider":"outlook","loginHint":a.email,
                    "expectedHomeId":a.home_id,"expectedAccount":a.id,"exchangeConsent":choice}}),
                ));
            }
            "owner" => {
                let mailbox = delivery::single(&choice).ok_or(tr("Enter one email address."))?;
                if self.is_own_account_address(&self.current().id, &mailbox)
                    || mailbox.eq_ignore_ascii_case(&self.current().email)
                {
                    return Err(tr("Enter a different shared mailbox address.").into());
                }
                self.draft_base["owner"] = json!(mailbox);
                if self.draft_base["operation"] == "send" {
                    let shared = self
                        .current()
                        .shared
                        .iter()
                        .find(|m| m.address.eq_ignore_ascii_case(&mailbox));
                    let sender = shared.map_or_else(
                        || crate::compose_pane::delegated::from_address(&mailbox),
                        crate::compose_pane::delegated::from_mailbox,
                    );
                    self.close_form(ui);
                    return self.open_compose_action(
                        "Compose",
                        String::new(),
                        json!({"delegatedSender":sender}),
                        ui,
                    );
                } else {
                    request = json!({"action":self.draft_base["operation"],"owner":mailbox});
                    if self.draft_base["operation"] == "mount" {
                        request["name"] = json!(self.form_value(1));
                    }
                }
            }
            "unmount" if self.current().shared.iter().any(|m| m.id == choice) => {
                request = json!({"action":"unmount","mailbox":choice})
            }
            "share" => {
                request = json!({"action":"share","calendar":choice,"recipient":self.form_value(1),"role":self.form_value(2)})
            }
            "calendar" if self.draft_base["edit"] == true => {
                self.editing.clear();
                let fields = self.event_fields(&Value::Null)?;
                self.draft_base["account"] = json!(self.current().id);
                self.draft_base["sharedOwner"] = json!(owner);
                self.draft_base["transactionId"] = json!(uuid::Uuid::new_v4().to_string());
                self.dialog(ui, "Event", fields, None, &["Cancel", "Save"]);
                ui.set_form_message(
                    tr1(
                        "Create an event on the shared calendar of {}",
                        &safe_address(&owner),
                    )
                    .into(),
                );
            }
            "mailbox" if choice == "policy" => {
                open_outlook(&format!(
                    "https://outlook.office.com/mail/{}/inbox",
                    graph::quote(&owner)
                ))?;
                self.close_form(ui);
            }
            "mailbox" => request = json!({"action":"read","owner":owner,"id":choice}),
            "message" | "read" => {
                if choice.starts_with("vote-")
                    && page == "message"
                    && selected == self.selected_id
                    && !selected.is_empty()
                {
                    let index = choice[5..].parse::<usize>()?;
                    let vote = self.draft_base["choices"]
                        .get(index)
                        .and_then(Value::as_str)
                        .ok_or(invalid)?
                        .to_string();
                    let mut original = self.selected.clone();
                    original["voteResponse"] = json!(vote);
                    self.close_form(ui);
                    return self.open_compose_action("Vote", selected, original, ui);
                }
                let link = val(&self.draft_base, "/link");
                if !graph::exchange::outlook_link(&link)
                    || !matches!(choice.as_str(), "outlook" | "react" | "remove" | "policy")
                {
                    return Err(invalid.into());
                }
                open_outlook(&link)?;
                self.close_form(ui);
                ui.set_status(match choice.as_str() {
                    "react" => tr("In Outlook, choose Reactions on this message and select a reaction."),
                    "remove" => tr("In Outlook, select your current reaction again to remove it."),
                    "policy" => tr("In Outlook, choose Assign policy and select an available retention policy."),
                    _ => tr("Opened in Outlook."),
                }.into());
            }
            _ => return Err(invalid.into()),
        }
        Ok(request.is_object().then(|| self.exchange_job(request)))
    }

    pub fn finish_exchange(&mut self, result: std::result::Result<Value, String>, ui: &Desktop) {
        let Ok(reply) = result else {
            // Never display raw Graph errors (which may echo addresses or IDs).
            let text =
                tr("Microsoft could not complete this request. Check permissions, then try again.");
            tracing::warn!("Microsoft resource request declined or unavailable");
            ui.set_form_message(text.into());
            ui.set_status(text.into());
            return;
        };
        ui.set_status("".into());
        let action = val(&reply, "/action");
        if action == "schedule" {
            self.show_availability(&reply, ui);
            return;
        }
        let shared_event = action == "addEvent"
            && ui.get_form() == "Event"
            && self.draft_base["sharedOwner"].is_string();
        if (!shared_event && ui.get_form() != FORM)
            || self.draft_base["account"] != self.current().id
        {
            return;
        }
        let items = reply["items"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if let Some(owner) = reply["owner"].as_str() {
            self.draft_base["owner"] = json!(owner)
        }
        match action.as_str() {
            "calendars" if !items.is_empty() => {
                let calendars: Vec<_> = items
                    .iter()
                    .map(|c| (val(c, "/id"), safe_identity(&val(c, "/name"))))
                    .collect();
                self.resource_page(
                    ui,
                    "share",
                    "Share my calendar",
                    vec![
                        choose_mapped("Calendar", &calendars),
                        field("Email address", String::new()),
                        choose_mapped(
                            "Permission",
                            &options(&[("read", "Can view"), ("write", "Can edit")]),
                        ),
                    ],
                    "Share",
                );
            }
            "calendar" => {
                self.draft_base["edit"] = reply["edit"].clone();
                let events: Vec<_> = items
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        (
                            i.to_string(),
                            format!(
                                "{} UTC · {}",
                                safe_identity(&val(e, "/start/dateTime").replace('T', " ")),
                                safe_identity(&val(e, "/subject"))
                            ),
                        )
                    })
                    .collect();
                let fields = if events.is_empty() {
                    vec![]
                } else {
                    vec![choose_mapped("Next 30 days", &events)]
                };
                let edit = reply["edit"] == true;
                self.resource_page(
                    ui,
                    "calendar",
                    if edit {
                        "Shared calendar · Can edit"
                    } else {
                        "Shared calendar · Read only"
                    },
                    fields,
                    if edit { "New event" } else { "" },
                );
                if events.is_empty() {
                    ui.set_form_message(
                        tr1(
                            "No events in the next 30 days for {}",
                            &safe_address(&val(&reply, "/owner")),
                        )
                        .into(),
                    )
                }
            }
            "mailbox" => {
                let mut list: Vec<_> = items
                    .iter()
                    .map(|m| {
                        (
                            val(m, "/id"),
                            format!(
                                "{} · {}",
                                safe_identity(&val(m, "/subject")),
                                safe_address(&val(m, "/from/emailAddress/address"))
                            ),
                        )
                    })
                    .collect();
                list.extend(options(&[("policy", "Assign a folder policy in Outlook")]));
                self.resource_page(
                    ui,
                    "mailbox",
                    "Shared inbox",
                    vec![choose_mapped("Recent messages", &list)],
                    "Continue",
                );
            }
            "read" => {
                let m = &reply["item"];
                self.draft_base["link"] = m["webLink"].clone();
                self.resource_page(
                    ui,
                    "read",
                    "Shared message",
                    vec![
                        multiline_field(
                            "Shared message",
                            format!(
                                "{}\n{}\n\n{}",
                                safe_address(&val(m, "/from/emailAddress/address")),
                                safe_identity(&val(m, "/subject")),
                                strip_bidi_controls(&val(m, "/body/content"))
                            ),
                        ),
                        choose_mapped(
                            "Action",
                            &options(&[("policy", "Assign a message policy in Outlook")]),
                        ),
                    ],
                    "Continue",
                );
            }
            "groups" if !items.is_empty() => {
                let groups: Vec<_> = items
                    .iter()
                    .map(|g| {
                        (
                            val(g, "/address"),
                            format!(
                                "{} · {}",
                                safe_identity(&val(g, "/name")),
                                safe_address(&val(g, "/address"))
                            ),
                        )
                    })
                    .collect();
                self.resource_page(
                    ui,
                    "groups",
                    "My Microsoft 365 groups",
                    vec![choose_mapped("Group", &groups)],
                    "",
                );
            }
            "message" => {
                self.draft_base["link"] = reply["link"].clone();
                self.draft_base["choices"] = reply["choices"].clone();
                let mut actions = Vec::new();
                for (i, choice) in reply["choices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .enumerate()
                {
                    actions.push((
                        format!("vote-{i}"),
                        tr1("Reply with vote {}", &safe_identity(choice)),
                    ));
                }
                if self.microsoft_work() && reply["reactions"] == true {
                    actions.extend(options(&[
                        ("react", "Add a reaction in Outlook"),
                        ("remove", "Remove a reaction in Outlook"),
                    ]));
                }
                if self.microsoft_work() {
                    actions.extend(options(&[("policy", "Assign a message policy in Outlook")]))
                }
                actions.extend(options(&[("outlook", "Open in Outlook")]));
                self.resource_page(
                    ui,
                    "message",
                    "Microsoft message options",
                    vec![choose_mapped("Action", &actions)],
                    "Continue",
                );
                if !val(&reply, "/response").is_empty() {
                    ui.set_form_message(
                        tr1(
                            "Vote received: {}",
                            &safe_identity(&val(&reply, "/response")),
                        )
                        .into(),
                    )
                }
            }
            "recall" => {
                self.close_form(ui);
                let link = val(&reply, "/link");
                let opened = graph::exchange::outlook_link(&link) && open_outlook(&link).is_ok();
                tracing::info!(
                    event = "recall.opened",
                    opened,
                    "Handed a recall over to Outlook"
                );
                ui.set_status(
                    if opened {
                        tr("In Outlook, choose Recall Message. Outlook sends you a report about each recipient.")
                    } else {
                        tr("Could not open Outlook in your browser.")
                    }
                    .into(),
                );
            }
            "share" | "addEvent" | "mount" | "unmount" => {
                self.close_form(ui);
                ui.set_status(
                    match action.as_str() {
                        "share" => tr("Calendar shared."),
                        "mount" => {
                            tr("Shared mailbox added. Its mail appears after the next sync.")
                        }
                        "unmount" => tr("Shared mailbox removed."),
                        _ => tr("Shared calendar event created."),
                    }
                    .into(),
                );
            }
            _ => ui.set_form_message(tr("No available Microsoft resources were found.").into()),
        }
    }
}
