//! Calendar sources, sticky notes and mailbox storage use the shared lazy
//! form, its focus trap, translated action keys and live status region.
use super::*;
use crate::{
    calendar::extras::COUNTRIES,
    i18n::{tr, tr_fmt, tr_str, tr1},
    store::local,
};

pub(super) fn request(a: &str, body: Value) -> Value {
    json!({"op":"organizer-tools","account":a,"body":body})
}
pub(super) fn form(name: &str) -> bool {
    matches!(
        name,
        "Calendar sources"
            | "Import calendar file"
            | "Subscribe to calendar"
            | "Country holidays"
            | "Calendar forecast"
            | "Sticky notes"
            | "Edit sticky note"
            | "Storage and archives"
            | "Archive and retention"
            | "Review transfer"
            | "Review retention"
    )
}
fn options(choices: &[(&str, &str)]) -> Vec<(String, String)> {
    choices
        .iter()
        .map(|(k, v)| (k.to_string(), tr_str(v)))
        .collect()
}
fn usage(v: &Value) -> String {
    crate::i18n::storage_usage(v["bytes"].as_u64().unwrap_or_default(), v["quota"].as_u64())
}
impl Workspace {
    pub(crate) fn organizer_panel(&mut self, account: &str, v: Value, ui: &Desktop) {
        self.settings_account = account.to_owned();
        match val(&v, "/panel").as_str() {
            "sources" => {
                let mut choices = options(&[
                    ("import", "Import calendar file"),
                    ("export-ics", "Export calendar file"),
                    ("subscribe", "Subscribe to calendar"),
                    ("holidays", "Country holidays"),
                    ("weather", "Calendar forecast"),
                ]);
                for (i, source) in v["sources"].as_array().into_iter().flatten().enumerate() {
                    if source["id"] == "forecast" {
                        continue;
                    }
                    let name = COUNTRIES
                        .iter()
                        .find(|(code, _)| source["country"] == *code)
                        .map(|(_, name)| tr_str(name))
                        .unwrap_or_else(|| crate::bidi::safe_identity(&val(source, "/label")));
                    choices.push((
                        format!("disable-{i}"),
                        tr1("Disable {}", &format!("{name} · {}", i + 1)),
                    ));
                }
                self.dialog(
                    ui,
                    "Calendar sources",
                    vec![choose_mapped("Calendar action", &choices)],
                    None,
                    &["Cancel", "Continue"],
                );
            }
            "notes" => {
                let mut choices = options(&[("new", "New sticky note")]);
                if self.current().provider == "outlook" {
                    if v["enabled"] == true {
                        choices.push(("sync".into(), tr("Sync notes").into()));
                    } else {
                        choices.push(("connect".into(), tr("Connect OneNote").into()));
                    }
                }
                for (i, n) in v["items"].as_array().into_iter().flatten().enumerate() {
                    let prefix = if n["conflict"] == true {
                        tr("Conflict copy")
                    } else if n["dirty"] == true {
                        tr("On this computer")
                    } else {
                        "OneNote"
                    };
                    let title = val(n, "/text")
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(55)
                        .collect::<String>();
                    choices.push((
                        i.to_string(),
                        format!(
                            "{} · {prefix} · {}",
                            i + 1,
                            crate::bidi::safe_identity(&title)
                        ),
                    ));
                }
                self.dialog(
                    ui,
                    "Sticky notes",
                    vec![choose_mapped("Note", &choices)],
                    None,
                    &["Cancel", "Continue"],
                );
                if v["conflicts"].as_u64().unwrap_or(0) > 0 {
                    ui.set_form_message(tr("Both versions of the note were saved.").into());
                } else if self.current().provider == "outlook" {
                    ui.set_form_message(
                        tr("OneNote sync saves each revision as a new page in Bareed.").into(),
                    );
                }
            }
            "storage" => {
                let mut sizes = vec![];
                let mut targets = options(&[("", "All folders")]);
                for f in v["folders"].as_array().into_iter().flatten() {
                    let name = crate::bidi::safe_identity(&val(f, "/name"));
                    let id = val(f, "/id");
                    sizes.push((id.clone(), format!("{name} · {}", usage(f))));
                    targets.push((id, name));
                }
                self.dialog(
                    ui,
                    "Storage and archives",
                    vec![
                        choose_mapped("Folder sizes", &sizes),
                        choose_mapped(
                            "Action",
                            &options(&[
                                ("policy", "Archive and retention"),
                                ("import", "Import PST or mbox"),
                                ("directory", "Import mail folder"),
                                ("pst", "Export Unicode PST"),
                                ("ansi", "Export ANSI PST"),
                                ("mbox", "Export mbox"),
                            ]),
                        ),
                        choose_mapped("Folders to export", &targets),
                    ],
                    None,
                    &["Cancel", "Continue"],
                );
                ui.set_form_message(
                    tr_fmt(
                        "Cached mail: {}. Estimated sizes: {}.",
                        &[&usage(&v), &v["estimates"]],
                    )
                    .into(),
                );
            }
            "transfer" => {
                self.dialog(ui, "Review transfer", vec![], None, &["Cancel", "Continue"]);
                let action = if v["request"]["format"] == "import" {
                    tr("Import into a local archive")
                } else {
                    tr("Export unencrypted copies")
                };
                ui.set_form_message(
                    tr_fmt(
                        "{} · {} messages in {} folders. Originals will be kept.",
                        &[&action, &v["messages"], &v["folders"]],
                    )
                    .into(),
                );
            }
            "policy" => {
                self.dialog(ui, "Review retention", vec![], None, &["Cancel", "Save"]);
                let exit = if v["request"]["exit"] == true {
                    tr1(
                        "Empty Deleted Items on every exit ({} messages now).",
                        &v["deleted"],
                    )
                } else {
                    tr("Exit cleanup is off.").to_string()
                };
                ui.set_form_message(
                    tr_fmt(
                        "Daily preview: {} to Archive, {} to Deleted Items. {}",
                        &[&v["archive"], &v["retain"], &exit],
                    )
                    .into(),
                );
            }
            _ => return,
        }
        self.draft_base = v;
    }
    pub(super) fn submit_organizer(&mut self, form: &str, ui: &Desktop) -> Result<Option<Value>> {
        let first = self.form_value(0);
        let a = self.settings_account.clone();
        let job = |b| Ok(Some(request(&a, b)));
        match form {
            "Calendar sources" => match first.as_str() {
                "import" => {
                    let mut targets = options(&[(local::CALENDAR, "On this computer")]);
                    if let Some(range) = &self.cal_range {
                        for (source, label) in calendar::writable_labels(&range.calendars) {
                            if source.id != local::CALENDAR {
                                targets.push((source.id, crate::bidi::safe_identity(&label)));
                            }
                        }
                    }
                    self.dialog(
                        ui,
                        "Import calendar file",
                        vec![choose_mapped("Calendar", &targets)],
                        None,
                        &["Cancel", "Continue"],
                    );
                }
                "export-ics" => return job(json!({"action":"export-ics"})),
                "subscribe" => {
                    self.dialog(
                        ui,
                        "Subscribe to calendar",
                        vec![field("Feed URL (HTTPS or webcal)", String::new())],
                        None,
                        &["Cancel", "Save"],
                    );
                }
                "holidays" => {
                    self.dialog(
                        ui,
                        "Country holidays",
                        vec![choose_mapped("Country", &options(COUNTRIES))],
                        None,
                        &["Cancel", "Save"],
                    );
                    ui.set_form_message(tr("Selected fixed dates only. No network needed.").into());
                }
                "weather" => {
                    let coords = self.draft_base["sources"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|s| s["id"] == "forecast")
                        .map(|v| val(v, "/coords"))
                        .unwrap_or_default();
                    self.dialog(
                        ui,
                        "Calendar forecast",
                        vec![field("Latitude, longitude", coords)],
                        None,
                        &["Cancel", "Save"],
                    );
                    ui.set_form_message(tr("Open-Meteo receives these coordinates hourly. Clear the field to turn it off.").into());
                }
                _ => {
                    let i = first
                        .strip_prefix("disable-")
                        .and_then(|s| s.parse::<usize>().ok())
                        .ok_or(tr("Select an item first."))?;
                    return job(
                        json!({"action":"disable","id":self.draft_base["sources"][i]["id"]}),
                    );
                }
            },
            "Import calendar file" => return job(json!({"action":"import","target":first})),
            "Subscribe to calendar" => return job(json!({"action":"subscribe","url":first})),
            "Country holidays" => return job(json!({"action":"holidays","country":first})),
            "Calendar forecast" => return job(json!({"action":"weather","location":first})),
            "Sticky notes" => {
                if first == "sync" {
                    return job(json!({"action":"sync-notes"}));
                }
                if first == "connect" {
                    let account = self.current().clone();
                    self.dialog(ui, "Connect OneNote", vec![], None, &["Cancel"]);
                    return Ok(Some(
                        json!({"op":"account","body":{"provider":"outlook","notesConsent":true,"expectedAccount":account.id,"expectedHomeId":account.home_id,"loginHint":account.email}}),
                    ));
                }
                let note = first
                    .parse::<usize>()
                    .ok()
                    .map(|i| self.draft_base["items"][i].clone())
                    .unwrap_or_default();
                self.dialog(
                    ui,
                    "Edit sticky note",
                    vec![multiline_field("Note text", val(&note, "/text"))],
                    None,
                    &["Cancel", "Save"],
                );
                self.draft_base = note;
            }
            "Edit sticky note" => {
                return job(
                    json!({"action":"save-note","base":self.draft_base,"text":self.fields[0].value.as_str()}),
                );
            }
            "Storage and archives" => {
                let format = self.form_value(1);
                if format != "policy" {
                    return job(
                        json!({"action":"transfer","format":format,"folder":self.form_value(2)}),
                    );
                }
                let p = &self.draft_base["policy"];
                let fields = vec![
                    field(
                        "Move Inbox mail to Archive after days",
                        p["archive"].to_string(),
                    ),
                    field(
                        "Move Archive mail to Deleted Items after days",
                        p["retain"].to_string(),
                    ),
                    choose_value(
                        "Empty Deleted Items on exit",
                        &["Off", "On"],
                        if p["exit"] == true { "On" } else { "Off" }.into(),
                    ),
                ];
                self.dialog(
                    ui,
                    "Archive and retention",
                    fields,
                    None,
                    &["Cancel", "Continue"],
                );
                ui.set_form_message(tr("Use 0 to disable a rule. Both rules use the received date. Exit cleanup permanently deletes cached trash.").into());
            }
            "Archive and retention" => {
                let days = |i| {
                    self.form_value(i)
                        .parse::<u32>()
                        .ok()
                        .filter(|&v| v <= 36500)
                        .ok_or(tr("Enter days from 0 to 36500."))
                };
                return job(
                    json!({"action":"preview-policy","policy":{"archive":days(0)?,"retain":days(1)?,"exit":self.form_value(2)=="On"}}),
                );
            }
            "Review retention" => {
                return job(json!({"action":"save-policy","policy":self.draft_base["request"]}));
            }
            "Review transfer" => return job(self.draft_base["request"].clone()),
            _ => return Err(tr("Unsupported action.").into()),
        }
        Ok(None)
    }
}
