use crate::{
    store::{val, Account, Entry, PAGE},
    Desktop, Field, Nav, Result, Row,
};
use serde_json::{json, Value};
use slint::{ModelRc, SharedString, VecModel};
use std::rc::Rc;

pub fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(items)).into()
}
pub fn strings(items: &[&str]) -> ModelRc<SharedString> {
    model(items.iter().map(|s| (*s).into()).collect())
}
fn field(label: &str, value: String) -> Field {
    Field {
        label: label.into(),
        value: value.into(),
        ..Default::default()
    }
}
fn choose(label: &str, options: &[&str]) -> Field {
    Field {
        choices: strings(options),
        ..field(label, options[0].into())
    }
}
pub struct Workspace {
    pub reader: crate::reader::Reader,
    pub view_version: u64,
    pub form_version: u64,
    pub accounts: Vec<Account>,
    pub account: usize,
    pub section: String,
    folder: String,
    page: usize,
    entries: Vec<Entry>,
    pub selected: Value,
    selected_id: String,
    text_part: usize,
    pub fields: Vec<Field>,
    editing: String,
    draft_base: Value,
}
impl Workspace {
    pub fn new(reader: crate::reader::Reader, accounts: Vec<Account>) -> Result<Self> {
        let mut s = Self {
            reader,
            view_version: 0,
            form_version: 0,
            accounts,
            account: 0,
            section: "Mail".into(),
            folder: String::new(),
            page: 0,
            entries: vec![],
            selected: Value::Null,
            selected_id: String::new(),
            text_part: 0,
            fields: vec![],
            editing: String::new(),
            draft_base: Value::Null,
        };
        s.folder = s.role("inbox").unwrap_or_default();
        Ok(s)
    }
    pub fn current(&self) -> &Account {
        &self.accounts[self.account]
    }
    fn role(&self, role: &str) -> Option<String> {
        self.current()
            .folders
            .iter()
            .find(|f| f.2 == role)
            .map(|f| f.0.clone())
    }
    fn kind(&self) -> &str {
        match self.section.as_str() {
            "Drafts" => "drafts",
            "Tasks" => "tasks",
            "Calendar" => "calendar",
            "People" => "people",
            s => s,
        }
    }
    pub fn switch_account(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        if i >= self.accounts.len() {
            return Ok(());
        }
        self.account = i;
        self.folder = self.role("inbox").unwrap_or_default();
        self.navigate("Mail", ui)
    }
    pub fn navigate(&mut self, section: &str, ui: &Desktop) -> Result<()> {
        self.view_version += 1;
        self.section = section.into();
        self.page = 0;
        self.entries.clear();
        self.selected = Value::Null;
        self.selected_id.clear();
        ui.set_rows(model(vec![]));
        ui.set_body("".into());
        ui.set_subject("".into());
        ui.set_sender("".into());
        ui.set_info("".into());
        ui.set_tools(strings(&[]));
        ui.set_search("".into());
        ui.set_status("".into());
        self.refresh(ui)
    }
    fn sidebar(&self) -> Vec<(String, String, String)> {
        let mut folders = self.current().folders.clone();
        if !folders.iter().any(|f| f.2 == "starred") {
            folders.insert(
                1.min(folders.len()),
                ("@star".into(), "Starred".into(), "starred".into()),
            );
        }
        // Local compose drafts are distinct from a provider's mail folder of the same name.
        for f in &mut folders {
            if f.2 == "drafts" {
                f.1 = "Server drafts".into();
            }
        }
        folders.insert(
            2.min(folders.len()),
            ("@draft".into(), "Drafts".into(), "draft".into()),
        );
        folders
    }
    pub fn pick_folder(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        if let Some(f) = self.sidebar().get(i) {
            self.folder = f.0.clone();
            self.navigate(
                if self.folder == "@draft" {
                    "Drafts"
                } else {
                    "Mail"
                },
                ui,
            )?;
        }
        Ok(())
    }
    pub fn search(&mut self, ui: &Desktop) -> Result<()> {
        self.page = 0;
        self.refresh(ui)
    }
    pub fn refresh(&mut self, ui: &Desktop) -> Result<()> {
        let acc = self.current();
        ui.set_account_name(acc.email.clone().into());
        ui.set_account_provider(
            match acc.provider.as_str() {
                "proton" => "Proton Mail Bridge",
                "outlook" => "Outlook.com",
                "sample" => "Local mailbox",
                _ => "IMAP / SMTP",
            }
            .into(),
        );
        ui.set_account_names(model(
            self.accounts
                .iter()
                .map(|a| a.email.clone().into())
                .collect(),
        ));
        let folders = self.sidebar();
        ui.set_folders(model(
            folders
                .iter()
                .map(|f| Nav {
                    name: f.1.clone().into(),
                    icon_index: match f.2.as_str() {
                        "inbox" => 0,
                        "starred" => 1,
                        "sent" => 2,
                        "draft" | "drafts" => 3,
                        "trash" => 5,
                        _ => 4,
                    },
                })
                .collect(),
        ));
        ui.set_mode(self.section.clone().into());
        let mail = self.section == "Mail";
        let folder = folders.iter().find(|f| f.0 == self.folder);
        ui.set_heading(
            if mail {
                folder.map(|f| f.1.as_str()).unwrap_or("Inbox")
            } else {
                &self.section
            }
            .into(),
        );
        let query = ui.get_search();
        let job = crate::reader::Query::List {
            account: acc.id.clone(),
            kind: self.kind().to_owned(),
            folder: self.folder.clone(),
            query: query.to_string(),
            page: self.page,
            label: folder.is_some_and(|f| f.2 == "label"),
        };
        self.reader.request(job);
        Ok(())
    }
    pub fn present(
        &mut self,
        mut entries: Vec<Entry>,
        accounts: Vec<Account>,
        ui: &Desktop,
    ) -> Result<()> {
        let aid = self.current().id.clone();
        self.accounts = accounts;
        self.account = self.accounts.iter().position(|a| a.id == aid).unwrap_or(0);
        ui.set_account_names(model(
            self.accounts
                .iter()
                .map(|a| a.email.clone().into())
                .collect(),
        ));
        ui.set_has_next(entries.len() > PAGE);
        ui.set_has_prev(self.page > 0);
        entries.truncate(PAGE);
        ui.set_rows(model(
            entries
                .iter()
                .map(|e| Row {
                    title: e.title.clone().into(),
                    subtitle: e.subtitle.clone().into(),
                    meta: e.meta.clone().into(),
                    unread: e.unread,
                    preview: e.preview.clone().into(),
                })
                .collect(),
        ));
        self.entries = entries;
        let idx = self
            .entries
            .iter()
            .position(|e| e.id == self.selected_id)
            .unwrap_or(0);
        self.pick(idx, ui)
    }
    pub fn pick(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        if let Some(row) = self.entries.get(i) {
            if self.section != "Accounts" {
                if row.id != self.selected_id {
                    self.text_part = 0;
                }
                self.reader.request(crate::reader::Query::Detail {
                    account: self.current().id.clone(),
                    kind: self.kind().into(),
                    id: row.id.clone(),
                    index: i,
                    part: self.text_part,
                });
                ui.set_picked(i as i32);
                ui.set_tools(strings(&[]));
                return Ok(());
            }
        }
        self.show_detail(i, Value::Null, ui)
    }
    pub fn show_detail(&mut self, i: usize, v: Value, ui: &Desktop) -> Result<()> {
        self.selected = Value::Null;
        self.selected_id.clear();
        ui.set_text_previous(false);
        ui.set_text_next(false);
        ui.set_picked(-1);
        let mut title = String::new();
        let mut sender = String::new();
        let mut info = String::new();
        let mut body = String::new();
        if let Some(row) = self.entries.get(i) {
            self.selected_id = row.id.clone();
            ui.set_picked(i as i32);
            title = row.title.clone();
            sender = row.subtitle.clone();
            if self.section == "Accounts" {
                body = if sender == "sample" {
                    "Local sample mailbox".into()
                } else {
                    "Connected mailbox".into()
                };
            } else {
                match self.kind() {
                    "Mail" => {
                        info = format!(
                            "{}   ·   {}",
                            val(&v, "/from/emailAddress/address"),
                            chrono::DateTime::parse_from_rfc3339(&val(&v, "/receivedDateTime"))
                                .map(|d| d
                                    .with_timezone(&chrono::Local)
                                    .format("%b %d, %Y · %H:%M")
                                    .to_string())
                                .unwrap_or_default()
                        );
                        body = val(&v, "/body/content");
                    }
                    "drafts" => {
                        info = format!("To {}", val(&v, "/to"));
                        body = val(&v, "/body");
                        if v["delivery"].is_string() {
                            info.push_str(" · Check Sent before resending");
                        }
                    }
                    "calendar" => {
                        info = format!(
                            "{} – {}",
                            val(&v, "/start/dateTime"),
                            val(&v, "/end/dateTime")
                        );
                        body = val(&v, "/location/displayName");
                    }
                    "people" => {
                        body = val(&v, "/companyName");
                    }
                    "tasks" => {
                        body = val(&v, "/dueDateTime/dateTime");
                    }
                    "Rules" => {
                        body = format_rule(&v);
                        info = if v["enabled"] == true {
                            "Enabled"
                        } else {
                            "Disabled"
                        }
                        .into();
                    }
                    _ => {}
                }
                ui.set_text_previous(v["textPart"].as_u64().unwrap_or(0) > 0);
                ui.set_text_next(v["moreText"] == true);
                self.selected = v;
            }
        } else if self.section != "Appearance" {
            title = if ui.get_search().is_empty() {
                format!("No items in {}", ui.get_heading())
            } else {
                "No matching items".into()
            };
        }
        ui.set_subject(title.into());
        ui.set_sender(sender.into());
        ui.set_info(info.into());
        ui.set_body(body.into());
        let has = !self.selected_id.is_empty();
        ui.set_tools(strings(match (self.section.as_str(), has) {
            ("Mail", true) => &["Reply", "Forward", "Archive", "Trash", "More"],
            ("Mail", false) => &["Compose", "New folder"],
            ("Accounts", _) => &["Add account", "Refresh"],
            ("Rules", true) => &["New", "Edit", "Toggle", "Run on folder", "Delete"],
            ("Rules", false) => &["New"],
            ("Drafts", true) => &["Compose", "Edit", "Delete"],
            ("Drafts", false) => &["Compose"],
            ("Appearance", _) => &[],
            ("Tasks", true) => &["New", "Edit", "Complete", "Delete"],
            (_, true) => &["New", "Edit", "Delete"],
            (_, false) => &["New"],
        }));
        Ok(())
    }
    fn dialog(
        &mut self,
        ui: &Desktop,
        name: &str,
        fields: Vec<Field>,
        body: Option<String>,
        actions: &[&str],
    ) {
        self.form_version += 1;
        self.fields = fields;
        ui.set_fields(model(self.fields.clone()));
        ui.set_form(name.into());
        ui.set_has_body(body.is_some());
        ui.set_editor_body(body.unwrap_or_default().into());
        ui.set_form_actions(strings(actions));
        ui.set_status("".into());
    }
    pub fn close_form(&mut self, ui: &Desktop) {
        self.form_version += 1;
        ui.set_busy(false);
        self.fields.clear();
        self.editing.clear();
        self.draft_base = Value::Null;
        ui.set_fields(model(vec![]));
        ui.set_form("".into());
        ui.set_editor_body("".into());
    }
    fn form_value(&self, i: usize) -> String {
        self.fields
            .get(i)
            .map(|f| f.value.trim().to_owned())
            .unwrap_or_default()
    }
    pub fn command(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let v = self.selected.clone();
        let id = self.selected_id.clone();
        match action {
            "Mail" | "Rules" | "Tasks" | "People" | "Calendar" | "Accounts" | "Appearance" => {
                if action == "Mail" {
                    self.folder = self.role("inbox").unwrap_or_default();
                }
                self.navigate(action, ui)?;
                if self.current().provider == "outlook"
                    && matches!(action, "Calendar" | "People" | "Tasks")
                {
                    return Ok(Some(json!({"op":"refresh-organizer","kind":self.kind()})));
                }
            }
            "Next text" | "Previous text" => {
                self.text_part = if action == "Next text" {
                    self.text_part + 1
                } else {
                    self.text_part.saturating_sub(1)
                };
                if let Some(i) = self.entries.iter().position(|e| e.id == id) {
                    self.pick(i, ui)?;
                }
            }
            "Refresh" => {
                self.refresh(ui)?;
                if self.current().provider != "sample" {
                    return Ok(Some(json!({"op":"sync"})));
                }
            }
            "Next page" | "Previous page" => {
                self.page = if action == "Next page" {
                    self.page + 1
                } else {
                    self.page.saturating_sub(1)
                };
                self.refresh(ui)?;
            }
            "Archive" | "Trash" | "Toggle read" | "Toggle star" => {
                let change = match action {
                    "Toggle read" => {
                        json!({"type":if v["isRead"]==true{"mark unread"}else{"mark read"}})
                    }
                    "Toggle star" => json!({"type":if v["flagged"]==true{"unflag"}else{"flag"}}),
                    _ => {
                        json!({"type":"move","value":self.role(if action=="Trash"{"trash"}else{"archive"}).ok_or("This mailbox has no matching destination folder")?})
                    }
                };
                return Ok(Some(json!({"op":"mail","id":id,"body":change})));
            }
            "More" => self.dialog(
                ui,
                "Message actions",
                vec![choose(
                    "Action",
                    &[
                        "Toggle read",
                        "Toggle star",
                        "Move",
                        "New folder",
                        "Run on folder",
                    ],
                )],
                None,
                &["Cancel", "Continue"],
            ),
            "Move" | "Run on folder" => {
                let fs: Vec<_> = self
                    .current()
                    .folders
                    .iter()
                    .filter(|f| f.2 != "label")
                    .map(|f| f.1.as_str())
                    .collect();
                if fs.is_empty() {
                    return Err("No folders available".into());
                }
                self.dialog(
                    ui,
                    action,
                    vec![choose("Folder", &fs)],
                    None,
                    &["Cancel", "Apply"],
                );
            }
            "New folder" => self.dialog(
                ui,
                action,
                vec![field("Name", String::new())],
                None,
                &["Cancel", "Create"],
            ),
            "Compose" | "Reply" | "Forward" | "Edit"
                if action != "Edit" || self.section == "Drafts" =>
            {
                if action == "Edit" && (v["delivery"].is_string() || v["scheduledAt"].is_string()) {
                    return Err("This draft is locked by its delivery status.".into());
                }
                let long = v["moreText"] == true || v["textPart"].as_u64().unwrap_or(0) > 0;
                if action == "Edit" && long {
                    return Err("This draft exceeds the native editor's current size limit.".into());
                }
                self.editing = if action == "Edit" {
                    id.clone()
                } else {
                    String::new()
                };
                self.draft_base = match action {
                    "Reply" => json!({"replySource":id,"replyMethod":"reply"}),
                    "Edit" => v.clone(),
                    "Forward" => {
                        if v["hasAttachments"] == true && v["attachmentsCached"] != true {
                            return Err(
                                "Download the message attachments before forwarding.".into()
                            );
                        }
                        json!({"forwardSource":id,"includeOriginal":long})
                    }
                    _ => json!({}),
                };
                let (to, subject, body) = match action {
                    "Edit" => (val(&v, "/to"), val(&v, "/subject"), val(&v, "/body")),
                    "Reply" => (
                        v.pointer("/replyTo/0/emailAddress/address")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| val(&v, "/from/emailAddress/address")),
                        format!("Re: {}", val(&v, "/subject")),
                        String::new(),
                    ),
                    "Forward" => (
                        String::new(),
                        format!("Fwd: {}", val(&v, "/subject")),
                        if long {
                            String::new()
                        } else {
                            val(&v, "/body/content")
                        },
                    ),
                    _ => Default::default(),
                };
                self.dialog(
                    ui,
                    "New message",
                    vec![
                        field("To", to),
                        field("Cc", val(&self.draft_base, "/cc")),
                        field("Bcc", val(&self.draft_base, "/bcc")),
                        field("Subject", subject),
                    ],
                    Some(body),
                    &["Cancel", "Save draft", "Send"],
                );
            }
            "Delete" => self.dialog(
                ui,
                "Delete selected item?",
                vec![],
                None,
                &["Cancel", "Delete"],
            ),
            "Complete" => {
                return Ok(Some(
                    json!({"op":"item","kind":"tasks","body":{"id":id,"title":v["title"],"done":v["status"]!="completed"}}),
                ));
            }
            "Toggle" => {
                let mut rule = v;
                rule["enabled"] = json!(rule["enabled"] != true);
                rule["id"] = json!(id);
                return Ok(Some(json!({"op":"rule","body":rule})));
            }
            "Add account" => self.dialog(
                ui,
                "Add account",
                vec![choose(
                    "Provider",
                    &["Outlook.com", "Proton Mail Bridge", "IMAP / SMTP"],
                )],
                None,
                &["Cancel", "Continue"],
            ),
            "New" | "Edit" => {
                self.editing = if action == "Edit" { id } else { String::new() };
                let v = if action == "Edit" { v } else { Value::Null };
                if action == "Edit"
                    && self.kind() == "calendar"
                    && (v["recurrence"].is_object() || v["seriesMasterId"].is_string())
                {
                    return Err("Recurring series need the existing calendar editor.".into());
                }
                let (name, mut fields) = match self.kind() {
                    "calendar" => (
                        "Event",
                        vec![
                            field("Subject", val(&v, "/subject")),
                            field(
                                "Start (ISO date and time, with offset)",
                                utc_time(&v, "/start"),
                            ),
                            field("End (ISO date and time, with offset)", utc_time(&v, "/end")),
                            field("Location", val(&v, "/location/displayName")),
                        ],
                    ),
                    "people" => (
                        "Contact",
                        vec![
                            field("Name", val(&v, "/displayName")),
                            field("Email", val(&v, "/emailAddresses/0/address")),
                            field("Company", val(&v, "/companyName")),
                        ],
                    ),
                    "tasks" => (
                        "Task",
                        vec![
                            field("Title", val(&v, "/title")),
                            field(
                                "Due date (YYYY-MM-DD)",
                                val(&v, "/dueDateTime/dateTime").chars().take(10).collect(),
                            ),
                        ],
                    ),
                    "Rules" => (
                        if action == "Edit" {
                            "Edit rule"
                        } else {
                            "New rule"
                        },
                        vec![
                            field("Rule name", String::new()),
                            choose(
                                "Match field",
                                &[
                                    "subject",
                                    "sender",
                                    "to",
                                    "cc",
                                    "body",
                                    "category",
                                    "importance",
                                    "attachments",
                                ],
                            ),
                            choose(
                                "Match type",
                                &["wildcard", "contains", "equals", "starts with", "ends with"],
                            ),
                            field("Pattern", String::new()),
                            choose(
                                "Action",
                                &[
                                    "mark read",
                                    "flag",
                                    "unflag",
                                    "mark unread",
                                    "move",
                                    "categorize",
                                ],
                            ),
                            field("Destination folder or category", String::new()),
                        ],
                    ),
                    _ => return Ok(None),
                };
                if name == "Edit rule" {
                    let target = val(&v, "/actions/0/value");
                    let destination = if v["actions"][0]["type"] == "move" {
                        self.current()
                            .folders
                            .iter()
                            .find(|f| f.0 == target)
                            .map(|f| f.1.clone())
                            .unwrap_or(target)
                    } else {
                        target
                    };
                    let current = [
                        val(&v, "/name"),
                        val(&v, "/conditions/0/field"),
                        val(&v, "/conditions/0/op"),
                        val(&v, "/conditions/0/value"),
                        val(&v, "/actions/0/type"),
                        destination,
                    ];
                    for (field, value) in fields.iter_mut().zip(current) {
                        field.value = value.into();
                    }
                }
                self.dialog(ui, name, fields, None, &["Cancel", "Save"]);
            }
            _ => {}
        }
        Ok(None)
    }
    pub fn submit(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        if action == "Cancel" {
            self.close_form(ui);
            ui.set_status("".into());
            self.refresh(ui)?;
            return Ok(None);
        }
        let form = ui.get_form().to_string();
        let f = |i| self.form_value(i);
        let id = self.selected_id.clone();
        let mut body = match form.as_str() {
            "Message actions" => {
                let action = f(0);
                self.close_form(ui);
                return self.command(&action, ui);
            }
            "Move" | "Run on folder" => {
                let target = self
                    .current()
                    .folders
                    .iter()
                    .find(|v| v.1 == f(0))
                    .ok_or("Folder is no longer available")?
                    .0
                    .clone();
                if form == "Move" {
                    return Ok(Some(
                        json!({"op":"mail","id":id,"body":{"type":"move","value":target}}),
                    ));
                }
                return Ok(Some(
                    json!({"op":"run","body":{"folder":target,"apply":true}}),
                ));
            }
            "New folder" => return Ok(Some(json!({"op":"folder","body":{"name":f(0)}}))),
            "Delete selected item?" => {
                return Ok(Some(
                    json!({"op":if self.section=="Rules"{"remove-rule"}else{"remove-item"},"kind":self.kind(),"id":id}),
                ))
            }
            "New message" => {
                let mut d = self.draft_base.clone();
                d["to"] = json!(f(0));
                d["cc"] = json!(f(1));
                d["bcc"] = json!(f(2));
                d["subject"] = json!(f(3));
                d["body"] = json!(ui.get_editor_body().as_str());
                if val(&self.draft_base, "/body") != val(&d, "/body") {
                    d["html"] = json!("");
                }
                if !self.editing.is_empty() {
                    d["id"] = json!(self.editing);
                }
                return Ok(Some(
                    json!({"op":if action=="Send"{"send"}else{"draft"},"body":d}),
                ));
            }
            "Add account" => {
                let provider = f(0);
                let fields = if provider == "Outlook.com" {
                    vec![field("Microsoft application client ID", String::new())]
                } else {
                    let proton = provider == "Proton Mail Bridge";
                    let host = if proton { "127.0.0.1" } else { "" };
                    let mut fields = vec![
                        field("Email", String::new()),
                        field("Username", String::new()),
                        Field {
                            secret: true,
                            ..field(
                                if proton {
                                    "Bridge password"
                                } else {
                                    "App password"
                                },
                                String::new(),
                            )
                        },
                        field("IMAP host", host.into()),
                        field("IMAP port", if proton { "1143" } else { "993" }.into()),
                        choose(
                            "IMAP security",
                            if proton {
                                &["STARTTLS", "TLS"]
                            } else {
                                &["TLS", "STARTTLS"]
                            },
                        ),
                        field("SMTP host", host.into()),
                        field("SMTP port", if proton { "1025" } else { "465" }.into()),
                        choose(
                            "SMTP security",
                            if proton {
                                &["STARTTLS", "TLS"]
                            } else {
                                &["TLS", "STARTTLS"]
                            },
                        ),
                    ];
                    if proton {
                        fields.push(field(
                            "Exported public Bridge certificate (.pem path)",
                            String::new(),
                        ));
                    }
                    fields
                };
                self.dialog(ui, &provider, fields, None, &["Cancel", "Connect"]);
                return Ok(None);
            }
            "Outlook.com" => {
                return Ok(Some(
                    json!({"op":"account","body":{"provider":"outlook","clientId":f(0)}}),
                ))
            }
            "IMAP / SMTP" | "Proton Mail Bridge" => {
                let proton = form == "Proton Mail Bridge";
                let mut config = json!({"provider":if proton{"proton"}else{"imap"},"email":f(0),"username":f(1),"password":self.fields[2].value.as_str(),"imapHost":f(3),"imapPort":f(4),"imapTls":f(5),"smtpHost":f(6),"smtpPort":f(7),"smtpTls":f(8)});
                if proton {
                    config["certificateFile"] = json!(f(9));
                }
                return Ok(Some(json!({"op":"account","body":config})));
            }
            "New rule" | "Edit rule" => {
                let mut change = json!({"type":f(4)});
                if f(4) == "move" {
                    change["value"] = json!(
                        self.current()
                            .folders
                            .iter()
                            .find(|v| v.1 == f(5))
                            .ok_or("Enter an existing folder name")?
                            .0
                    );
                }
                if f(4) == "categorize" {
                    change["value"] = json!(f(5));
                }
                let mut rule = if form == "Edit rule" {
                    self.selected.clone()
                } else {
                    json!({"mode":"all","enabled":true,"stop":false,"exceptions":[],"actions":[{}],"conditions":[{}]})
                };
                rule["name"] = json!(f(0));
                rule["conditions"][0] = json!({"field":f(1),"op":f(2),"value":f(3)});
                rule["actions"][0] = change;
                return Ok(Some(json!({"op":"rule","body":rule})));
            }
            "Event" => json!({"title":f(0),"start":f(1),"end":f(2),"location":f(3)}),
            "Contact" => json!({"name":f(0),"email":f(1),"company":f(2)}),
            "Task" => {
                json!({"title":f(0),"due":f(1),"done":!self.editing.is_empty()&&self.selected["status"]=="completed"})
            }
            _ => return Ok(None),
        };
        if !self.editing.is_empty() {
            body["id"] = json!(self.editing);
        }
        Ok(Some(json!({"op":"item","kind":self.kind(),"body":body})))
    }
    pub fn failed_draft(&mut self, id: &str) {
        self.editing = id.into();
    }
}
fn utc_time(v: &Value, key: &str) -> String {
    let s = val(v, &format!("{key}/dateTime"));
    if !s.is_empty()
        && val(v, &format!("{key}/timeZone")) == "UTC"
        && !s.ends_with('Z')
        && !s.contains('+')
    {
        format!("{s}Z")
    } else {
        s
    }
}
fn format_rule(v: &Value) -> String {
    let mut lines = vec![];
    for (key, title) in [
        ("conditions", "Conditions"),
        ("exceptions", "Exceptions"),
        ("actions", "Actions"),
    ] {
        if let Some(rows) = v[key].as_array() {
            if rows.is_empty() {
                continue;
            }
            lines.push(title.to_string());
            for row in rows {
                lines.push(
                    ["field", "op", "type", "value"]
                        .iter()
                        .filter_map(|k| row[k].as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
            lines.push(String::new());
        }
    }
    lines.join("\n")
}
