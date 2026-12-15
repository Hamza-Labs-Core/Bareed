use super::*;
use crate::server_rules::*;
use std::collections::{HashMap, VecDeque};
mod editor;
use editor::Editor;
pub(crate) enum LiveCheck {
    Request(Value),
    RetryAfter(std::time::Duration),
    Skip,
}
#[derive(Default)]
pub(super) struct State {
    revision: u64,
    cache: HashMap<String, (std::time::Instant, Value)>,
    live_check_times: VecDeque<std::time::Instant>,
    last_live_checked: Option<String>,
    pending_activate: Option<(String, String)>,
    pub(super) editor: Option<Editor>,
    pub(super) seed: Option<(String, Value)>,
}
fn tr(_ui: &Desktop, key: &str) -> String {
    crate::i18n::tr_str(key)
}
fn gmail(a: &Account) -> bool {
    a.gmail
        || matches!(
            a.email.to_ascii_lowercase().split_once('@'),
            Some((_, "gmail.com" | "googlemail.com"))
        )
}
fn supported(a: &Account) -> bool {
    !gmail(a)
        && matches!(
            a.provider.as_str(),
            "imap" | "proton" | "outlook" | "proton-native"
        )
}
fn label(r: &Value) -> String {
    ["displayName", "Name", "id"]
        .iter()
        .find_map(|k| r[*k].as_str())
        .unwrap_or_default()
        .into()
}
fn enabled(r: &Value) -> bool {
    r["isEnabled"] == true || r["enabled"] == true || r["Status"] == 1
}
fn locked(r: &Value) -> bool {
    r["isReadOnly"] == true || r["hasError"] == true
}
fn job(account: &str, change: Value) -> Value {
    json!({"op":"server-rules","account":account,"change":change})
}
fn header(account: &str) -> String {
    format!("@rules/{account}")
}
fn rid(r: &Value) -> &str {
    r["id"]
        .as_str()
        .or_else(|| r["ID"].as_str())
        .unwrap_or_default()
}
impl Workspace {
    pub(super) fn rules_supported(&self) -> bool {
        supported(self.current())
    }
    pub(super) fn rule_sections(&mut self, rows: &mut Vec<Entry>, ui: &Desktop) {
        self.server.cache.retain(|id, (at, _)| {
            at.elapsed().as_secs() < 300 && self.accounts.iter().any(|a| &a.id == id)
        });
        rows.insert(
            0,
            Entry {
                id: "@rules/".into(),
                title: tr(ui, "Bareed rules"),
                subtitle: tr(ui, "Run in Bareed while it's open, on all accounts."),
                ..Default::default()
            },
        );
        for a in &self.accounts {
            let data = self
                .server
                .cache
                .get(&a.id)
                .map(|(_, v)| v)
                .unwrap_or(&Value::Null);
            let provider = match a.provider.as_str() {
                "outlook" => "Microsoft",
                "proton" | "proton-native" => "Proton",
                _ => a.email.split_once('@').map_or("IMAP", |(_, s)| s),
            };
            let unavailable = !supported(a) || data["unsupported"] == true;
            let single_active = data["capabilities"]["singleActive"] == true;
            let active_name = data["rules"]
                .as_array()
                .and_then(|rs| rs.iter().find(|r| enabled(r)).map(label));
            let note = if gmail(a) {
                tr(ui, "Gmail filters: coming soon")
            } else if unavailable {
                tr(
                    ui,
                    if a.provider == "proton" {
                        "Manage filters in Proton"
                    } else {
                        "Server rules not supported"
                    },
                )
            } else if single_active {
                if let Some(name) = active_name.as_deref() {
                    crate::i18n::tr_fmt(
                        "Active script \"{}\" runs on {}'s servers, even when Bareed is closed. Only one script can be active.",
                        &[
                            &crate::bidi::strip_bidi_controls(name),
                            &crate::bidi::safe_identity(provider),
                        ],
                    )
                } else {
                    crate::i18n::tr_fmt(
                        "No script is active yet. Activate a script to run rules on {}'s servers when Bareed is closed.",
                        &[&crate::bidi::safe_identity(provider)],
                    )
                }
            } else {
                tr(ui, "Run on %1's servers, even when Bareed is closed.")
                    .replace("%1", &crate::bidi::safe_identity(provider))
            };
            rows.push(Entry {
                id: header(&a.id),
                folder: a.id.clone(),
                title: if unavailable {
                    a.email.clone()
                } else {
                    format!(
                        "{} – {}",
                        tr(ui, "Server rules"),
                        crate::bidi::safe_address(&a.email)
                    )
                },
                subtitle: note,
                tab: if unavailable { "unsupported" } else { "header" }.into(),
                ..Default::default()
            });
            for r in data["rules"].as_array().into_iter().flatten() {
                rows.push(Entry {
                    id: format!("{}/{}", header(&a.id), rid(r)),
                    folder: a.id.clone(),
                    title: crate::bidi::strip_bidi_controls(&label(r)),
                    subtitle: tr(
                        ui,
                        if locked(r) {
                            "Edit in Outlook on the web"
                        } else if single_active {
                            if enabled(r) {
                                "Active — runs on server"
                            } else {
                                "Inactive — does not run"
                            }
                        } else if enabled(r) {
                            "Enabled"
                        } else {
                            "Disabled"
                        },
                    ),
                    tab: "rule".into(),
                    ..Default::default()
                })
            }
        }
    }
    fn rule_at(&self, row: &Entry) -> Value {
        self.server
            .cache
            .get(&row.folder)
            .and_then(|(_, v)| v["rules"].as_array())
            .and_then(|rs| {
                rs.iter()
                    .find(|r| row.id == format!("{}/{}", header(&row.folder), rid(r)))
            })
            .cloned()
            .unwrap_or_default()
    }
    pub(super) fn show_rule_section(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        let row = &self.entries[i];
        let r = self.rule_at(row);
        if self.selected_id != row.id || self.selected != r {
            self.clear_detail(ui);
            self.selected_id = self.entries[i].id.clone();
            self.selected = r.clone();
        }
        let row = &self.entries[i];
        ui.set_picked(i as i32);
        ui.set_subject(row.title.as_str().into());
        ui.set_sender(row.subtitle.as_str().into());
        if row.folder.is_empty() {
            sync_tools(ui, &["New"]);
            return Ok(());
        }
        let mut tools = vec![];
        if row.tab != "unsupported" {
            tools.push("Server rules");
            let data = self
                .server
                .cache
                .get(&row.folder)
                .map(|(_, d)| d)
                .unwrap_or(&Value::Null);
            if data["rules"].is_array() {
                tools.push("New")
            }
            if r.is_object() {
                if locked(&r) {
                    ui.set_body(
                        tr(
                            ui,
                            if r["hasError"] == true {
                                "Outlook reported a rule error. Edit in Outlook on the web."
                            } else {
                                "This rule is read-only. Edit in Outlook on the web."
                            },
                        )
                        .into(),
                    );
                } else {
                    tools.extend(["Edit", "Toggle", "Duplicate", "Test rule"]);
                    if data["capabilities"]["reorder"] == true {
                        tools.extend(["Move up", "Move down"])
                    }
                    tools.push("Delete");
                    let account = self
                        .accounts
                        .iter()
                        .find(|a| a.id == row.folder)
                        .ok_or("Account missing")?;
                    ui.set_body(editor::summary(&r, account, ui).into());
                }
            }
        }
        sync_tools(ui, &tools);
        Ok(())
    }
    pub(crate) fn discard_rule_seed(&mut self, account: &str) {
        if self
            .server
            .seed
            .as_ref()
            .is_some_and(|(id, _)| id == account)
        {
            self.server.seed = None
        }
    }
    pub(super) fn rule_from_message(&mut self, ui: &Desktop) -> Result<Option<Value>> {
        if !self.rules_supported() || !self.selected.is_object() {
            return Ok(None);
        }
        let id = self.current().id.clone();
        let seed = prefill(&self.selected);
        let remote = if self.current().provider == "outlook" && seed["headerContains"].is_null() {
            val(&self.selected, "/remote")
        } else {
            String::new()
        };
        self.navigate("Rules", ui)?;
        self.row_id = header(&id);
        self.server.seed = Some((id.clone(), seed));
        Ok(Some(job(
            &id,
            json!({"kind":"list","sourceMessage":remote}),
        )))
    }
    pub(super) fn server_command(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let Some(row) = self.entries.iter().find(|e| e.id == self.row_id).cloned() else {
            return Ok(None);
        };
        if row.folder.is_empty() {
            return Ok(None);
        }
        if row.tab == "unsupported" {
            return Ok(None);
        }
        let account = &row.folder;
        if action == "Server rules" {
            return Ok(Some(job(account, json!({"kind":"list"}))));
        }
        let before = self.rule_at(&row);
        if action == "New"
            || (!locked(&before)
                && before.is_object()
                && matches!(action, "Edit" | "Duplicate" | "Delete"))
        {
            self.edit_server(account, action, before, Value::Null, ui)?;
            return Ok(None);
        }
        if !before.is_object() || locked(&before) {
            return Ok(None);
        }
        let change = match action {
            "Toggle" => {
                let single_active = self
                    .server
                    .cache
                    .get(account)
                    .is_some_and(|(_, d)| d["capabilities"]["singleActive"] == true);
                let turning_on = !enabled(&before);
                if single_active {
                    if !turning_on {
                        self.confirm_server_toggle(account, before, false, None, ui)?;
                        return Ok(None);
                    }
                    let other_active = self
                        .server
                        .cache
                        .get(account)
                        .and_then(|(_, d)| d["rules"].as_array())
                        .and_then(|rs| {
                            rs.iter()
                                .find(|r| enabled(r) && rid(r) != rid(&before))
                                .map(label)
                        });
                    if other_active.is_some() {
                        self.confirm_server_toggle(account, before, true, other_active, ui)?;
                        return Ok(None);
                    }
                    self.server.pending_activate =
                        Some((account.to_owned(), rid(&before).to_owned()));
                    return Ok(Some(job(
                        account,
                        json!({"kind":"toggle","enabled":true,"before":before,"expectedActive":""}),
                    )));
                }
                json!({"kind":"toggle","enabled":turning_on,"before":before})
            }
            "Move up" | "Move down" => {
                return self.move_rule(&row, if action == "Move up" { -1 } else { 1 })
            }
            "Test rule" => {
                return Ok(Some(
                    json!({"op":"rule-preview","account":account,"body":before}),
                ))
            }
            _ => return Ok(None),
        };
        Ok(Some(job(account, change)))
    }
    fn move_rule(&self, row: &Entry, delta: isize) -> Result<Option<Value>> {
        let Some((_, data)) = self.server.cache.get(&row.folder) else {
            return Ok(None);
        };
        if data["capabilities"]["reorder"] != true {
            return Ok(None);
        }
        let r = self.rule_at(row);
        let rs = data["rules"].as_array().ok_or("Missing rules")?;
        let Some(i) = rs
            .iter()
            .position(|x| x == &r)
            .and_then(|i| i.checked_add_signed(delta))
            .filter(|i| *i < rs.len())
        else {
            return Ok(None);
        };
        if locked(&r) || locked(&rs[i]) {
            return Ok(None);
        }
        Ok(Some(job(
            &row.folder,
            json!({"kind":"reorder","before":r,"sequence":i+1}),
        )))
    }
    pub(crate) fn drag_server_rule(&self, i: usize, delta: isize) -> Result<Option<Value>> {
        if self.section != "Rules" || delta == 0 {
            return Ok(None);
        }
        let Some(row) = self.entries.get(i).filter(|e| e.tab == "rule") else {
            return Ok(None);
        };
        self.move_rule(row, delta)
    }
    pub(crate) fn server_result(
        &mut self,
        account: &str,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) {
        let data = match result {
            Err(e) => {
                if self
                    .server
                    .seed
                    .as_ref()
                    .is_some_and(|(id, _)| id == account)
                {
                    self.server.seed = None
                }
                if self
                    .server
                    .pending_activate
                    .as_ref()
                    .is_some_and(|(id, _)| id == account)
                {
                    self.server.pending_activate = None;
                }
                if e == CONSENT && ui.get_form().is_empty() {
                    if let Some(a) = self
                        .accounts
                        .iter()
                        .find(|a| a.id == account && a.provider == "outlook")
                    {
                        self.setup_email = a.email.clone();
                        self.dialog(ui, "Server rules", vec![], None, &["Cancel", "Reconnect"]);
                        ui.set_form_title(
                            format!(
                                "{} \u{2013} {}",
                                tr(ui, "Server rules"),
                                crate::bidi::safe_address(&self.setup_email)
                            )
                            .into(),
                        );
                    }
                }
                if !self.show_rule_line_error(&e, ui) {
                    ui.set_rule_error("".into());
                    ui.set_rule_error_index(-1);
                    ui.set_rule_error_rule_index(-1);
                }
                let (friendly, details) = editor::friendly_server_error(&e, ui);
                ui.set_status(friendly.into());
                ui.set_status_details(details.unwrap_or_default().into());
                ui.set_status_details_open(false);
                return;
            }
            Ok(v) => v,
        };
        ui.set_status_details("".into());
        ui.set_status_details_open(false);
        if let Some(list) = data["preview"].as_array() {
            if !ui.get_form().is_empty() {
                if let Some(rev) = data["revision"].as_u64() {
                    if rev != self.server.revision {
                        return;
                    }
                }
            }
            let items: Vec<slint::SharedString> = list
                .iter()
                .filter_map(Value::as_str)
                .map(|s| crate::bidi::strip_bidi_controls(s).into())
                .collect();
            let total = data["total"].as_u64().unwrap_or(items.len() as u64);
            let needs_body = data["needsBody"].as_u64().unwrap_or(0);
            let server_only = data["serverOnly"].as_u64().unwrap_or(0);
            let matched_str = items.len().to_string();
            let total_str = total.to_string();
            let summary_line = if total == 0 {
                tr(ui, "No recent messages to check")
            } else {
                crate::i18n::tr_fmt("Matched {} of {}", &[&matched_str, &total_str])
            };
            let mut notes = Vec::new();
            if total > 0 {
                notes.push(crate::i18n::tr_fmt(
                    "Checked the {} most recent messages.",
                    &[&total_str],
                ));
            }
            if needs_body > 0 {
                notes.push(format!("{needs_body} {}", tr(ui, "needs message body")));
            }
            if server_only > 0 {
                let s_str = server_only.to_string();
                notes.push(crate::i18n::tr_fmt(
                    "Can't tell here for {} (depends on server-only data).",
                    &[&s_str],
                ));
            }
            let empty_line = if total == 0 {
                tr(ui, "No recent messages in this inbox to check.")
            } else if server_only.saturating_add(needs_body) >= total {
                tr(ui, "Can't tell here for any of the checked messages.")
            } else if server_only.saturating_add(needs_body) > 0 {
                tr(ui, "None of the messages that could be checked here matched.")
            } else {
                tr(ui, "None of the checked recent messages matched.")
            };
            let note_line = notes.join("  \u{b7}  ");
            let header_line = if note_line.is_empty() {
                summary_line.clone()
            } else {
                format!("{summary_line}  \u{b7}  {note_line}")
            };
            if ui.get_form().is_empty() {
                let titles = if items.is_empty() {
                    empty_line
                } else {
                    items
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let full = format!("{header_line}\n{titles}");
                ui.set_status(header_line.into());
                ui.set_body(full.into());
            } else {
                ui.set_rule_preview_summary(summary_line.into());
                ui.set_rule_preview_note(note_line.into());
                ui.set_rule_preview_empty(empty_line.into());
                ui.set_rule_preview_items(model(items));
                ui.set_rule_preview_open(true);
                ui.set_status("".into());
            }
            return;
        }
        if data["checked"] == true {
            ui.set_rule_error("".into());
            ui.set_rule_error_index(-1);
            ui.set_rule_error_rule_index(-1);
            ui.set_status(tr(ui, "Script is valid").into());
            return;
        }
        let pending_act = if self
            .server
            .pending_activate
            .as_ref()
            .is_some_and(|(id, _)| id == account)
        {
            self.server.pending_activate.take().map(|(_, s)| s)
        } else {
            None
        };
        if data["deactivatedButDeleteFailed"] == true {
            let deact_id = val(&data, "/deactivatedId");
            let delete_err = val(&data, "/deleteError");
            let rule = data["rules"]
                .as_array()
                .and_then(|rs| rs.iter().find(|r| rid(r) == deact_id))
                .cloned()
                .unwrap_or_else(|| json!({"id": deact_id, "enabled": false}));
            if self.server.editor.is_some() {
                self.close_form(ui);
            }
            self.server
                .cache
                .insert(account.into(), (std::time::Instant::now(), data));
            let _ = self.refresh(ui);
            if let Err(e) = self.confirm_server_reenable(account, rule, delete_err, ui) {
                ui.set_status(e.to_string().into());
            }
            return;
        }
        let conflict = data["conflict"] == true;
        if conflict && self.show_rule_conflict(account, &data, ui) {
            self.server
                .cache
                .insert(account.into(), (std::time::Instant::now(), data));
            return;
        }
        if conflict {
            if let Some(target_id) = pending_act {
                let target = data["rules"]
                    .as_array()
                    .and_then(|rs| rs.iter().find(|r| rid(r) == target_id))
                    .cloned();
                let other_active = data["rules"].as_array().and_then(|rs| {
                    rs.iter()
                        .find(|r| enabled(r) && rid(r) != target_id)
                        .map(label)
                });
                self.server
                    .cache
                    .insert(account.into(), (std::time::Instant::now(), data));
                let _ = self.refresh(ui);
                if let (Some(target), Some(other)) = (target, other_active) {
                    if !enabled(&target)
                        && self
                            .confirm_server_toggle(account, target, true, Some(other), ui)
                            .is_ok()
                    {
                        return;
                    }
                }
                ui.set_status(tr(ui, "Changed elsewhere, reloaded").into());
                return;
            }
        }
        if self.server.editor.is_some() {
            self.close_form(ui)
        }
        if data["listHeader"].is_array() {
            if let Some((id, seed)) = &mut self.server.seed {
                if id == account {
                    seed["headerContains"] = data["listHeader"].clone()
                }
            }
        }
        self.server
            .cache
            .insert(account.into(), (std::time::Instant::now(), data));
        if self.row_id.starts_with(&header(account))
            && self.row_id != header(account)
            && self
                .entries
                .iter()
                .find(|e| e.id == self.row_id)
                .is_none_or(|e| self.rule_at(e).is_null())
        {
            self.row_id = header(account)
        }
        ui.set_status(if conflict {
            tr(ui, "Changed elsewhere, reloaded").into()
        } else {
            "".into()
        });
        if let Err(e) = self.refresh(ui) {
            ui.set_status(e.to_string().into())
        }
        if self
            .server
            .seed
            .as_ref()
            .is_some_and(|(id, _)| id == account)
        {
            let seed = self.server.seed.take().unwrap().1;
            if let Err(e) = self.edit_server(account, "New", Value::Null, seed, ui) {
                ui.set_status(e.to_string().into())
            }
        }
    }
}
